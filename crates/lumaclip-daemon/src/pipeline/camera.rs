//! What takes the pictures: the capture of a window or of a monitor, the conversion for the
//! encoder, and the encoder. All three live on the graphics card, and come and go together.

use super::lookout::window;
use super::*;
use crate::game_detect::monitor_area;
use crate::health::problem;
use lumaclip_capture::display::{find_nvidia_adapter, get_output6_by_index};
use lumaclip_capture::{list_monitors, resolve_monitor, NoPicture, Picture};
use lumaclip_core::config::VideoConfig;
use lumaclip_core::{HealthFix, HealthProblem, VideoCodec};
use lumaclip_encode::sys::load_nvenc_api;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};

/// The graphics card, and what its encoder can do.
pub(super) struct Card {
    pub(super) gpu: GpuDeviceContext,
    av1: bool,
    hevc: bool,
}

pub(super) enum NoCard {
    /// Trying again changes nothing.
    ForGood(HealthProblem),
    Now(anyhow::Error),
}

impl Card {
    pub(super) fn open() -> Result<Self, NoCard> {
        let useless = |text: &str| NoCard::ForGood(problem("no_card", "", text, None));
        let gpu = GpuDeviceContext::create_nvidia().map_err(|e| match find_nvidia_adapter() {
            Ok(_) => NoCard::Now(e),
            Err(_) => {
                useless("LumaClip needs an NVIDIA RTX graphics card, and found none in this PC.")
            }
        })?;
        let caps = NvencEncoder::probe_capabilities(&gpu.device).map_err(|e| {
            match load_nvenc_api() {
                Ok(_) => NoCard::Now(e),
                Err(driver) => {
                    let text = format!("The graphics driver has to be updated: {driver}.");
                    let restart = Some(HealthFix::RestartRecorder);
                    NoCard::ForGood(problem("no_driver", "", text, restart))
                }
            }
        })?;
        tracing::info!(
            "Encoder: driver {}.{} | AV1 10-bit={} | HEVC 10-bit={} | split frame={}",
            caps.driver_nvenc_version.0,
            caps.driver_nvenc_version.1,
            caps.supports_av1_10bit,
            caps.supports_hevc_10bit,
            caps.supports_split_frame
        );
        let (av1, hevc) = (caps.supports_av1_10bit, caps.supports_hevc_10bit);
        select_effective_codec(VideoCodec::Av110Bit, av1, hevc)
            .map_err(|e| useless(&e.to_string()))?;
        Ok(Self { gpu, av1, hevc })
    }

    /// `asked`, or the other one when the card has no encoder for it.
    pub(super) fn codec_for(&self, asked: VideoCodec) -> VideoCodec {
        select_effective_codec(asked, self.av1, self.hevc).unwrap_or(asked)
    }

    /// To be called when a camera was let go of. Direct3D frees its memory only with the
    /// next work for the card, and while nothing is recorded there is none.
    pub(super) fn give_memory_back(&self) {
        unsafe {
            self.gpu.context.ClearState();
            self.gpu.context.Flush();
        }
    }
}

/// Chooses the effective hardware 10-bit codec for the active GPU, automatically falling back
/// from AV1 10-bit to HEVC 10-bit on RTX 20/30-series GPUs.
pub fn select_effective_codec(
    requested: VideoCodec,
    supports_av1_10bit: bool,
    supports_hevc_10bit: bool,
) -> Result<VideoCodec> {
    match (requested, supports_av1_10bit, supports_hevc_10bit) {
        (VideoCodec::Av110Bit, true, _) => Ok(VideoCodec::Av110Bit),
        (VideoCodec::Av110Bit, false, true) => Ok(VideoCodec::Hevc10Bit),
        (VideoCodec::Hevc10Bit, _, true) => Ok(VideoCodec::Hevc10Bit),
        (VideoCodec::Hevc10Bit, true, false) => Ok(VideoCodec::Av110Bit),
        (_, false, false) => Err(anyhow!(
            "LumaClip needs an NVIDIA RTX graphics card. The one in this PC cannot record HDR video."
        )),
    }
}

