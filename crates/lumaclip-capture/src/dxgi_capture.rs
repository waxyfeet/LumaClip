use crate::cursor_overlay::{decode_pointer_shape, CursorOverlay, MAX_POINTER_SHAPE_BYTES};
use crate::display::{
    connected_monitors, get_output6_by_index, is_output_current, output_showing,
    query_output_info, refresh_adapter_if_stale, ConnectedMonitor,
};
use crate::gpu_pipeline::GpuDeviceContext;
use anyhow::{Context, Result};
use lumaclip_core::ColorSpaceEpoch;
use std::time::{Duration, Instant};
use windows::core::{Interface, HRESULT};
use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIOutput1, IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_MODE_CHANGE_IN_PROGRESS,
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_SESSION_DISCONNECTED,
    DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};
use windows::Win32::System::Performance::QueryPerformanceCounter;

const COLOR_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// An outage is over when the new duplication has worked for so long. One that Windows takes
/// away sooner belongs to the outage before.
const WORKS_AFTER: Duration = Duration::from_secs(1);
/// So many of one outage are replaced on the spot, and pictures go on. A switch to another
/// mode takes one or two away. A game that has the screen to itself takes them all.
const REPLACED_AT_ONCE: u32 = 3;

fn default_dxgi_format_for_epoch(epoch: &ColorSpaceEpoch) -> DXGI_FORMAT {
    if epoch.is_hdr() {
        DXGI_FORMAT_R16G16B16A16_FLOAT
    } else {
        DXGI_FORMAT_B8G8R8A8_UNORM
    }
}

/// Why there is no picture of a monitor. `to_string()` gives the words for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoPicture {
    /// Switched off or unplugged. Recording goes on by itself when it comes back.
    MonitorGone(String),
    /// Windows shows its lock screen or asks for permission, where no program may look. That
    /// is normal and passes.
    LockScreen,
    /// The screen is in a mode that Windows cannot copy, or it takes the screen away from
    /// everyone again and again. Both need a program that has it to itself: a game in
    /// exclusive full screen.
    ExclusiveAccess,
    /// Windows lets four programs at a time record the screen this way.
    TooManyRecorders,
}

impl std::fmt::Display for NoPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MonitorGone(name) => write!(f, "{name} is switched off or not connected."),
            Self::LockScreen => {
                f.write_str("The lock screen or a Windows security question is in front.")
            }
            Self::ExclusiveAccess => f.write_str(
                "LumaClip gets no picture of this game. Choose borderless or windowed in the game's settings.",
            ),
            Self::TooManyRecorders => {
                f.write_str("Too many programs are recording the screen at the same time.")
            }
        }
    }
}

/// What Windows' answer means, as far as it can be told.
fn no_picture_because(code: HRESULT, monitor: &str) -> Option<NoPicture> {
    match code {
        DXGI_ERROR_NOT_FOUND => Some(NoPicture::MonitorGone(monitor.into())),
        E_ACCESSDENIED | DXGI_ERROR_SESSION_DISCONNECTED => Some(NoPicture::LockScreen),
        DXGI_ERROR_UNSUPPORTED => Some(NoPicture::ExclusiveAccess),
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => Some(NoPicture::TooManyRecorders),
        _ => None,
    }
}

/// Puts the reason in front of an error, for whoever shows it.
fn with_reason(e: anyhow::Error, monitors: &[ConnectedMonitor]) -> anyhow::Error {
    let monitor = monitors.first().map_or("The chosen monitor", |m| &m.name);
    let code = e.downcast_ref::<windows::core::Error>().map(|e| e.code());
    match code.and_then(|code| no_picture_because(code, monitor)) {
        Some(reason) => e.context(reason),
        None => e,
    }
}

/// A time without a duplication that works.
struct Outage {
    since: Instant,
    reason: Option<NoPicture>,
    /// Attempts to end it, and the earliest time of the next one; avoids retrying and
    /// logging at capture frame rate.
    attempts: u32,
    retry_at: Instant,
    /// How many duplications Windows has taken away.
    taken_away: u32,
    /// Since when the one there is now has answered.
    works_since: Option<Instant>,
}

impl Outage {
    fn begin() -> Self {
        let now = Instant::now();
        Self {
            since: now,
            reason: None,
            attempts: 0,
            retry_at: now,
            taken_away: 0,
            works_since: None,
        }
    }

    /// Windows takes them all away.
    fn is_endless(&self) -> bool {
        self.taken_away > REPLACED_AT_ONCE
    }

    /// The duplication is gone. Returns whether to replace it on the spot; not when it never
    /// gave an answer, or that would be done over and over.
    fn lose(&mut self) -> bool {
        self.taken_away += 1;
        let has_worked = self.works_since.take().is_some();
        if self.is_endless() {
            self.reason = Some(NoPicture::ExclusiveAccess);
        }
        self.taken_away == 1 || (has_worked && !self.is_endless())
    }

    /// The duplication has answered. Returns whether the outage is over.
    fn answer(&mut self, now: Instant) -> bool {
        now.duration_since(*self.works_since.get_or_insert(now)) >= WORKS_AFTER
    }

    /// Whether pictures can be shown already. After a switch to another mode they go on with
    /// the first answer, but nothing is made of one now and then.
    fn has_pictures(&self) -> bool {
        self.works_since.is_some() && !self.is_endless()
    }
}

/// A picture that a capture hands out. It stays on the graphics card.
pub struct Picture {
    texture: Option<ID3D11Texture2D>,
    /// Windows has lent it, and gets it back when this is dropped.
    lent_by: Option<IDXGIOutputDuplication>,
}

impl Picture {
    /// `None`: it is still the one from before, and that was given back. What was made of it is
    /// all there is; see [`DxgiOutputCapturer::ask_again`].
    pub fn texture(&self) -> Option<&ID3D11Texture2D> {
        self.texture.as_ref()
    }
}

impl From<ID3D11Texture2D> for Picture {
    fn from(texture: ID3D11Texture2D) -> Self {
        Self { texture: Some(texture), lent_by: None }
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        if let Some(dupl) = self.lent_by.take() {
            self.texture = None;
            // What the graphics card was told to do with it comes first: Windows sees to that.
            let _ = unsafe { dupl.ReleaseFrame() };
        }
    }
}

/// The last desktop image.
enum Desktop {
    /// There is none, or it was taken in other colours or in another size.
    None,
    /// Windows had lent it, in this format, and has it back.
    GivenBack(DXGI_FORMAT),
    /// A copy: the mouse pointer is drawn on it, also when only the pointer moves.
    Kept(ID3D11Texture2D),
}

/// DXGI Output5 Desktop Duplication capturer (fallback & full-monitor mode). Hands out the
/// pictures of Windows without copying them, unless the mouse pointer is drawn on them.
/// Requests `[R16G16B16A16_FLOAT, R10G10B10A2_UNORM, B8G8R8A8_UNORM]` for full HDR + MPO support.
pub struct DxgiOutputCapturer {
    gpu: GpuDeviceContext,
    monitor_index: u32,
    /// The monitor this capturer was made for (all of them when several mirror each other).
    /// Its place in the list changes when monitors come and go. Empty when Windows did not
    /// say; then the place is all there is.
    monitors: Vec<ConnectedMonitor>,
    output6: IDXGIOutput6,
    dupl: Option<IDXGIOutputDuplication>,
    desktop: Desktop,
    color_epoch: ColorSpaceEpoch,
    width: u32,
    height: u32,
    using_legacy_dupl: bool,
    /// From the loss of the duplication (locked PC, UAC prompt, monitor unplugged) until a
    /// new one has worked for a while.
    outage: Option<Outage>,
    last_color_poll: Instant,
    /// Present while "Capture Mouse Cursor" is on. Desktop duplication leaves the pointer
    /// out of the desktop image, so it is drawn onto a copy of each frame. (While Windows draws
    /// it there itself nothing is: see [`Self::pointer_is_apart`].)
    cursor: Option<CursorOverlay>,
    /// `false` on a rotated display: the pointer position is reported in the rotated
    /// desktop's coordinates while the image is not rotated, so it would land elsewhere.
    pointer_drawable: bool,
    /// See [`Self::pointer_is_apart`].
    pointer_is_apart: bool,
    /// See [`Self::count_from_now`]. On the clock of the pictures.
    counts_from: i64,
    /// See [`Self::frame_serial`].
    frame_serial: u64,
    /// The copy handed out last (its address; `0` for none, also when the picture was lent), to
    /// notice a change between the plain desktop image and the one with the pointer on it.
    last_handed_out: usize,
}

