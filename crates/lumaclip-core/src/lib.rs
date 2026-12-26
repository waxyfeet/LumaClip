pub mod config;
pub mod copies;
pub mod db;
pub mod frame;
pub mod hdr;
pub mod in_use;
pub mod ipc;
pub mod lost;
pub mod rescue;
pub mod screenshots;
pub mod sessions;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub use chrono;
pub use config::*;
pub use db::*;
pub use frame::*;
pub use hdr::*;
pub use in_use::*;
pub use ipc::*;
pub use screenshots::*;

/// Validates that a clip/webhook/marker ID is safe for path construction and database keys.
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Canonical flat folder layout resolved from a user-configured capture location.
///
/// - If `configured_dir` already ends with `LumaClip` (case-insensitive), it is used directly as `root`.
/// - Otherwise (e.g. `F:\` or `D:\Recordings`), nests inside `<configured_dir>\LumaClip`.
/// - Stores all captured/trimmed clips in `root\Clips` and shared/transcoded exports in `root\Exports`.
/// - Stores screenshots in `root\Screenshots`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageLayout {
    pub root: PathBuf,
    pub clips_dir: PathBuf,
    pub exports_dir: PathBuf,
    pub screenshots_dir: PathBuf,
}

pub fn resolve_storage_layout(configured_dir: &Path) -> StorageLayout {
    use std::path::Component;

    // Picking the existing `...\LumaClip\Clips` (or `Exports`, `Screenshots`) folder - the one
    // Explorer shows the clips in - must resolve to the same root, not nest a second
    // `LumaClip\Clips` in it.
    let names: Vec<String> = configured_dir
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    if let [.., parent, last] = names.as_slice() {
        if parent == "lumaclip" && matches!(last.as_str(), "clips" | "exports" | "screenshots") {
            if let Some(root) = configured_dir.parent() {
                return resolve_storage_layout(root);
            }
        }
    }

    let mut meaningful = configured_dir
        .components()
        .filter(|c| !matches!(c, Component::CurDir));
    let is_already_lumaclip = meaningful
        .next_back()
        .and_then(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().eq_ignore_ascii_case("lumaclip")),
            _ => None,
        })
        .unwrap_or(false);

    let root = if is_already_lumaclip {
        // Strip trailing separator artifacts while keeping exact casing if possible
        let mut clean = PathBuf::new();
        for comp in configured_dir.components() {
            if !matches!(comp, Component::CurDir) {
                clean.push(comp);
            }
        }
        clean
    } else {
        configured_dir.join("LumaClip")
    };

    StorageLayout {
        clips_dir: root.join("Clips"),
        exports_dir: root.join("Exports"),
        screenshots_dir: root.join("Screenshots"),
        root,
    }
}

/// Standard directories used by both `lumaclip-daemon` and `lumaclip-studio`.
#[derive(Debug, Clone)]
pub struct LumaClipPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub default_clips_dir: PathBuf,
    pub config_file: PathBuf,
    pub db_file: PathBuf,
    pub ring_file: PathBuf,
    pub thumbnails_dir: PathBuf,
    pub previews_dir: PathBuf,
}

fn probe_dir_writable(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create directory {}", dir.display()))?;
    let probe_path = dir.join(format!(".write_probe_{}", Uuid::new_v4().simple()));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
        .with_context(|| format!("Directory is not writable: {}", dir.display()))?;
    drop(file);
    let _ = std::fs::remove_file(&probe_path);
    Ok(())
}

fn resolve_writable_dir(primary: PathBuf, fallback: PathBuf, label: &str) -> Result<PathBuf> {
    match probe_dir_writable(&primary) {
        Ok(()) => Ok(primary),
        Err(err) => {
            tracing::warn!(
                "{label} directory '{}' is not writable ({err:#}); falling back to '{}'",
                primary.display(),
                fallback.display()
            );
            probe_dir_writable(&fallback).with_context(|| {
                format!(
                    "Neither primary {label} directory '{}' nor fallback '{}' is writable",
                    primary.display(),
                    fallback.display()
                )
            })?;
            Ok(fallback)
        }
    }
}

