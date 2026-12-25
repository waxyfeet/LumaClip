//! A copy of the clip catalogue once a day, and the way back from one.

use crate::*;
use chrono::NaiveDateTime;
use lumaclip_core::copies::{copies_in, is_damaged, put_aside, remove_old_copies};
use lumaclip_core::USUAL_STORAGE_LIMIT_GB;
use std::time::Duration;

/// How often the thread looks whether there is a new day and no game: that is a question
/// to the clock and one to a lock.
const LOOK_EVERY: Duration = Duration::from_secs(10 * 60);

/// Copies the catalogue if today has no copy yet, in the background and with a delay, and
/// removes the oldest copies. Never while a game is running.
pub(crate) fn spawn(paths: &LumaClipPaths) {
    let (db_file, dir) = (paths.db_file.clone(), paths.catalogue_copies_dir());
    let work = move || {
        let mut copied = None;
        let mut wait = Duration::from_secs(30);
        loop {
            std::thread::sleep(wait);
            wait = LOOK_EVERY;
            let now = chrono::Local::now().naive_local();
            if copied == Some(now.date()) || sessions::current().is_some() {
                continue;
            }
            match copy_once_a_day(&db_file, &dir, now) {
                Ok(()) => copied = Some(now.date()),
                Err(e) => {
                    // The disk may be full: not again every few minutes.
                    tracing::warn!("Could not make today's copy of the catalogue: {e:#}");
                    wait = Duration::from_secs(60 * 60);
                }
            }
        }
    };
    if let Err(e) = std::thread::Builder::new().name("catalogue-copy".into()).spawn(work) {
        tracing::warn!("Could not start the thread that copies the catalogue: {e}");
    }
}

fn copy_once_a_day(db_file: &Path, dir: &Path, now: NaiveDateTime) -> anyhow::Result<()> {
    if copies_in(dir).iter().any(|copy| copy.made_at.date() == now.date()) {
        return Ok(());
    }
    let copy = ClipCatalog::open(db_file)?.copy_to(dir, now)?;
    tracing::info!("Copied the catalogue: {}", copy.path.display());
    // Only now that there is a new one.
    remove_old_copies(dir);
    Ok(())
}

/// Opens the catalogue. A damaged one is put aside and replaced by the newest copy that
/// can be read, or by an empty one; the notes say what happened, for the user.
///
/// `new_settings`: the settings, when nobody has chosen them yet (see `ConfigLoad::is_new`).
/// They get their storage limit here, where it is known whether there are clips.
pub(crate) fn open_or_recover(
    paths: &LumaClipPaths,
    new_settings: Option<&mut AppConfig>,
) -> anyhow::Result<(ClipCatalog, Vec<String>)> {
    let (cat, mut notes) = recover_at(paths, chrono::Local::now().naive_local())?;
    if let Some(config) = new_settings {
        // A catalogue that was damaged or gone had clips, even if none came back.
        if notes.is_empty() && matches!(cat.clip_count(), Ok(0)) {
            config.buffer.max_unstarred_storage_gb = USUAL_STORAGE_LIMIT_GB;
            if let Err(e) = config.save(&paths.config_file) {
                tracing::warn!("Could not write the storage limit of new settings: {e:#}");
            }
        } else {
            notes.push(
                "LumaClip starts with new settings, and they have no storage limit: no old clip is deleted to make \
                 room. To set a limit, open Settings and choose \"Use at most\"."
                    .into(),
            );
        }
    }
    Ok((cat, notes))
}

fn recover_at(paths: &LumaClipPaths, now: NaiveDateTime) -> anyhow::Result<(ClipCatalog, Vec<String>)> {
    let copies = copies_in(&paths.catalogue_copies_dir());
    let mut notes = Vec::new();
    // Where there are copies there was a catalogue. To begin a new one without a word would
    // look as if all clips were deleted.
    let what = if matches!(paths.db_file.try_exists(), Ok(false)) && !copies.is_empty() {
        tracing::error!("The catalogue is not there any more");
        "gone"
    } else {
        match ClipCatalog::open_checked(&paths.db_file, &mut notes) {
            Err(e) if is_damaged(&e) => {
                tracing::error!("The catalogue is damaged: {e:#}");
                "damaged"
            }
            opened => return opened.map(|cat| (cat, notes)),
        }
    };
    let aside = put_aside(&paths.db_file, now)?;
    tracing::warn!("What was left of the catalogue is kept as {}", aside.display());
    let newest = copies.iter().find(|copy| match copy.check() {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("The copy {} cannot be used: {e:#}", copy.name());
            false
        }
    });
    let cat = match newest {
        Some(copy) => copy.put_in_place(&paths.db_file)?,
        None => ClipCatalog::open(&paths.db_file)?,
    };
    Ok((cat, vec![note(what, newest.map(|copy| copy.made_at), now)]))
}

