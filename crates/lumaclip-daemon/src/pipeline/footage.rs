//! Where the footage goes: into the replay, and into a recording the user has started.
//!
//! Nothing here waits for a drive. The writing is done on threads of its own, and when the
//! drive of the replay is gone, hangs or was never there, the replay goes on in memory.

use super::*;
use lumaclip_buffer::open_split_with_ram_limit;
use std::collections::VecDeque;
use std::sync::OnceLock;
use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

/// A drive that leaves a piece lying for this long is not waited for any more. One that has
/// gone to sleep needs up to ten seconds.
const DRIVE_HANGS_AFTER: Duration = Duration::from_secs(12);
/// So many looks in a row have to find it hanging: after the PC has slept, a piece only seems
/// to have waited all night.
const HANGS_FOR_LOOKS: u32 = 3;
/// How long the end of the recorder waits for the replay's file to be gone.
const RING_CLOSES_WITHIN: Duration = Duration::from_secs(3);
/// A replay that has to move into memory gets at most this part of what is free there.
const MEMORY_SHARE: u64 = 4;
const SHORTEST_IN_MEMORY_SECS: u32 = 30;
const MAX_IN_MEMORY_SECS: u32 = 120;
const MIN_RAM_CEILING_BYTES: u64 = 64 * 1024 * 1024;

/// Where the replay of one game is kept, and how much of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RingPlan {
    pub(super) mode: RingStorageMode,
    pub(super) path: PathBuf,
    pub(super) requested_secs: u32,
    pub(super) secs: u32,
    pub(super) kbps: u32,
    pub(super) max_ram_bytes: Option<u64>,
}

impl RingPlan {
    /// `monitor_height`: the height of the monitor that is recorded, or that the game is on.
    pub(super) fn of(cfg: &AppConfig, paths: &LumaClipPaths, monitor_height: u32) -> Self {
        let base = Self {
            mode: cfg.buffer.storage_mode,
            path: resolve_ring_path(cfg, paths),
            requested_secs: cfg.buffer.replay_duration_secs,
            secs: cfg.buffer.replay_duration_secs,
            kbps: highest_bitrate_kbps(cfg, monitor_height),
            max_ram_bytes: None,
        };
        if cfg.buffer.storage_mode == RingStorageMode::RamOnly {
            base.in_memory(free_memory_bytes())
        } else {
            base
        }
    }

    /// The same in memory, capped to 2 minutes and as far back as `free_bytes` of it allow.
    fn in_memory(&self, free_bytes: Option<u64>) -> Self {
        let capped = self.secs.min(MAX_IN_MEMORY_SECS);
        let bytes_per_sec = (u64::from(self.kbps) + 1024) * 1000 / 8;
        let fits = free_bytes.map_or(u64::from(capped), |free| {
            (free / MEMORY_SHARE / bytes_per_sec).min(u64::from(capped))
        });
        let secs = capped.min((fits as u32).max(SHORTEST_IN_MEMORY_SECS));
        let planned_bytes = (u64::from(secs) + 4).saturating_mul(bytes_per_sec);
        let max_ram_bytes = Some(match free_bytes {
            Some(free) => planned_bytes.min((free / MEMORY_SHARE).max(MIN_RAM_CEILING_BYTES)),
            None => planned_bytes,
        });
        Self {
            mode: RingStorageMode::RamOnly,
            requested_secs: self.requested_secs,
            secs,
            max_ram_bytes,
            ..self.clone()
        }
    }
}

/// The bitrate the replay's file needs room for: that of the largest picture this monitor
/// can give. A game that starts in a small window can fill the screen a moment later.
pub(super) fn highest_bitrate_kbps(cfg: &AppConfig, monitor_height: u32) -> u32 {
    let chosen = match cfg.video.resolution {
        ResolutionPreset::P1080 => 1080,
        ResolutionPreset::P1440 => 1440,
        ResolutionPreset::P2160 => 2160,
        ResolutionPreset::Native => u32::MAX,
    };
    // Only the bitrate is read, and that follows the height.
    let height = monitor_height.min(chosen);
    cfg.video.resolve_encode_params(height * 16 / 9, height).max_bitrate_kbps
}

fn free_memory_bytes() -> Option<u64> {
    let mut info = PERFORMANCE_INFORMATION::default();
    let size = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
    unsafe { GetPerformanceInfo(&mut info, size) }.ok()?;
    Some(info.PhysicalAvailable as u64 * info.PageSize as u64)
}

pub(super) fn resolve_ring_path(cfg: &AppConfig, paths: &LumaClipPaths) -> PathBuf {
    cfg.buffer
        .ring_dir
        .as_ref()
        .map(|d| d.join("ring.luma"))
        .unwrap_or_else(|| paths.ring_file.clone())
}

enum RingOrder {
    Piece(Arc<GopChunk>),
    /// What follows is another game: nothing from before may get into its replays.
    AnotherGame,
}

/// One ring, and the thread that writes it.
struct Ring {
    plan: RingPlan,
    orders: Sender<RingOrder>,
    shared: Arc<RingShared>,
    thread: JoinHandle<()>,
    /// Sent and not stored yet, and since when.
    on_the_way: VecDeque<(Instant, Arc<GopChunk>)>,
    last_sent: Option<u64>,
    found_hanging: u32,
}

#[derive(Default)]
struct RingShared {
    /// There as soon as the ring is open.
    reader: OnceLock<RingSnapshotter>,
    /// The number of the last piece that was stored, plus one.
    stored: AtomicU64,
    /// Why the drive cannot be used, in words for the user. The thread has ended then.
    failure: OnceLock<String>,
    /// Nobody needs this ring any more: what still waits for it is not to be written.
    is_given_up: AtomicBool,
}