/// Backoff between attempts to re-create the desktop duplication: 250 ms doubling to 2 s.
fn duplication_retry_delay(failures: u32) -> std::time::Duration {
    let exp = failures.saturating_sub(1).min(3);
    std::time::Duration::from_millis(250u64 << exp)
}

/// Answers that are about this moment and not about the way of asking. The older call would
/// be refused as well, or accepted an instant later, and then an HDR monitor would be
/// recorded in SDR until the next change of the display.
fn is_only_for_now(code: HRESULT) -> bool {
    matches!(
        code,
        E_ACCESSDENIED
            | DXGI_ERROR_SESSION_DISCONNECTED
            | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
            | DXGI_ERROR_MODE_CHANGE_IN_PROGRESS
            | DXGI_ERROR_ACCESS_LOST
            | DXGI_ERROR_DEVICE_REMOVED
            | DXGI_ERROR_DEVICE_RESET
    )
}

/// Surface formats to ask desktop duplication for. An SDR display is asked for 8-bit BGRA
/// only: with Auto Color Management (Windows 11 24H2+) the desktop is composed in FP16 even
/// though the display is SDR, and an FP16 frame would go through the HDR shader into a
/// stream tagged BT.709, giving dark, grey clips. DXGI converts to the requested format.
fn duplication_formats(is_hdr: bool) -> &'static [DXGI_FORMAT] {
    if is_hdr {
        &[
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        ]
    } else {
        &[DXGI_FORMAT_B8G8R8A8_UNORM]
    }
}

/// Whether at least half of the desktop image is new in a frame that is held: a game that
/// fills the screen draws all of it, a notification or a small video beside it does not.
unsafe fn most_is_new(
    dupl: &IDXGIOutputDuplication,
    frame_info: &DXGI_OUTDUPL_FRAME_INFO,
    width: u32,
    height: u32,
) -> bool {
    let size_of_one = std::mem::size_of::<RECT>();
    let mut parts =
        vec![RECT::default(); frame_info.TotalMetadataBufferSize as usize / size_of_one];
    let mut bytes = 0;
    let size = (parts.len() * size_of_one) as u32;
    if parts.is_empty() || dupl.GetFrameDirtyRects(size, parts.as_mut_ptr(), &mut bytes).is_err() {
        // Windows does not say which part.
        return true;
    }
    parts.truncate(bytes as usize / size_of_one);
    covers_half(&parts, width, height)
}

/// Whether this answer brings a picture, and one that was made after `from`. With neither a time
/// nor a number of pictures there is only news of the mouse pointer. What comes with that is no
/// picture, least of all with the first answer: that one is black.
fn brings_a_picture(answer: &DXGI_OUTDUPL_FRAME_INFO, from: i64) -> bool {
    match answer.LastPresentTime {
        0 => answer.AccumulatedFrames != 0,
        made_at => made_at > from,
    }
}

fn covers_half(parts: &[RECT], width: u32, height: u32) -> bool {
    let area = |part: &RECT| i64::from(part.right - part.left) * i64::from(part.bottom - part.top);
    parts.iter().map(area).sum::<i64>() * 2 >= i64::from(width) * i64::from(height)
}

impl DxgiOutputCapturer {
    /// `capture_cursor`: draw the Windows mouse pointer into the recorded frames.
    ///
    /// Where the reason of a failure is known, the error holds a [`NoPicture`]
    /// (`e.downcast_ref::<NoPicture>()`).
    pub fn new(gpu: GpuDeviceContext, monitor_index: u32, capture_cursor: bool) -> Result<Self> {
        let output6 = get_output6_by_index(&gpu.adapter, monitor_index)
            .map_err(|e| with_reason(e, &[]))?;
        let info = query_output_info(&output6, monitor_index)?;
        let mut monitors = connected_monitors();
        monitors.retain(|m| m.shows(&info.device_name));
        let mut cap = Self {
            gpu,
            monitor_index,
            monitors,
            output6,
            dupl: None,
            desktop: Desktop::None,
            color_epoch: info.color_epoch,
            width: info.width,
            height: info.height,
            using_legacy_dupl: false,
            outage: None,
            last_color_poll: Instant::now(),
            cursor: None,
            pointer_drawable: true,
            pointer_is_apart: false,
            counts_from: 0,
            frame_serial: 0,
            last_handed_out: 0,
        };
        cap.recreate_duplication()?;
        // After the duplication: creating a capturer is retried several times a second
        // while the desktop cannot be duplicated, and none of this is needed until it can.
        if capture_cursor {
            cap.start_drawing_the_pointer();
        }
        Ok(cap)
    }

    fn start_drawing_the_pointer(&mut self) {
        match CursorOverlay::new(&self.gpu.device) {
            Ok(overlay) => self.cursor = Some(overlay),
            Err(e) => tracing::warn!(
                "The mouse pointer cannot be drawn in Full Monitor capture ({e:#}); recording continues without it"
            ),
        }
        if !self.pointer_drawable {
            tracing::info!(
                "The display is rotated; the mouse pointer is not drawn in Full Monitor capture"
            );
        }
    }

    /// Switches the mouse pointer in the recorded frames on or off while recording goes on.
    pub fn set_cursor(&mut self, on: bool) {
        if on == self.cursor.is_some() {
            return;
        }
        self.cursor = None;
        if on {
            self.start_drawing_the_pointer();
            // Windows reports a pointer when it changes, and to a new duplication: with this
            // one, a pointer that keeps its shape would not be drawn at all.
            self.begin_anew();
            self.ask_again();
        }
    }

    /// Lets go of a duplication that works, for another one at once: to wait is for those that
    /// Windows refuses.
    fn begin_anew(&mut self) {
        self.dupl = None;
        if let Some(outage) = &mut self.outage {
            (outage.attempts, outage.retry_at) = (0, Instant::now());
        }
    }

    /// For whoever needs the picture itself while the one from before is still the newest: Windows
    /// is asked for the whole screen once more. Until it answers, in a moment, there is none.
    pub fn ask_again(&mut self) {
        if matches!(self.desktop, Desktop::GivenBack(_)) {
            // A new duplication gets a picture of all there is, also when nothing moves.
            self.begin_anew();
            self.desktop = Desktop::None;
        }
    }

    /// For how long the monitor could not be recorded, so that no picture came. `None` while
    /// it can, also when nothing moves on it.
    pub fn no_picture_for(&self) -> Option<Duration> {
        let outage = self.outage.as_ref().filter(|outage| !outage.has_pictures());
        outage.map(|outage| outage.since.elapsed())
    }

    /// The reason for that, when Windows tells it.
    pub fn no_picture_reason(&self) -> Option<&NoPicture> {
        self.outage.as_ref()?.reason.as_ref()
    }

    pub fn color_epoch(&self) -> ColorSpaceEpoch {
        self.color_epoch
    }