fn migrate_config_if_missing(target_dir: &Path, alternate_dir: &Path) {
    if target_dir == alternate_dir {
        return;
    }
    let target_cfg = target_dir.join("config.toml");
    if target_cfg.exists() {
        return;
    }
    let alternate_cfg = alternate_dir.join("config.toml");
    if alternate_cfg.is_file() {
        match std::fs::copy(&alternate_cfg, &target_cfg) {
            Ok(_) => {
                tracing::info!(
                    "Migrated existing config.toml from '{}' to '{}'",
                    alternate_cfg.display(),
                    target_cfg.display()
                );
            }
            Err(err) => {
                tracing::warn!(
                    "Failed to migrate config.toml from '{}' to '{}': {err}",
                    alternate_cfg.display(),
                    target_cfg.display()
                );
            }
        }
    }
}

impl LumaClipPaths {
    /// The picture "What friends see" shows for a clip. Made again for every look.
    pub fn friend_still(&self, clip_id: &str) -> PathBuf {
        self.previews_dir.join(clip_id).join("friend.jpg")
    }

    /// Where the short films of "Play the last 10 seconds" go. Emptied at every start.
    pub fn proof_dir(&self) -> PathBuf {
        self.cache_dir.join("proof")
    }

    /// The daily copies of the catalogue.
    pub fn catalogue_copies_dir(&self) -> PathBuf {
        self.data_dir.join("catalogue-copies")
    }

    pub fn resolve() -> Result<Self> {
        let proj = ProjectDirs::from("com", "LumaClip", "LumaClip")
            .context("Failed to resolve Windows AppData directories")?;

        let primary_config_dir = proj.config_dir().to_path_buf();
        let data_dir = proj.data_local_dir().to_path_buf();
        let primary_cache_dir = proj.cache_dir().to_path_buf();

        let primary_clips_dir = directories::UserDirs::new()
            .and_then(|u| u.video_dir().map(|p| p.join("LumaClip")))
            .unwrap_or_else(|| data_dir.join("Clips"));

        Self::resolve_from_bases(
            primary_config_dir,
            data_dir,
            primary_cache_dir,
            primary_clips_dir,
        )
    }

