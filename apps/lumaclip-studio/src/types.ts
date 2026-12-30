export type VideoCodec = "av110_bit" | "hevc10_bit";

/** A Library clip's codec: a capture codec, or H.264 for a clip made by an SDR export. */
export type ClipCodec = VideoCodec | "h264";

export type CaptureMode = "wgc_game_window" | "dxgi_monitor";

export type ResolutionPreset = "native" | "p1080" | "p1440" | "p2160";

/** Recording quality. "archival" is the step Settings shows as High. */
export type QualityTier = "compact" | "balanced" | "archival" | "maximum" | "custom";

/**
 * What the recording favours when the game needs the whole graphics card: the game's
 * frame rate ("performance", shown as Game Performance) or the recording's picture
 * ("quality", shown as Sharper Recording). Neither changes the bitrate limit.
 */
export type EncoderMode = "performance" | "quality";

export type RingStorageMode = "disk_circular" | "ram_only";

export type ToneMapAlgorithm = "bt2390" | "aces" | "mobius";

export type AspectPreset = "original" | "ratio16x9" | "ratio9x16" | "ratio1x1";

export type RecorderState =
  | "off"
  | "idle"
  | "buffering"
  | "manual_recording"
  | "paused"
  | "privacy_blanked";

export interface HdrLightStats {
  max_cll: number;
  max_fall: number;
}

export interface PerSecondNitSample {
  sec_offset: number;
  peak_nits: number;
  avg_nits: number;
}

export type MarkerKind = "manual_pin" | "auto_audio_spike" | "stitch_join";

export interface HighlightMarker {
  id: string;
  timestamp_ms: number;
  kind: MarkerKind;
  label?: string | null;
}

export interface AudioTrackMeta {
  index: number;
  name: string;
  sample_rate: number;
  channels: number;
}

export interface UploadRecord {
  id: string;
  provider: string;
  url: string;
  uploaded_at: string;
}

/** Where a clip came from. A clip added from the folder, or edited, has no key press. */
export type ClipOrigin = "replay" | "recording" | "edit" | "added";

export interface ClipRecord {
  id: string;
  title: string;
  game_name: string;
  game_exe: string;
  file_path: string;
  thumbnail_path?: string | null;
  created_at: string;
  duration_ms: number;
  width: number;
  height: number;
  fps: number;
  codec: ClipCodec;
  is_hdr: boolean;
  hdr_stats: HdrLightStats;
  file_size_bytes: number;
  starred: boolean;
  tracks: AudioTrackMeta[];
  markers: HighlightMarker[];
  nit_timeline: PerSecondNitSample[];
  uploads: UploadRecord[];
  /** When it was played (the end of the footage). Null in old rows: use `created_at`. */
  recorded_at: string | null;
  origin: ClipOrigin;
  /** The clip an edit was made from; it may be gone by now. */
  source_id: string | null;
  /** The moment the clip is about, set by hand; null: worked out (`momentOf`). */
  moment_ms: number | null;
  /** When the user looked at it in "Go through the night". */
  reviewed_at: string | null;
  /** The editor's work on it. The recording itself is never changed by it. */
  edit: ClipEdit | null;
  /** How bright Windows showed ordinary white when an HDR clip was recorded. */
  sdr_white_nits: number | null;
}