    /// The format the pictures of this monitor have as a rule. A single one may come in
    /// another (a full-screen game's own); that changes nothing about the recording, the
    /// conversion looks at the texture itself.
    pub fn pixel_format(&self) -> DXGI_FORMAT {
        default_dxgi_format_for_epoch(&self.color_epoch)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The part of the desktop that this monitor shows.
    pub fn area(&self) -> Option<RECT> {
        unsafe { self.output6.GetDesc1() }.ok().map(|desc| desc.DesktopCoordinates)
    }

    /// Whether the pictures stand the way the monitor shows them. Windows hands out those of a
    /// rotated display unrotated.
    pub fn is_upright(&self) -> bool {
        self.pointer_drawable
    }

    /// Whether there is a mouse pointer on this monitor that is not in the pictures, by the last
    /// frame that said anything about it. Otherwise there is none, or Windows draws it into them:
    /// as long as any program captures a window, and for a pointer that leaves a trail.
    pub fn pointer_is_apart(&self) -> bool {
        self.pointer_is_apart
    }

    /// No picture counts any more that was made before now. When the last window has just been let
    /// go of, Windows has already taken the mouse pointer out: it does so before that returns. The
    /// picture without it can be the only new one for a long time, so none may be missed.
    pub fn count_from_now(&mut self) {
        let _ = unsafe { QueryPerformanceCounter(&mut self.counts_from) };
    }

    /// The same, and the picture that is there does not count either.
    pub fn forget_what_was(&mut self) {
        self.desktop = Desktop::None;
        self.count_from_now();
    }

    /// A number that changes whenever [`Self::acquire_latest_picture`] hands out another
    /// picture than the time before (a new desktop image, the mouse pointer redrawn, the
    /// pointer gone), and stays the same while nothing on the display changed. Never equal
    /// to a number from another capturer.
    pub fn frame_serial(&self) -> u64 {
        self.frame_serial
    }

    /// Lets go of the duplication and asks for a new one.
    pub fn recreate_duplication(&mut self) -> Result<()> {
        let result = self.duplicate_monitor().map_err(|e| with_reason(e, &self.monitors));
        let reason = result.as_ref().err().and_then(|e| e.downcast_ref::<NoPicture>());
        // It does not end here: Windows can grant one and take it away again at once.
        let outage = self.outage.get_or_insert_with(Outage::begin);
        outage.works_since = None;
        if reason.is_some() || !outage.is_endless() {
            outage.reason = reason.cloned();
        }
        result
    }

    /// The output that this capturer's monitor shows, wherever it stands in the list by now.
    fn find_output(&self) -> Result<IDXGIOutput6> {
        let adapter = refresh_adapter_if_stale(&self.gpu.adapter)?;
        if self.monitors.is_empty() {
            return get_output6_by_index(&adapter, self.monitor_index);
        }
        connected_monitors()
            .iter()
            .filter(|m| self.monitors.iter().any(|mine| mine.id == m.id))
            .find_map(|m| output_showing(&adapter, m))
            .map(|(_, output6)| output6)
            .ok_or_else(|| windows::core::Error::from_hresult(DXGI_ERROR_NOT_FOUND).into())
    }

    fn duplicate_monitor(&mut self) -> Result<()> {
        let before =
            (self.color_epoch.is_hdr(), self.using_legacy_dupl, self.width, self.height);

        // Release old duplication first, but retain `desktop` across transient failures.
        self.dupl = None;
        let output6 = self.find_output()?;
        let info = query_output_info(&output6, self.monitor_index)?;

        let (dupl, color_epoch, using_legacy_dupl) = unsafe {
            let output5: IDXGIOutput5 = output6
                .cast()
                .context("Output does not support IDXGIOutput5")?;
            let formats = duplication_formats(info.color_epoch.is_hdr());
            match output5.DuplicateOutput1(&self.gpu.device, 0, formats) {
                Ok(d) => (d, info.color_epoch, false),
                Err(e) if is_only_for_now(e.code()) => return Err(e.into()),
                Err(e) => {
                    let output1: IDXGIOutput1 = output6.cast()?;
                    let d = output1.DuplicateOutput(&self.gpu.device).with_context(|| {
                        format!("DuplicateOutput1 failed ({e}) and DuplicateOutput as well")
                    })?;
                    tracing::warn!(
                        "DuplicateOutput1 failed ({e}), falling back to IDXGIOutput1::DuplicateOutput (SDR Rec.709)"
                    );
                    (d, ColorSpaceEpoch::SdrRec709, true)
                }
            }
        };

        self.output6 = output6;
        self.color_epoch = color_epoch;
        self.width = info.width;
        self.height = info.height;
        self.using_legacy_dupl = using_legacy_dupl;
        let is_other =
            before != (self.color_epoch.is_hdr(), self.using_legacy_dupl, self.width, self.height);
        if is_other {
            // Taken in other colours or in another size: not to be shown as a picture of now.
            self.desktop = Desktop::None;
        }
        let is_news = is_other || self.outage.is_none();
        self.pointer_drawable = unsafe {
            let rotation = dupl.GetDesc().Rotation;
            rotation == DXGI_MODE_ROTATION_IDENTITY || rotation == DXGI_MODE_ROTATION_UNSPECIFIED
        };
        if let Some(overlay) = self.cursor.as_mut() {
            // The old position may be wrong for the new mode, and the pointer may have been
            // hidden while there was no duplication: wait for the new one to report it.
            overlay.forget_position();
        }
        self.dupl = Some(dupl);
        self.last_color_poll = Instant::now();

        let colours = if self.color_epoch.is_hdr() { "HDR10/scRGB" } else { "SDR" };
        let message = format!(
            "DXGI DuplicateOutput1 initialized: {}x{} ({colours})",
            self.width, self.height
        );
        // A picture that stands still can be asked for again every few seconds.
        if is_news {
            tracing::info!("{message}");
        } else {
            tracing::debug!("{message}");
        }
        Ok(())
    }

    fn poll_color_space_if_due(&mut self) -> bool {
        if self.last_color_poll.elapsed() < COLOR_POLL_INTERVAL {
            return false;
        }
        self.last_color_poll = Instant::now();

        // Without a duplication there is nothing to adapt; the next one starts with the
        // colours as they are then.
        if self.using_legacy_dupl || self.dupl.is_none() {
            return false;
        }

        let was_hdr = self.color_epoch.is_hdr();
        self.refresh_color_epoch();
        if self.color_epoch.is_hdr() != was_hdr {
            tracing::info!(
                "DXGI detected live HDR toggle -> {}",
                if self.color_epoch.is_hdr() { "HDR10/scRGB" } else { "SDR Rec.709" }
            );
            // Clear stale cached texture immediately so DXGI_ERROR_WAIT_TIMEOUT can never
            // return a pre-transition surface into the new SDR/HDR epoch.
            self.desktop = Desktop::None;
            let _ = self.recreate_duplication();
            return true;
        }
        false
    }

    /// Reads the colours of the monitor as they are now.
    fn refresh_color_epoch(&mut self) {
        if !is_output_current(&self.output6) {
            if let Ok(fresh_out6) = self.find_output() {
                self.output6 = fresh_out6;
            }
        }
        if let Ok(info) = query_output_info(&self.output6, self.monitor_index) {
            self.color_epoch = info.color_epoch;
        }
    }

    /// The duplication. Without one: an attempt at a new one, when it is time for that.
    fn duplication(&mut self) -> Result<Option<IDXGIOutputDuplication>> {
        if self.dupl.is_none() {
            // While the desktop cannot be duplicated (lock screen, UAC prompt) retry with a
            // backoff and log once per outage instead of at capture frame rate.
            let outage = self.outage.get_or_insert_with(Outage::begin);
            let now = Instant::now();
            if now < outage.retry_at {
                return Ok(None);
            }
            outage.attempts += 1;
            outage.retry_at = now + duplication_retry_delay(outage.attempts);
            let first = outage.attempts == 1;
            if let Err(e) = self.recreate_duplication() {
                if self.gpu.is_lost_by(&e) {
                    return Err(e);
                }
                if first {
                    tracing::warn!(
                        "DXGI desktop duplication unavailable ({e:#}); retrying in the background"
                    );
                }
                return Ok(None);
            }
        }
        Ok(self.dupl.clone())
    }

    /// A frame says where the mouse pointer is when that has changed.
    fn take_note_of_the_pointer(&mut self, frame_info: &DXGI_OUTDUPL_FRAME_INFO) {
        if frame_info.LastMouseUpdateTime != 0 {
            self.pointer_is_apart = frame_info.PointerPosition.Visible.as_bool();
        }
    }

    /// The duplication has answered: what was wrong is over when it goes on doing so.
    fn answered(&mut self) {
        let is_over = |outage: &mut Outage| outage.answer(Instant::now());
        if let Some(outage) = self.outage.take_if(is_over).filter(|outage| outage.attempts > 1) {
            tracing::info!(
                "DXGI desktop duplication re-acquired after {} attempts",
                outage.attempts
            );
        }
    }

    /// The duplication failed. Replaces it on the spot, which is all a mode switch takes;
    /// when that does not help [`Self::duplication`] goes on trying.
    fn duplication_lost(
        &mut self,
        dupl: IDXGIOutputDuplication,
        e: windows::core::Error,
    ) -> Result<()> {
        // Windows gives a program one duplication per monitor. While this one is held nobody
        // gets another, neither this capturer nor the one that replaces it.
        drop(dupl);
        self.dupl = None;
        let outage = self.outage.get_or_insert_with(Outage::begin);
        let is_replaced_at_once = outage.lose();
        if outage.taken_away == REPLACED_AT_ONCE + 1 {
            tracing::warn!("Windows takes the screen away again and again: a game has it to itself");
        }
        let e = anyhow::Error::from(e);
        if self.gpu.is_lost_by(&e) {
            return Err(e);
        }
        if is_replaced_at_once {
            tracing::info!("DXGI mode-switch / access-lost ({e:#}) — rebuilding duplication");
            let _ = self.recreate_duplication();
        }
        Ok(())
    }

    /// Non-blocking acquire (`timeout_ms = 0`) of the latest desktop frame. Automatically recovers
    /// from `DXGI_ERROR_ACCESS_LOST` (HDR toggle / resolution switch / UAC prompt) and polls live
    /// HDR state every 500 ms.
    ///
    /// The picture is to be dropped as soon as it is of no more use, and long before the next call.
    /// While somebody has it Windows does not update it, and one that is given back just before the
    /// next call is not ready then: every second picture would be missed.
    ///
    /// `Ok(None)`: no picture this time (see [`Self::no_picture_for`]); asking again is all
    /// there is to do. After an error [`GpuDeviceContext::is_lost_by`] tells whether the
    /// graphics device is gone.
    pub fn acquire_latest_picture(&mut self) -> Result<Option<Picture>> {
        if self.poll_color_space_if_due() {
            return Ok(None);
        }
        let Some(dupl) = self.duplication()? else {
            return Ok(None);
        };

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        match unsafe { dupl.AcquireNextFrame(0, &mut frame_info, &mut resource) } {
            Ok(()) => {
                self.answered();
                self.take_note_of_the_pointer(&frame_info);
                let is_new = brings_a_picture(&frame_info, self.counts_from);
                // From here on it is given back whatever happens.
                let lent = Picture {
                    texture: resource.filter(|_| is_new).and_then(|res| res.cast().ok()),
                    lent_by: Some(dupl.clone()),
                };
                let is_new = lent.texture().map_or(Ok(false), |image| self.take_note_of(image));
                // The pointer shape can only be fetched while the frame is held.
                unsafe { self.read_pointer_update(&dupl, &frame_info) };
                let picture = self.hand_out(is_new?.then_some(lent));
                Ok(picture.filter(|_| self.no_picture_for().is_none()))
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                // Screen didn't change since last tick (CFR smooth!)
                self.answered();
                Ok(self.hand_out(None).filter(|_| self.no_picture_for().is_none()))
            }
            Err(e) => self.duplication_lost(dupl, e).map(|()| None),
        }
    }

    /// Whether most of the monitor shows something new since the last call. For whoever wants
    /// to know no more than that: no picture is handed out, and
    /// [`Self::acquire_latest_picture`] does not get to see the ones that were counted here.
    pub fn has_changed(&mut self) -> Result<bool> {
        let Some(dupl) = self.duplication()? else {
            return Ok(false);
        };
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match dupl.AcquireNextFrame(0, &mut frame_info, &mut resource) {
                Ok(()) => {
                    self.answered();
                    self.take_note_of_the_pointer(&frame_info);
                    // Without that time only the mouse pointer has moved.
                    let has_changed = frame_info.LastPresentTime != 0
                        && most_is_new(&dupl, &frame_info, self.width, self.height);
                    drop(resource);
                    let _ = dupl.ReleaseFrame();
                    Ok(has_changed)
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    self.answered();
                    Ok(false)
                }
                Err(e) => self.duplication_lost(dupl, e).map(|()| false),
            }
        }
    }