/// What the pictures are taken of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    /// The game's own window, whatever is in front of it.
    Window(isize),
    /// The monitor that this window fills, while nothing else can be seen on it and the game pays
    /// less for it than for its window.
    Screen(isize),
    /// The monitor this window is on, because the window itself cannot be had.
    MonitorOf(isize),
    /// The one chosen in Settings.
    ChosenMonitor,
    MainMonitor,
}

impl Source {
    /// Whether everything else on the screen gets into the picture too.
    pub(super) fn is_monitor(self) -> bool {
        !matches!(self, Self::Window(_))
    }

    /// The height of the monitor the pictures come from.
    pub(super) fn monitor_height(self, card: Option<&Card>, video: &VideoConfig) -> Option<u32> {
        let area = match (self, card) {
            (Self::Window(hwnd) | Self::Screen(hwnd) | Self::MonitorOf(hwnd), _) => monitor_of(hwnd)?,
            (_, Some(card)) => {
                let output = get_output6_by_index(&card.gpu.adapter, self.monitor(card, video).ok()?);
                unsafe { output.ok()?.GetDesc1() }.ok()?.DesktopCoordinates
            }
            (_, None) => return None,
        };
        Some((area.bottom - area.top).unsigned_abs())
    }

    /// The place of the monitor among those of the card.
    fn monitor(self, card: &Card, video: &VideoConfig) -> Result<u32> {
        let found = match self {
            Self::Window(hwnd) | Self::Screen(hwnd) | Self::MonitorOf(hwnd) => {
                let monitor = unsafe { MonitorFromWindow(window(hwnd), MONITOR_DEFAULTTONEAREST) };
                (0..)
                    .map_while(|n| Some((n, get_output6_by_index(&card.gpu.adapter, n).ok()?)))
                    .find(|(_, output)| {
                        unsafe { output.GetDesc1() }.is_ok_and(|desc| desc.Monitor == monitor)
                    })
                    .map(|(n, _)| n)
            }
            Self::ChosenMonitor => {
                resolve_monitor(video.monitor_id.as_deref(), video.monitor_index)
            }
            Self::MainMonitor => list_monitors()?.iter().find(|m| m.primary).map(|m| m.index),
        };
        found.ok_or_else(|| {
            if self == Self::ChosenMonitor && video.monitor_id.is_some() {
                anyhow::Error::msg(NoPicture::MonitorGone("The chosen monitor".into()))
            } else {
                anyhow!("the monitor is not connected to the NVIDIA graphics card")
            }
        })
    }
}

/// The monitor this window is on, as a part of the desktop.
pub(super) fn monitor_of(hwnd_raw: isize) -> Option<RECT> {
    monitor_area(window(hwnd_raw))
}

/// The monitor that this window is on, to be asked whether the game goes on there.
pub(super) fn monitor_beside(card: &Card, hwnd_raw: isize, video: &VideoConfig) -> Result<Monitor> {
    let number = Source::MonitorOf(hwnd_raw).monitor(card, video)?;
    let mut monitor = DxgiOutputCapturer::new(card.gpu.clone(), number, false)?;
    Ok(Box::new(move || {
        let has_changed = monitor.has_changed().unwrap_or(false);
        if monitor.no_picture_reason() == Some(&NoPicture::ExclusiveAccess) {
            Beside::Taken
        } else if has_changed {
            Beside::SomethingNew
        } else {
            Beside::Nothing
        }
    }))
}

/// The window that this monitor is recorded for, to be asked the same.
pub(super) fn window_beside(card: &Card, hwnd_raw: isize, video: &VideoConfig) -> Result<Monitor> {
    let mut window = Capture::start(card, Source::Window(hwnd_raw), video)?;
    let mut newest = 0;
    Ok(Box::new(move || {
        let has_picture = matches!(window.newest_picture(), Ok(Some(_)));
        let number = window.picture_number();
        if has_picture && std::mem::replace(&mut newest, number) != number {
            Beside::SomethingNew
        } else {
            Beside::Nothing
        }
    }))
}

pub(super) enum Capture {
    Window(WgcWindowCapturer),
    Monitor(DxgiOutputCapturer),
}