impl Ring {
    /// `before`: the thread of the ring whose place this one takes. Its file has to be gone
    /// first, or the room it needs is missing.
    fn open(plan: RingPlan, before: Option<JoinHandle<()>>, vitals: Arc<Vitals>) -> Result<Self> {
        let (orders, incoming) = unbounded();
        let shared = Arc::<RingShared>::default();
        let (thread_plan, thread_shared) = (plan.clone(), Arc::clone(&shared));
        let thread = thread::Builder::new()
            .name("lumaclip-ring-io".into())
            .spawn(move || {
                if let Some(before) = before {
                    let _ = before.join();
                }
                write_ring(&thread_plan, &incoming, &thread_shared, &vitals);
            })
            .context("Failed to start the thread that writes the replay")?;
        Ok(Self {
            plan,
            orders,
            shared,
            thread,
            on_the_way: VecDeque::new(),
            last_sent: None,
            found_hanging: 0,
        })
    }

    fn send(&mut self, piece: Arc<GopChunk>) {
        self.last_sent = Some(piece.gop_id);
        self.on_the_way.push_back((Instant::now(), Arc::clone(&piece)));
        // When the thread is gone, `Store::look_after` finds out and moves these pieces.
        let _ = self.orders.send(RingOrder::Piece(piece));
    }

    /// Why the drive is of no use any more. Never waits.
    fn trouble(&mut self) -> Option<String> {
        let stored = self.shared.stored.load(Ordering::Acquire);
        while self.on_the_way.front().is_some_and(|(_, piece)| piece.gop_id < stored) {
            self.on_the_way.pop_front();
        }
        if let Some(why) = self.shared.failure.get() {
            return Some(why.clone());
        }
        let hangs = self.on_the_way.front().is_some_and(|(sent, _)| sent.elapsed() > DRIVE_HANGS_AFTER);
        self.found_hanging = if hangs { self.found_hanging + 1 } else { 0 };
        (self.found_hanging >= HANGS_FOR_LOOKS)
            .then(|| format!("{} does not answer.", drive_name(&self.plan.path)))
    }
}

fn write_ring(plan: &RingPlan, orders: &Receiver<RingOrder>, shared: &RingShared, vitals: &Vitals) {
    unsafe {
        // Not Windows' background mode: that puts the writes behind everything else, and a
        // drive that is busy with the game would starve the replay.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let fail = |e: anyhow::Error| {
        tracing::error!("The replay cannot be kept on the drive: {e:#}");
        let _ = shared.failure.set(why_not_written(&e, &plan.path));
    };
    let (mut writer, reader) = match open_split_with_ram_limit(
        plan.mode,
        &plan.path,
        plan.secs,
        plan.kbps,
        plan.max_ram_bytes,
    ) {
        Ok(ring) => ring,
        Err(e) => return fail(e),
    };
    let _ = shared.reader.set(reader);
    for order in orders {
        if shared.is_given_up.load(Ordering::Relaxed) {
            return;
        }
        match order {
            RingOrder::AnotherGame => writer.begin_session(),
            RingOrder::Piece(piece) => {
                let id = piece.gop_id;
                if let Err(e) = writer.push_gop(piece) {
                    return fail(e);
                }
                shared.stored.store(id + 1, Ordering::Release);
                vitals.piece_stored();
            }
        }
    }
}

/// A recording the user has started and will stop.
pub(super) struct ManualRecording {
    pub(super) file: SpillWriter,
    pub(super) since: Instant,
    pub(super) began: DateTime<Utc>,
    pub(super) bytes: u64,
}

/// Takes the finished pieces.
pub(super) struct Store {
    vitals: Arc<Vitals>,
    next_id: u64,
    /// For the game that is recorded now.
    plan: Option<RingPlan>,
    ring: Option<Ring>,
    /// The thread of a ring that is being closed.
    closing: Option<JoinHandle<()>>,
    /// The next piece is the first one of another game. Until it comes, what is in the
    /// replay can still be saved.
    begins_anew: bool,
    /// Why the replay is in memory although it should be on a drive.
    no_drive: Option<String>,
    manual: Option<ManualRecording>,
    lost_pieces: u64,
    written_bytes: u64,
}

impl Store {
    /// `before`: a thread the first ring has to wait for.
    pub(super) fn new(vitals: Arc<Vitals>, before: Option<JoinHandle<()>>) -> Self {
        Self {
            vitals,
            next_id: 0,
            plan: None,
            ring: None,
            closing: before,
            begins_anew: false,
            no_drive: None,
            manual: None,
            lost_pieces: 0,
            written_bytes: 0,
        }
    }

    /// Another game begins, or the same one with other settings. The drive is tried (again).
    pub(super) fn begin(&mut self, plan: RingPlan) {
        self.plan = Some(plan);
        self.begins_anew = self.ring.is_some();
        if self.ring.is_none() {
            // Now and not with the first piece: a drive that sleeps is awake by then.
            self.open_ring();
        }
    }

    /// The game that was announced is gone before a piece of it came.
    pub(super) fn do_not_begin(&mut self) {
        self.begins_anew = false;
    }

    /// What there is belongs to the game before the one that is about to begin.
    pub(super) fn begins_anew(&self) -> bool {
        self.begins_anew
    }

    fn open_ring(&mut self) {
        let Some(plan) = self.plan.clone() else { return };
        self.close_ring();
        self.no_drive = None;
        match Ring::open(plan, self.closing.take(), Arc::clone(&self.vitals)) {
            Ok(ring) => self.ring = Some(ring),
            Err(e) => tracing::error!("There is no replay: {e:#}"),
        }
    }

    fn close_ring(&mut self) {
        // The thread ends when nobody can send it orders any more, and the file goes with it.
        if let Some(Ring { thread, .. }) = self.ring.take() {
            self.closing = Some(thread);
        }
    }

