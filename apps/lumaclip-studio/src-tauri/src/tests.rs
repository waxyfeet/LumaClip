use super::*;
use crate::commands::{clips::*, exports::*, settings::*};

/// One with settings and folders of its own, what it reports, and the folder to remove when
/// it is no longer needed. Nothing is recorded by it.
pub(crate) fn recorder_that_is_off() -> (Arc<RecorderHandle>, std::sync::mpsc::Receiver<DaemonUiEvent>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("lumaclip_off_{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths = LumaClipPaths {
        config_dir: dir.clone(),
        data_dir: dir.clone(),
        cache_dir: dir.join("cache"),
        default_clips_dir: dir.join("Clips"),
        config_file: dir.join("config.toml"),
        db_file: dir.join("clips.db"),
        ring_file: dir.join("ring.luma"),
        thumbnails_dir: dir.join("thumbnails"),
        previews_dir: dir.join("previews"),
    };
    let mut settings = AppConfig::default_with_clips_dir(paths.default_clips_dir.clone());
    settings.replay_enabled = false;
    let (reports, events) = std::sync::mpsc::channel();
    (Arc::new(RecorderHandle::start(paths, settings, Some(reports)).unwrap()), events, dir)
}

/// The installer is a separate program and repeats these names.
#[test]
fn the_installer_asks_the_tray_window_to_quit_by_the_names_the_app_uses() {
    let app = include_str!("tray.rs");
    let installer = include_str!("../../../../crates/lumaclip-installer/src/main.rs");
    for (constant, value) in [
        ("TRAY_WINDOW_CLASS", "LumaClipUnifiedTrayWindow"),
        ("QUIT_MSG_NAME", "LumaClipQuit"),
        ("ACCEPTS_QUIT_PROP", "LumaClipAcceptsQuit"),
        ("UNFINISHED_JOBS_PROP", "LumaClip.UnfinishedJobs"),
    ] {
        let app_line = format!("pub const {constant}: PCWSTR = w!(\"{value}\");");
        let installer_line = format!("const {constant}: PCWSTR = w!(\"{value}\");");
        assert!(app.contains(&app_line), "tray.rs: {app_line}");
        assert!(installer.contains(&installer_line), "installer: {installer_line}");
    }
}

/// The version is written in four files. They have to agree: the installer and the
/// app show one of them, and the recorder decides by another whether this is a new
/// version that should try the set-aside recordings again.
#[test]
fn every_version_file_names_the_same_version() {
    let app = env!("CARGO_PKG_VERSION"); // apps/lumaclip-studio/src-tauri/Cargo.toml
    let json_version = |text: &str| {
        serde_json::from_str::<serde_json::Value>(text).unwrap()["version"]
            .as_str()
            .map(str::to_string)
    };
    let tauri_conf = json_version(include_str!("../tauri.conf.json"));
    let package_json = json_version(include_str!("../../package.json"));
    // `version = "x"` in the `[workspace.package]` table of the root Cargo.toml, which
    // every crate of the workspace (the recorder among them) takes its version from.
    let workspace = include_str!("../../../../Cargo.toml")
        .lines()
        .skip_while(|line| line.trim() != "[workspace.package]")
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "version").then(|| value.trim().trim_matches('"').to_string())
        });
    assert_eq!(tauri_conf.as_deref(), Some(app), "apps/lumaclip-studio/src-tauri/tauri.conf.json");
    assert_eq!(package_json.as_deref(), Some(app), "apps/lumaclip-studio/package.json");
    assert_eq!(workspace.as_deref(), Some(app), "[workspace.package] in the root Cargo.toml");
}