    fn resolve_from_bases(
        primary_config_dir: PathBuf,
        data_dir: PathBuf,
        primary_cache_dir: PathBuf,
        primary_clips_dir: PathBuf,
    ) -> Result<Self> {
        probe_dir_writable(&data_dir).with_context(|| {
            format!("Local data directory '{}' is not writable", data_dir.display())
        })?;

        let fallback_config_dir = data_dir.join("config");
        let config_dir = resolve_writable_dir(
            primary_config_dir.clone(),
            fallback_config_dir.clone(),
            "config",
        )?;

        if config_dir == fallback_config_dir {
            migrate_config_if_missing(&fallback_config_dir, &primary_config_dir);
        } else {
            migrate_config_if_missing(&config_dir, &fallback_config_dir);
        }

        let cache_dir = resolve_writable_dir(
            primary_cache_dir,
            data_dir.join("cache"),
            "cache",
        )?;

        // Only settings that are made new start with this folder. Looking whether it can be
        // written creates it, and somebody who keeps the clips elsewhere has deleted it.
        let config_file = config_dir.join("config.toml");
        let has_settings = std::fs::read_to_string(&config_file)
            .is_ok_and(|text| toml::from_str::<AppConfig>(&text).is_ok());
        let default_clips_dir = if has_settings {
            primary_clips_dir
        } else {
            resolve_writable_dir(primary_clips_dir, data_dir.join("Clips"), "clips")?
        };

        let thumbnails_dir = data_dir.join("thumbnails");
        let previews_dir = cache_dir.join("previews");

        probe_dir_writable(&thumbnails_dir)?;
        probe_dir_writable(&previews_dir)?;

        Ok(Self {
            config_file,
            db_file: data_dir.join("clips.db"),
            ring_file: cache_dir.join("ring.luma"),
            thumbnails_dir,
            previews_dir,
            config_dir,
            data_dir,
            cache_dir,
            default_clips_dir,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picking_the_existing_clips_or_exports_folder_does_not_double_nest() {
        let root = Path::new("D:\\Videos\\LumaClip");
        let expected = resolve_storage_layout(root);
        assert_eq!(expected.clips_dir, root.join("Clips"));
        assert_eq!(expected.screenshots_dir, root.join("Screenshots"));
        for picked in [
            "D:\\Videos\\LumaClip\\Clips",
            "D:\\Videos\\lumaclip\\exports\\",
            "D:\\Videos\\LumaClip\\Screenshots",
        ] {
            let layout = resolve_storage_layout(Path::new(picked));
            assert!(
                layout.clips_dir.to_string_lossy().eq_ignore_ascii_case("D:\\Videos\\LumaClip\\Clips"),
                "{picked} -> {}",
                layout.clips_dir.display()
            );
        }
        // An unrelated folder that happens to be called Clips is still namespaced.
        let other = resolve_storage_layout(Path::new("D:\\Clips"));
        assert_eq!(other.clips_dir, Path::new("D:\\Clips\\LumaClip\\Clips"));
    }

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lumaclip_core_{label}_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn is_safe_id_enforces_constraints() {
        assert!(is_safe_id("abc-123_XYZ"));
        assert!(is_safe_id("a"));
        assert!(is_safe_id(&"x".repeat(128)));

        assert!(!is_safe_id(""));
        assert!(!is_safe_id(&"x".repeat(129)));
        assert!(!is_safe_id("../secret"));
        assert!(!is_safe_id("..\\secret"));
        assert!(!is_safe_id("id/sub"));
        assert!(!is_safe_id("id\\sub"));
        assert!(!is_safe_id("bad id"));
        assert!(!is_safe_id("bad.id"));
        assert!(!is_safe_id("café"));
    }

    #[test]
    fn paths_resolve_falls_back_when_primary_dirs_are_not_writable() {
        let root = unique_temp_dir("paths_fallback");
        let data_dir = root.join("LocalData");

        // Block primary dirs with regular files so create_dir_all fails deterministically.
        let blocked_roaming = root.join("blocked_roaming_file");
        let blocked_cache = root.join("blocked_cache_file");
        let blocked_videos = root.join("blocked_videos_file");
        std::fs::write(&blocked_roaming, b"not a dir").unwrap();
        std::fs::write(&blocked_cache, b"not a dir").unwrap();
        std::fs::write(&blocked_videos, b"not a dir").unwrap();

        let resolved = LumaClipPaths::resolve_from_bases(
            blocked_roaming.join("config"),
            data_dir.clone(),
            blocked_cache.join("cache"),
            blocked_videos.join("LumaClip"),
        )
        .expect("fallback path resolution must succeed");

        assert_eq!(resolved.config_dir, data_dir.join("config"));
        assert_eq!(resolved.config_file, data_dir.join("config").join("config.toml"));
        assert_eq!(resolved.cache_dir, data_dir.join("cache"));
        assert_eq!(resolved.ring_file, data_dir.join("cache").join("ring.luma"));
        assert_eq!(resolved.default_clips_dir, data_dir.join("Clips"));
        assert!(resolved.thumbnails_dir.is_dir());
        assert!(resolved.previews_dir.is_dir());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_default_clips_folder_is_made_for_new_settings_and_not_at_every_start() {
        let root = unique_temp_dir("paths_clips");
        let videos = root.join("Videos");
        let start = || {
            let paths = LumaClipPaths::resolve_from_bases(
                root.join("Roaming"),
                root.join("LocalData"),
                root.join("Cache"),
                videos.clone(),
            )
            .unwrap();
            assert_eq!(paths.default_clips_dir, videos);
            paths.config_file
        };

        let config_file = start();
        assert!(videos.is_dir(), "the first start needs a folder that can be written");
        AppConfig::default_with_clips_dir(root.join("Elsewhere")).save(&config_file).unwrap();
        std::fs::remove_dir(&videos).unwrap();
        start();
        assert!(!videos.exists(), "the clips are elsewhere");

        // Settings that cannot be read are made new, from the default folder.
        std::fs::write(&config_file, "damaged [").unwrap();
        start();
        assert!(videos.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn paths_resolve_migrates_config_between_primary_and_fallback() {
        let root = unique_temp_dir("paths_migrate");
        let primary_cfg = root.join("RoamingConfig");
        let data_dir = root.join("LocalData");
        let fallback_cfg = data_dir.join("config");
        std::fs::create_dir_all(&fallback_cfg).unwrap();
        std::fs::write(fallback_cfg.join("config.toml"), "onboarding_completed = true\n").unwrap();

        let resolved = LumaClipPaths::resolve_from_bases(
            primary_cfg.clone(),
            data_dir.clone(),
            root.join("Cache"),
            root.join("Clips"),
        )
        .unwrap();

        assert_eq!(resolved.config_dir, primary_cfg);
        let migrated = std::fs::read_to_string(&resolved.config_file).unwrap();
        assert_eq!(migrated, "onboarding_completed = true\n");

        // Also verify reverse migration (readable primary -> writable fallback)
        let src_dir = root.join("Src");
        let dst_dir = root.join("Dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        std::fs::write(src_dir.join("config.toml"), "show_save_toast = false\n").unwrap();
        migrate_config_if_missing(&dst_dir, &src_dir);
        assert_eq!(
            std::fs::read_to_string(dst_dir.join("config.toml")).unwrap(),
            "show_save_toast = false\n"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_storage_layout_normalizes_root_and_avoids_double_nesting() {
        let drive_root = resolve_storage_layout(Path::new(r"F:\"));
        assert_eq!(drive_root.root, PathBuf::from(r"F:\LumaClip"));
        assert_eq!(drive_root.clips_dir, PathBuf::from(r"F:\LumaClip\Clips"));
        assert_eq!(drive_root.exports_dir, PathBuf::from(r"F:\LumaClip\Exports"));

        let already_named = resolve_storage_layout(Path::new(r"F:\LumaClip"));
        assert_eq!(already_named.root, PathBuf::from(r"F:\LumaClip"));
        assert_eq!(already_named.clips_dir, PathBuf::from(r"F:\LumaClip\Clips"));
        assert_eq!(already_named.exports_dir, PathBuf::from(r"F:\LumaClip\Exports"));

        let trailing_slash = resolve_storage_layout(Path::new(r"F:\lumaclip\"));
        assert_eq!(trailing_slash.root, PathBuf::from(r"F:\lumaclip"));
        assert_eq!(trailing_slash.clips_dir, PathBuf::from(r"F:\lumaclip\Clips"));
        assert_eq!(trailing_slash.exports_dir, PathBuf::from(r"F:\lumaclip\Exports"));

        let custom_dir = resolve_storage_layout(Path::new(r"D:\Recordings"));
        assert_eq!(custom_dir.root, PathBuf::from(r"D:\Recordings\LumaClip"));
        assert_eq!(custom_dir.clips_dir, PathBuf::from(r"D:\Recordings\LumaClip\Clips"));
        assert_eq!(custom_dir.exports_dir, PathBuf::from(r"D:\Recordings\LumaClip\Exports"));

        let videos_default = resolve_storage_layout(Path::new(r"C:\Users\Alice\Videos\LumaClip"));
        assert_eq!(
            videos_default.root,
            PathBuf::from(r"C:\Users\Alice\Videos\LumaClip")
        );
        assert_eq!(
            videos_default.clips_dir,
            PathBuf::from(r"C:\Users\Alice\Videos\LumaClip\Clips")
        );
        assert_eq!(
            videos_default.exports_dir,
            PathBuf::from(r"C:\Users\Alice\Videos\LumaClip\Exports")
        );
    }
}
