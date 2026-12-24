use crate::config::{AppConfig, CaptureMode, VideoCodec};
use serde::{Deserialize, Serialize};

/// Windows Named Pipe exposed by `lumaclip-daemon` for zero-overhead IPC with `lumaclip-studio`.
pub const DAEMON_PIPE_NAME: &str = r"\\.\pipe\lumaclip-daemon";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecorderState {
    Off,
    Idle,
    Buffering,
    ManualRecording,
    Paused,
    PrivacyBlanked,
}

fn default_silent_db() -> f32 {
    -96.0
}

/// What a save in progress is saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveKind {
    /// The last minutes of the buffer: Save Replay (hotkey, tray menu, button, test clip).
    Replay,
    /// A manual recording that was stopped.
    Recording,
}

/// A save that has been accepted and has not ended yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveInProgress {
    pub save_id: String,
    pub kind: SaveKind,
    pub game_name: String,
}

/// Real-time telemetry displayed in Clip Studio's broadcast status bar and tray tooltip.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonTelemetry {
    pub state: RecorderState,
    pub active_game: Option<String>,
    pub active_game_exe: Option<String>,
    /// Full path of that program, when Windows let LumaClip read it. Used to put exactly
    /// this program on the ignore list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_game_path: Option<String>,
    pub capture_mode: CaptureMode,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: VideoCodec,
    pub is_hdr: bool,
    pub current_peak_nits: u16,
    pub sdr_white_level_nits: f32,
    pub gpu_shader_ms: f32,
    pub nvenc_encode_ms: f32,
    pub dropped_frames: u64,
    pub buffered_secs: u32,
    pub daemon_ram_mb: f32,
    pub ring_disk_mb: f32,
    pub active_audio_tracks: Vec<String>,
    #[serde(default)]
    pub hotkey_warnings: Vec<String>,
    #[serde(default)]
    pub dropped_gops: u64,
    #[serde(default)]
    pub replay_enabled: bool,
    #[serde(default = "default_silent_db")]
    pub audio_peak_db: f32,
    /// Video memory LumaClip's recorder holds on the graphics card, in MiB, as Windows
    /// counts it for this process (`0` when Windows cannot say). The Studio window's own
    /// video memory belongs to other processes (WebView2) and is not in this figure.
    #[serde(default)]
    pub gpu_vram_mb: f32,
    /// Recorded frames for which the game had shown nothing new, so the frame before was
    /// encoded again without converting it a second time. Counted since the recorder
    /// started; with a game at 30 FPS and a 60 FPS recording it grows by about 30 a second.
    #[serde(default)]
    pub repeated_frames: u64,
    /// Saves that are under way right now, oldest first. The interface is told about each
    /// one as it starts and ends; this is for a window that was not listening then.
    #[serde(default)]
    pub saves_in_progress: Vec<SaveInProgress>,
}