impl Capture {
    pub(super) fn start(card: &Card, source: Source, video: &VideoConfig) -> Result<Self> {
        let (gpu, pointer) = (card.gpu.clone(), video.capture_cursor);
        match source {
            Source::Window(hwnd) => {
                WgcWindowCapturer::attach(gpu, window(hwnd), pointer, video.fps).map(Self::Window)
            }
            _ => {
                let monitor = source.monitor(card, video)?;
                DxgiOutputCapturer::new(gpu, monitor, pointer).map(Self::Monitor)
            }
        }
    }

    fn colours(&self) -> ColorSpaceEpoch {
        match self {
            Self::Window(capture) => capture.color_epoch(),
            Self::Monitor(capture) => capture.color_epoch(),
        }
    }

    fn size(&self) -> (u32, u32) {
        match self {
            Self::Window(capture) => capture.dimensions(),
            Self::Monitor(capture) => capture.dimensions(),
        }
    }

    /// The part of the desktop that is recorded. `None` for a window.
    pub(super) fn area(&self) -> Option<RECT> {
        match self {
            Self::Window(_) => None,
            Self::Monitor(capture) => capture.area(),
        }
    }

    /// See [`DxgiOutputCapturer::is_upright`].
    fn is_upright(&self) -> bool {
        match self {
            Self::Window(_) => true,
            Self::Monitor(capture) => capture.is_upright(),
        }
    }

    fn format(&self, video: &VideoConfig) -> Format {
        let (width, height) = self.size();
        let (width, height) = video.resolution.resolve_dimensions(width, height);
        let is_hdr = self.colours().is_hdr();
        Format { width, height, is_hdr, is_10_bit: is_hdr || video.ten_bit_sdr }
    }

    pub(super) fn newest_picture(&mut self) -> Result<Option<Picture>> {
        match self {
            Self::Window(capture) => Ok(capture.acquire_latest_texture()?.map(Picture::from)),
            Self::Monitor(capture) => capture.acquire_latest_picture(),
        }
    }

    /// The same number as long as the game (or the desktop) has shown nothing new, another
    /// one as soon as it has, and never one that another capture has used.
    fn picture_number(&self) -> u64 {
        match self {
            Self::Window(capture) => capture.frame_serial(),
            Self::Monitor(capture) => capture.frame_serial(),
        }
    }
}

/// What an encoder is made for. Another one means another encoder, and a new piece.
///
/// The brightness of white in HDR is not in it: it goes with every picture. Nor is the
/// format of the captured picture, which only the conversion sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Format {
    width: u32,
    height: u32,
    is_hdr: bool,
    is_10_bit: bool,
}

/// So long the pictures have to have another size before an encoder is made for it. A game
/// that goes from full screen to a window and back has another one for a moment, and one
/// whose window is dragged larger has a hundred of them. No clip can hold two sizes: each new
/// encoder ends the clip and most of the replay.
const SIZE_COUNTS_AFTER: Duration = Duration::from_millis(500);

/// While something moves, the next picture of a monitor comes by itself within this time.
const NEXT_ONE_COMES_WITHIN: Duration = Duration::from_millis(100);

/// Whether the pictures still are what the encoder was made for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fit {
    Fits,
    /// They have another size, maybe only for a moment. They are scaled into the one that is
    /// recorded.
    Scaled,
    /// They need another encoder.
    No,
}

/// Another size than the one that is recorded, and since when the pictures have it.
#[derive(Default)]
struct NewSize(Option<(Format, Instant)>);

impl NewSize {
    /// `made_for`: what the encoder takes. `comes`: what the pictures are at `now`.
    fn fit(&mut self, made_for: Format, comes: Format, now: Instant) -> Fit {
        let Format { width, height, .. } = made_for;
        if comes == made_for {
            self.0 = None;
            return Fit::Fits;
        }
        // Other colours cannot be put into this recording at all.
        if (Format { width, height, ..comes }) != made_for {
            return Fit::No;
        }
        let since = self.0.filter(|(size, _)| *size == comes).map_or(now, |(_, since)| since);
        self.0 = Some((comes, since));
        if now.duration_since(since) < SIZE_COUNTS_AFTER { Fit::Scaled } else { Fit::No }
    }
}

