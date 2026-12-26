//! "Copy for Discord" and "Post": the best version that fits, on the clipboard or in a
//! channel.

use super::copies::{Copies, Copy, Facts};
use super::desk::{colour_note, make_folder, no_place, Asked, Desk};
use super::files::Unfinished;
use super::part::{name_of, plan_of};
use super::queue::{Failure, Running, Work};
use super::{ClipEdit, JobResult};
use lumaclip_core::resolve_storage_layout;
use lumaclip_export::ExportMode;
use lumaclip_upload::{DiscordError, Sending};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// A copy that is ready.
struct Ready {
    copy: Copy,
    /// Where it lies. Another clips folder can be chosen in Settings while the job runs.
    folder: Copies,
    /// It was there before this job.
    was_there: bool,
}

impl Ready {
    fn path(&self) -> PathBuf {
        self.folder.path(&self.copy)
    }
}

/// The copies of a job. They stay when it fails, so that a second try does not make them
/// again.
struct Made {
    desk: Arc<Desk>,
    clips: Vec<Asked>,
    limit_mb: u32,
    /// One for each clip whose copy is ready.
    copies: Vec<Option<Ready>>,
}

impl Made {
    fn new(desk: Arc<Desk>, clips: Vec<Asked>, limit_mb: u32) -> Self {
        let copies = clips.iter().map(|_| None).collect();
        Self { desk, clips, limit_mb, copies }
    }

    /// Makes the copy of clip `n`, unless it is there. `share`: see [`Desk::export`].
    fn make(&mut self, n: usize, on: &Running, share: impl Fn(f32) -> f32) -> Result<(), Failure> {
        if self.copies[n].as_ref().is_some_and(|ready| ready.folder.is_there(&ready.copy)) {
            return Ok(());
        }
        self.copies[n] = None;
        on.step(&match self.clips.len() {
            1 => "Making the copy".into(),
            many => format!("Making copy {} of {many}", n + 1),
        });
        let (clip, part) = self.desk.clip(&self.clips[n])?;
        let use_av1 = self.desk.outside.config().upload.default_discord_use_av1 && self.desk.outside.has_av1();
        let plan = plan_of(&clip, &part, self.limit_mb, use_av1).map_err(Failure::for_good)?;

        // Everything that decides what the copy looks like and what it is called.
        let name = name_of(&clip);
        let part = ClipEdit { stamp: None, v: 0, ..part };
        let file = (clip.file_size_bytes, clip.duration_ms);
        let made_of = json!([env!("CARGO_PKG_VERSION"), clip.id, name, file, part, self.limit_mb, use_av1]).to_string();
        let clips_dir = self.desk.outside.config().buffer.clips_dir;
        let folder = Copies::within(&resolve_storage_layout(&clips_dir).exports_dir);
        if let Some(copy) = folder.find(&made_of) {
            // So that the window may have it copied later, too.
            self.desk.mark_as_made(&folder.path(&copy));
            self.copies[n] = Some(Ready { copy, folder, was_there: true });
            return Ok(());
        }

        make_folder(folder.folder())?;
        let file = Unfinished::making(folder.folder());
        let mode = ExportMode::DiscordAutoFit {
            limit_mb: self.limit_mb,
            use_av1,
            tonemap: part.tone,
        };
        let done = self.desk.export(&self.desk.request(&clip, &part, file.path(), mode), on, share)?;
        let size = self.desk.facts(file.path()).map(|facts| (facts.width, facts.height));
        let (width, height) = size.unwrap_or((plan.out_width, plan.out_height));
        let soft = plan.below_sharpness_floor.then(|| "At this length it looks soft in motion.".to_string());
        let facts = Facts {
            file_size_bytes: done.file_size_bytes,
            width,
            height,
            fps: plan.out_fps,
            notes: soft.into_iter().chain(colour_note(&done)).collect(),
        };
        let copy = folder.keep(file, &format!("{name}.mp4"), &made_of, facts).map_err(no_place)?;
        self.desk.mark_as_made(&folder.path(&copy));
        self.copies[n] = Some(Ready { copy, folder, was_there: false });
        Ok(())
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.copies.iter().flatten().map(Ready::path).collect()
    }

