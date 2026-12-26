// Everything the window asks the program, and what it hears from it. In one place, so
// that a name or a shape is written down once. An error is always a sentence for the user.
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AppConfig,
  AudioDeviceInfo,
  AutostartState,
  CatalogueCopy,
  ClipEdit,
  ClipRecord,
  CopiedPicture,
  CropSettings,
  DaemonTelemetry,
  DeleteBatch,
  DiscordWebhookTarget,
  FfmpegStatus,
  HardwareCapabilities,
  JobInfo,
  JobRequest,
  LengthPlan,
  LostClip,
  MonitorInfo,
  OfflineState,
  OutputOptions,
  PictureCrop,
  PlaySession,
  PreparedAudioLane,
  PreparedEditorBundle,
  RecorderReport,
  RecorderUiEvent,
  ResolvedProgramPath,
  RunningProgram,
  Screenshot,
  ScreenshotGoing,
  SoundKind,
  StorageOutlook,
  StripPicture,
  TidyReceipt,
  ToneMapParams,
  UnsavedRecordingsInfo,
  UnsavedRetryInfo,
  VersionInfo,
} from "./types";

// --- The recorder ---

export const getTelemetry = () => invoke<DaemonTelemetry>("get_daemon_telemetry");
/** What a click on the status light shows. Asks Windows a few things: only while it is open. */
export const getRecorderReport = () => invoke<RecorderReport>("get_recorder_report");
/** Saves the replay (`secs`: only its last seconds) and gives the new clip's id. */
export const saveReplay = (secs: number | null = null) =>
  invoke<string>("daemon_save_replay", { durationSecs: secs });
export const setPaused = (paused: boolean) => invoke<void>("daemon_set_paused", { paused });
/** Nothing is recorded any more until another game starts. */
export const pauseUntilNextGame = () => invoke<void>("pause_until_next_game");
export const setReplayEnabled = (enabled: boolean) =>
  invoke<void>("daemon_set_replay_enabled", { enabled });
/** Uses changed settings at once, too, at the price of what is in the replay now. */
export const restartRecorder = () => invoke<void>("restart_recorder");
export const markMoment = () => invoke<void>("daemon_drop_marker", { label: null });
export const toggleRecording = () => invoke<void>("daemon_toggle_manual_record");
/** The address of a film of the last seconds. The next one replaces it; it is no clip. */
export const playLastSeconds = (secs: number) => invoke<string>("play_last_seconds", { secs });
/**
 * Records the screen as if it were a game, for the first start. Ends by itself after 90
 * seconds: call it again and again while the page is open.
 */
export const trialRecording = (on: boolean) => invoke<void>("trial_recording", { on });
/** A picture of the frame that is being recorded, as with the key. */
export const takePicture = () => invoke<void>("take_picture");
/** Puts the running game on the list of programs that are never recorded. */
export const ignoreProgram = (exe: string) => invoke<void>("ignore_game_exe", { exeName: exe });
/** While a key is being chosen in Settings the program must not take it. */
export const setHotkeysSuspended = (suspended: boolean) =>
  invoke<void>("set_hotkeys_suspended", { suspended });
export const getUnsavedRecordings = () => invoke<UnsavedRecordingsInfo>("get_unsaved_recordings");
export const retryUnsavedRecordings = () => invoke<UnsavedRetryInfo>("retry_unsaved_recordings");
export const openUnsavedRecordingsFolder = () => invoke<void>("open_unsaved_recordings_folder");

// --- The Library ---

/** The address the program serves pictures, films and sounds at. */
export const getMediaBase = () => invoke<string>("get_media_base_url");
/** The Library is on screen: only then are missing pictures made while a game runs. */
export const setLibraryVisible = (visible: boolean) => invoke<void>("library_visible", { visible });
export const listClips = () =>
  invoke<ClipRecord[]>("list_clips", { query: { hdr_only: false, starred_only: false } });
/** Drops entries whose files were deleted elsewhere; says how many. */
export const reconcileLibrary = (force: boolean) => invoke<number>("reconcile_library", { force });
export const getOfflineState = () => invoke<OfflineState>("get_offline_state");
/** Takes clips that cannot be reached out of the Library. No file is touched. */
export const removeOfflineClips = (clipIds: string[]) =>
  invoke<number>("remove_offline_clips", { clipIds });
export const renameClip = (clipId: string, title: string) =>
  invoke<void>("rename_clip", { clipId, title });
export const setClipsStarred = (clipIds: string[], starred: boolean) =>
  invoke<void>("set_clips_starred", { clipIds, starred });
/** Null: back to the moment that is worked out. A new picture follows (`thumbnail_ready`). */
export const setClipMoment = (clipId: string, momentMs: number | null) =>
  invoke<ClipRecord>("set_clip_moment", { clipId, momentMs });