    /// Takes the pointer's position and, when it changed, its shape from a held frame.
    /// A mouse move arrives as a frame of its own, without a new desktop image.
    unsafe fn read_pointer_update(
        &mut self,
        dupl: &IDXGIOutputDuplication,
        frame_info: &DXGI_OUTDUPL_FRAME_INFO,
    ) {
        let Some(overlay) = self.cursor.as_mut() else {
            return;
        };
        if frame_info.LastMouseUpdateTime == 0 {
            return; // nothing about the pointer in this frame
        }
        let at = frame_info.PointerPosition;
        overlay.set_position(at.Position.x, at.Position.y, at.Visible.as_bool());

        let size = frame_info.PointerShapeBufferSize;
        if size == 0 || size > MAX_POINTER_SHAPE_BYTES {
            return; // same shape as before (or a size no pointer has)
        }
        let mut buffer = vec![0u8; size as usize];
        let mut needed = 0u32;
        let mut info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        if let Err(e) = dupl.GetFramePointerShape(
            size,
            buffer.as_mut_ptr() as *mut _,
            &mut needed,
            &mut info,
        ) {
            tracing::debug!("Could not read the mouse pointer shape ({e}); keeping the last one");
            return;
        }
        let Some(image) =
            decode_pointer_shape(info.Type, info.Width, info.Height, info.Pitch, &buffer)
        else {
            tracing::debug!(
                "Unusable mouse pointer shape (type {}, {}x{}, pitch {}); keeping the last one",
                info.Type,
                info.Width,
                info.Height,
                info.Pitch
            );
            return;
        };
        if let Err(e) = overlay.set_shape(&self.gpu.device, &image) {
            tracing::debug!("Could not upload the mouse pointer shape ({e:#}); keeping the last one");
        }
    }

    /// Hands out the newest picture, `new` when a desktop image has just come. Moves
    /// [`Self::frame_serial`] on when it is not the one handed out last time: a new image, the
    /// pointer was redrawn, or another texture (the pointer appeared or went, so the plain image
    /// and the copy changed places).
    fn hand_out(&mut self, new: Option<Picture>) -> Option<Picture> {
        let draws_before = self.cursor.as_ref().map(CursorOverlay::draws);
        let frame = self.frame_with_pointer();
        let draws_after = self.cursor.as_ref().map(CursorOverlay::draws);
        let handed_out = frame.as_ref().map_or(0, |tex| tex.as_raw() as usize);
        if new.is_some() || draws_after != draws_before || handed_out != self.last_handed_out {
            self.frame_serial = crate::next_frame_serial();
        }
        self.last_handed_out = handed_out;
        match self.desktop {
            Desktop::None => None,
            Desktop::Kept(_) => frame.map(Picture::from),
            Desktop::GivenBack(_) => Some(new.unwrap_or(Picture { texture: None, lent_by: None })),
        }
    }