pub(super) struct Camera {
    // They are let go of in this order: the encoder holds textures of the conversion.
    encoder: Option<NvencEncoder>,
    conversion: ColorConvertPipeline,
    capture: Capture,
    pub(super) source: Source,
    pub(super) pacer: CfrFramePacer,
    format: Format,
    new_size: NewSize,
    fps: u32,
    codec: VideoCodec,
    stream_header: Vec<u8>,
    /// The picture that was converted last. While the capture still shows it, the converted
    /// one is encoded again as it is.
    converted: Option<u64>,
    /// A sample for the brightness was due when nothing was converted: the next conversion
    /// takes it.
    owes_light: bool,
    /// Whether it is known how bright the picture is that was converted last.
    is_measured: bool,
    skipped_in_a_row: u32,
    /// When there was a picture last, or when the capture began.
    pub(super) saw_at: Instant,
    pub(super) has_seen: bool,
    /// The number of the newest picture, and since when it is the newest.
    pub(super) newest: u64,
    pub(super) same_since: Instant,
    pub(super) repeated: u64,
    pub(super) skipped: u64,
    pub(super) convert_ms: f32,
    pub(super) encode_ms: f32,
    pub(super) peak_nits: u16,
}

impl Camera {
    pub(super) fn new(card: &Card, capture: Capture, source: Source, video: &VideoConfig) -> Result<Self> {
        let format = capture.format(video);
        let Format { width, height, is_10_bit, .. } = format;
        let conversion = ColorConvertPipeline::new(card.gpu.clone(), width, height, is_10_bit)?;
        let mut camera = Self {
            encoder: None,
            conversion,
            capture,
            source,
            pacer: CfrFramePacer::new(video.fps)?,
            format,
            new_size: NewSize::default(),
            fps: video.fps,
            codec: video.codec,
            stream_header: Vec::new(),
            converted: None,
            owes_light: false,
            is_measured: false,
            skipped_in_a_row: 0,
            saw_at: Instant::now(),
            has_seen: false,
            newest: 0,
            same_since: Instant::now(),
            repeated: 0,
            skipped: 0,
            convert_ms: 0.0,
            encode_ms: 0.0,
            peak_nits: 0,
        };
        camera.make_encoder(card, video)?;
        Ok(camera)
    }

    fn make_encoder(&mut self, card: &Card, video: &VideoConfig) -> Result<()> {
        let encoder = NvencEncoder::new(
            &card.gpu.device,
            &self.conversion.pool_textures(),
            NvencSessionConfig {
                width: self.format.width,
                height: self.format.height,
                fps: self.fps,
                codec: self.codec,
                input_format: self.conversion.output_format(),
                color_epoch: self.capture.colours(),
                rate_control: video.resolve_encode_params(self.format.width, self.format.height),
            },
        )?;
        self.stream_header = encoder.sequence_params().unwrap_or_default();
        self.encoder = Some(encoder);
        Ok(())
    }

    /// Whether the picture that [`Self::look`] has just handed out can be recorded as it is.
    pub(super) fn fit(&mut self, video: &VideoConfig, now: Instant) -> Fit {
        self.new_size.fit(self.format, self.capture.format(video), now)
    }

    /// For pictures that are no [`Fit`] any more. The open piece has to be finished before.
    pub(super) fn change_encoder(&mut self, card: &Card, video: &VideoConfig) -> Result<()> {
        let format = self.capture.format(video);
        tracing::info!("The picture changes from {:?} to {format:?}", self.format);
        // Before the textures it holds are made anew.
        self.encoder = None;
        self.conversion.reconfigure(format.width, format.height, format.is_10_bit)?;
        self.format = format;
        // Whatever was converted was made for the old size or the old colours.
        (self.converted, self.owes_light) = (None, false);
        self.make_encoder(card, video)
    }

    /// The newest picture, also when it is still the one from before. It stays on the
    /// graphics card, and is not to be kept for longer than this turn.
    pub(super) fn look(&mut self) -> Result<Option<Picture>> {
        let picture = self.capture.newest_picture()?;
        if picture.is_some() {
            (self.saw_at, self.has_seen) = (Instant::now(), true);
            let number = self.capture.picture_number();
            if std::mem::replace(&mut self.newest, number) != number {
                self.same_since = self.saw_at;
            }
        } else {
            // It can be a while until the next one, and Windows needs its memory back.
            self.conversion.forget_sources();
        }
        Ok(picture)
    }