export const markClipsReviewed = (clipIds: string[]) =>
  invoke<void>("mark_clips_reviewed", { clipIds });
/** Out of the Library now, to the Recycle Bin when the time for Undo is over. */
export const deleteClips = (clipIds: string[]) => invoke<DeleteBatch>("delete_clips", { clipIds });
/** Says how many clips came back. */
export const undoDelete = (token: string) => invoke<number>("undo_delete", { token });
/** A limit and a clips folder that are only being tried; null: the ones in the settings. */
export const getStorageOutlook = (capGb: number | null = null, clipsDir: string | null = null) =>
  invoke<StorageOutlook>("get_storage_outlook", { capGb, clipsDir });
/** What the storage rule has deleted since it was last read about; null: nothing. */
export const getTidyReceipt = () => invoke<TidyReceipt | null>("get_tidy_receipt");
export const confirmTidyReceipt = (clipIds: string[]) =>
  invoke<void>("confirm_tidy_receipt", { clipIds });
export const listPlaySessions = (days: number) =>
  invoke<PlaySession[]>("list_play_sessions", { days });
/** Call while the mouse button is down; answers when the files were dropped or not. */
export const startDragOut = (clipIds: string[]) => invoke<boolean>("start_drag_out", { clipIds });
/** The recordings themselves on the clipboard, as files. */
export const copyClipFiles = (clipIds: string[]) => invoke<number>("copy_clip_files", { clipIds });
export const findLostClips = () => invoke<LostClip[]>("find_lost_clips");
export const addLostClips = (paths: string[]) => invoke<number>("add_lost_clips", { paths });
export const listCatalogueCopies = () => invoke<CatalogueCopy[]>("list_catalogue_copies");
export const restoreCatalogueCopy = (name: string) =>
  invoke<number>("restore_catalogue_copy", { name });
export const openClipsFolder = () => invoke<void>("open_clips_folder");

// --- Screenshots ---

/** Newest first, without those whose file or drive is away. */
export const listScreenshots = () => invoke<Screenshot[]>("list_screenshots");
/** An empty name gives it the automatic one back. */
export const renameScreenshot = (id: string, title: string) =>
  invoke<void>("rename_screenshot", { id, title });
/** Remembers which part is kept; null: all of it. */
export const cropScreenshot = (id: string, crop: PictureCrop | null) =>
  invoke<void>("crop_screenshot", { id, crop });
/** This part of it on the clipboard, as small as Discord wants it. */
export const copyScreenshot = (id: string, crop: PictureCrop | null) =>
  invoke<CopiedPicture>("copy_screenshot", { id, crop });
export const showScreenshotInFolder = (id: string) => invoke<void>("show_screenshot_in_folder", { id });
export const openHdrOriginal = (id: string) => invoke<void>("open_hdr_original", { id });
/** Out of the Library now, to the Recycle Bin when the time for Undo is over. */
export const deleteScreenshot = (id: string) => invoke<ScreenshotGoing>("delete_screenshot", { id });
/** Says how many came back. */
export const undoDeleteScreenshots = (ids: string[]) => invoke<number>("undo_delete_screenshots", { ids });

// --- The editor ---

export const prepareEditor = (clipId: string) =>
  invoke<PreparedEditorBundle>("prepare_clip_editor", { clipId });
/** Reads the whole recording; `waitForSound` asks for it. */
export const prepareEditorSound = (clipId: string) =>
  invoke<PreparedAudioLane[]>("prepare_editor_audio", { clipId });
export const prepareFilmstrip = (clipId: string) =>
  invoke<string[]>("prepare_editor_filmstrip", { clipId });
/** More pictures, for a part of the clip that fills the strip: about one every 3 seconds. */
export const prepareStripPart = (clipId: string, fromMs: number, toMs: number) =>
  invoke<StripPicture[]>("prepare_filmstrip_part", { clipId, fromMs, toMs });
/**
 * A film of the clip as a normal screen shows it; also for clips the page cannot play. Can
 * take minutes; `waitForFilm` asks for it.
 */
export const preparePreviewFilm = (clipId: string) =>
  invoke<string>("generate_hdr_preview_proxy", { clipId });
/** Ends what `preparePreviewFilm` or `prepareEditorSound` makes: it fails then, and leaves nothing. */
export const stopMaking = (what: "film" | "sound", clipId: string) =>
  invoke<void>("stop_making", { what, clipId });
/** While a clip is open it is neither deleted nor tidied away. */
export const setOpenClip = (clipId: string | null) => invoke<void>("set_open_clip", { clipId });
export const saveClipEdit = (clipId: string, edit: ClipEdit | null) =>
  invoke<void>("save_clip_edit", { clipId, edit });