    /// The copy of the desktop image, where there is one, with the mouse pointer drawn on a
    /// copy of it when "Capture Mouse Cursor" is on and the pointer is on this display.
    fn frame_with_pointer(&mut self) -> Option<ID3D11Texture2D> {
        let Desktop::Kept(desktop) = &self.desktop else {
            return None;
        };
        let desktop = desktop.clone();
        if !self.pointer_drawable {
            return Some(desktop);
        }
        let Some(overlay) = self.cursor.as_mut() else {
            return Some(desktop);
        };
        let sdr_white_nits = match self.color_epoch {
            ColorSpaceEpoch::HdrRec2020Pq {
                sdr_white_level_nits,
                ..
            } => sdr_white_level_nits,
            ColorSpaceEpoch::SdrRec709 => 80.0,
        };
        match overlay.compose(&self.gpu.device, &self.gpu.context, &desktop, sdr_white_nits) {
            Ok(frame) => Some(frame),
            Err(e) => {
                // Never worth losing footage over: stop drawing it for this capture.
                tracing::warn!(
                    "Could not draw the mouse pointer ({e:#}); recording continues without it"
                );
                self.cursor = None;
                Some(desktop)
            }
        }
    }

    /// A new desktop image has come. It is copied when the pointer is drawn on it, or when it
    /// cannot be read where it is. `false`: it is left out.
    fn take_note_of(&mut self, image: &ID3D11Texture2D) -> Result<bool> {
        let desc = desc_of(image);
        if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT && !self.color_epoch.is_hdr() {
            // What comes the way the desktop is composed, whatever was asked for, cannot be
            // recorded in SDR.
            return Ok(false);
        }
        let before = match &self.desktop {
            Desktop::None => None,
            Desktop::GivenBack(format) => Some(*format),
            Desktop::Kept(copy) => Some(desc_of(copy).Format),
        };
        if before.is_some_and(|before| before != desc.Format) && !self.using_legacy_dupl {
            self.refresh_color_epoch();
        }
        (self.width, self.height) = (desc.Width, desc.Height);

        let is_readable = desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0;
        if self.cursor.is_none() && is_readable {
            self.desktop = Desktop::GivenBack(desc.Format);
            return Ok(true);
        }
        let shape = |desc: D3D11_TEXTURE2D_DESC| (desc.Width, desc.Height, desc.Format);
        let copy = match std::mem::replace(&mut self.desktop, Desktop::None) {
            Desktop::Kept(copy) if shape(desc_of(&copy)) == shape(desc) => copy,
            _ => {
                let desc = D3D11_TEXTURE2D_DESC {
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    MiscFlags: 0,
                    Usage: D3D11_USAGE_DEFAULT,
                    CPUAccessFlags: 0,
                    ..desc
                };
                let mut copy = None;
                unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut copy)) }?;
                copy.context("CreateTexture2D returned no texture")?
            }
        };
        unsafe { self.gpu.context.CopyResource(&copy, image) };
        self.desktop = Desktop::Kept(copy);
        if let Some(overlay) = self.cursor.as_mut() {
            overlay.mark_desktop_changed();
        }
        Ok(true)
    }
}