    /// The picture itself is needed, and there is only what was made of it.
    pub(super) fn ask_again(&mut self) {
        if let Capture::Monitor(capture) = &mut self.capture {
            if self.same_since.elapsed() >= NEXT_ONE_COMES_WITHIN {
                capture.ask_again();
                self.conversion.forget_sources();
            }
        }
    }

    /// Why there is no picture of the monitor, when Windows says so.
    pub(super) fn why_blind(&self) -> Option<&NoPicture> {
        match &self.capture {
            Capture::Window(_) => None,
            Capture::Monitor(capture) => capture.no_picture_reason(),
        }
    }

    /// Converts and encodes the picture that [`Self::look`] has just handed out. `nth`: its
    /// place in the open piece, 0 for the first one. `None`: it had to be skipped.
    ///
    /// A picture that is still the one from before is not converted again. A game that runs
    /// below the recording's frame rate shows every picture for several ticks; converting it
    /// each time would be a full-screen pass on the part of the graphics card the game
    /// renders with, for a picture that is there already. The encoder still gets one on every
    /// tick, so the recording keeps its frame rate; a repeat costs it next to nothing. The
    /// first picture of a piece is converted whenever it is there, so that every piece has its
    /// brightness measured. (The picture of a monitor is not there any more when it stands still;
    /// it is asked for again when nobody has measured it.) What was made for another size or
    /// other colours is never encoded again: with a new encoder nothing counts as converted.
    pub(super) fn encode(
        &mut self,
        card: &Card,
        picture: Picture,
        at_us: i64,
        nth: usize,
    ) -> Result<Option<StoredVideoPacket>> {
        let number = self.capture.picture_number();
        let light_is_due = nth % 4 == 0 || self.owes_light;
        let last_slot = self.conversion.last_converted_slot();
        let begins = nth == 0 && picture.texture().is_some();
        let slot = if let Some(slot) = slot_to_encode_again(begins, self.converted, number, last_slot) {
            self.owes_light = light_is_due;
            self.repeated += 1;
            if nth == 0 && !self.is_measured {
                self.ask_again();
            }
            slot
        } else {
            let Some(texture) = picture.texture() else {
                self.ask_again();
                return Ok(None);
            };
            match self.conversion.convert(texture, self.capture.colours(), light_is_due) {
                Ok(converted) => {
                    (self.converted, self.owes_light) = (Some(number), false);
                    // In SDR there is nothing to measure.
                    self.is_measured = converted.is_measured || !self.format.is_hdr;
                    self.convert_ms = converted.shader_time_ms;
                    self.skipped_in_a_row = 0;
                    converted.slot_index
                }
                Err(e) => {
                    self.skipped += 1;
                    self.skipped_in_a_row += 1;
                    // A monitor that switches out of HDR hands out a few pictures that are
                    // still made for it. After a second it is something else.
                    if self.skipped_in_a_row >= self.fps || card.gpu.is_lost_by(&e) {
                        return Err(e);
                    }
                    tracing::debug!("A picture could not be converted: {e:#}");
                    return Ok(None);
                }
            }
        };
        // Windows needs it for the next one.
        drop(picture);
        let encoder = self.encoder.as_mut().context("there is no encoder")?;
        let encoded = encoder.encode_pool_slot(slot, at_us, nth == 0)?;
        self.encode_ms = encoded.encode_time_ms;
        Ok(Some(StoredVideoPacket {
            data: encoded.data,
            pts_us: encoded.pts_us,
            duration_us: encoded.duration_us,
            is_keyframe: encoded.is_keyframe,
        }))
    }

    /// An empty piece for the pictures that come now.
    pub(super) fn new_piece(&self, begins_us: i64) -> GopChunk {
        GopChunk {
            gop_id: 0,
            start_pts_us: begins_us,
            end_pts_us: begins_us + 1,
            width: self.format.width,
            height: self.format.height,
            fps: self.fps,
            codec: self.codec,
            color_epoch: self.capture.colours(),
            hdr_stats: HdrLightStats::default(),
            sequence_header: self.stream_header.clone(),
            video_packets: Vec::with_capacity(self.pictures_in_a_piece() + 1),
            audio_packets: Vec::new(),
            markers: Vec::new(),
        }
    }