/** A part of a picture, in its own pixels. */
export interface PictureCrop {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface Screenshot {
  id: string;
  title: string;
  game_name: string;
  game_exe: string;
  file_path: string;
  created_at: string;
  width: number;
  height: number;
  is_hdr: boolean;
  /** Always false: nothing tidies screenshots away. */
  starred: boolean;
  /** The part that is kept; null: all of it. The file itself is never changed. */
  crop: PictureCrop | null;
  /** The size of the PNG alone. */
  picture_bytes: number;
  /** The HDR capture as it was, next to the PNG. */
  has_original: boolean;
}

/** What `copyScreenshot` put on the clipboard. */
export interface CopiedPicture {
  bytes: number;
  /** The PNG would not have fitted into Discord. */
  as_jpeg: boolean;
}

/** What becomes of a screenshot that was just deleted. */
export interface ScreenshotGoing {
  /** How long Undo is offered, for the ones deleted just before as well. */
  undo_secs: number;
  /** It will not be in the Recycle Bin. */
  for_good: boolean;
}

/** A stretch of a game being played while LumaClip ran. */
export interface PlaySession {
  id: string;
  game_name: string;
  game_exe: string;
  started_at: string;
  ended_at: string;
  /** Parts of it that nothing was recorded of. */
  gaps: SessionGap[];
}

export interface SessionGap {
  from: string;
  to: string;
  /** In the user's words ("Paused"). */
  reason: string;
}

/** A clip that the storage rule removed. */
export interface TidiedClip {
  id: string;
  title: string;
  game_name: string;
  recorded_at: string;
  file_size_bytes: number;
  /** It is not in the Recycle Bin: the drive was nearly full, or has none. */
  for_good: boolean;
}

/** What the storage rule did after a save. */
export interface TidyReceipt {
  /** In the order in which they went. */
  removed: TidiedClip[];
  /** What no longer counts toward the limit. In the Recycle Bin it still takes room. */
  freed_bytes: number;
  /** All of them can be taken back from there. */
  to_recycle_bin: boolean;
  /** Entries whose file had been deleted outside LumaClip. */
  missing: number;
  /** So much is still over the limit: those clips are too new, or in use. */
  over_bytes: number;
  /** Clips that are in the Library again, because their file is. */
  came_back: string[];
}

/** A clip that `delete_clips` left alone, and why ("it is open in the editor"). */
export interface NotDeleted {
  clip_id: string;
  title: string;
  reason: string;
}

/** Clips that are gone from the Library and not yet from the disk. */
export interface DeleteBatch {
  /** For `undo_delete`. */
  token: string;
  clip_ids: string[];
  undo_secs: number;
  /** What Undo brings back: these, and the ones deleted just before. */
  undo_count: number;
  /** So many of those will be deleted for good: no Recycle Bin for them, or one that is too small. */
  for_good_count: number;
  /** False: at least one will be deleted for good. */
  to_recycle_bin: boolean;
  kept: NotDeleted[];
}

/** The storage rule in figures. They are all about the drive that new clips go to. */
export interface StorageOutlook {
  used_bytes: number;
  starred_bytes: number;
  /** 0: no limit. */
  cap_bytes: number;
  /** How many more clips of the usual size fit; null: cannot be told, or no limit. */
  room_for: number | null;
  /** The clips that go first, in that order (at most 12). */
  next_ids: string[];
  next_bytes: number;
  /** Clips that go at the next save, because the limit is already passed. */
  over_count: number;
  over_bytes: number;
  /** So many of those are deleted for good. */
  over_for_good: number;
  /** Why what goes next is deleted for good; null: it goes to the Recycle Bin. */
  for_good: "no_bin" | "bin_too_small" | "nearly_full" | null;
  /** Clips on other drives: they stay, and do not count. */
  elsewhere: number;
  drive: string;
  drive_free_bytes: number | null;
}

/** A video in the clips folder that the Library does not know. */
export interface LostClip {
  path: string;
  file_size_bytes: number;
  modified_ms: number;
}

/** One of the daily copies of the catalogue. */
export interface CatalogueCopy {
  name: string;
  made_ms: number;
  clips: number;
}

/** A place a clip's file is in that cannot be reached right now. */
export interface UnreachablePlace {
  /** The drive or share (`F:\`) when that is what is away, else the folder. Never empty. */
  place: string;
  /**
   * True: the whole drive or share is away (a memory card that was taken out) and may come
   * back by itself. False: the drive is there and the folder is not (moved, renamed, deleted).
   */
  is_drive: boolean;
}

/**
 * Which clips cannot be reached right now. Read apart from the clip list: finding out
 * means asking Windows about drives, which can take a while when one is a share that is off.
 */
export interface OfflineState {
  /** Clip id to the place its file is in, for the clips that cannot be reached. */
  clips: Record<string, UnreachablePlace>;
  /** The drive new clips are saved to, when it is not connected right now. */
  clips_drive_offline?: string | null;
}

/** What a save in progress is saving: the replay buffer, or a manual recording. */
export type SaveKind = "replay" | "recording";

/** A save the recorder has accepted and not finished yet. */
export interface SaveInProgress {
  save_id: string;
  kind: SaveKind;
  game_name: string;
}

/**
 * What the status light says. Decided in one place (`health.rs`), for the tray and for
 * this window alike.
 */
export type Lamp =
  | "off"
  /** Switched on, no game is running. */
  | "waiting"
  /** The game has closed; what it left can still be saved. */
  | "closed"
  /** Recording, with less ready than the chosen length. */
  | "filling"
  | "recording"
  /** Recording, and something the user asked for is not in it. */
  | "missing"
  /** Paused, or a private window is in front. */
  | "hidden"
  /** Something should be recorded and nothing is. */
  | "stopped";

/** What the button next to a problem does about it. */
export type HealthFix =
  | "restart_recorder"
  | "sound_settings"
  | "key_settings"
  | "clips_folder"
  | "picture_settings"
  | "privacy_settings";

export interface HealthProblem {
  code: string;
  /** What follows "last 2:00 ready, " ("without your voice"); empty: a line of its own. */
  short: string;
  /** One sentence. */
  text: string;
  fix?: HealthFix | null;
}

/** The state of the recorder as the user reads it. `title` and `line` are shown as they are. */
export interface RecorderHealth {
  lamp: Lamp;
  /** Seconds a save would really hold right now, of the length the user chose. */
  ready_secs: number;
  target_secs: number;
  /** The game being recorded, or the one that has just closed. */
  game: string | null;
  frames_arrive: boolean;
  /** Length of the manual recording under way. */
  recording_secs: number | null;
  /** Worst first. */
  problems: HealthProblem[];
  title: string;
  line: string;
}

export interface DaemonTelemetry {
  state: RecorderState;
  active_game?: string | null;
  active_game_exe?: string | null;
  /** Full path of that program, when Windows lets LumaClip read it. */
  active_game_path?: string | null;
  capture_mode: CaptureMode;
  width: number;
  height: number;
  fps: number;
  codec: VideoCodec;
  is_hdr: boolean;
  current_peak_nits: number;
  sdr_white_level_nits: number;
  gpu_shader_ms: number;
  nvenc_encode_ms: number;
  dropped_frames: number;
  buffered_secs: number;
  daemon_ram_mb: number;
  ring_disk_mb: number;
  active_audio_tracks: string[];
  hotkey_warnings: string[];
  dropped_gops: number;
  replay_enabled: boolean;
  audio_peak_db: number;
  /**
   * Video memory the recorder holds on the graphics card, in MiB (0 when Windows cannot
   * say). This window's own video memory belongs to other processes and is not in it.
   */
  gpu_vram_mb: number;
  /** Recorded frames that were the frame before, encoded again without converting it. */
  repeated_frames: number;
  /**
   * The saves under way right now. Each is also announced as it starts and ends
   * (`save_started`, `save_ended`); this is for a window that was not listening then.
   */
  saves_in_progress?: SaveInProgress[];
  health: RecorderHealth;
}

export type RecorderUiEvent =
  | {
      kind: "replay_saved";
      clip_id: string;
      file_path: string;
      game_name: string;
      duration_ms: number;
      /** What the user should know about this clip ("without your voice"). */
      notes: string[];
      /** It is of the test at the first start, and only shows the desktop. */
      trial: boolean;
    }
  /** A save was asked for and there was nothing to save; `message` says why. */
  | { kind: "nothing_to_save"; message: string }
  /** The storage rule removed clips after a save. */
  | { kind: "library_tidied"; receipt: TidyReceipt }
  /** Clips that could not be deleted when the time for Undo was over: they are back. */
  | { kind: "clips_kept"; kept: NotDeleted[] }
  /** The same for screenshots. */
  | { kind: "screenshots_kept"; kept: Pick<NotDeleted, "title" | "reason">[] }
  | { kind: "thumbnail_ready"; clip_id: string; thumbnail_path: string }
  | {
      kind: "screenshot_saved";
      screenshot_id: string;
      file_path: string;
      game_name: string;
      is_hdr: boolean;
    }
  | { kind: "marker_dropped"; label: string }
  | { kind: "manual_record_toggled"; recording: boolean }
  | { kind: "replay_toggled"; enabled: boolean }
  | { kind: "status_changed" }
  | { kind: "pipeline_error"; message: string }
  /** A save was accepted. Sent before any footage is read; one `save_ended` follows. */
  | { kind: "save_started"; save: SaveInProgress }
  /** That save is over. `clip_id`: the clip it made, null when it made none. */
  | { kind: "save_ended"; save_id: string; clip_id: string | null };

export interface PreparedAudioLane {
  track_index: number;
  name: string;
  audio_url: string;
  peaks: number[];
}

export interface PreparedEditorBundle {
  clip: ClipRecord;
  video_url: string;
  proxy_url?: string | null;
  audio_tracks: PreparedAudioLane[];
  audio_ready: boolean;
  filmstrip_urls: string[];
}

export interface CropSettings {
  aspect: AspectPreset;
  pan_x: number;
  pan_y: number;
}

export interface CutRangeMs {
  start_ms: number;
  end_ms: number;
}

export interface EditOptions {
  cut_ranges: CutRangeMs[];
  speed: number;
  crop?: CropSettings | null;
  audio_fade: boolean;
  cut_fade?: boolean;
}

/** The editor's work on a clip, as it is kept with the clip and sent with a job. */
export interface ClipEdit {
  /** Version of this shape. */
  v: number;
  /** What is kept, in the recording's own time. */
  start_ms: number;
  end_ms: number;
  options: EditOptions;
  tracks: TrackMixSetting[];
  /** Quiet clips louder and loud ones quieter, to what players are used to. */
  even_loudness: boolean;
  tone: ToneMapParams;
  /** Which file the edit was made on; an edit for another file is not applied (`editOf`). */
  stamp: EditStamp | null;
}

export interface EditStamp {
  file_size_bytes: number;
  duration_ms: number;
}

/** A picture for the editor's strip, and its place in the clip. */
export interface StripPicture {
  at_ms: number;
  url: string;
}

/**
 * Work that goes on after the click, also when the window is closed. Without `edit` the
 * edit kept with the clip counts, or the whole clip when there is none. `last_secs` counts
 * from the end of the recording and leaves a kept edit out: as long as the clip or longer,
 * it means all of the recording.
 */
export type JobRequest =
  /** A version that fits Discord, on the clipboard. Nothing leaves the PC. */
  | {
      kind: "copy_for_discord";
      clip_ids: string[];
      /** Only the last seconds of each clip. */
      last_secs?: number | null;
      edit?: ClipEdit | null;
      /** Null: the size in Settings. */
      limit_mb?: number | null;
    }
  /** The same version, sent to a channel. */
  | {
      kind: "post_to_channel";
      clip_ids: string[];
      last_secs?: number | null;
      edit?: ClipEdit | null;
      limit_mb?: number | null;
      webhook_id: string;
      /** Exactly what is posted above the clip: the user has seen it. */
      caption: string;
    }
  /** A file in the Exports folder. */
  | { kind: "save_file"; clip_id: string; edit?: ClipEdit | null; output: OutputOptions; keep_hdr: boolean }
  /** A clip of its own in the Library. */
  | { kind: "save_as_clip"; clip_id: string; edit?: ClipEdit | null; keep_hdr: boolean }
  /** The edit becomes the recording. */
  | { kind: "replace_original"; clip_id: string; edit: ClipEdit; keep_hdr: boolean }
  /** The same clip in a smaller file. */
  | { kind: "shrink"; clip_ids: string[]; strength: ShrinkStrength }
  /** Two or more clips joined into a new clip in the Library, in the order given. */
  | {
      kind: "stitch_clips";
      clip_ids: string[];
      title?: string | null;
      allow_convert?: boolean;
      delete_originals?: boolean;
    };

export type JobKind = JobRequest["kind"];
export type JobState = "waiting" | "running" | "done" | "failed" | "cancelled";

export interface JobResult {
  paths: string[];
  file_size_bytes: number;
  width: number;
  height: number;
  fps: number;
  /** It is on the clipboard now. */
  copied: boolean;
  /** The posted message. */
  link: string | null;
  /** The clip that was made or changed. */
  clip: ClipRecord | null;
  /** What the user should know about it. */
  notes: string[];
  /** For `stitch_clips` with `delete_originals`: how many originals were removed post-commit. */
  deleted_originals?: number;
  /** For `stitch_clips` with `delete_originals`: how many originals could not be removed post-commit. */
  failed_original_deletes?: number;
}

/** One job. Sent whole with every `job-changed` event. */
export interface JobInfo {
  id: string;
  kind: JobKind;
  clip_ids: string[];
  /** Of a post: the channel it goes to. */
  webhook_id: string | null;
  title: string;
  state: JobState;
  /** What it is doing ("Making the copy", "Sending 4 of 18 MB"). */
  stage: string;
  /** 0 to 1; null while that is not known. */
  progress: number | null;
  result: JobResult | null;
  error: string | null;
  can_retry: boolean;
  /** With "failed": it may have arrived all the same, and `error` says where to look. */
  unsure: boolean;
  created_ms: number;
}

/** What a copy of a given length would look like. */
export interface LengthPlan {
  secs: number;
  width: number;
  height: number;
  fps: number;
  estimated_size_bytes: number;
  fits: boolean;
  /** It fits, with too few bits to look sharp. */
  soft: boolean;
  /**
   * The longest length that is better: it fits at all, or it is no longer soft, or it gets
   * more frames or a larger picture. null: this is the best.
   */
  better: { secs: number; height: number; fps: number } | null;
}

export interface FfmpegStatus {
  found: boolean;
  path?: string | null;
  version?: string | null;
}

export interface ToneMapParams {
  algorithm: ToneMapAlgorithm;
  target_peak_nits: number;
  exposure: number;
  saturation: number;
  contrast: number;
}

export interface TrackMixSetting {
  track_index: number;
  muted: boolean;
  gain: number;
  noise_reduction: boolean;
}

/** Answer of the host's `resolve_program_path`. */
export interface ResolvedProgramPath {
  path: string;
  /** False when the file could not be looked at and `path` is what was typed. */
  verified: boolean;
}

/** A program with a window, to pick from. */
export interface RunningProgram {
  /** What its file says it is ("Cloud Hopper"), else the name of the file. */
  name: string;
  /** The whole path; only the file name where Windows does not tell more. */
  path: string;
}

/** Answer of the host's `retry_unsaved_recordings`. */
export interface UnsavedRetryInfo {
  saved: number;
  failed: number;
  discarded: number;
  last_error: string | null;
}

/** Recordings that could not be saved and were set aside by the recorder. */
export interface UnsavedRecordingsInfo {
  count: number;
  total_bytes: number;
  folders: string[];
}

/** How much smaller "Shrink Recording" should make the file. */
export type ShrinkStrength = "light" | "strong";

export interface DiscordWebhookTarget {
  id: string;
  name: string;
  has_secret: boolean;
}

export type ExportQuality = "smaller" | "balanced" | "best";

export type ExportCodec = "auto" | "h264" | "hevc" | "av1";

/** The Export tab's choices for an SDR export. */
export interface OutputOptions {
  quality: ExportQuality;
  codec: ExportCodec;
  /** Scale down to this height if the picture is taller; null keeps the size. */
  max_height: number | null;
  /** Reduce to this frame rate if the clip's is higher; null keeps it. */
  max_fps: number | null;
}

export interface MonitorCapabilityInfo {
  monitor_index: number;
  device_name: string;
  width: number;
  height: number;
  refresh_hz: number;
  is_hdr: boolean;
  max_luminance_nits: number;
  sdr_white_level_nits: number;
}

export interface HardwareCapabilities {
  gpu_name: string;
  dedicated_vram_mb: number;
  total_ram_bytes: number;
  is_rtx_40_plus: boolean;
  supports_av1_10bit: boolean;
  supports_hevc_10bit: boolean;
  supports_split_frame: boolean;
  monitors: MonitorCapabilityInfo[];
}

/** Start with Windows, as Windows sees it. */
export interface AutostartState {
  on: boolean;
  /** Switched on here and switched off in Task Manager, which wins. */
  blocked_by_windows: boolean;
}

export interface VersionInfo {
  version: string;
  /** "2026-12-25" */
  built: string | null;
  commit: string | null;
}

/** The three sounds: the key was pressed, the clip is safe, there was nothing to save. */
export type SoundKind = "pressed" | "saved" | "nothing";

export interface MonitorInfo {
  /** `video.monitor_id` */
  id: string;
  /** `video.monitor_index` */
  index: number;
  name: string;
  width: number;
  height: number;
  hz: number;
  hdr: boolean;
  primary: boolean;
}

/** What a sound lane of the recording is doing. */
export interface SoundLane {
  name: string;
  /** "Headset (Realtek)", "Discord, TeamSpeak" */
  source: string | null;
  recording: boolean;
  /** Last loudest value in dB; -96 is silence. */
  peak_db: number;
}

/** What a click on the status light shows. */
export interface RecorderReport {
  game: string | null;
  since_ms: number | null;
  recorded_secs: number;
  clips_saved: number;
  gaps: SessionGap[];
  /** "The game's own window, 3840 x 2160, 60 fps, HDR" */
  picture: string;
  lanes: SoundLane[];
  late_frames: number;
  frames: number;
  processor_percent: number | null;
  video_memory_mb: number | null;
  memory_mb: number;
  written_bytes: number;
}

export interface AudioDeviceInfo {
  id: string;
  name: string;
  is_default: boolean;
}

export interface AppConfig {
  /** The Export tab's starting point: the choices last made there by hand. */
  export_choices?: OutputOptions;
  video: {
    capture_mode: CaptureMode;
    /** Only with "wgc_game_window". See `captureOf` in utils/recording.ts. */
    always_the_window: boolean;
    resolution: ResolutionPreset;
    fps: number;
    codec: VideoCodec;
    quality_tier: QualityTier;
    custom_cq: number;
    custom_max_bitrate_mbps: number;
    /** "Priority" in Settings. Settings saved before the setting existed have none. */
    encoder_mode?: EncoderMode;
    /** `false` turns Temporal AQ on; it only has an effect with `encoder_mode` "quality". */
    zero_cuda_contention: boolean;
    dual_nvenc_split_frame: boolean;
    ten_bit_sdr: boolean;
    capture_cursor: boolean;
    /** The monitor's place in Windows' list; only counts without `monitor_id`. */
    monitor_index: number;
    monitor_id?: string | null;
    allow_desktop_recording: boolean;
    ignored_game_executables?: string[];
    /** Executables always treated as games, bypassing automatic detection. */
    forced_game_executables?: string[];
  };
  audio: {
    capture_game_track: boolean;
    capture_voice_track: boolean;
    capture_mic_track: boolean;
    capture_other_desktop_track: boolean;
    voice_app_executables: string[];
    mic_device_id?: string | null;
    aac_bitrate_kbps: number;
    auto_highlight_audio_spikes: boolean;
    spike_threshold_db: number;
  };
  buffer: {
    storage_mode: RingStorageMode;
    replay_duration_secs: number;
    ring_dir?: string | null;
    clips_dir: string;
    max_unstarred_storage_gb: number;
  };
  hotkeys: {
    save_replay: string;
    /** Saves the last 30 seconds instead of the whole replay. Nobody has it until they set it. */
    save_last_30?: string | null;
    drop_marker: string;
    toggle_manual_record: string;
    toggle_replay?: string | null;
    /** Saves a picture of the frame being captured; unset on installs from before it existed. */
    take_screenshot?: string | null;
  };
  sounds: {
    enabled: boolean;
    /** 0 to 100. */
    volume: number;
  };
  screenshots?: {
    /** For a screenshot taken in HDR: also keep the untouched capture as a JPEG XR file. */
    keep_hdr_original: boolean;
  };
  privacy: {
    enabled: boolean;
    blocked_executables: string[];
    blocked_title_substrings: string[];
  };
  upload: {
    discord_webhooks: DiscordWebhookTarget[];
    default_discord_limit_mb: number;
    default_discord_use_av1: boolean;
  };
  ffmpeg_path?: string | null;
  start_with_windows: boolean;
  show_save_toast: boolean;
  replay_enabled: boolean;
  onboarding_completed: boolean;
  game_profiles: Record<string, unknown>;
}