    /// What has come out: the size of all of them, and the picture of the first.
    fn result(&self) -> JobResult {
        let copies: Vec<&Copy> = self.copies.iter().flatten().map(|ready| &ready.copy).collect();
        let first = copies.first();
        let mut notes: Vec<String> = Vec::new();
        for note in copies.iter().flat_map(|copy| &copy.notes) {
            if !notes.contains(note) {
                notes.push(note.clone());
            }
        }
        JobResult {
            paths: self.paths().iter().map(|path| path.to_string_lossy().into_owned()).collect(),
            file_size_bytes: copies.iter().map(|copy| copy.file_size_bytes).sum(),
            width: first.map_or(0, |copy| copy.width),
            height: first.map_or(0, |copy| copy.height),
            fps: first.map_or(0, |copy| copy.fps),
            notes,
            ..Default::default()
        }
    }

    /// Removes what this job has made. What was there before stays.
    fn throw_away(&mut self) {
        for ready in self.copies.iter_mut().filter_map(Option::take) {
            if !ready.was_there {
                ready.folder.remove(&ready.copy);
            }
        }
    }
}

/// One failure for a job of whose clips none has worked.
pub(crate) fn none_worked(failures: Vec<Failure>, clips: usize) -> Failure {
    let another_try_helps = failures.iter().any(|f| matches!(f, Failure::Failed { can_retry: true, .. }));
    match failures.into_iter().next() {
        Some(Failure::Failed { why, .. }) if clips > 1 => {
            Failure::Failed { why: format!("None of the {clips} worked. {why}"), can_retry: another_try_helps }
        }
        Some(failure) => failure,
        None => Failure::for_good("No clip is chosen."),
    }
}

/// "1 of 3 could not be made: ...", with the reason of the first.
pub(crate) fn some_failed(failures: &[Failure], clips: usize, what: &str) -> Option<String> {
    match failures.first()? {
        Failure::Failed { why, .. } | Failure::Unsure { why } => {
            Some(format!("{} of {clips} {what}: {why}", failures.len()))
        }
        Failure::Cancelled => None,
    }
}

pub(crate) struct CopyForDiscord {
    made: Made,
    /// The number of the clipboard at the last press.
    since: Arc<AtomicU32>,
}

impl CopyForDiscord {
    pub(crate) fn new(desk: Arc<Desk>, clips: Vec<Asked>, limit_mb: u32) -> Self {
        Self { made: Made::new(desk, clips, limit_mb), since: Arc::default() }
    }

    /// Says why they are not there when that did not work.
    fn put_on_clipboard(&self, on: &Running) -> Result<Option<&'static str>, Failure> {
        let paths = self.made.paths();
        if !paths.iter().all(|path| path.is_file()) {
            return Err(Failure::try_again("A finished copy is not in its folder any more. Try again."));
        }
        let files: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
        // Whoever looks at everything new on the clipboard has it open for a moment.
        for _ in 0..10 {
            on.go_on()?;
            match self.made.desk.put_on_clipboard(&files, self.since.load(Ordering::Relaxed)) {
                Ok(true) => return Ok(None),
                Ok(false) => return Ok(Some("You copied something else meanwhile.")),
                Err(e) => tracing::warn!("A copy did not get onto the clipboard: {e:#}"),
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(Some("Another program is using the clipboard."))
    }
}

impl Work for CopyForDiscord {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        let clips = self.made.clips.len();
        let mut failures = Vec::new();
        for n in 0..clips {
            match self.made.make(n, on, |p| (n as f32 + p) / clips as f32) {
                Ok(()) => {}
                Err(Failure::Cancelled) => return Err(Failure::Cancelled),
                Err(failure) => failures.push(failure),
            }
        }
        if failures.len() == clips {
            return Err(none_worked(failures, clips));
        }
        let why_not = self.put_on_clipboard(on)?;
        let result = self.made.result();
        // What there is to do about comes first.
        let notes = why_not.map(String::from).into_iter().chain(some_failed(&failures, clips, "could not be made"));
        Ok(JobResult { copied: why_not.is_none(), notes: notes.chain(result.notes).collect(), ..result })
    }

    fn throw_away(&mut self) {
        self.made.throw_away();
    }

    /// There is only one clipboard.
    fn last_one_counts(&self) -> bool {
        true
    }

    fn on_press(&self) -> Box<dyn Fn() + Send> {
        let (desk, since) = (Arc::clone(&self.made.desk), Arc::clone(&self.since));
        Box::new(move || since.store(desk.clipboard_number(), Ordering::Relaxed))
    }
}

pub(crate) struct Channel {
    pub(crate) id: String,
    /// "#clips"
    pub(crate) name: String,
}