    pub(super) fn pictures_in_a_piece(&self) -> usize {
        (self.fps.max(1) * DEFAULT_GOP_SECS) as usize
    }

    /// How bright the pictures of the piece that ends here were.
    pub(super) fn take_light(&mut self) -> HdrLightStats {
        let sample = self.format.is_hdr.then(|| self.conversion.take_light_sample()).flatten();
        let light = sample.map(|sample| sample.stats).unwrap_or_default();
        self.peak_nits = light.max_cll;
        light
    }

    /// No pictures are wanted for a while, and those that come meanwhile do not count.
    pub(super) fn rest(&mut self) {
        self.pacer.reset();
        self.conversion.clear_histogram();
        (self.converted, self.owes_light) = (None, false);
        self.same_since = Instant::now();
    }

    /// Whether the pictures of this capture can go into the open recording as they are.
    pub(super) fn can_go_on_with(&self, other: &Capture, video: &VideoConfig) -> bool {
        let is_like_it = other.size() == self.capture.size() && other.format(video) == self.format;
        is_like_it && other.is_upright()
    }

    /// Takes the next pictures from elsewhere. The encoder and the beat stay.
    pub(super) fn go_on_with(&mut self, capture: Capture, source: Source) {
        // With this the window that was captured is let go of.
        (self.capture, self.source) = (capture, source);
        self.forget_what_was();
        self.conversion.forget_sources();
        (self.saw_at, self.has_seen, self.same_since) = (Instant::now(), false, Instant::now());
        self.new_size = NewSize::default();
    }

    /// A window is captured, or was until now, and what the monitor has shown meanwhile has the
    /// mouse pointer in it. None of that is to be recorded.
    pub(super) fn forget_what_was(&mut self) {
        if let Capture::Monitor(capture) = &mut self.capture {
            capture.forget_what_was();
        }
    }

    /// The same, but the picture that is there has been looked at, and the pointer is not in it.
    pub(super) fn count_from_now(&mut self) {
        if let Capture::Monitor(capture) = &mut self.capture {
            capture.count_from_now();
        }
    }

    /// See [`DxgiOutputCapturer::pointer_is_apart`].
    pub(super) fn pointer_is_apart(&self) -> bool {
        match &self.capture {
            Capture::Window(_) => true,
            Capture::Monitor(capture) => capture.pointer_is_apart(),
        }
    }

    /// Shows the mouse pointer from now on, or not any more, as the settings say.
    pub(super) fn follow_pointer(&mut self, card: &Card, video: &VideoConfig) {
        match &mut self.capture {
            Capture::Monitor(capture) => capture.set_cursor(video.capture_cursor),
            // Windows is asked for a window with or without it.
            Capture::Window(_) => match Capture::start(card, self.source, video) {
                Ok(capture) => self.capture = capture,
                Err(e) => tracing::warn!("The mouse pointer stays as it was: {e:#}"),
            },
        }
    }

    /// See [`Capture::area`].
    pub(super) fn area(&self) -> Option<RECT> {
        self.capture.area()
    }

    /// Of the picture that [`Self::look`] hands out, before it is scaled for the recording.
    pub(super) fn captured_size(&self) -> (u32, u32) {
        self.capture.size()
    }

    pub(super) fn colours(&self) -> ColorSpaceEpoch {
        self.capture.colours()
    }

    pub(super) fn size(&self) -> (u32, u32) {
        (self.format.width, self.format.height)
    }

    /// "The game's own window, 3840 x 2160, 60 fps, HDR"
    pub(super) fn describe(&self) -> String {
        let what = match self.source {
            Source::Window(_) => "The game's own window",
            Source::Screen(_) => "The whole screen, because that costs the game less right now",
            Source::MonitorOf(_) => "The whole screen, because the game's window cannot be recorded",
            Source::ChosenMonitor | Source::MainMonitor => "The whole screen",
        };
        let Format { width, height, is_hdr, .. } = self.format;
        let colours = if is_hdr { "HDR" } else { "SDR" };
        format!("{what}, {width} x {height}, {} fps, {colours}", self.fps)
    }
}

