//! Where the footage goes: into the replay, and into a recording the user has started.
//!
//! Nothing here waits for a drive. The writing is done on threads of its own, and when the
//! drive of the replay is gone, hangs or was never there, the replay goes on in memory.

use super::*;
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

/// Where the replay of one game is kept, and how much of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RingPlan {
    pub(super) mode: RingStorageMode,
    pub(super) path: PathBuf,
    pub(super) secs: u32,
    pub(super) kbps: u32,
}

impl RingPlan {
    /// `monitor_height`: the height of the monitor that is recorded, or that the game is on.
    pub(super) fn of(cfg: &AppConfig, paths: &LumaClipPaths, monitor_height: u32) -> Self {
        Self {
            mode: cfg.buffer.storage_mode,
            path: resolve_ring_path(cfg, paths),
            secs: cfg.buffer.replay_duration_secs,
            kbps: highest_bitrate_kbps(cfg, monitor_height),
        }
    }

    /// The same in memory, as far back as `free_bytes` of it allow.
    fn in_memory(&self, free_bytes: Option<u64>) -> Self {
        let bytes_per_sec = (u64::from(self.kbps) + 1024) * 1000 / 8;
        let fits = free_bytes.map_or(u64::from(self.secs), |free| free / MEMORY_SHARE / bytes_per_sec);
        Self {
            mode: RingStorageMode::RamOnly,
            secs: self.secs.min((fits as u32).max(SHORTEST_IN_MEMORY_SECS)),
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
    let (mut writer, reader) = match open_split(plan.mode, &plan.path, plan.secs, plan.kbps) {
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
        if let Some(manual) = &self.manual {
            if manual.file.push(Arc::clone(&piece)) {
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

    /// Seconds a save would hold.
    pub(super) fn ready_secs(&self) -> u32 {
        self.reader().map_or(0, RingSnapshotter::saveable_secs)
    }

    /// A save would find something, now or as soon as it is written.
    pub(super) fn has_footage(&self) -> bool {
        self.ready_secs() > 0 || self.ring.as_ref().is_some_and(|ring| !ring.on_the_way.is_empty())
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
        let chosen = self.plan.as_ref().map_or(ring.plan.secs, |plan| plan.secs);
        let fits = self.reader().and_then(RingSnapshotter::limited_to_secs).unwrap_or(ring.plan.secs);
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
pub(super) fn keep_until(
    until_us: i64,
    video: &mut Vec<StoredVideoPacket>,
    audio: &mut Vec<StoredAudioPacket>,
    markers: &mut Vec<HighlightMarker>,
) {
    video.retain(|p| p.pts_us <= until_us);
    audio.retain(|p| p.pts_us < until_us);
    markers.retain(|m| m.timestamp_ms as i64 * 1000 <= until_us);
}

/// Pieces of a whole monitor, until a look at the windows that began after them has found no
/// private one.
#[derive(Default)]
pub(super) struct HeldBack {
    pieces: VecDeque<GopChunk>,
    /// When the last look began that found none.
    clean_until_us: i64,
}

impl HeldBack {
    pub(super) fn hold(&mut self, piece: GopChunk) {
        self.pieces.push_back(piece);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    pub(super) fn clean_until_us(&self) -> i64 {
        self.clean_until_us
    }

    pub(super) fn found_clean(&mut self, look_began_us: i64) {
        self.clean_until_us = self.clean_until_us.max(look_began_us);
    }

    /// A private window has come up since the last clean look: what was recorded after that
    /// one goes.
    pub(super) fn found_private(&mut self) {
        let until_us = self.clean_until_us;
        for piece in &mut self.pieces {
            keep_until(until_us, &mut piece.video_packets, &mut piece.audio_packets, &mut piece.markers);
            piece.end_pts_us = piece.end_pts_us.min(until_us.max(piece.start_pts_us + 1));
        }
        self.pieces.retain(|piece| !piece.video_packets.is_empty());
    }

    /// The next piece that is known to be clean. `all`: no monitor is recorded, so every one is.
    pub(super) fn next(&mut self, all: bool) -> Option<GopChunk> {
        let last_picture_us = self.pieces.front()?.video_packets.last()?.pts_us;
        (all || last_picture_us <= self.clean_until_us)
            .then(|| self.pieces.pop_front())
            .flatten()
    }

    /// Whether they are clean will never be known.
    pub(super) fn drop_all(&mut self) {
        self.pieces.clear();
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
                secs: 60,
                kbps: 8_000,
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

    #[test]
    fn nothing_recorded_after_the_last_clean_look_is_kept() {
        let mut held = HeldBack::default();
        held.found_clean(900_000);
        held.hold(piece(0));
        held.hold(piece(1));
        // The last picture of the first piece was taken when that look began.
        assert_eq!(held.next(false).map(|p| p.start_pts_us), Some(0));
        assert!(held.next(false).is_none());

        held.found_clean(1_250_000);
        held.hold(piece(2));
        held.found_private();
        let rest = held.next(false).unwrap();
        let times: Vec<i64> = rest.video_packets.iter().map(|p| p.pts_us).collect();
        assert_eq!(times, [1_000_000, 1_100_000, 1_200_000]);
        assert_eq!((rest.audio_packets.len(), rest.end_pts_us), (3, 1_250_000));
        assert!(held.next(true).is_none() && held.is_empty());
    }
}