/** What copies of these lengths would look like. Only calculates: fine on every movement. */
export const planLengths = (
  clipId: string,
  seconds: number[],
  limitMb: number,
  crop: CropSettings | null = null
) => invoke<LengthPlan[]>("plan_discord_lengths", { clipId, seconds, limitMb, crop });
/** The frame at `atMs` exactly as a copy shows it, as a picture. */
export const renderFriendStill = (clipId: string, atMs: number, tone: ToneMapParams) =>
  invoke<string>("render_friend_still", { clipId, atMs, tone });
export const defaultTone = () => invoke<ToneMapParams>("default_tonemap_params");
/** Copies one frame as a picture. */
export const copyFrame = (
  clipId: string,
  timestampMs: number,
  tonemap: ToneMapParams,
  crop: CropSettings | null
) => invoke<void>("grab_still_frame", { clipId, timestampMs, tonemap, crop });
export const canExportAv1 = () => invoke<boolean>("supports_av1_export");
export const rememberExportChoices = (choices: OutputOptions) =>
  invoke<OutputOptions>("remember_export_choices", { choices });
export const openYoutubeStudio = () => invoke<void>("open_youtube_studio");
/** Finished files from the Exports folder on the clipboard, as files. */
export const copyExportedFiles = (filePaths: string[]) =>
  invoke<void>("copy_exported_file_to_clipboard", { filePaths });
/** Shows a finished file in the Explorer. */
export const showInFolder = (path: string) => invoke<void>("reveal_exported_file", { path });

// --- Work that goes on after the click (see state/jobs.ts) ---

export const startJob = (request: JobRequest) => invoke<JobInfo>("start_job", { request });
export const listJobs = () => invoke<JobInfo[]>("list_jobs");
export const cancelJob = (jobId: string) => invoke<void>("cancel_job", { jobId });
export const retryJob = (jobId: string) => invoke<JobInfo>("retry_job", { jobId });
export const dismissJob = (jobId: string) => invoke<void>("dismiss_job", { jobId });

// --- Settings and the program itself ---

export const getConfig = () => invoke<AppConfig>("get_config");
export const updateConfig = (config: AppConfig) => invoke<void>("update_config", { config });
export const markOnboardingCompleted = () => invoke<void>("mark_onboarding_completed");
export const getHardware = () => invoke<HardwareCapabilities>("get_system_hardware");
export const listMonitors = () => invoke<MonitorInfo[]>("list_monitors");
export const listMicrophones = () => invoke<AudioDeviceInfo[]>("list_audio_input_devices");
export const pickClipsFolder = () => invoke<string | null>("pick_clips_folder");
export const pickFolder = (title: string) => invoke<string | null>("pick_folder", { title });
export const pickFfmpeg = () => invoke<string | null>("pick_ffmpeg_binary");
export const checkFfmpeg = (overridePath: string | null) =>
  invoke<FfmpegStatus>("check_ffmpeg_status", { overridePath });
export const resolveProgramPath = (path: string) =>
  invoke<ResolvedProgramPath>("resolve_program_path", { path });
/** The programs that have a window right now, the one used last first; not LumaClip itself. */
export const listRunningPrograms = () => invoke<RunningProgram[]>("list_running_programs");
/** Windows' own dialog for a program file. */
export const pickProgram = () => invoke<string | null>("pick_program");
/** Keeps the address in Windows' own store; the settings only know its name. */
export const addDiscordChannel = (name: string, webhookUrl: string) =>
  invoke<DiscordWebhookTarget>("save_discord_webhook", { name, webhookUrl });
export const removeDiscordChannel = (id: string) => invoke<void>("delete_discord_webhook", { id });
export const getAutostart = () => invoke<AutostartState>("get_autostart");
export const playSound = (kind: SoundKind, volume: number) =>
  invoke<void>("play_sound", { kind, volume });
export const getVersionInfo = () => invoke<VersionInfo>("get_version_info");
export const openDownloadPage = () => invoke<void>("open_download_page");
/** Writes the report about a problem and gives its path. */
export const saveProblemReport = () => invoke<string>("export_diagnostics_zip");

// --- What the program says by itself ---

const hear = <T>(event: string, tell: (payload: T) => void): Promise<UnlistenFn> =>
  listen<T>(event, (e) => tell(e.payload));

export const onRecorderEvent = (tell: (event: RecorderUiEvent) => void) =>
  hear("recorder-event", tell);
export const onJobChanged = (tell: (job: JobInfo) => void) => hear("job-changed", tell);
/** Entries left the catalogue without the window asking for it. */
export const onLibraryReconciled = (tell: (removed: number) => void) =>
  hear("library-reconciled", tell);