#[test]
fn a_library_clip_made_by_an_export_gets_the_codec_of_the_encoder_that_wrote_it() {
    let export = |encoder: Option<&str>| {
        let mut exp: ExportResult = serde_json::from_str(
            r#"{"output_path":"a.mp4","file_size_bytes":1}"#,
        )
        .unwrap();
        exp.video_encoder = encoder.map(str::to_string);
        exp
    };
    let hevc = ClipCodec::Hevc10Bit;
    // An SDR export of an HEVC recording is an H.264 file, not HEVC.
    let not_asked = || -> Option<String> { panic!("the encoder is known: no probe") };
    assert_eq!(
        exported_library_codec(hevc, &export(Some("h264_nvenc")), not_asked),
        ClipCodec::H264
    );
    assert_eq!(
        exported_library_codec(hevc, &export(Some("av1_nvenc")), not_asked),
        ClipCodec::Av110Bit
    );
    assert_eq!(
        exported_library_codec(ClipCodec::Av110Bit, &export(Some("hevc_nvenc")), not_asked),
        ClipCodec::Hevc10Bit
    );
    // A stream copy, or nothing known about the encoder: what the written file is.
    // The source of an old H.264 export can be labelled HEVC.
    let file_is = |name: &'static str| move || Some(name.to_string());
    assert_eq!(
        exported_library_codec(hevc, &export(Some("copy")), file_is("h264")),
        ClipCodec::H264
    );
    assert_eq!(exported_library_codec(hevc, &export(None), file_is("av1")), ClipCodec::Av110Bit);
    // Only when the file cannot be asked, or holds something else: the source's label.
    assert_eq!(exported_library_codec(hevc, &export(Some("copy")), || None), hevc);
    assert_eq!(exported_library_codec(ClipCodec::H264, &export(None), file_is("vp9")), ClipCodec::H264);
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("lumaclip_host_{tag}_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_typed_program_path_is_canonicalised_and_a_typo_is_rejected() {
    assert_eq!(strip_verbatim_prefix(r"\\?\C:\Games\x.exe"), r"C:\Games\x.exe");
    assert_eq!(strip_verbatim_prefix(r"\\?\UNC\nas\share\x.exe"), r"\\nas\share\x.exe");
    assert_eq!(strip_verbatim_prefix(r"D:\x.exe"), r"D:\x.exe");

    let dir = temp_dir("typed_path");
    let real_dir = dir.join("Real Folder");
    std::fs::create_dir_all(&real_dir).unwrap();
    std::fs::write(real_dir.join("Game.exe"), b"MZ").unwrap();
    // The canonical long path, without the verbatim prefix (the temp folder itself may
    // be spelled with an 8.3 short name, as on CI runners). That this is also what
    // Windows reports for a running program was checked by hand for local, junction,
    // SUBST, UNC and mapped-drive launches; this test does not start a program.
    let reported = strip_verbatim_prefix(
        &std::fs::canonicalize(real_dir.join("Game.exe")).unwrap().to_string_lossy(),
    );
    assert!(!reported.starts_with(r"\\?\"));

    // Another spelling of the same file.
    let roundabout = real_dir.join("..").join("Real Folder").join("GAME.EXE");
    assert_eq!(
        resolve_typed_program_path(&roundabout),
        TypedProgramPath::Resolved(reported.clone())
    );

    // Through a junction (what a moved Steam library or a linked folder looks like).
    let link = dir.join("link");
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&real_dir)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if made {
        assert_eq!(
            resolve_typed_program_path(&link.join("Game.exe")),
            TypedProgramPath::Resolved(reported)
        );
        let _ = std::fs::remove_dir(&link); // removes the junction, not its target
    }

    // A typo is reported, not stored as an entry that never matches.
    assert_eq!(
        resolve_typed_program_path(&real_dir.join("Gmae.exe")),
        TypedProgramPath::Missing
    );
    assert_eq!(resolve_typed_program_path(&real_dir), TypedProgramPath::NotAFile);

    // A drive that is not connected is not a typo: the path is kept as typed.
    if let Some(letter) = ('D'..='Z').rev().find(|l| !Path::new(&format!("{l}:\\")).exists()) {
        assert_eq!(
            resolve_typed_program_path(Path::new(&format!("{letter}:\\Games\\Foo\\foo.exe"))),
            TypedProgramPath::Unchecked
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_second_export_gets_a_new_name_instead_of_replacing_the_first() {
    let dir = temp_dir("export_name");
    let first = unique_export_path(&dir, "Halo_sdr.mp4");
    assert_eq!(first, dir.join("Halo_sdr.mp4"));
    std::fs::write(&first, b"1").unwrap();

    let second = unique_export_path(&dir, "Halo_sdr.mp4");
    assert_eq!(second, dir.join("Halo_sdr (2).mp4"));
    std::fs::write(&second, b"2").unwrap();
    assert_eq!(unique_export_path(&dir, "Halo_sdr.mp4"), dir.join("Halo_sdr (3).mp4"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preview_cache_sweep_only_removes_folders_of_clips_that_no_longer_exist() {
    let dir = temp_dir("previews");
    let catalog = ClipCatalog::open(&dir.join("catalog.db")).unwrap();
    let previews = dir.join("previews");
    for name in ["kept-clip", "deleted-clip"] {
        std::fs::create_dir_all(previews.join(name)).unwrap();
        std::fs::write(previews.join(name).join("track_0.m4a"), b"x").unwrap();
    }
    std::fs::write(previews.join("loose-file.txt"), b"x").unwrap();
    catalog
        .insert_clip(&ClipRecord {
            id: "kept-clip".into(),
            title: "Kept".into(),
            game_name: "Game".into(),
            game_exe: "game.exe".into(),
            file_path: dir.join("kept.mp4"),
            thumbnail_path: None,
            created_at: lumaclip_core::chrono::Utc::now(),
            duration_ms: 1_000,
            width: 1920,
            height: 1080,
            fps: 60,
            codec: ClipCodec::Hevc10Bit,
            is_hdr: false,
            hdr_stats: Default::default(),
            mastering_display: None,
            file_size_bytes: 1,
            starred: false,
            tracks: Vec::new(),
            markers: Vec::new(),
            nit_timeline: Vec::new(),
            uploads: Vec::new(),
                ..Default::default()
        })
        .unwrap();

    // Of the clip that is still there: what version 1 left, what was made of an earlier file,
    // and what belongs to the present one.
    let kept = previews.join("kept-clip");
    for version in ["99-60000", "1-1000"] {
        std::fs::create_dir_all(kept.join(version)).unwrap();
        std::fs::write(kept.join(version).join("track_0.m4a"), b"x").unwrap();
    }
    std::fs::write(kept.join("friend.jpg"), b"x").unwrap();

    assert_eq!(sweep_orphan_previews(&previews, &catalog), 2);
    let mut left: Vec<_> = std::fs::read_dir(&kept).unwrap().map(|e| e.unwrap().file_name()).collect();
    left.sort();
    assert_eq!(left, ["1-1000", "friend.jpg"]);
    assert!(kept.join("1-1000").join("track_0.m4a").is_file());
    assert_eq!(sweep_orphan_previews(&previews, &catalog), 0);
    assert!(!previews.join("deleted-clip").exists());
    assert!(previews.join("loose-file.txt").is_file(), "only folders are swept");
    // Windows keeps the folder for as long as the catalogue in it is open.
    drop(catalog);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The interface reads this answer by field name.
#[test]
fn the_offline_state_has_the_shape_the_interface_reads() {
    let drive = UnreachablePlace {
        place: "F:\\".into(),
        is_drive: true,
    };
    let state = OfflineState {
        clips: [("clip-1".to_string(), drive)].into_iter().collect(),
        clips_drive_offline: Some("F:\\".into()),
    };
    assert_eq!(
        serde_json::to_value(state).unwrap(),
        serde_json::json!({
            "clips": { "clip-1": { "place": "F:\\", "is_drive": true } },
            "clips_drive_offline": "F:\\"
        })
    );
}