/// The pool slot to hand to the encoder again on this tick, or `None` when the captured
/// picture has to be converted first.
///
/// A slot is encoded again only when all of this holds: the tick does not begin a GOP while
/// the picture is there to be converted (`begins_with_it`), the capturer reports the very
/// picture that was converted last (`frame_serial` equals `converted_serial`), and the pool
/// still holds that conversion (`last_converted_slot`, which a rebuilt pool no longer does).
pub(super) fn slot_to_encode_again(
    begins_with_it: bool,
    converted_serial: Option<u64>,
    frame_serial: u64,
    last_converted_slot: Option<usize>,
) -> Option<usize> {
    if begins_with_it || converted_serial != Some(frame_serial) {
        return None;
    }
    last_converted_slot
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::tests::{a_private_window_can_be_seen, the_monitor};
    use windows::Win32::UI::WindowsAndMessaging::GetShellWindow;

    const FORMAT: Format = Format { width: 2560, height: 1440, is_hdr: true, is_10_bit: true };

    fn sized(width: u32, height: u32) -> Format {
        Format { width, height, ..FORMAT }
    }

    /// What is done about pictures that come in these formats, at these times in milliseconds.
    fn fits(comes: &[(u64, Format)]) -> Vec<Fit> {
        let (mut new_size, start) = (NewSize::default(), Instant::now());
        let at = |ms| start + Duration::from_millis(ms);
        comes.iter().map(|&(ms, format)| new_size.fit(FORMAT, format, at(ms))).collect()
    }

    #[test]
    fn another_size_counts_when_it_has_stood_for_half_a_second() {
        let window = sized(1920, 1080);
        assert_eq!(
            fits(&[(0, FORMAT), (16, window), (33, window), (515, window), (516, window)]),
            [Fit::Fits, Fit::Scaled, Fit::Scaled, Fit::Scaled, Fit::No]
        );
        // Back in time: nothing has happened, and the next time begins from the start.
        assert_eq!(
            fits(&[(0, window), (400, window), (416, FORMAT), (433, window), (900, window), (933, window)]),
            [Fit::Scaled, Fit::Scaled, Fit::Fits, Fit::Scaled, Fit::Scaled, Fit::No]
        );
    }

    /// Looks until a picture comes that is still the one from before, or a new one. What comes
    /// until then goes to `others`. It has stood for long enough then that nobody waits for the
    /// next one any more. `None`: no such picture comes.
    fn look_for(
        camera: &mut Camera,
        a_new_one: bool,
        mut others: impl FnMut(&mut Camera, Picture),
    ) -> Option<Picture> {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) {
            let Some(picture) = camera.look().expect("a monitor") else { continue };
            if picture.texture().is_some() == a_new_one {
                camera.same_since = Instant::now().checked_sub(NEXT_ONE_COMES_WITHIN).unwrap();
                return Some(picture);
            }
            others(camera, picture);
        }
        None
    }

    /// Live GPU test (skipped where that is not available), of the screen as it is: asked twice
    /// at once, a monitor has nothing new the second time. Nothing of it is kept.
    #[test]
    fn a_monitor_that_stands_still_is_recorded_and_asked_again_for_what_is_missing() {
        let _turn = the_monitor();
        let mut cfg = AppConfig::default();
        cfg.video.capture_cursor = false;
        let (video, source) = (&cfg.video, Source::ChosenMonitor);
        let card = Card::open().ok().filter(|_| !a_private_window_can_be_seen(&cfg));
        let capture = card.as_ref().and_then(|card| Capture::start(card, source, video).ok());
        let Some((card, capture)) = card.zip(capture) else {
            return eprintln!("skipping: the desktop cannot be recorded in this session");
        };
        let mut camera = Camera::new(&card, capture, source, video).expect("camera");
        let record = |camera: &mut Camera, picture, nth| {
            camera.encode(&card, picture, 0, nth).expect("no failure")
        };
        // Something always moves somewhere.
        let and_record = |camera: &mut Camera, picture| {
            assert!(record(camera, picture, 1).is_some());
        };
        let moves_too_fast =
            || eprintln!("not checked: the screen shows something new on every single look");
        let new = look_for(&mut camera, true, |_, _| {}).expect("the first one");
        assert!(record(&mut camera, new, 0).unwrap().is_keyframe);
        assert!(camera.is_measured, "the first one is");

        // What was made of it is recorded again, and that is all anybody needs. The next piece
        // begins with it as well.
        for nth in [1, 4, 0] {
            let same = look_for(&mut camera, false, and_record);
            let Some(same) = same else { return moves_too_fast() };
            camera.is_measured = true;
            let before = (camera.repeated, camera.converted);
            let packet = record(&mut camera, same, nth).expect("a repeat");
            assert_eq!((packet.is_keyframe, camera.repeated), (nth == 0, before.0 + 1));
            assert_eq!(camera.converted, before.1);
            // Whoever asks again has none for a moment.
            let next = camera.look().expect("a monitor").expect("nobody has to ask");
            and_record(&mut camera, next);
        }

        // Nobody knows how bright it is: it has to be converted once more. That is only found out
        // twice a second.
        std::thread::sleep(Duration::from_millis(510));
        camera.owes_light = false;
        let same = look_for(&mut camera, false, and_record);
        let Some(same) = same else { return moves_too_fast() };
        camera.is_measured = false;
        let before = camera.converted;
        assert!(record(&mut camera, same, 0).is_some(), "nothing is missing for that");
        let the_next = |camera: &mut Camera| {
            look_for(camera, true, |_, _| panic!("still the one from before")).expect("another one")
        };
        let new = the_next(&mut camera);
        assert!(record(&mut camera, new, 1).is_some());
        assert!(camera.converted > before && camera.is_measured);
        // And only one in four is measured.
        camera.ask_again();
        let new = the_next(&mut camera);
        assert!(record(&mut camera, new, 1).is_some());
        assert_eq!(camera.is_measured, !camera.format.is_hdr);

        // Nothing was made of it for the new encoder.
        camera.change_encoder(&card, video).expect("encoder");
        let same = look_for(&mut camera, false, |_, _| {});
        let Some(same) = same else { return moves_too_fast() };
        assert!(record(&mut camera, same, 0).is_none());
        let new = the_next(&mut camera);
        assert!(record(&mut camera, new, 0).unwrap().is_keyframe);

        // What the monitor has shown while a window was captured does not count after that. Now and
        // then the next one is there at once, and says nothing about it.
        let window = Source::Window(unsafe { GetShellWindow() }.0 as isize);
        for _ in 0..4 {
            let Ok(capture) = Capture::start(&card, window, video) else { return };
            camera.go_on_with(capture, window);
            let mut monitor = Capture::start(&card, source, video).expect("the monitor is free");
            while !matches!(monitor.newest_picture(), Ok(Some(new)) if new.texture().is_some()) {
                std::thread::sleep(Duration::from_millis(1));
            }
            let number = monitor.picture_number();
            camera.go_on_with(monitor, source);
            let next = camera.look().expect("a monitor");
            assert!(next.is_none() || camera.newest > number, "the one from before");
        }
    }

    #[test]
    fn a_window_that_is_dragged_larger_gets_one_new_encoder_and_not_a_hundred() {
        let dragged: Vec<_> = (0..200).map(|n| (n * 16, sized(1280 + n as u32 * 2, 720))).collect();
        assert!(fits(&dragged).iter().all(|fit| *fit == Fit::Scaled));
        let last = dragged[199].1;
        let and_let_go = [&dragged[..], &[(3_600, last), (3_700, last)]].concat();
        assert_eq!(fits(&and_let_go)[200..], [Fit::Scaled, Fit::No]);
    }

    /// The pictures of an SDR window cannot be put into an HDR recording, for no time at all.
    #[test]
    fn other_colours_count_at_once() {
        let sdr = Format { is_hdr: false, is_10_bit: false, ..FORMAT };
        assert_eq!(fits(&[(0, sdr)]), [Fit::No]);
        assert_eq!(fits(&[(0, Format { width: 1920, ..sdr })]), [Fit::No]);
        assert_eq!(fits(&[(0, Format { is_10_bit: false, ..FORMAT })]), [Fit::No]);
    }
}