impl Default for DaemonTelemetry {
    fn default() -> Self {
        Self {
            state: RecorderState::Idle,
            active_game: None,
            active_game_exe: None,
            active_game_path: None,
            capture_mode: CaptureMode::WgcGameWindow,
            width: 0,
            height: 0,
            fps: 60,
            codec: VideoCodec::Av110Bit,
            is_hdr: false,
            current_peak_nits: 0,
            sdr_white_level_nits: 240.0,
            gpu_shader_ms: 0.0,
            nvenc_encode_ms: 0.0,
            dropped_frames: 0,
            buffered_secs: 0,
            daemon_ram_mb: 0.0,
            ring_disk_mb: 0.0,
            active_audio_tracks: Vec::new(),
            hotkey_warnings: Vec::new(),
            dropped_gops: 0,
            replay_enabled: false,
            audio_peak_db: default_silent_db(),
            gpu_vram_mb: 0.0,
            repeated_frames: 0,
            saves_in_progress: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    GetTelemetry,
    SaveReplay { duration_secs: Option<u32> },
    DropMarker { label: Option<String> },
    ToggleManualRecord,
    SetPaused { paused: bool },
    SetReplayEnabled { enabled: bool },
    IgnoreGameExe { exe_name: String },
    GetConfig,
    UpdateConfig { config: Box<AppConfig> },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok,
    Telemetry(DaemonTelemetry),
    Config(Box<AppConfig>),
    SavedClip { clip_id: String, file_path: String },
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_request_response_roundtrip() {
        let requests = vec![
            IpcRequest::GetTelemetry,
            IpcRequest::SaveReplay { duration_secs: Some(60) },
            IpcRequest::DropMarker { label: Some("Ace".into()) },
            IpcRequest::ToggleManualRecord,
            IpcRequest::SetPaused { paused: true },
            IpcRequest::SetReplayEnabled { enabled: true },
            IpcRequest::SetReplayEnabled { enabled: false },
            IpcRequest::IgnoreGameExe { exe_name: "WaveLink.exe".into() },
            IpcRequest::GetConfig,
            IpcRequest::UpdateConfig { config: Box::new(AppConfig::default()) },
            IpcRequest::Shutdown,
        ];

        for req in requests {
            let json = serde_json::to_string(&req).unwrap();
            let decoded: IpcRequest = serde_json::from_str(&json).unwrap();
            let json2 = serde_json::to_string(&decoded).unwrap();
            assert_eq!(json, json2);
        }

        let mut tel = DaemonTelemetry::default();
        assert_eq!(tel.audio_peak_db, -96.0);
        tel.state = RecorderState::Buffering;
        tel.replay_enabled = true;
        tel.hotkey_warnings = vec!["Alt+F10 conflict".into()];
        tel.dropped_gops = 3;
        tel.audio_peak_db = -14.5;

        let mut tel_off = DaemonTelemetry::default();
        tel_off.state = RecorderState::Off;
        tel_off.replay_enabled = false;
        assert_eq!(serde_json::to_string(&RecorderState::Off).unwrap(), "\"off\"");

        let responses = vec![
            IpcResponse::Ok,
            IpcResponse::Telemetry(tel),
            IpcResponse::Telemetry(tel_off),
            IpcResponse::Config(Box::new(AppConfig::default())),
            IpcResponse::SavedClip {
                clip_id: "clip_1".into(),
                file_path: "C:\\Clips\\test.mp4".into(),
            },
            IpcResponse::Error { message: "boom".into() },
        ];

        for resp in responses {
            let json = serde_json::to_string(&resp).unwrap();
            let decoded: IpcResponse = serde_json::from_str(&json).unwrap();
            let json2 = serde_json::to_string(&decoded).unwrap();
            assert_eq!(json, json2);
        }
    }

    #[test]
    fn telemetry_deserializes_without_new_optional_fields() {
        let legacy_json = r#"{
            "state": "buffering",
            "active_game": "Elden Ring",
            "active_game_exe": "eldenring.exe",
            "capture_mode": "wgc_game_window",
            "width": 3840,
            "height": 2160,
            "fps": 60,
            "codec": "av110_bit",
            "is_hdr": true,
            "current_peak_nits": 900,
            "sdr_white_level_nits": 240.0,
            "gpu_shader_ms": 0.4,
            "nvenc_encode_ms": 1.1,
            "dropped_frames": 0,
            "buffered_secs": 30,
            "daemon_ram_mb": 19.5,
            "ring_disk_mb": 512.0,
            "active_audio_tracks": ["Game", "Mic"]
        }"#;
        let parsed: DaemonTelemetry = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.state, RecorderState::Buffering);
        assert!(parsed.hotkey_warnings.is_empty());
        assert_eq!(parsed.dropped_gops, 0);
        assert!(!parsed.replay_enabled);
        assert_eq!(parsed.audio_peak_db, -96.0);
        assert_eq!(parsed.gpu_vram_mb, 0.0);
        assert_eq!(parsed.repeated_frames, 0);
        assert!(parsed.saves_in_progress.is_empty());
    }

    #[test]
    fn a_save_in_progress_is_written_the_way_the_interface_reads_it() {
        let tel = DaemonTelemetry {
            saves_in_progress: vec![SaveInProgress {
                save_id: "s1".into(),
                kind: SaveKind::Recording,
                game_name: "Elden Ring".into(),
            }],
            ..Default::default()
        };
        let json: serde_json::Value = serde_json::to_value(&tel).unwrap();
        assert_eq!(
            json["saves_in_progress"],
            serde_json::json!([{ "save_id": "s1", "kind": "recording", "game_name": "Elden Ring" }])
        );
        let back: DaemonTelemetry = serde_json::from_value(json).unwrap();
        assert_eq!(back.saves_in_progress, tel.saves_in_progress);
    }
}