/// What the user is told. `copy`: when the copy was made that is used now.
fn note(what: &str, copy: Option<NaiveDateTime>, now: NaiveDateTime) -> String {
    match copy {
        Some(made_at) => format!(
            "The list of your clips was {what}, so LumaClip went back to the copy it made {}. No video was \
             touched. To bring back the clips from after that, open Settings and choose \"Look for lost clips\".",
            how_long_ago(made_at, now)
        ),
        None => format!(
            "The list of your clips was {what} and there is no copy of it to go back to, so your Library is empty \
             now. No video was touched. To bring your clips back, open Settings and choose \"Look for lost clips\"."
        ),
    }
}

fn how_long_ago(then: NaiveDateTime, now: NaiveDateTime) -> String {
    match (now.date() - then.date()).num_days() {
        ..=0 => format!("today at {}", then.format("%H:%M")),
        1 => format!("yesterday at {}", then.format("%H:%M")),
        days => format!("{days} days ago"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The folders of a program that nobody runs.
    struct Place(LumaClipPaths);

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0.data_dir);
        }
    }

    impl Place {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("lumaclip_recover_{label}_{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(LumaClipPaths {
                config_dir: dir.join("config"),
                data_dir: dir.clone(),
                cache_dir: dir.join("cache"),
                default_clips_dir: dir.join("Clips"),
                config_file: dir.join("config.toml"),
                db_file: dir.join("clips.db"),
                ring_file: dir.join("ring.luma"),
                thumbnails_dir: dir.join("thumbnails"),
                previews_dir: dir.join("previews"),
            })
        }

        /// A catalogue with so many clips, copied at these times.
        fn with_copies(label: &str, copies: &[(u32, &str)]) -> Self {
            let place = Self::new(label);
            let cat = ClipCatalog::open(&place.0.db_file).unwrap();
            let mut clips = 0;
            for &(count, made_at) in copies {
                while clips < count {
                    clips += 1;
                    cat.insert_clip(&ClipRecord { id: format!("clip-{clips}"), ..Default::default() }).unwrap();
                }
                cat.copy_to(&place.0.catalogue_copies_dir(), at(made_at)).unwrap();
            }
            place
        }

        fn damaged_files(&self) -> usize {
            let entries = std::fs::read_dir(&self.0.data_dir).unwrap().flatten();
            entries.filter(|e| e.file_name().to_string_lossy().starts_with("clips.damaged-")).count()
        }
    }

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn what_an_earlier_version_wrote_is_kept_with_the_copies() {
        let place = Place::with_copies("earlier", &[(3, "2026-03-13 14:30")]);
        // The head of the file has the number of its form.
        let mut file = std::fs::read(&place.0.db_file).unwrap();
        file[60..64].copy_from_slice(&3u32.to_be_bytes());
        std::fs::write(&place.0.db_file, file).unwrap();
        let _ = recover_at(&place.0, at("2026-03-14 20:11"));
        assert!(place.0.catalogue_copies_dir().join("clips.schema-3.db").is_file());
    }

    #[test]
    fn a_damaged_catalogue_gives_way_to_its_newest_copy() {
        let place = Place::with_copies("damaged", &[(3, "2026-03-10 12:00"), (5, "2026-03-13 14:30")]);
        std::fs::write(&place.0.db_file, "no catalogue at all").unwrap();
        let (cat, notes) = recover_at(&place.0, at("2026-03-14 20:11")).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 5);
        assert_eq!(
            notes,
            ["The list of your clips was damaged, so LumaClip went back to the copy it made yesterday at 14:30. No \
              video was touched. To bring back the clips from after that, open Settings and choose \"Look for lost \
              clips\"."]
        );
        assert_eq!(place.damaged_files(), 1);
        // From then on it is a catalogue like any other.
        drop(cat);
        let (cat, notes) = recover_at(&place.0, at("2026-03-15 08:00")).unwrap();
        assert_eq!((cat.clip_count().unwrap(), notes.len()), (5, 0));
    }

    #[test]
    fn a_copy_that_cannot_be_read_is_passed_over() {
        let place = Place::with_copies("passed", &[(3, "2026-03-10 12:00"), (5, "2026-03-13 14:30")]);
        let newest = copies_in(&place.0.catalogue_copies_dir()).remove(0);
        std::fs::write(&newest.path, "damaged as well").unwrap();
        std::fs::write(&place.0.db_file, "no catalogue at all").unwrap();
        let (cat, notes) = recover_at(&place.0, at("2026-03-14 20:11")).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 3);
        assert!(notes[0].contains("the copy it made 4 days ago."), "{notes:?}");
    }

    #[test]
    fn a_catalogue_that_vanished_comes_back_too() {
        let place = Place::with_copies("gone", &[(3, "2026-03-14 12:00")]);
        std::fs::remove_file(&place.0.db_file).unwrap();
        let (cat, notes) = recover_at(&place.0, at("2026-03-14 20:11")).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 3);
        assert!(notes[0].starts_with("The list of your clips was gone, so LumaClip went back to the copy it made today at 12:00."));
    }

    #[test]
    fn without_a_copy_the_library_starts_empty_and_says_so() {
        let place = Place::new("empty");
        std::fs::write(&place.0.db_file, "no catalogue at all").unwrap();
        let (cat, notes) = recover_at(&place.0, at("2026-03-14 20:11")).unwrap();
        assert_eq!(cat.clip_count().unwrap(), 0);
        assert!(notes[0].contains("your Library is empty now. No video was touched."), "{notes:?}");
        assert_eq!(place.damaged_files(), 1);
    }

    #[test]
    fn the_first_start_and_every_other_say_nothing() {
        let place = Place::new("first");
        for _ in 0..2 {
            let (cat, notes) = open_or_recover(&place.0, None).unwrap();
            assert_eq!((cat.clip_count().unwrap(), notes.len()), (0, 0));
        }
        assert_eq!(place.damaged_files(), 0);
    }

    /// The storage limit after a start of the program, and what the user is told.
    fn limit_after_a_start(paths: &LumaClipPaths) -> (u32, Vec<String>) {
        let load = || AppConfig::load_or_recover(&paths.config_file, paths.default_clips_dir.clone()).unwrap();
        let mut loaded = load();
        let new_settings = loaded.is_new.then_some(&mut loaded.config);
        let (_, notes) = open_or_recover(paths, new_settings).unwrap();
        let limit = loaded.config.buffer.max_unstarred_storage_gb;
        assert_eq!(load().config.buffer.max_unstarred_storage_gb, limit, "also in the file");
        (limit, notes)
    }

    #[test]
    fn a_limit_that_nobody_chose_deletes_none_of_the_clips_that_are_there() {
        let told = |notes: &[String]| notes.last().is_some_and(|note| note.contains("no storage limit"));
        let place = Place::with_copies("limit", &[(3, "2026-03-13 14:30")]);
        // Without a settings file, and with a damaged one.
        let (limit, notes) = limit_after_a_start(&place.0);
        assert!(limit == 0 && told(&notes), "{limit}, {notes:?}");
        std::fs::write(&place.0.config_file, "replay_enabled = tru").unwrap();
        let (limit, notes) = limit_after_a_start(&place.0);
        assert!(limit == 0 && told(&notes), "{limit}, {notes:?}");
        // Told once.
        assert_eq!(limit_after_a_start(&place.0), (0, Vec::new()));

        // The list of clips is lost as well: there were clips, and they may come back.
        let place = Place::new("both");
        std::fs::write(&place.0.db_file, "no catalogue at all").unwrap();
        let (limit, notes) = limit_after_a_start(&place.0);
        assert!(limit == 0 && notes.len() == 2 && told(&notes), "{limit}, {notes:?}");
    }

    #[test]
    fn a_computer_without_clips_starts_with_the_usual_limit() {
        let place = Place::new("usual");
        assert_eq!(limit_after_a_start(&place.0), (USUAL_STORAGE_LIMIT_GB, Vec::new()));
        // From then on it is the user's, whatever the Library holds.
        ClipCatalog::open(&place.0.db_file).unwrap().insert_clip(&ClipRecord::default()).unwrap();
        assert_eq!(limit_after_a_start(&place.0), (USUAL_STORAGE_LIMIT_GB, Vec::new()));
    }

    #[test]
    fn a_catalogue_that_cannot_be_opened_now_is_left_alone() {
        let place = Place::with_copies("busy", &[(3, "2026-03-14 12:00")]);
        std::fs::remove_file(&place.0.db_file).unwrap();
        // Not a damaged file: something else is in its place.
        std::fs::create_dir_all(&place.0.db_file).unwrap();
        assert!(recover_at(&place.0, at("2026-03-14 20:11")).is_err());
        assert!(place.0.db_file.is_dir());
        assert_eq!(place.damaged_files(), 0);
    }

    #[test]
    fn a_day_has_one_copy() {
        let place = Place::with_copies("day", &[(3, "2026-03-13 23:50")]);
        let dir = place.0.catalogue_copies_dir();
        for now in ["2026-03-14 00:10", "2026-03-14 12:00", "2026-03-15 09:00"] {
            copy_once_a_day(&place.0.db_file, &dir, at(now)).unwrap();
        }
        let days: Vec<String> = copies_in(&dir).iter().map(|copy| copy.made_at.format("%d %H:%M").to_string()).collect();
        assert_eq!(days, ["15 09:00", "14 00:10", "13 23:50"]);
    }
}