    /// Takes a finished piece for the replay and for the recording under way.
    pub(super) fn take(&mut self, mut piece: GopChunk) {
        piece.gop_id = self.next_id;
        self.next_id += 1;
        let piece = Arc::new(piece);
        if let Some(manual) = &mut self.manual {
            if manual.file.push(Arc::clone(&piece)) {
                manual.bytes += footage_bytes(&piece);
                self.written_bytes += footage_bytes(&piece);
            }
        }
        if std::mem::take(&mut self.begins_anew) {
            match &self.ring {
                // The ring there is will do, once it is empty.
                Some(ring) if self.plan.as_ref() == Some(&ring.plan) => {
                    let _ = ring.orders.send(RingOrder::AnotherGame);
                }
                _ => self.open_ring(),
            }
        }
        match &mut self.ring {
            Some(ring) => {
                if ring.plan.mode == RingStorageMode::DiskCircular {
                    self.written_bytes += footage_bytes(&piece);
                }
                ring.send(piece);
            }
            None => self.lost_pieces += 1,
        }
    }

    /// To be called once a second: a drive that is gone or hangs is given up, and what it had
    /// not taken yet goes into memory with everything that follows.
    pub(super) fn look_after(&mut self) {
        let Some(why) = self.ring.as_mut().and_then(Ring::trouble) else {
            return;
        };
        let Some(ring) = self.ring.take() else { return };
        tracing::error!("The replay goes on in memory: {why}");
        // Its thread is not waited for: Windows can hold it for minutes.
        ring.shared.is_given_up.store(true, Ordering::Relaxed);
        self.no_drive = Some(why);
        let plan = ring.plan.in_memory(free_memory_bytes());
        match Ring::open(plan, None, Arc::clone(&self.vitals)) {
            Ok(ring) => self.ring = Some(ring),
            Err(e) => tracing::error!("There is no replay: {e:#}"),
        }
        for (_, piece) in ring.on_the_way {
            match &mut self.ring {
                Some(ring) => ring.send(piece),
                None => self.lost_pieces += 1,
            }
        }
    }

    fn reader(&self) -> Option<&RingSnapshotter> {
        self.ring.as_ref()?.shared.reader.get()
    }

    /// The drive has answered: what it holds can be read.
    pub(super) fn is_open(&self) -> bool {
        self.reader().is_some()
    }

    /// Seconds a save would hold.
    pub(super) fn ready_secs(&self) -> u32 {
        self.reader().map_or(0, RingSnapshotter::saveable_secs)
    }

    /// A save would find something, now or as soon as it is written.
    pub(super) fn has_footage(&self) -> bool {
        self.ready_secs() > 0 || self.ring.as_ref().is_some_and(|ring| !ring.on_the_way.is_empty())
    }

    /// Whether everything that was sent has been stored.
    #[cfg(test)]
    pub(super) fn is_written(&mut self) -> bool {
        self.look_after();
        self.ring.as_ref().map_or(true, |ring| ring.on_the_way.is_empty())
    }

    /// `None`: the drive has not answered yet.
    pub(super) fn order(&self, secs: u32) -> Option<ReplayOrder> {
        let last_sent = self.ring.as_ref()?.last_sent;
        Some(self.reader()?.order_replay(secs, last_sent))
    }

    /// Why the replay is in memory although it should be on a drive.
    pub(super) fn no_drive(&self) -> Option<&str> {
        self.no_drive.as_deref()
    }

    /// How far back the replay can go when there is not enough room for the length the user
    /// chose.
    pub(super) fn room_for_secs(&self) -> Option<u32> {
        let ring = self.ring.as_ref()?;
        let chosen = self
            .plan
            .as_ref()
            .map_or(ring.plan.requested_secs, |plan| plan.requested_secs);
        let fits = self
            .reader()
            .and_then(RingSnapshotter::limited_to_secs)
            .unwrap_or(ring.plan.secs)
            .min(ring.plan.secs);
        (fits < chosen).then_some(fits)
    }

    pub(super) fn disk_mb(&self) -> f32 {
        self.reader().map_or(0.0, RingSnapshotter::disk_footprint_mb)
    }

    pub(super) fn lost_pieces(&self) -> u64 {
        self.lost_pieces
    }

    /// What went to a drive since the last time this was asked.
    pub(super) fn take_written_bytes(&mut self) -> u64 {
        std::mem::take(&mut self.written_bytes)
    }

    /// Lets go of the replay. Its file goes with it, and saves that were ordered keep theirs.
    pub(super) fn forget(&mut self) {
        self.close_ring();
        self.begins_anew = false;
        self.no_drive = None;
    }

    /// Starts a recording at `path`. A drive that cannot take it says so later:
    /// [`Self::recording_failure`].
    pub(super) fn start_recording(&mut self, path: &Path) -> Result<()> {
        self.manual = Some(ManualRecording {
            file: SpillWriter::create(path)?,
            since: Instant::now(),
            began: Utc::now(),
            bytes: 0,
        });
        Ok(())
    }

    pub(super) fn recording(&self) -> Option<&ManualRecording> {
        self.manual.as_ref()
    }

    /// Why the recording under way has ended by itself.
    pub(super) fn recording_failure(&self) -> Option<&str> {
        self.manual.as_ref()?.file.failed()
    }

    pub(super) fn end_recording(&mut self) -> Option<ManualRecording> {
        self.manual.take()
    }