pub(crate) struct PostToChannel {
    made: Made,
    channel: Channel,
    /// Posted as it is, above the first clip.
    caption: String,
    /// The server that the channel is on, as soon as Discord has told.
    server: Option<String>,
    /// How many of the clips are in the channel. They are never sent again.
    posted: usize,
    link: Option<String>,
}

impl PostToChannel {
    pub(crate) fn new(desk: Arc<Desk>, clips: Vec<Asked>, limit_mb: u32, channel: Channel, caption: String) -> Self {
        Self { made: Made::new(desk, clips, limit_mb), channel, caption, server: None, posted: 0, link: None }
    }

    /// The channel's address. It is a secret: it goes from here to Discord and nowhere else.
    fn address(&self) -> Result<String, Failure> {
        match self.made.desk.outside.address_of(&self.channel.id) {
            Ok(Some(address)) => Ok(address),
            Ok(None) => Err(Failure::for_good(DiscordError::AddressGone.to_string())),
            Err(e) => {
                tracing::warn!("The address of a channel could not be read: {e:#}");
                Err(Failure::try_again("Windows did not give out the address of this channel. Try again."))
            }
        }
    }

    /// Asks for the server, which is part of the link to the message. An address that is
    /// dead is told here, before anything is made for it. Without a connection the copy is
    /// made all the same: it may be back by then.
    fn ask_for_server(&mut self, address: &str, on: &Running) -> Result<(), Failure> {
        if self.server.is_some() {
            return Ok(());
        }
        match self.made.desk.outside.server_of(address, on.cancel()) {
            Ok(server) => self.server = server,
            Err(e @ (DiscordError::AddressGone | DiscordError::Cancelled)) => return Err(self.refused(&e)),
            Err(e) => tracing::warn!("Discord did not say where a channel is: {e:?}"),
        }
        Ok(())
    }

    fn refused(&self, e: &DiscordError) -> Failure {
        use DiscordError::*;
        match e {
            Cancelled => Failure::Cancelled,
            MaybePosted(_) => {
                Failure::Unsure { why: format!("{e} Look in {} before you post it again.", self.channel.name) }
            }
            NoConnection(_) | BrokenOff(_) | TooMany { .. } | FileUnreadable(_) => Failure::try_again(e.to_string()),
            AddressGone | TooLarge { .. } | ForumChannel | Refused { .. } => Failure::for_good(e.to_string()),
        }
    }

    fn send(&mut self, n: usize, address: &str, on: &Running) -> Result<(), Failure> {
        let desk = Arc::clone(&self.made.desk);
        let file = self.made.copies[n].as_ref().map(Ready::path).unwrap_or_default();
        let caption = if n == 0 { self.caption.as_str() } else { "" };
        on.step("Sending");
        let posted = desk.outside.post(address, &file, caption, on.cancel(), &mut |sending| match sending {
            Sending::Bytes { sent, of } => {
                let mb = |bytes: u64| bytes.div_ceil(1024 * 1024);
                let share = sent as f32 / of.max(1) as f32;
                on.counting(format!("Sending {} of {} MB", mb(sent), mb(of)), share);
            }
            Sending::Pause { secs } => on.step(&format!("Discord wants a pause of {} s", secs.max(1))),
        });
        let posted = posted.map_err(|e| {
            tracing::warn!("A post did not work: {e:?}");
            self.refused(&e)
        })?;
        // From here on it is in the channel, whatever else goes wrong.
        self.posted = n + 1;
        if self.server.is_none() {
            // The connection is there again.
            self.server = desk.outside.server_of(address, on.cancel()).unwrap_or_default();
        }
        self.link = posted.link(self.server.as_deref());
        if let Some(link) = &self.link {
            let _ = desk.catalogue(|db| db.add_upload_record(&self.made.clips[n].id, "discord", link));
        }
        Ok(())
    }
}

impl Work for PostToChannel {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
        on.step("Asking Discord");
        let address = self.address()?;
        self.ask_for_server(&address, on)?;
        for n in self.posted..self.made.clips.len() {
            on.go_on()?;
            self.made.make(n, on, |p| p)?;
            self.send(n, &address, on)?;
        }
        let clip = match self.made.clips.as_slice() {
            [one] => self.made.desk.catalogue(|db| db.get_clip(&one.id)).unwrap_or_default(),
            _ => None,
        };
        Ok(JobResult { link: self.link.clone(), clip, ..self.made.result() })
    }

    fn throw_away(&mut self) {
        self.made.throw_away();
    }
}