fn desc_of(texture: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    desc
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };

    #[test]
    fn an_sdr_display_is_never_duplicated_as_fp16() {
        assert_eq!(duplication_formats(false), &[DXGI_FORMAT_B8G8R8A8_UNORM]);
        assert_eq!(duplication_formats(true)[0], DXGI_FORMAT_R16G16B16A16_FLOAT);
        assert!(duplication_formats(true).contains(&DXGI_FORMAT_B8G8R8A8_UNORM));
    }

    #[test]
    fn news_of_the_pointer_is_no_picture_and_neither_is_one_from_before() {
        let answer = |made_at, pictures| DXGI_OUTDUPL_FRAME_INFO {
            LastPresentTime: made_at,
            LastMouseUpdateTime: 500,
            AccumulatedFrames: pictures,
            ..Default::default()
        };
        assert!(!brings_a_picture(&answer(0, 0), 0));
        assert!(brings_a_picture(&answer(300, 1), 0) && brings_a_picture(&answer(0, 1), 0));
        let counts = [299, 300, 301].map(|made_at| brings_a_picture(&answer(made_at, 2), 300));
        assert_eq!(counts, [false, false, true]);
    }

    fn address(picture: &Picture) -> Option<usize> {
        picture.texture().map(|texture| texture.as_raw() as usize)
    }

    fn copy_of(cap: &DxgiOutputCapturer) -> Option<&ID3D11Texture2D> {
        if let Desktop::Kept(copy) = &cap.desktop { Some(copy) } else { None }
    }

    /// Runs only where the recorder itself can run (NVIDIA adapter, a desktop to duplicate):
    /// the real pointer of this desktop, drawn by the real driver.
    #[test]
    fn monitor_capture_numbers_its_pictures() {
        for cursor in [true, false] {
            let Some((_turn, _gpu, mut cap)) = real_capture(cursor) else { return };
            // What the recorder relies on to skip converting a picture twice: while the
            // number stays, the very same texture is handed out, or none when it was given
            // back; a new number is a higher one.
            let started = Instant::now();
            let mut last: Option<(u64, Option<usize>)> = None;
            let (mut ticks, mut pictures) = (0u32, 0u32);
            while started.elapsed() < Duration::from_millis(600) {
                if let Some(picture) = cap.acquire_latest_picture().expect("acquire") {
                    ticks += 1;
                    let (serial, raw) = (cap.frame_serial(), address(&picture));
                    assert_ne!(serial, 0, "a picture was handed out without a number");
                    match last {
                        Some((prev_serial, prev_raw)) if serial == prev_serial => {
                            let expected = prev_raw.filter(|_| cursor);
                            assert_eq!(raw, expected, "the same number for another texture");
                        }
                        Some((prev_serial, _)) => {
                            assert!(serial > prev_serial, "numbers only go up");
                            assert!(raw.is_some(), "a new picture, and nothing to see");
                            pictures += 1;
                        }
                        None => pictures += 1,
                    }
                    last = Some((serial, raw));
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            assert!(pictures > 0, "no picture");
            assert_eq!(copy_of(&cap).is_some(), cursor, "copied only for the pointer");
            eprintln!("monitor capture: {ticks} ticks, {pictures} different pictures");
        }
    }

    /// Windows' own picture is converted into the same as a copy of it is, and once it has been
    /// given back nothing of it stands in the way: Windows gives a program one duplication per
    /// monitor.
    #[test]
    fn a_lent_picture_is_as_good_as_a_copy_and_leaves_nothing_behind() {
        use crate::cursor_overlay::test_support::read_back;

        let Some((_turn, gpu, mut cap)) = real_capture(false) else { return };
        let mut pipe = crate::ColorConvertPipeline::new(gpu.clone(), 1280, 720, true)
            .expect("ColorConvertPipeline::new");
        for _ in 0..3 {
            let mut found = None;
            assert!(poll_until(&mut cap, |cap, picture| {
                let Some(lent) = picture.filter(|picture| picture.texture().is_some()) else {
                    return false;
                };
                let desc = D3D11_TEXTURE2D_DESC { MiscFlags: 0, ..desc_of(lent.texture().unwrap()) };
                let mut copy = None;
                unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut copy)) }.expect("copy");
                let copy = copy.unwrap();
                unsafe { gpu.context.CopyResource(&copy, lent.texture().unwrap()) };
                let of_lent = pipe.convert(lent.texture().unwrap(), cap.color_epoch(), true);
                // Before the graphics card has done any of it.
                drop(lent);
                let of_copy = pipe.convert(&copy, cap.color_epoch(), true);
                found = Some((of_lent.expect("convert"), of_copy.expect("convert")));
                true
            }));
            let (of_lent, of_copy) = found.unwrap();
            assert_ne!(of_lent.slot_index, of_copy.slot_index);
            let luma = |texture| read_back(&gpu.device, &gpu.context, texture, 2);
            assert!(luma(&of_lent.texture) == luma(&of_copy.texture), "another picture");
            // The conversion still knows the texture.
            cap.recreate_duplication().expect("the monitor is free");
        }
    }

    #[test]
    fn a_picture_can_be_had_again_while_nothing_moves() {
        let Some((_turn, _gpu, mut cap)) = real_capture(false) else { return };
        let is_there = |picture: Option<Picture>| picture.is_some_and(|p| p.texture().is_some());
        assert!(poll_until(&mut cap, |_, picture| is_there(picture)), "no picture");
        let before = cap.frame_serial();
        let started = Instant::now();
        cap.ask_again();
        // On most screens something moves by itself, and that would do as an answer here.
        assert!(cap.dupl.is_none() && matches!(cap.desktop, Desktop::None), "nobody is asked");
        assert!(poll_until(&mut cap, |_, picture| is_there(picture)), "no picture");
        assert!(cap.frame_serial() > before, "it could be taken for the one from before");
        eprintln!("the screen as a whole once more: after {:?}", started.elapsed());
        assert!(poll_until(&mut cap, |cap, _| cap.outage.is_none()), "nothing was wrong");
    }

    /// However often, and also when Windows has just taken the screen away: nothing has failed,
    /// so there is nothing to wait for. The first answer of a new duplication is only about the
    /// mouse pointer when one can be seen, and the picture that comes with it is black.
    #[test]
    fn a_picture_that_is_asked_for_again_comes_soon_and_is_not_black() {
        use crate::cursor_overlay::test_support::read_back;

        let Some((_turn, gpu, mut cap)) = real_capture(false) else { return };
        assert!(poll_until(&mut cap, |_, picture| picture.is_some()), "no picture");
        let mut waited = Vec::new();
        for nth in 0..6 {
            if nth == 3 {
                lose(&mut cap, DXGI_ERROR_ACCESS_LOST).expect("not a lost device");
                assert!(poll_until(&mut cap, |_, picture| picture.is_some()), "no picture");
            }
            cap.ask_again();
            let started = Instant::now();
            let picture = loop {
                assert!(started.elapsed() < Duration::from_millis(750), "after {waited:?}");
                let picture = cap.acquire_latest_picture().expect("acquire");
                if let Some(picture) = picture.filter(|picture| picture.texture().is_some()) {
                    break picture;
                }
            };
            waited.push(started.elapsed());
            let texture = picture.texture().unwrap();
            let is_hdr = desc_of(texture).Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
            let bytes = read_back(&gpu.device, &gpu.context, texture, if is_hdr { 8 } else { 4 });
            assert!(bytes.iter().any(|&byte| byte != 0), "a black picture");
        }
        eprintln!("asked again in a row: after {waited:?}");
    }

    /// The pointer is drawn on a copy, and that is of the newest picture. So is what is around it.
    #[test]
    fn the_copy_for_the_pointer_is_kept_up_to_date() {
        use crate::cursor_overlay::test_support::read_back;
        use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

        let Some((_turn, gpu, mut cap)) = real_capture(true) else { return };
        let (format, bpp) = if cap.color_epoch().is_hdr() {
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8)
        } else {
            (DXGI_FORMAT_B8G8R8A8_UNORM, 4)
        };
        let (width, height) = (16, 4);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        // In the upper half, and as wide as that.
        let pointer = decode_pointer_shape(2, width, height / 2, width * 4, &[255; 128]);
        let overlay = cap.cursor.as_mut().expect("the pointer is drawn");
        overlay.set_shape(&gpu.device, &pointer.expect("a shape")).unwrap();
        overlay.set_position(0, 0, true);
        cap.pointer_drawable = true;
        let mut copies = Vec::new();
        for shade in [7, 200] {
            let pixels = vec![shade; (width * height * bpp) as usize];
            let begin = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: width * bpp,
                ..Default::default()
            };
            let mut image = None;
            unsafe { gpu.device.CreateTexture2D(&desc, Some(&begin), Some(&mut image)) }.unwrap();
            assert!(cap.take_note_of(&image.unwrap()).expect("copied"));
            let copy = copy_of(&cap).expect("a copy");
            assert!(read_back(&gpu.device, &gpu.context, copy, bpp as usize) == pixels, "{shade}");
            copies.push(copy.as_raw());
            let drawn = cap.frame_with_pointer().expect("a picture");
            let drawn = read_back(&gpu.device, &gpu.context, &drawn, bpp as usize);
            let (upper, lower) = drawn.split_at(pixels.len() / 2);
            assert!(lower == &pixels[..lower.len()], "{shade}: around the pointer");
            assert!(upper != &pixels[..upper.len()], "{shade}: no pointer");
        }
        assert_eq!(copies[0], copies[1], "a new one for every picture");
    }

    #[test]
    fn monitor_capture_draws_the_pointer_and_nothing_else() {
        use crate::cursor_overlay::test_support::read_back;
        use windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE2D_DESC;

        let Some((_turn, gpu, mut cap)) = real_capture(true) else { return };
        assert!(cap.cursor.is_some(), "the pointer shaders must build on real hardware");
        // Stop at the first frame that has the pointer drawn and compare it at once: both
        // textures are updated in place by the next acquire.
        let started = Instant::now();
        let mut frames = 0u32;
        let mut found = None;
        while found.is_none() && started.elapsed() < Duration::from_millis(600) {
            if let Some(picture) = cap.acquire_latest_picture().expect("acquire") {
                frames += 1;
                let frame = picture.texture().expect("a copy is there all the time").clone();
                let desktop = copy_of(&cap).expect("a frame implies a desktop image").clone();
                if frame.as_raw() != desktop.as_raw() {
                    let rect = cap.cursor.as_ref().and_then(|c| c.visible_pointer_rect());
                    found = Some((frame, desktop, rect.expect("composited without a pointer")));
                }
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        assert!(cap.cursor.is_some(), "drawing the pointer failed and was switched off");
        // The composited frame differs from the desktop image inside the pointer's
        // rectangle and nowhere else.
        let Some((frame, desktop, (x, y, w, h))) = found else {
            eprintln!(
                "not checked: {frames} frames, but the pointer is hidden or not on this display"
            );
            return;
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { frame.GetDesc(&mut desc) };
        let bpp = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
        let a = read_back(&gpu.device, &gpu.context, &frame, bpp);
        let b = read_back(&gpu.device, &gpu.context, &desktop, bpp);
        assert!(b.iter().any(|&byte| byte != 0), "the copy is empty");
        let width = desc.Width as usize;
        let (mut inside, mut outside) = (0u32, 0u32);
        for (i, (pa, pb)) in a.chunks_exact(bpp).zip(b.chunks_exact(bpp)).enumerate() {
            if pa != pb {
                let (px, py) = ((i % width) as i32, (i / width) as i32);
                if px >= x && px < x + w && py >= y && py < y + h {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
        }
        eprintln!(
            "pointer {w}x{h} at ({x},{y}) on a {}x{} {:?} frame: {inside} pixels changed inside its rectangle, {outside} outside",
            desc.Width, desc.Height, desc.Format
        );
        assert_eq!(outside, 0, "pixels outside the pointer rectangle were changed");
        assert!(inside > 0, "the pointer left no mark on the frame");
        assert!(inside < (w * h) as u32, "the whole rectangle was painted, not a pointer shape");
    }

    /// The capture of the primary monitor, or `None` where that is not possible. Windows
    /// gives this process one at a time, so the tests that need it take turns.
    fn real_capture(
        cursor: bool,
    ) -> Option<(std::sync::MutexGuard<'static, ()>, GpuDeviceContext, DxgiOutputCapturer)> {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
        // LumaClip does so when it starts. To anybody else Windows only gives the screen in SDR.
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let Ok(gpu) = GpuDeviceContext::create_nvidia() else {
            eprintln!("skipped: no NVIDIA adapter");
            return None;
        };
        match DxgiOutputCapturer::new(gpu.clone(), 0, cursor) {
            Ok(cap) => {
                assert!(!cap.using_legacy_dupl, "that would test the way out for old PCs");
                Some((turn, gpu, cap))
            }
            Err(e) => {
                eprintln!("skipped: the desktop cannot be duplicated here ({e:#})");
                None
            }
        }
    }

    /// Asks for pictures for up to three seconds, until one satisfies `enough`.
    fn poll_until(
        cap: &mut DxgiOutputCapturer,
        mut enough: impl FnMut(&DxgiOutputCapturer, Option<Picture>) -> bool,
    ) -> bool {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) {
            let frame = cap.acquire_latest_picture().expect("acquire");
            if enough(cap, frame) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        false
    }

    fn lose(cap: &mut DxgiOutputCapturer, code: HRESULT) -> Result<()> {
        let dupl = cap.dupl.clone().expect("a duplication to lose");
        cap.duplication_lost(dupl, windows::core::Error::from_hresult(code))
    }

    /// With the mouse pointer drawn on it the last picture is kept, and without it only what was
    /// made of it.
    #[test]
    fn what_was_there_can_be_forgotten() {
        for cursor in [true, false] {
            let Some((_turn, _gpu, mut cap)) = real_capture(cursor) else { return };
            assert!(poll_until(&mut cap, |_, picture| picture.is_some()), "no picture");
            // The time alone says which of the next ones count.
            cap.count_from_now();
            assert!(cap.acquire_latest_picture().expect("acquire").is_some(), "it was still good");
            let (before, mut from, mut to) = (cap.frame_serial(), 0, 0);
            unsafe { QueryPerformanceCounter(&mut from) }.unwrap();
            cap.forget_what_was();
            unsafe { QueryPerformanceCounter(&mut to) }.unwrap();
            assert!((from..=to).contains(&cap.counts_from), "too many of them count, or too few");
            // Something new can have come in this very moment.
            let next = cap.acquire_latest_picture().expect("acquire");
            assert!(next.is_none() || cap.frame_serial() > before, "the one from before");
        }
    }

    #[test]
    fn where_the_pointer_is_stands_until_there_is_news_of_it() {
        let Some((_turn, _gpu, mut cap)) = real_capture(false) else { return };
        for (told_at, is_visible, is_apart) in
            [(5, true, true), (0, false, true), (6, false, false), (0, true, false)]
        {
            let mut news =
                DXGI_OUTDUPL_FRAME_INFO { LastMouseUpdateTime: told_at, ..Default::default() };
            news.PointerPosition.Visible = is_visible.into();
            cap.take_note_of_the_pointer(&news);
            assert_eq!(cap.pointer_is_apart(), is_apart, "{told_at}");
        }
    }

    #[test]
    fn a_lost_duplication_is_replaced_at_once() {
        let Some((_turn, _gpu, mut cap)) = real_capture(false) else { return };
        assert!(poll_until(&mut cap, |_, frame| frame.is_some()), "no picture");
        assert_eq!(cap.no_picture_for(), None);
        for _ in 0..REPLACED_AT_ONCE {
            // Windows refuses a second duplication of the same monitor: this only works when
            // the old one is really gone.
            lose(&mut cap, DXGI_ERROR_ACCESS_LOST).expect("not a lost device");
            assert!(cap.dupl.is_some(), "not replaced: {:?}", cap.no_picture_reason());
            // The last picture stays until the new duplication has one, also when its first
            // cannot be used.
            let frame = cap.acquire_latest_picture().expect("acquire").expect("no gap");
            let format = frame.texture().map(|texture| desc_of(texture).Format);
            let hdr = cap.color_epoch().is_hdr();
            assert!(hdr || format.map_or(true, |f| f == DXGI_FORMAT_B8G8R8A8_UNORM), "{format:?}");
            drop(frame);
            assert!(poll_until(&mut cap, |cap, _| cap.no_picture_for().is_none()));
        }
        // One that has worked for a second begins again from the start.
        assert!(poll_until(&mut cap, |cap, _| cap.outage.is_none()));
        // One that fails again before it has shown anything is not replaced over and over.
        lose(&mut cap, DXGI_ERROR_ACCESS_LOST).expect("not a lost device");
        lose(&mut cap, DXGI_ERROR_ACCESS_LOST).expect("not a lost device");
        assert!(cap.dupl.is_none() && cap.no_picture_for().is_some());
        assert!(poll_until(&mut cap, |cap, _| cap.no_picture_for().is_none()));
    }

    /// What a game in exclusive full screen can do to every duplication: it is granted, it
    /// answers once, and it is taken away.
    #[test]
    fn a_screen_that_is_taken_away_again_and_again_gives_no_picture_and_says_why() {
        let Some((_turn, _gpu, mut cap)) = real_capture(false) else { return };
        assert!(poll_until(&mut cap, |cap, _| cap.outage.is_none()));
        let (started, mut pictures, mut granted) = (Instant::now(), 0, 0);
        while started.elapsed() < Duration::from_millis(700) {
            pictures += u32::from(cap.acquire_latest_picture().expect("acquire").is_some());
            if cap.dupl.is_some() {
                granted += 1;
                lose(&mut cap, DXGI_ERROR_ACCESS_LOST).expect("not a lost device");
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        assert!(pictures <= 1 + REPLACED_AT_ONCE, "{pictures} pictures");
        assert!(granted <= 4 + REPLACED_AT_ONCE, "asked for the screen {granted} times");
        assert!(cap.no_picture_for().unwrap() >= Duration::from_millis(500));
        assert_eq!(cap.no_picture_reason(), Some(&NoPicture::ExclusiveAccess));
        // The game lets go of the screen. One picture does not mean much.
        let (mut answered_at, mut first_at) = (None, None);
        assert!(poll_until(&mut cap, |cap, frame| {
            let works = cap.outage.as_ref().map_or(true, |outage| outage.works_since.is_some());
            answered_at = answered_at.or(works.then(Instant::now));
            first_at = frame.map(|_| Instant::now());
            first_at.is_some()
        }));
        let waited = first_at.unwrap() - answered_at.unwrap();
        assert!(waited >= WORKS_AFTER - Duration::from_millis(50), "{waited:?}");
        assert_eq!((cap.no_picture_for(), cap.no_picture_reason()), (None, None));
    }

    #[test]
    fn an_outage_is_over_when_the_screen_is_not_taken_away_again_within_a_second() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        // A switch to another mode takes it away twice, and pictures go on.
        let mut outage = Outage::begin();
        for ms in [0, 300] {
            assert!(outage.lose() && !outage.has_pictures());
            assert!(!outage.answer(at(ms)) && outage.has_pictures());
        }
        assert!(!outage.answer(at(1_299)) && outage.answer(at(1_300)));

        // Each one is taken away before its second is over.
        let mut outage = Outage::begin();
        for ms in [0, 900, 1_800] {
            assert!(outage.lose() && !outage.answer(at(ms)) && outage.reason.is_none());
        }
        for ms in [2_700, 3_600, 4_500] {
            assert!(!outage.lose(), "not replaced on the spot any more");
            assert_eq!(outage.reason, Some(NoPicture::ExclusiveAccess));
            assert!(!outage.answer(at(ms)) && !outage.has_pictures());
        }
        assert!(outage.answer(at(5_500)), "it has worked for a second");
    }

    #[test]
    fn a_small_video_beside_the_game_is_not_the_game() {
        let part = |left, top, right, bottom| RECT { left, top, right, bottom };
        let is_new = |parts: &[RECT]| covers_half(parts, 2560, 1440);
        assert!(is_new(&[part(0, 0, 2560, 1440)]));
        assert!(is_new(&[part(0, 0, 1280, 1440)]));
        // Windows can tell it in strips.
        assert!(is_new(&[part(0, 0, 2560, 400), part(0, 400, 2560, 800)]));
        assert!(!is_new(&[part(1900, 1000, 2540, 1360), part(2200, 0, 2560, 200)]));
        assert!(!is_new(&[]));
    }

    /// Runs only where the recorder itself can run (NVIDIA adapter, a desktop to duplicate).
    #[test]
    fn whether_the_monitor_shows_something_new_can_be_asked_without_a_picture() {
        let Some((_turn, _gpu, mut cap)) = real_capture(false) else { return };
        let mut times = 0;
        for _ in 0..10 {
            times += u32::from(cap.has_changed().expect("asked"));
            std::thread::sleep(Duration::from_millis(20));
        }
        // The first picture of a duplication is new as a whole.
        assert!(times >= 1);
        assert!(matches!(cap.desktop, Desktop::None), "a picture was handed out");
        eprintln!("most of the screen was new in {times} of 10 looks");
    }

    #[test]
    fn a_monitor_that_is_gone_is_named_and_found_again() {
        let Some((_turn, gpu, mut cap)) = real_capture(false) else { return };
        assert!(poll_until(&mut cap, |_, frame| frame.is_some()), "no picture");
        assert!(!cap.monitors.is_empty(), "the monitor of this capture has no name");
        // The place in the list means nothing once the monitor is known.
        cap.monitor_index = 99;
        cap.recreate_duplication().expect("found by what it is");
        assert!(poll_until(&mut cap, |cap, _| cap.no_picture_for().is_none()));

        // Nobody pulls a plug here: the capturer looks for a monitor that does not exist.
        let known = cap.monitors.clone();
        let name = known[0].name.clone();
        cap.monitors.iter_mut().for_each(|m| m.id.push_str(" elsewhere"));
        lose(&mut cap, DXGI_ERROR_ACCESS_LOST).expect("not a lost device");
        for _ in 0..20 {
            assert!(cap.acquire_latest_picture().expect("acquire").is_none());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(cap.no_picture_for().unwrap() >= Duration::from_millis(100));
        assert_eq!(cap.no_picture_reason(), Some(&NoPicture::MonitorGone(name)));
        // It is plugged in again.
        cap.monitors = known;
        assert!(poll_until(&mut cap, |cap, frame| {
            frame.is_some() && cap.no_picture_for().is_none()
        }));
        assert_eq!(cap.no_picture_reason(), None);

        // The same goes for a start on a monitor that is not there.
        let e = DxgiOutputCapturer::new(gpu, 99, false).err().expect("there is no monitor 99");
        assert_eq!(
            e.downcast_ref::<NoPicture>(),
            Some(&NoPicture::MonitorGone("The chosen monitor".into()))
        );
    }

    #[test]
    fn a_lost_device_is_reported_and_leaves_the_monitor_to_others() {
        let Some((_turn, gpu, mut cap)) = real_capture(false) else { return };
        assert!(!gpu.is_device_lost());
        let e = lose(&mut cap, DXGI_ERROR_DEVICE_REMOVED).expect_err("this ends the capture");
        assert!(gpu.is_lost_by(&e) && gpu.is_lost_by(&e.context("while recording")));
        assert!(!gpu.is_lost_by(&anyhow::anyhow!("something else")));
        assert!(cap.no_picture_for().is_some());
        // The old capturer still exists and no longer stands in the way.
        let mut next = DxgiOutputCapturer::new(gpu, 0, false).expect("the monitor is free");
        assert!(poll_until(&mut next, |_, frame| frame.is_some()), "no picture");
        drop(cap);
    }

    /// After a lost device all is made anew, maybe many times before it works. One object
    /// that stayed would keep the old device, and the video memory of everything on it.
    #[test]
    fn nothing_is_left_of_a_lost_device_when_all_is_made_anew() {
        // Everything that was made on a device and still exists holds a reference to it.
        let references = |gpu: &GpuDeviceContext| unsafe {
            let (device, unknown) = (gpu.device.as_raw(), &gpu.device.vtable().base__);
            (unknown.AddRef)(device);
            (unknown.Release)(device)
        };
        for _ in 0..4 {
            let Some((_turn, gpu, mut cap)) = real_capture(true) else { return };
            let mut pipe = crate::ColorConvertPipeline::new(gpu.clone(), 1280, 720, true)
                .expect("ColorConvertPipeline::new");
            assert!(poll_until(&mut cap, |cap, frame| {
                let texture = frame.as_ref().and_then(Picture::texture);
                texture.is_some_and(|f| pipe.convert(f, cap.color_epoch(), true).is_ok())
            }));
            assert!(pipe.take_light_sample().is_none(), "nothing has been fetched yet");
            lose(&mut cap, DXGI_ERROR_DEVICE_REMOVED).expect_err("this ends the capture");
            let in_use = references(&gpu);
            drop((pipe, cap));
            let unused = GpuDeviceContext::create_nvidia().expect("the next device");
            assert_eq!(references(&gpu), references(&unused), "{in_use} while in use");
        }
    }

    #[test]
    fn the_pointer_can_be_switched_while_recording() {
        let Some((_turn, _gpu, mut cap)) = real_capture(false) else { return };
        // Before the first picture as well: how the pointer looks may have been told already.
        cap.set_cursor(true);
        assert!(cap.dupl.is_none(), "nobody will tell it again");
        cap.set_cursor(false);
        assert!(poll_until(&mut cap, |_, frame| frame.is_some()), "no picture");
        cap.set_cursor(true);
        assert!(cap.cursor.is_some(), "the pointer shaders must build on real hardware");
        // Nobody moves the mouse here: the pointer has to come with the new duplication.
        let drawn = poll_until(&mut cap, |cap, frame| {
            let desktop = copy_of(cap).map(|tex| tex.as_raw() as usize);
            frame.is_some_and(|frame| address(&frame) != desktop)
        });
        assert!(copy_of(&cap).is_some(), "there is nothing it could be drawn on");
        if !drawn {
            eprintln!("not checked: the pointer is hidden or not on this display");
        }
        cap.set_cursor(true); // already on: nothing is thrown away
        assert!(cap.dupl.is_some());
        cap.set_cursor(false);
        let serial = cap.frame_serial();
        let frame = cap.acquire_latest_picture().expect("acquire").expect("no gap");
        // The copy, until the screen shows something new.
        let desktop = copy_of(&cap).map(|tex| tex.as_raw() as usize);
        assert!(address(&frame).is_some() && desktop.map_or(true, |d| address(&frame) == Some(d)));
        assert!(!drawn || cap.frame_serial() > serial, "a picture without the pointer is new");
    }

    #[test]
    fn the_reasons_are_told_apart_and_in_plain_words() {
        let say = |code| no_picture_because(code, "DELL AW3423DW").map(|r| r.to_string());
        for (code, words) in [
            (DXGI_ERROR_NOT_FOUND, "DELL AW3423DW is switched off or not connected."),
            (E_ACCESSDENIED, "The lock screen or a Windows security question is in front."),
            (
                DXGI_ERROR_UNSUPPORTED,
                "LumaClip gets no picture of this game. Choose borderless or windowed in the game's settings.",
            ),
        ] {
            assert_eq!(say(code).as_deref(), Some(words));
        }
        // Nothing is made up about the rest.
        assert_eq!(say(DXGI_ERROR_ACCESS_LOST), None);
        // The reason is in front and the cause stays readable behind it.
        let cause = windows::core::Error::from_hresult(E_ACCESSDENIED);
        let e = with_reason(anyhow::Error::from(cause).context("DuplicateOutput"), &[]);
        assert_eq!(e.downcast_ref::<NoPicture>(), Some(&NoPicture::LockScreen));
        assert!(e.downcast_ref::<windows::core::Error>().is_some());
    }

    #[test]
    fn duplication_retry_backs_off_to_two_seconds() {
        let ms = |n| duplication_retry_delay(n).as_millis();
        assert_eq!((ms(1), ms(2), ms(3), ms(4), ms(50)), (250, 500, 1000, 2000, 2000));
    }
    use lumaclip_core::MasteringDisplayMetadata;

    fn sample_hdr_epoch() -> ColorSpaceEpoch {
        ColorSpaceEpoch::HdrRec2020Pq {
            mastering_display: MasteringDisplayMetadata::default(),
            sdr_white_level_nits: 240.0,
        }
    }

    #[test]
    fn default_dxgi_format_matches_sdr_and_hdr_epochs() {
        assert_eq!(
            default_dxgi_format_for_epoch(&ColorSpaceEpoch::SdrRec709),
            DXGI_FORMAT_B8G8R8A8_UNORM
        );
        assert_eq!(
            default_dxgi_format_for_epoch(&sample_hdr_epoch()),
            DXGI_FORMAT_R16G16B16A16_FLOAT
        );
    }
}