    /// Ends the replay and waits a moment for its file to be gone.
    pub(super) fn close(mut self) {
        self.close_ring();
        let Some(thread) = self.closing.take() else { return };
        let deadline = Instant::now() + RING_CLOSES_WITHIN;
        while !thread.is_finished() {
            if Instant::now() >= deadline {
                // Windows deletes the file as soon as the drive answers, or LumaClip ends.
                tracing::warn!("The drive of the replay does not answer");
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn footage_bytes(piece: &GopChunk) -> u64 {
    let pictures = piece.video_packets.iter().map(|p| p.data.len());
    let sound = piece.audio_packets.iter().map(|p| p.data.len());
    pictures.chain(sound).sum::<usize>() as u64
}

/// Takes out what was recorded after `until_us`.
fn keep_until(until_us: i64, piece: &mut GopChunk) {
    piece.video_packets.retain(|p| p.pts_us <= until_us);
    piece.audio_packets.retain(|p| p.pts_us < until_us);
    piece.markers.retain(|m| m.timestamp_ms as i64 * 1000 <= until_us);
    piece.end_pts_us = piece.end_pts_us.min(until_us.max(piece.start_pts_us + 1));
}

/// Pieces of a whole monitor, until a look at the windows that began after them has found no
/// private one.
#[derive(Default)]
struct HeldBack {
    pieces: VecDeque<GopChunk>,
    /// When the last look began that found none.
    clean_until_us: i64,
}

impl HeldBack {
    /// A private window has come up since the last clean look: what was recorded after that
    /// one goes.
    fn found_private(&mut self) {
        for piece in &mut self.pieces {
            keep_until(self.clean_until_us, piece);
        }
        self.pieces.retain(|piece| !piece.video_packets.is_empty());
    }

    /// The next piece that is known to be clean. `all`: no monitor is recorded, so every one is.
    fn next(&mut self, all: bool) -> Option<GopChunk> {
        let last_picture_us = self.pieces.front()?.video_packets.last()?.pts_us;
        (all || last_picture_us <= self.clean_until_us)
            .then(|| self.pieces.pop_front())
            .flatten()
    }
}

/// A break between two pictures that is longer than this ends the piece where they stopped.
/// The muxer cuts a break of this length out of a clip.
pub(super) const CAPTURE_GAP_SEAL_US: i64 = 2_000_000;
/// Two packets of sound from before the first picture: a player needs them to get going.
const SOUND_BEFORE_US: i64 = 42_667;

/// Where to end the open piece when the next picture comes long after the last one; `None`
/// when it comes on time.
pub(super) fn capture_gap_seal_end(last_pts_us: i64, last_duration_us: i64, next_pts_us: i64) -> Option<i64> {
    let end_us = last_pts_us + last_duration_us.max(0);
    (next_pts_us - end_us > CAPTURE_GAP_SEAL_US).then_some(end_us)
}

/// What follows the piece that ends.
pub(super) enum Next {
    /// The picture of this time.
    PictureAt(i64),
    /// More pictures, as soon as the next one comes.
    Pictures,
    /// Nothing for a while. What was heard after the last picture goes with it.
    Nothing,
}

/// The way of the pieces: the one that is being recorded, those that wait for a look at the
/// windows, and the store.
pub(super) struct Reel {
    pub(super) store: Store,
    open: Option<GopChunk>,
    /// Marks of the open piece, or of the next one when none is open.
    marks: Vec<HighlightMarker>,
    held: HeldBack,
    /// A whole monitor is recorded: nothing is kept before it is known that no private
    /// window was to be seen. Not to be changed while [`Self::waits`].
    pub(super) is_watched: bool,
    /// When the last picture ended. `None`: nothing is being recorded.
    ended_us: Option<i64>,
    sound_from_us: i64,
    /// Of pieces that have lost all their pictures; it goes with the next one.
    heard: Vec<StoredAudioPacket>,
}

impl Reel {
    pub(super) fn new(store: Store) -> Self {
        Self {
            store,
            open: None,
            marks: Vec::new(),
            held: HeldBack::default(),
            is_watched: false,
            ended_us: None,
            sound_from_us: 0,
            heard: Vec::new(),
        }
    }

    /// How many pictures the open piece has.
    pub(super) fn pictures(&self) -> usize {
        self.open.as_ref().map_or(0, |piece| piece.video_packets.len())
    }

    /// When the last picture ended; `None` when the next one is the first after a break.
    pub(super) fn ended_us(&self) -> Option<i64> {
        self.ended_us
    }

    /// `begin` makes an empty piece when none is open.
    pub(super) fn add(&mut self, picture: StoredVideoPacket, begin: impl FnOnce() -> GopChunk) {
        if self.ended_us.is_none() {
            self.sound_from_us = picture.pts_us - SOUND_BEFORE_US;
            self.heard.clear();
        }
        self.ended_us = Some(picture.pts_us + picture.duration_us.max(0));
        let piece = self.open.get_or_insert_with(begin);
        piece.audio_packets.append(&mut self.heard);
        piece.video_packets.push(picture);
    }

    /// To be called after the first picture: sound from before it belongs to nothing.
    pub(super) fn add_sound(&mut self, packet: EncodedAudioPacket) {
        let is_too_early = packet.pts_us + packet.duration_us <= self.sound_from_us;
        if let Some(piece) = self.open.as_mut().filter(|_| !is_too_early) {
            piece.audio_packets.push(StoredAudioPacket {
                track_index: packet.track_index,
                track_name: packet.track_name.as_ref().to_owned(),
                data: packet.data,
                pts_us: packet.pts_us,
                duration_us: packet.duration_us,
            });
        }
    }

    pub(super) fn mark(&mut self, marker: HighlightMarker) {
        self.marks.push(marker);
    }

    /// Ends the open piece and sends it on its way.
    pub(super) fn end_piece(&mut self, light: HdrLightStats, next: Next) {
        if matches!(next, Next::Nothing) {
            self.ended_us = None;
        }
        let Some(mut piece) = self.open.take() else { return };
        let last = piece.video_packets.last();
        let (last_us, lasted_us) = last.map_or((piece.start_pts_us, 0), |p| (p.pts_us, p.duration_us));
        let stopped_us = last_us + lasted_us.max(0);
        let (end_us, goes_on) = match next {
            Next::PictureAt(next_us) => match capture_gap_seal_end(last_us, lasted_us, next_us) {
                Some(end_us) => (end_us, false),
                None => (next_us, true),
            },
            Next::Pictures => (stopped_us, true),
            Next::Nothing => (stopped_us, false),
        };
        piece.end_pts_us = end_us.max(piece.start_pts_us + 1);
        piece.hdr_stats = light;
        let ends_ms = (piece.end_pts_us / 1000).max(0) as u64;
        if goes_on {
            let marks = std::mem::take(&mut self.marks).into_iter();
            (piece.markers, self.marks) = marks.partition(|mark| mark.timestamp_ms < ends_ms);
        } else {
            piece.audio_packets.retain(|p| p.pts_us < end_us);
            // What was marked after the last picture is that picture.
            piece.markers = std::mem::take(&mut self.marks);
            for mark in &mut piece.markers {
                mark.timestamp_ms = mark.timestamp_ms.min(ends_ms.saturating_sub(1));
            }
        }
        self.held.pieces.push_back(piece);
        self.send();
    }

    fn send(&mut self) {
        while let Some(piece) = self.held.next(!self.is_watched) {
            self.store.take(piece);
        }
    }

    /// Whether pieces wait for the next look.
    pub(super) fn waits(&self) -> bool {
        !self.held.pieces.is_empty()
    }

    pub(super) fn waiting_pieces(&self) -> usize {
        self.held.pieces.len()
    }

    /// No private window could be seen when this look began.
    pub(super) fn found_clean(&mut self, look_began_us: i64) {
        self.held.clean_until_us = self.held.clean_until_us.max(look_began_us);
        self.send();
    }

    /// Whether what could be seen at this time may be kept, as far as is known by now.
    pub(super) fn is_clean(&self, at_us: i64) -> bool {
        !self.is_watched || at_us <= self.held.clean_until_us
    }

    /// A private window has come up since the last clean look: everything that was recorded
    /// after that one goes. Also when nobody can tell whether one has: then the pieces that
    /// wait would wait forever.
    pub(super) fn keep_only_clean(&mut self, light: HdrLightStats) {
        self.ended_us = None;
        if let Some(mut piece) = self.open.take() {
            piece.hdr_stats = light;
            piece.markers = std::mem::take(&mut self.marks);
            let last = piece.video_packets.last();
            piece.end_pts_us = last.map_or(piece.end_pts_us, |p| p.pts_us + p.duration_us.max(1));
            self.held.pieces.push_back(piece);
        }
        self.held.found_private();
        while let Some(piece) = self.held.pieces.pop_front() {
            self.store.take(piece);
        }
    }

    /// From this time on a whole monitor is recorded. What came before did not need a look, so the
    /// last one can be long ago.
    pub(super) fn watch_from(&mut self, at_us: i64) {
        self.is_watched = true;
        self.held.clean_until_us = at_us - 1;
    }

    /// Whether everything that was recorded until now may be kept, as far as is known.
    pub(super) fn is_all_clean(&self) -> bool {
        let last = self.open.as_ref().or(self.held.pieces.back());
        let last = last.and_then(|piece| piece.video_packets.last());
        last.map_or(true, |picture| self.is_clean(picture.pts_us))
    }

    /// Something else has come up on the monitor since the last clean look: the pictures from
    /// after that one go. Unlike [`Self::keep_only_clean`] this is no break. The next picture
    /// comes in a moment, from elsewhere, and what is heard and marked until then is kept.
    pub(super) fn go_on_from_the_last_clean(&mut self, light: HdrLightStats) {
        self.end_piece(light, Next::Pictures);
        let clean_until_us = self.held.clean_until_us;
        self.ended_us = self.ended_us.map(|ended_us| ended_us.min(clean_until_us));
        let mut marks = Vec::new();
        for mut piece in std::mem::take(&mut self.held.pieces) {
            piece.video_packets.retain(|p| p.pts_us <= clean_until_us);
            if let Some(last) = piece.video_packets.last() {
                piece.end_pts_us = piece.end_pts_us.min(last.pts_us + last.duration_us.max(1));
                self.store.take(piece);
            } else {
                self.heard.append(&mut piece.audio_packets);
                marks.append(&mut piece.markers);
            }
        }
        marks.append(&mut self.marks);
        self.marks = marks;
    }

    /// Lets go of everything that is not in the store yet.
    pub(super) fn drop_what_waits(&mut self) {
        (self.open, self.ended_us) = (None, None);
        self.marks.clear();
        self.held.pieces.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(pts_us: i64) -> StoredVideoPacket {
        StoredVideoPacket { data: vec![7; 100], pts_us, duration_us: 100_000, is_keyframe: true }
    }

    fn sound(pts_us: i64) -> StoredAudioPacket {
        StoredAudioPacket {
            track_index: 0,
            track_name: "Game".into(),
            data: vec![1; 10],
            pts_us,
            duration_us: 20_000,
        }
    }

    /// A piece of one second that begins at `second`, with ten pictures.
    fn piece(second: i64) -> GopChunk {
        let start_pts_us = second * 1_000_000;
        let times = (0..10).map(|n| start_pts_us + n * 100_000);
        GopChunk {
            gop_id: 0,
            start_pts_us,
            end_pts_us: start_pts_us + 1_000_000,
            width: 1920,
            height: 1080,
            fps: 10,
            codec: lumaclip_core::VideoCodec::Av110Bit,
            color_epoch: ColorSpaceEpoch::SdrRec709,
            hdr_stats: HdrLightStats::default(),
            sequence_header: vec![1, 2, 3],
            video_packets: times.clone().map(picture).collect(),
            audio_packets: times.map(sound).collect(),
            markers: Vec::new(),
        }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("lumaclip_footage_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn plan(&self) -> RingPlan {
            RingPlan {
                mode: RingStorageMode::DiskCircular,
                path: self.0.join("ring.luma"),
                requested_secs: 60,
                secs: 60,
                kbps: 8_000,
                max_ram_bytes: None,
            }
        }

        /// A place no ring can be made in: its folder is a file.
        fn plan_without_a_drive(&self) -> RingPlan {
            std::fs::write(self.0.join("no folder"), b"x").unwrap();
            RingPlan { path: self.0.join("no folder").join("ring.luma"), ..self.plan() }
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store() -> Store {
        Store::new(Arc::default(), None)
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_until_stored(store: &mut Store) {
        wait_for("the pieces were not stored", || {
            store.look_after();
            store.ring.as_ref().is_some_and(|ring| ring.on_the_way.is_empty())
        });
    }

    /// The second each piece of the replay begins at.
    fn replay(store: &Store) -> Vec<i64> {
        let snapshot = store.order(60).unwrap().wait(Duration::from_secs(5));
        let seconds = snapshot.read().map(|p| p.unwrap().start_pts_us / 1_000_000);
        seconds.collect()
    }

    #[test]
    fn what_is_stored_can_be_saved_and_the_file_goes_with_the_replay() {
        let folder = Folder::new("stored");
        let mut store = store();
        store.begin(folder.plan());
        (0..5).for_each(|s| store.take(piece(s)));
        wait_until_stored(&mut store);
        assert_eq!(replay(&store), [0, 1, 2, 3, 4]);
        assert_eq!((store.ready_secs(), store.no_drive()), (5, None));
        assert!(folder.plan().path.exists());
        assert!(store.vitals.facts(true, 60, 0).since_piece.is_some());

        store.close();
        assert!(!folder.plan().path.exists());
    }

    #[test]
    fn a_game_keeps_its_footage_until_the_first_piece_of_the_next_one() {
        let folder = Folder::new("next_game");
        let mut store = store();
        store.begin(folder.plan());
        (0..3).for_each(|s| store.take(piece(s)));
        wait_until_stored(&mut store);

        // A window that was a game for a moment only.
        store.begin(folder.plan());
        assert!(store.begins_anew());
        store.do_not_begin();
        assert_eq!(replay(&store), [0, 1, 2]);

        store.begin(folder.plan());
        assert_eq!(store.ready_secs(), 3);
        store.take(piece(10));
        wait_until_stored(&mut store);
        assert_eq!((replay(&store), store.ready_secs()), (vec![10], 1));

        // With other settings it is another file.
        store.begin(RingPlan { secs: 30, ..folder.plan() });
        store.take(piece(20));
        wait_until_stored(&mut store);
        assert_eq!(replay(&store), [20]);
        assert_eq!(store.ring.as_ref().unwrap().plan.secs, 30);
        store.close();
    }

    #[test]
    fn a_missing_drive_costs_no_piece_and_is_tried_again_for_the_next_game() {
        let folder = Folder::new("no_drive");
        let mut store = store();
        store.begin(folder.plan_without_a_drive());
        (0..3).for_each(|s| store.take(piece(s)));
        wait_for("it did not move into memory", || {
            store.look_after();
            store.no_drive().is_some()
        });
        store.take(piece(3));
        wait_until_stored(&mut store);
        assert_eq!(replay(&store), [0, 1, 2, 3]);
        assert_eq!(store.reader().unwrap().mode(), RingStorageMode::RamOnly);
        assert_eq!(store.lost_pieces(), 0);

        store.begin(folder.plan());
        store.take(piece(9));
        wait_until_stored(&mut store);
        assert_eq!((replay(&store), store.no_drive()), (vec![9], None));
        assert_eq!(store.reader().unwrap().mode(), RingStorageMode::DiskCircular);
        store.close();
    }

    #[test]
    fn a_drive_that_hangs_is_given_up_with_nothing_lost() {
        let folder = Folder::new("hangs");
        let (let_go, held) = bounded::<()>(1);
        let hanging = thread::spawn(move || {
            let _ = held.recv();
        });
        let mut store = Store::new(Arc::default(), Some(hanging));
        store.begin(folder.plan());
        (0..2).for_each(|s| store.take(piece(s)));
        store.look_after();
        assert_eq!((store.no_drive(), store.has_footage(), store.order(60).is_none()), (None, true, true));

        store.ring.as_mut().unwrap().on_the_way[0].0 -= DRIVE_HANGS_AFTER;
        // One look alone can mean that the PC has slept.
        (1..HANGS_FOR_LOOKS).for_each(|_| store.look_after());
        assert_eq!(store.no_drive(), None);
        store.look_after();
        assert!(store.no_drive().is_some_and(|why| why.ends_with("does not answer.")));
        wait_until_stored(&mut store);
        assert_eq!(replay(&store), [0, 1]);
        drop(let_go);
        store.close();
    }

    #[test]
    fn a_recording_gets_every_piece_and_says_when_it_cannot_go_on() {
        let folder = Folder::new("recording");
        let mut store = store();
        store.begin(RingPlan { mode: RingStorageMode::RamOnly, ..folder.plan() });
        store.take(piece(0));
        store.start_recording(&folder.0.join("manual_a.luma")).unwrap();
        (1..4).for_each(|s| store.take(piece(s)));
        let recording = store.end_recording().unwrap().file.finish().unwrap();
        assert_eq!((recording.file.len(), recording.failure), (3, None));

        store.start_recording(&folder.plan_without_a_drive().path).unwrap();
        wait_for("it did not say why", || store.recording_failure().is_some());
        // The replay goes on without it.
        store.take(piece(4));
        wait_until_stored(&mut store);
        assert_eq!(replay(&store), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn in_memory_the_replay_is_as_long_as_there_is_room() {
        let plan = Folder::new("memory").plan();
        assert_eq!(plan.in_memory(None).secs, 60);
        // A quarter of 40 MB at a good megabyte a second.
        assert_eq!(plan.in_memory(Some(180_000_000)).secs, 39);
        assert_eq!(plan.in_memory(Some(0)).secs, SHORTEST_IN_MEMORY_SECS);
        assert_eq!(plan.in_memory(Some(u64::MAX)).secs, 60);
    }

    #[test]
    fn the_replays_file_is_as_large_as_the_monitor_asks_for() {
        let mut cfg = AppConfig::default();
        let kbps = |cfg: &AppConfig, height| highest_bitrate_kbps(cfg, height);
        assert_eq!((kbps(&cfg, 1080), kbps(&cfg, 1440), kbps(&cfg, 2160)), (12_000, 20_000, 32_000));
        cfg.video.resolution = ResolutionPreset::P2160;
        assert_eq!(kbps(&cfg, 1440), 20_000);
        cfg.video.resolution = ResolutionPreset::P1080;
        assert_eq!(kbps(&cfg, 2160), 12_000);
    }

    fn reel(is_watched: bool) -> Reel {
        let mut reel = Reel::new(store());
        let mode = RingStorageMode::RamOnly;
        reel.store.begin(RingPlan {
            mode,
            path: PathBuf::new(),
            requested_secs: 60,
            secs: 60,
            kbps: 8_000,
            max_ram_bytes: None,
        });
        reel.is_watched = is_watched;
        reel
    }

    /// Records ten pictures a second from `from_ms` to `to_ms`.
    fn shoot(reel: &mut Reel, from_ms: i64, to_ms: i64) {
        for at_ms in (from_ms..to_ms).step_by(100) {
            reel.add(picture(at_ms * 1000), || {
                let nothing = (Vec::new(), Vec::new());
                let (video_packets, audio_packets) = nothing;
                GopChunk { start_pts_us: at_ms * 1000, video_packets, audio_packets, ..piece(0) }
            });
        }
    }

    fn hear(reel: &mut Reel, at_ms: &[i64]) {
        for ms in at_ms {
            reel.add_sound(EncodedAudioPacket {
                track_index: 0,
                track_name: "Game".into(),
                data: vec![1; 10],
                pts_us: ms * 1000,
                duration_us: 20_000,
                rms_db: -30.0,
            });
        }
    }

    fn mark(reel: &mut Reel, at_ms: &[u64]) {
        for &timestamp_ms in at_ms {
            let (id, kind) = (timestamp_ms.to_string(), MarkerKind::ManualPin);
            reel.mark(HighlightMarker { id, timestamp_ms, kind, label: None });
        }
    }

    /// Of every piece in the replay, in milliseconds: from, to, its sounds, its marks.
    fn kept(reel: &mut Reel) -> Vec<(i64, i64, Vec<i64>, Vec<u64>)> {
        wait_for("the replay did not open", || reel.store.reader().is_some());
        wait_until_stored(&mut reel.store);
        let snapshot = reel.store.order(60).unwrap().wait(Duration::from_secs(5));
        let pieces = snapshot.read().map(|piece| {
            let piece = piece.unwrap();
            let sounds = piece.audio_packets.iter().map(|p| p.pts_us / 1000).collect();
            let marks = piece.markers.iter().map(|m| m.timestamp_ms).collect();
            (piece.start_pts_us / 1000, piece.end_pts_us / 1000, sounds, marks)
        });
        pieces.collect()
    }

    fn end(reel: &mut Reel, next: Next) {
        reel.end_piece(HdrLightStats::default(), next);
    }

    #[test]
    fn a_pause_keeps_what_came_before_it() {
        let mut reel = reel(false);
        shoot(&mut reel, 1000, 2000);
        hear(&mut reel, &[1500, 1990, 2010]);
        // Marked after the last picture that there will be.
        mark(&mut reel, &[2050]);
        end(&mut reel, Next::Nothing);
        assert_eq!((reel.pictures(), reel.ended_us()), (0, None));

        // After it, picture and sound begin together.
        shoot(&mut reel, 9000, 9100);
        hear(&mut reel, &[2500, 8900, 8970, 9050]);
        end(&mut reel, Next::PictureAt(9_100_000));
        assert_eq!(
            kept(&mut reel),
            [(1000, 2000, vec![1500, 1990], vec![1999]), (9000, 9100, vec![8970, 9050], vec![])]
        );
        reel.store.close();
    }

    #[test]
    fn a_save_in_the_middle_costs_no_sound_and_no_mark() {
        let mut reel = reel(false);
        shoot(&mut reel, 0, 1000);
        hear(&mut reel, &[900, 1010]);
        mark(&mut reel, &[500, 1020]);
        end(&mut reel, Next::Pictures);
        shoot(&mut reel, 1000, 2000);
        // On its way when the piece before ended, and heard after the pictures stopped: the
        // computer slept.
        hear(&mut reel, &[990, 3000]);
        end(&mut reel, Next::PictureAt(9_000_000));
        assert_eq!(
            kept(&mut reel),
            [(0, 1000, vec![900, 1010], vec![500]), (1000, 2000, vec![990], vec![1020])]
        );
        reel.store.close();
    }

    #[test]
    fn going_back_to_the_window_costs_pictures_but_no_sound_and_no_mark() {
        let mut reel = reel(true);
        shoot(&mut reel, 0, 1000);
        hear(&mut reel, &[100, 650, 900]);
        mark(&mut reel, &[300, 800]);
        reel.found_clean(500_000);
        assert!(!reel.is_all_clean());
        reel.go_on_from_the_last_clean(HdrLightStats::default());
        assert!(!reel.waits() && reel.is_all_clean());
        assert_eq!((reel.pictures(), reel.ended_us()), (0, Some(500_000)));
        reel.is_watched = false;
        shoot(&mut reel, 1200, 1300);
        hear(&mut reel, &[1000, 1250]);
        end(&mut reel, Next::PictureAt(1_300_000));

        // The clean look was in the piece before, so this one loses every picture.
        reel.watch_from(1_300_000);
        shoot(&mut reel, 1300, 2000);
        end(&mut reel, Next::PictureAt(2_000_000));
        shoot(&mut reel, 2000, 2200);
        hear(&mut reel, &[2010, 2190]);
        mark(&mut reel, &[2100]);
        reel.found_clean(1_950_000);
        reel.go_on_from_the_last_clean(HdrLightStats::default());
        reel.is_watched = false;
        mark(&mut reel, &[2300]);
        shoot(&mut reel, 2400, 2500);
        hear(&mut reel, &[2290]);
        end(&mut reel, Next::PictureAt(2_500_000));
        assert_eq!(
            kept(&mut reel),
            [
                (0, 600, vec![100, 650, 900], vec![300, 800]),
                (1200, 1300, vec![1000, 1250], vec![]),
                (1300, 2000, vec![], vec![]),
                (2400, 2500, vec![2010, 2190, 2290], vec![2100, 2300]),
            ]
        );
        reel.store.close();
    }

    #[test]
    fn what_was_heard_before_a_break_is_not_heard_after_it() {
        let mut reel = reel(true);
        // Nothing of it was ever looked at.
        shoot(&mut reel, 100, 1000);
        hear(&mut reel, &[900]);
        reel.go_on_from_the_last_clean(HdrLightStats::default());
        // The window cannot be had either.
        end(&mut reel, Next::Nothing);
        reel.is_watched = false;
        shoot(&mut reel, 1500, 1600);
        end(&mut reel, Next::Nothing);
        assert_eq!(kept(&mut reel), [(1500, 1600, vec![], vec![])]);
        reel.store.close();
    }

    /// While the window is recorded a look is only told when something has changed.
    #[test]
    fn a_first_look_at_the_monitor_that_finds_something_costs_pictures_and_nothing_else() {
        let mut reel = reel(false);
        shoot(&mut reel, 0, 9000);
        end(&mut reel, Next::PictureAt(9_000_000));
        reel.watch_from(9_000_000);
        shoot(&mut reel, 9000, 9100);
        hear(&mut reel, &[9050]);
        reel.go_on_from_the_last_clean(HdrLightStats::default());
        assert_eq!(reel.ended_us(), Some(8_999_999), "nobody has to wonder about a break");
        reel.is_watched = false;
        shoot(&mut reel, 9200, 9300);
        end(&mut reel, Next::Nothing);
        assert_eq!(
            kept(&mut reel),
            [(0, 9000, vec![], vec![]), (9200, 9300, vec![9050], vec![])]
        );
        reel.store.close();
    }

    /// A look from the time of the window did not ask what else is on the monitor.
    #[test]
    fn a_look_from_before_the_monitor_was_recorded_says_nothing_about_it() {
        let mut reel = reel(false);
        reel.found_clean(1_050_000);
        reel.watch_from(1_000_000);
        assert!(reel.is_clean(999_999) && !reel.is_clean(1_000_000));
        shoot(&mut reel, 1000, 1100);
        end(&mut reel, Next::Pictures);
        assert!(reel.waits() && !reel.is_all_clean());
        reel.found_clean(1_100_000);
        assert!(!reel.waits() && reel.is_all_clean());
        reel.store.close();
    }

    #[test]
    fn of_a_whole_monitor_only_what_was_looked_at_is_kept() {
        let mut reel = reel(true);
        shoot(&mut reel, 0, 1000);
        end(&mut reel, Next::PictureAt(1_000_000));
        shoot(&mut reel, 1000, 2000);
        assert!(reel.waits() && kept(&mut reel).is_empty());
        assert!(!reel.is_clean(900_000));
        // The last picture of the first piece was taken when this look began.
        reel.found_clean(900_000);
        assert!(!reel.waits() && reel.is_clean(900_000));
        assert_eq!(kept(&mut reel).len(), 1);

        // A private window comes up in the middle of the second.
        hear(&mut reel, &[1100, 1400]);
        reel.found_clean(1_250_000);
        reel.keep_only_clean(HdrLightStats::default());
        assert_eq!((reel.waits(), reel.ended_us()), (false, None));
        let second = kept(&mut reel).pop().unwrap();
        assert_eq!(second, (1000, 1250, vec![1100], vec![]));

        // One that begins after the last clean look leaves nothing.
        shoot(&mut reel, 5000, 6000);
        reel.keep_only_clean(HdrLightStats::default());
        assert_eq!(kept(&mut reel).len(), 2);
        reel.store.close();
    }

    #[test]
    fn ram_only_clamps_hand_edited_600s_config_to_120s_and_reports_room() {
        let (root, paths, mut cfg) = super::super::tests::temp_paths("ram_clamp_600");
        cfg.buffer.storage_mode = RingStorageMode::RamOnly;
        cfg.buffer.replay_duration_secs = 600;
        let plan = RingPlan::of(&cfg, &paths, 1440);
        assert_eq!(plan.mode, RingStorageMode::RamOnly);
        assert_eq!(plan.requested_secs, 600);
        assert!(plan.secs <= MAX_IN_MEMORY_SECS);
        assert!(plan.secs >= SHORTEST_IN_MEMORY_SECS);
        assert!(plan.max_ram_bytes.is_some());

        let mut store = store();
        store.begin(plan);
        wait_for("the replay did not open", || store.is_open());
        assert!(store.room_for_secs().is_some_and(|secs| secs <= MAX_IN_MEMORY_SECS));
        store.close();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ram_only_respects_low_free_ram_and_sets_ceiling() {
        let plan = RingPlan {
            mode: RingStorageMode::RamOnly,
            path: PathBuf::new(),
            requested_secs: 600,
            secs: 600,
            kbps: 55_000,
            max_ram_bytes: None,
        };
        let tight = plan.in_memory(Some(400 * 1024 * 1024));
        assert_eq!(tight.requested_secs, 600);
        assert_eq!(tight.secs, SHORTEST_IN_MEMORY_SECS);
        assert_eq!(tight.max_ram_bytes, Some(100 * 1024 * 1024));

        let mid = plan.in_memory(Some(1_600 * 1024 * 1024));
        assert_eq!(mid.secs, 59);
        assert_eq!(mid.max_ram_bytes, Some(400 * 1024 * 1024));

        let none_free = plan.in_memory(Some(0));
        assert_eq!(none_free.secs, SHORTEST_IN_MEMORY_SECS);
        assert_eq!(none_free.max_ram_bytes, Some(MIN_RAM_CEILING_BYTES));

        let unknown = plan.in_memory(None);
        assert_eq!(unknown.secs, MAX_IN_MEMORY_SECS);
        assert_eq!(unknown.max_ram_bytes, Some((120 + 4) * 7_003_000));
    }

    #[test]
    fn ram_only_store_evicts_oldest_gops_under_max_ram_bytes() {
        let mut store = store();
        // Each `piece(s)` carries 3 + 10*100 + 10*10 = 1_103 bytes in memory.
        store.begin(RingPlan {
            mode: RingStorageMode::RamOnly,
            path: PathBuf::new(),
            requested_secs: 60,
            secs: 60,
            kbps: 8_000,
            max_ram_bytes: Some(3_000),
        });
        (0..5).for_each(|s| store.take(piece(s)));
        wait_until_stored(&mut store);
        assert_eq!(replay(&store), [3, 4]);
        assert_eq!(store.room_for_secs(), Some(2));
        store.close();
    }
}
