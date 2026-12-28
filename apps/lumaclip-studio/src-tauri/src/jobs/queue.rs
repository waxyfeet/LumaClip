//! The queue: one job at a time, in the order they were asked for. What the jobs do is
//! somebody else's business ([`Work`]); here they wait, run, end, and are told about.

use super::{JobInfo, JobResult, JobState};
use lumaclip_core::{ClipHold, ClipsInUse};
use parking_lot::{Condvar, Mutex, MutexGuard};
use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// How many jobs that are over stay in the list.
const KEPT: usize = 20;
/// Progress is told this often at most.
const TELL_EVERY: Duration = Duration::from_millis(200);
/// How long quitting waits for the running job to clear away its half-written file. It
/// takes a tenth of that: FFmpeg only has to be ended.
const WAIT_FOR_THE_LAST: Duration = Duration::from_secs(2);

/// How a job ends that is not done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Stopped by the user.
    Cancelled,
    /// `why` is for the user. `can_retry`: a second try could end differently.
    Failed { why: String, can_retry: bool },
    /// It may have worked all the same, and that cannot be found out from here. It is not done
    /// a second time: `why` tells the user where to look.
    Unsure { why: String },
}

impl Failure {
    pub(crate) fn try_again(why: impl Into<String>) -> Self {
        Self::Failed { why: why.into(), can_retry: true }
    }

    pub(crate) fn for_good(why: impl Into<String>) -> Self {
        Self::Failed { why: why.into(), can_retry: false }
    }
}

/// What a job does. It is kept for as long as the job can be tried again, and remembers
/// which steps are behind it.
pub(crate) trait Work: Send {
    fn run(&mut self, on: &Running) -> Result<JobResult, Failure>;

    /// The job is not going to be done any more: what it has finished goes, too.
    fn throw_away(&mut self) {}

    /// Of these the last one that is asked for decides, because each takes the place of the
    /// one before it: copies for the clipboard.
    fn last_one_counts(&self) -> bool {
        false
    }

    /// What to do with every press: when the job is asked for, once more while it is under way,
    /// and to try it again. The job can be running at that time.
    fn on_press(&self) -> Box<dyn Fn() + Send> {
        Box::new(|| ())
    }
}

/// What somebody asks for.
pub(crate) struct NewJob {
    pub(crate) kind: String,
    pub(crate) clip_ids: Vec<String>,
    pub(crate) webhook_id: Option<String>,
    pub(crate) title: String,
    /// The request as text. The same one while the first is not over is no second job: a
    /// double click must not post twice.
    pub(crate) request: String,
    pub(crate) work: Box<dyn Work>,
}

struct Job {
    info: JobInfo,
    request: String,
    /// See [`Work::last_one_counts`].
    last_one_counts: bool,
    on_press: Box<dyn Fn() + Send>,
    cancel: Arc<AtomicBool>,
    /// `None` while it runs, and when there is nothing to try again.
    work: Option<Box<dyn Work>>,
    /// Nobody deletes the clips of a job that is not over.
    holds: Vec<ClipHold>,
}

impl Job {
    fn is_over(&self) -> bool {
        !matches!(self.info.state, JobState::Waiting | JobState::Running)
    }
}

#[derive(Default)]
struct List {
    /// Those that are over stand in the order in which they ended.
    jobs: Vec<Job>,
    waiting: VecDeque<String>,
    /// There is a thread that sees to `waiting`.
    is_working: bool,
    is_closed: bool,
    last_created_ms: u64,
}

impl List {
    fn job(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|job| job.info.id == id)
    }

    /// Of those of which only the last one counts, the one that comes last as things are.
    fn last_that_counts(&self) -> Option<&Job> {
        let waiting = self.waiting.iter().rev().filter_map(|id| self.jobs.iter().find(|job| job.info.id == *id));
        let running = self.jobs.iter().filter(|job| job.info.state == JobState::Running);
        // One that is being stopped does not come any more.
        waiting.chain(running).find(|job| job.last_one_counts && !job.cancel.load(Ordering::Relaxed))
    }

    /// In the order in which the jobs were asked for.
    fn infos(&self, wanted: impl Fn(&Job) -> bool) -> Vec<JobInfo> {
        let mut infos: Vec<JobInfo> = self.jobs.iter().filter(|j| wanted(j)).map(|j| j.info.clone()).collect();
        infos.sort_by_key(|info| info.created_ms);
        infos
    }
}

pub(crate) struct Queue {
    list: Mutex<List>,
    /// The thread has nothing left to do.
    idle: Condvar,
    clips_in_use: ClipsInUse,
    /// Hears about every change, in the order in which they come about: the list is locked
    /// meanwhile, so it must not ask the queue anything.
    tell: Box<dyn Fn(&JobInfo) + Send + Sync>,
}

impl Queue {
    pub(crate) fn new(clips_in_use: ClipsInUse, tell: impl Fn(&JobInfo) + Send + Sync + 'static) -> Arc<Self> {
        // Whoever hears of a job does not bring the queue down.
        let tell = move |info: &JobInfo| {
            let _ = catch_unwind(AssertUnwindSafe(|| tell(info)));
        };
        Arc::new(Self { list: Mutex::default(), idle: Condvar::new(), clips_in_use, tell: Box::new(tell) })
    }

    pub(crate) fn add(self: &Arc<Self>, new: NewJob) -> Result<JobInfo, String> {
        let mut list = self.list.lock();
        let last_one_counts = new.work.last_one_counts();
        let same = match last_one_counts {
            // When another one was asked for since, this one has to come after it.
            true => list.last_that_counts().filter(|job| job.request == new.request),
            false => list.jobs.iter().find(|j| !j.is_over() && j.request == new.request),
        };
        if let Some(same) = same {
            (same.on_press)();
            return Ok(same.info.clone());
        }
        let on_press = new.work.on_press();
        on_press();
        // Something else is wanted of these clips now.
        let is_given_up = |job: &&Job| {
            let of_the_same = in_order(&job.info.clip_ids) == in_order(&new.clip_ids);
            last_one_counts && job.last_one_counts && !job.is_over() && of_the_same && job.request != new.request
        };
        let given_up: Vec<String> = list.jobs.iter().filter(is_given_up).map(|job| job.info.id.clone()).collect();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        // The window sorts by this.
        list.last_created_ms = now.max(list.last_created_ms + 1);
        let info = JobInfo {
            id: Uuid::new_v4().to_string(),
            kind: new.kind,
            clip_ids: new.clip_ids,
            webhook_id: new.webhook_id,
            title: new.title,
            state: JobState::Waiting,
            stage: String::new(),
            progress: None,
            result: None,
            error: None,
            can_retry: false,
            unsure: false,
            created_ms: list.last_created_ms,
        };
        let id = info.id.clone();
        list.jobs.push(Job {
            info,
            request: new.request,
            last_one_counts,
            on_press,
            cancel: Arc::default(),
            work: Some(new.work),
            holds: Vec::new(),
        });
        let started = self.line_up(&mut list, &id);
        if started.is_err() {
            list.jobs.retain(|j| j.info.id != id);
            return started;
        }
        let gone = given_up.iter().flat_map(|id| self.stop(&mut list, id)).collect();
        drop(list);
        throw_all_away(gone);
        started
    }

    /// The same job again, from the step that failed.
    pub(crate) fn retry(self: &Arc<Self>, id: &str) -> Result<JobInfo, String> {
        let mut list = self.list.lock();
        let job = list.job(id).ok_or("This is not in the list any more.")?;
        if !job.info.can_retry || job.work.is_none() {
            return Err("This cannot be tried again.".into());
        }
        (job.on_press)();
        self.line_up(&mut list, id)
    }

    fn line_up(self: &Arc<Self>, list: &mut MutexGuard<List>, id: &str) -> Result<JobInfo, String> {
        if list.is_closed {
            return Err("LumaClip is closing.".into());
        }
        if !list.is_working {
            let queue = Arc::clone(self);
            std::thread::Builder::new()
                .name("lumaclip-jobs".into())
                .spawn(move || queue.work_off())
                .map_err(|e| format!("Windows did not let LumaClip begin: {e}"))?;
            list.is_working = true;
        }
        list.waiting.push_back(id.to_string());
        let job = list.job(id).ok_or("This is not in the list any more.")?;
        job.cancel = Arc::default();
        job.holds = job.info.clip_ids.iter().map(|clip| self.clips_in_use.hold(clip)).collect();
        job.info.state = JobState::Waiting;
        job.info.stage = "Waiting".into();
        (job.info.progress, job.info.error, job.info.can_retry) = (None, None, false);
        (self.tell)(&job.info);
        Ok(job.info.clone())
    }

    /// The thread: one job after the other, until none is waiting.
    fn work_off(self: Arc<Self>) {
        loop {
            let (id, cancel, mut work) = {
                let mut list = self.list.lock();
                let Some(id) = list.waiting.pop_front() else {
                    list.is_working = false;
                    self.idle.notify_all();
                    return;
                };
                let Some(job) = list.job(&id) else { continue };
                let Some(work) = job.work.take() else { continue };
                job.info.state = JobState::Running;
                job.info.stage = "Starting".into();
                (self.tell)(&job.info);
                (id, Arc::clone(&job.cancel), work)
            };
            let on = Running { queue: &self, id: &id, cancel: &cancel, told: Cell::new(Instant::now()) };
            // What went wrong inside is in the log: the program's panic hook writes it.
            let ended = catch_unwind(AssertUnwindSafe(|| work.run(&on))).unwrap_or_else(|_| {
                Err(Failure::try_again("Something went wrong inside LumaClip. Try again."))
            });
            if matches!(ended, Err(Failure::Cancelled)) {
                throw_away(work.as_mut());
            }
            self.end(&id, ended, work);
        }
    }

    fn end(&self, id: &str, ended: Result<JobResult, Failure>, work: Box<dyn Work>) {
        let mut list = self.list.lock();
        let Some(at) = list.jobs.iter().position(|j| j.info.id == id) else {
            return;
        };
        let mut job = list.jobs.remove(at);
        job.holds.clear();
        job.info.stage.clear();
        job.info.progress = None;
        match ended {
            Ok(result) => {
                job.info.state = JobState::Done;
                job.info.result = Some(result);
            }
            Err(Failure::Cancelled) => job.info.state = JobState::Cancelled,
            Err(Failure::Failed { why, can_retry }) => {
                job.info.state = JobState::Failed;
                (job.info.error, job.info.can_retry) = (Some(why), can_retry);
                job.work = Some(work);
            }
            // What was made for it stays, as after a job that is done.
            Err(Failure::Unsure { why }) => {
                job.info.state = JobState::Failed;
                (job.info.error, job.info.unsure) = (Some(why), true);
            }
        }
        (self.tell)(&job.info);
        list.jobs.push(job);
        let gone = Self::the_oldest(&mut list);
        drop(list);
        throw_all_away(gone);
    }

    /// Takes out what has been over for longest, so that [`KEPT`] stay. Gives what is to be
    /// thrown away for it.
    fn the_oldest(list: &mut List) -> Vec<Box<dyn Work>> {
        let mut too_many = list.jobs.iter().filter(|j| j.is_over()).count().saturating_sub(KEPT);
        let (gone, stay) = std::mem::take(&mut list.jobs).into_iter().partition(|job| {
            let goes = job.is_over() && too_many > 0;
            too_many -= usize::from(goes);
            goes
        });
        list.jobs = stay;
        gone.into_iter().filter_map(|job: Job| job.work).collect()
    }

    pub(crate) fn cancel(&self, id: &str) -> Result<(), String> {
        let mut list = self.list.lock();
        if list.job(id).is_none() {
            return Err("This is not in the list any more.".into());
        }
        let gone = self.stop(&mut list, id);
        drop(list);
        throw_all_away(gone);
        Ok(())
    }

    /// Takes a waiting job off, stops a running one: that takes a moment, and it says so
    /// itself when it is over. Gives what is to be thrown away for it.
    fn stop(&self, list: &mut List, id: &str) -> Vec<Box<dyn Work>> {
        let was_waiting = list.waiting.iter().any(|w| w == id);
        list.waiting.retain(|w| w != id);
        let Some(at) = list.jobs.iter().position(|j| j.info.id == id) else {
            return Vec::new();
        };
        if !was_waiting {
            let job = &mut list.jobs[at];
            if job.info.state == JobState::Running && !job.cancel.swap(true, Ordering::Relaxed) {
                (job.info.stage, job.info.progress) = ("Stopping".into(), None);
                (self.tell)(&job.info);
            }
            return Vec::new();
        }
        let mut job = list.jobs.remove(at);
        job.holds.clear();
        job.info.stage.clear();
        job.info.state = JobState::Cancelled;
        (self.tell)(&job.info);
        let work = job.work.take();
        list.jobs.push(job);
        work.into_iter().chain(Self::the_oldest(list)).collect()
    }

    /// Takes a job that is over off the list, with what a failed one has left.
    pub(crate) fn dismiss(&self, id: &str) -> Result<(), String> {
        let mut list = self.list.lock();
        let Some(at) = list.jobs.iter().position(|j| j.info.id == id) else {
            return Ok(());
        };
        if !list.jobs[at].is_over() {
            return Err("This is still under way.".into());
        }
        let job = list.jobs.remove(at);
        drop(list);
        throw_all_away(job.work.into_iter().collect());
        Ok(())
    }

    pub(crate) fn all(&self) -> Vec<JobInfo> {
        self.list.lock().infos(|_| true)
    }

    /// Waiting and running ones.
    pub(crate) fn unfinished(&self) -> Vec<JobInfo> {
        self.list.lock().infos(|job| !job.is_over())
    }

    /// Ends everything, for quitting. What is running gets a moment to clear away its
    /// half-written file; whatever is left after that goes when LumaClip starts again.
    pub(crate) fn close(&self) {
        let mut list = self.list.lock();
        list.is_closed = true;
        list.waiting.clear();
        for job in &mut list.jobs {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.idle.wait_while_for(&mut list, |list| list.is_working, WAIT_FOR_THE_LAST);
    }

    fn change(&self, id: &str, at_once: bool, told: &Cell<Instant>, change: impl FnOnce(&mut JobInfo)) {
        let mut list = self.list.lock();
        let Some(job) = list.job(id) else {
            return;
        };
        // From then on it only says that it is stopping.
        if job.cancel.load(Ordering::Relaxed) {
            return;
        }
        change(&mut job.info);
        if at_once || told.get().elapsed() >= TELL_EVERY {
            told.set(Instant::now());
            (self.tell)(&job.info);
        }
    }
}

/// Not with the list locked: this deletes files.
fn throw_away(work: &mut dyn Work) {
    let _ = catch_unwind(AssertUnwindSafe(|| work.throw_away()));
}

fn throw_all_away(gone: Vec<Box<dyn Work>>) {
    for mut work in gone {
        throw_away(work.as_mut());
    }
}

/// The same clips chosen in another order are the same clips.
fn in_order(clip_ids: &[String]) -> Vec<&String> {
    let mut ids: Vec<&String> = clip_ids.iter().collect();
    ids.sort();
    ids
}

/// What the work of a job hears and says while it runs.
pub(crate) struct Running<'a> {
    queue: &'a Queue,
    id: &'a str,
    cancel: &'a AtomicBool,
    told: Cell<Instant>,
}

impl Running<'_> {
    pub(crate) fn cancel(&self) -> &AtomicBool {
        self.cancel
    }

    /// `Err` when the user has stopped the job: for `?` between two steps.
    pub(crate) fn go_on(&self) -> Result<(), Failure> {
        match self.cancel.load(Ordering::Relaxed) {
            true => Err(Failure::Cancelled),
            false => Ok(()),
        }
    }

    /// The next step: "Making the copy".
    pub(crate) fn step(&self, stage: &str) {
        self.queue.change(self.id, true, &self.told, |info| (info.stage, info.progress) = (stage.into(), None));
    }

    /// How far the step is, from 0 to 1.
    pub(crate) fn progress(&self, share: f32) {
        self.queue.change(self.id, false, &self.told, |info| info.progress = Some(share.clamp(0.0, 1.0)));
    }

    /// The same in words, for what can be counted: "Sending 4 of 18 MB".
    pub(crate) fn counting(&self, stage: String, share: f32) {
        self.queue.change(self.id, false, &self.told, |info| {
            (info.stage, info.progress) = (stage, Some(share.clamp(0.0, 1.0)));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{channel, Receiver, Sender};

    /// Stands in for the work: does what the test tells it, and says what is done with it.
    type Doing = Box<dyn FnMut(&Running, u32) -> Result<JobResult, Failure> + Send>;

    struct Task {
        doing: Doing,
        /// Which try it is, from 1.
        tries: u32,
        thrown_away: Arc<AtomicBool>,
        is_copy: bool,
    }

    impl Work for Task {
        fn run(&mut self, on: &Running) -> Result<JobResult, Failure> {
            self.tries += 1;
            (self.doing)(on, self.tries)
        }

        fn throw_away(&mut self) {
            self.thrown_away.store(true, Ordering::Relaxed);
        }

        fn last_one_counts(&self) -> bool {
            self.is_copy
        }
    }

    struct Bench {
        queue: Arc<Queue>,
        in_use: ClipsInUse,
        told: Receiver<JobInfo>,
    }

    impl Bench {
        fn new() -> Self {
            let (tx, told) = channel();
            let tx = Mutex::new(tx);
            let in_use = ClipsInUse::default();
            let queue = Queue::new(in_use.clone(), move |info| {
                let _ = tx.lock().send(info.clone());
            });
            Self { queue, in_use, told }
        }

        /// A copy of these clips: "all", or another part of them.
        fn copy(&self, clips: &[&str], part: &str, doing: impl FnMut(&Running, u32) -> Result<JobResult, Failure> + Send + 'static) -> String {
            let work = Task { doing: Box::new(doing), tries: 0, thrown_away: Arc::default(), is_copy: true };
            let job = NewJob {
                kind: "copy_for_discord".into(),
                clip_ids: clips.iter().map(|clip| clip.to_string()).collect(),
                webhook_id: None,
                title: String::new(),
                request: format!("{part} of {clips:?}"),
                work: Box::new(work),
            };
            self.queue.add(job).unwrap().id
        }

        fn add(&self, name: &str, doing: impl FnMut(&Running, u32) -> Result<JobResult, Failure> + Send + 'static) -> (String, Arc<AtomicBool>) {
            let thrown_away = Arc::new(AtomicBool::new(false));
            let work = Task { doing: Box::new(doing), tries: 0, thrown_away: Arc::clone(&thrown_away), is_copy: false };
            let job = NewJob {
                kind: "save_file".into(),
                clip_ids: vec![format!("clip-{name}")],
                webhook_id: None,
                title: name.into(),
                request: name.into(),
                work: Box::new(work),
            };
            (self.queue.add(job).unwrap().id, thrown_away)
        }

        /// What was told, up to the first about `id` in `state`.
        fn until(&self, id: &str, state: JobState) -> Vec<JobInfo> {
            let mut told = Vec::new();
            loop {
                let info = self.told.recv_timeout(Duration::from_secs(10)).expect("nothing more was told");
                let is_it = info.id == id && info.state == state;
                told.push(info);
                if is_it {
                    return told;
                }
            }
        }
    }

    fn fine() -> Result<JobResult, Failure> {
        Ok(JobResult::default())
    }

    /// Work that goes on until the test opens the gate, or the job is stopped.
    fn gate() -> (Sender<()>, impl FnMut(&Running, u32) -> Result<JobResult, Failure> + Send) {
        let (open, opened) = channel();
        let wait = move |on: &Running, _| loop {
            on.go_on()?;
            if opened.recv_timeout(Duration::from_millis(5)).is_ok() {
                return fine();
            }
        };
        (open, wait)
    }

    #[test]
    fn one_job_runs_at_a_time_and_the_others_wait_in_order() {
        let bench = Bench::new();
        let (open, wait) = gate();
        let (first, _) = bench.add("first", wait);
        let (second, _) = bench.add("second", |_, _| fine());
        let (third, _) = bench.add("third", |_, _| fine());
        bench.until(&first, JobState::Running);
        let states: Vec<JobState> = bench.queue.all().iter().map(|j| j.state).collect();
        assert_eq!(states, [JobState::Running, JobState::Waiting, JobState::Waiting]);
        assert_eq!(bench.queue.unfinished().len(), 3);
        open.send(()).unwrap();
        let ended: Vec<String> = bench
            .until(&third, JobState::Done)
            .into_iter()
            .filter(|j| j.state == JobState::Done)
            .map(|j| j.id)
            .collect();
        assert_eq!(ended, [first, second, third]);
        assert!(bench.queue.unfinished().is_empty());
        // The list stays in the order they were asked for, each with a time of its own.
        let created: Vec<u64> = bench.queue.all().iter().map(|j| j.created_ms).collect();
        assert!(created.windows(2).all(|two| two[0] < two[1]), "{created:?}");
    }

    #[test]
    fn a_running_job_stops_and_a_waiting_one_never_starts() {
        let bench = Bench::new();
        let (_open, wait) = gate();
        let (running, thrown_away) = bench.add("running", wait);
        let (waiting, _) = bench.add("waiting", |_, _| panic!("it was taken off"));
        bench.until(&running, JobState::Running);
        bench.queue.cancel(&waiting).unwrap();
        bench.until(&waiting, JobState::Cancelled);
        let at = Instant::now();
        bench.queue.cancel(&running).unwrap();
        let told = bench.until(&running, JobState::Cancelled);
        assert!(at.elapsed() < Duration::from_secs(1));
        assert_eq!(told[0].stage, "Stopping");
        assert!(thrown_away.load(Ordering::Relaxed));
        assert!(told.last().unwrap().error.is_none());
        // Neither can be stopped twice, and that is no error.
        assert!(bench.queue.cancel(&running).is_ok());
        assert!(bench.queue.cancel("unknown").is_err());
        assert!(!bench.in_use.contains("clip-running") && !bench.in_use.contains("clip-waiting"));
    }

    #[test]
    fn a_failed_job_is_tried_again_under_its_id_and_knows_what_is_done() {
        let bench = Bench::new();
        let (id, thrown_away) = bench.add("post", |_, tries| match tries {
            1 => Err(Failure::try_again("No connection.")),
            _ => fine(),
        });
        let failed = bench.until(&id, JobState::Failed).pop().unwrap();
        assert_eq!((failed.error.as_deref(), failed.can_retry), (Some("No connection."), true));
        assert!(!bench.in_use.contains("clip-post"), "a failed job keeps nobody from deleting the clip");
        // Nothing starts by itself.
        assert!(bench.told.recv_timeout(Duration::from_millis(100)).is_err());

        let again = bench.queue.retry(&id).unwrap();
        assert_eq!((again.id.as_str(), again.state, again.error), (id.as_str(), JobState::Waiting, None));
        bench.until(&id, JobState::Done);
        assert!(!thrown_away.load(Ordering::Relaxed));
        assert!(bench.queue.retry(&id).is_err(), "it is done");

        let (id, _) = bench.add("too long", |_, _| Err(Failure::for_good("Too long.")));
        bench.until(&id, JobState::Failed);
        assert!(bench.queue.retry(&id).is_err());
    }

    #[test]
    fn what_may_have_worked_is_not_done_again_and_what_it_made_stays() {
        let bench = Bench::new();
        let (id, thrown_away) = bench.add("post", |_, _| Err(Failure::Unsure { why: "Look there.".into() }));
        let ended = bench.until(&id, JobState::Failed).pop().unwrap();
        assert_eq!((ended.error.as_deref(), ended.unsure, ended.can_retry), (Some("Look there."), true, false));
        assert!(bench.queue.retry(&id).is_err());
        bench.queue.dismiss(&id).unwrap();
        assert!(!thrown_away.load(Ordering::Relaxed));
    }

    #[test]
    fn the_queue_goes_on_after_a_crash_inside_a_job() {
        let bench = Bench::new();
        let (crashed, _) = bench.add("crashes", |_, tries| match tries {
            1 => panic!("the test wants this"),
            _ => fine(),
        });
        let (next, _) = bench.add("next", |_, _| fine());
        let told = bench.until(&next, JobState::Done);
        let failed = told.iter().find(|j| j.state == JobState::Failed).unwrap();
        assert_eq!(failed.id, crashed);
        assert!(failed.error.as_deref().unwrap().starts_with("Something went wrong inside LumaClip"));
        bench.queue.retry(&crashed).unwrap();
        bench.until(&crashed, JobState::Done);
    }

    #[test]
    fn the_same_request_twice_is_one_job_until_it_is_over() {
        let bench = Bench::new();
        let (open, wait) = gate();
        let (first, _) = bench.add("post it", wait);
        let (second, _) = bench.add("post it", |_, _| panic!("a double click"));
        assert_eq!(first, second);
        open.send(()).unwrap();
        bench.until(&first, JobState::Done);
        let (third, _) = bench.add("post it", |_, _| fine());
        assert_ne!(first, third);
    }

    /// Which jobs ended like this, in the order in which they did.
    fn ended(told: Vec<JobInfo>, state: JobState) -> Vec<String> {
        told.into_iter().filter(|job| job.state == state).map(|job| job.id).collect()
    }

    #[test]
    fn of_several_copies_the_one_that_was_asked_for_last_comes_last() {
        let bench = Bench::new();
        let (open, wait) = gate();
        let made_already = |_: &Running, _| panic!("this one is being made");
        let first = bench.copy(&["a"], "all", wait);
        assert_eq!(bench.copy(&["a"], "all", made_already), first);
        let second = bench.copy(&["b"], "all", |_, _| fine());
        // As things are, b would lie on the clipboard in the end.
        let third = bench.copy(&["a"], "all", |_, _| fine());
        assert_ne!(third, first);
        assert_eq!(bench.copy(&["a"], "all", made_already), third);
        open.send(()).unwrap();
        assert_eq!(ended(bench.until(&third, JobState::Done), JobState::Done), [first, second, third]);
    }

    #[test]
    fn something_else_of_the_same_clips_takes_the_place_of_the_copy_under_way() {
        let bench = Bench::new();
        let (_open, wait) = gate();
        let all = bench.copy(&["a", "b"], "all", wait);
        let (_open_too, wait) = gate();
        let end = bench.copy(&["a", "b"], "the end", wait);
        let (post, _) = bench.add("a", |_, _| fine());
        let one = bench.copy(&["a"], "the end", |_, _| fine());
        // In another order they are still these two.
        let start = bench.copy(&["b", "a"], "the start", |_, _| fine());
        let told = bench.until(&start, JobState::Done);
        assert_eq!(ended(told.clone(), JobState::Done), [post, one, start]);
        let mut stopped = ended(told, JobState::Cancelled);
        stopped.sort();
        assert_eq!(stopped, sorted([all, end]));
    }

    #[test]
    fn a_copy_that_is_being_stopped_does_not_take_a_new_press_with_it() {
        let bench = Bench::new();
        let (stop_seen, may_end) = channel::<()>();
        let slow_to_stop = move |on: &Running, _| {
            let _ = may_end.recv_timeout(Duration::from_secs(10));
            on.go_on().and_then(|()| fine())
        };
        let first = bench.copy(&["a"], "all", slow_to_stop);
        bench.until(&first, JobState::Running);
        bench.queue.cancel(&first).unwrap();
        let again = bench.copy(&["a"], "all", |_, _| fine());
        assert_ne!(again, first);
        stop_seen.send(()).unwrap();
        assert_eq!(ended(bench.until(&again, JobState::Done), JobState::Cancelled), [first]);
    }

    fn sorted(mut ids: [String; 2]) -> [String; 2] {
        ids.sort();
        ids
    }

    #[test]
    fn clips_are_held_from_the_asking_to_the_end() {
        let bench = Bench::new();
        let (open, wait) = gate();
        let (first, _) = bench.add("first", wait);
        let (second, _) = bench.add("second", |_, _| fine());
        assert!(bench.in_use.contains("clip-first") && bench.in_use.contains("clip-second"));
        open.send(()).unwrap();
        bench.until(&first, JobState::Done);
        bench.until(&second, JobState::Done);
        assert!(!bench.in_use.contains("clip-first") && !bench.in_use.contains("clip-second"));
    }

    #[test]
    fn progress_is_told_at_most_five_times_a_second_and_a_new_step_at_once() {
        let bench = Bench::new();
        let begun = Instant::now();
        let (id, _) = bench.add("copy", |on, _| {
            on.step("Making the copy");
            for i in 0..50 {
                on.progress(i as f32 / 50.0);
                std::thread::sleep(Duration::from_millis(10));
            }
            on.counting("Sending 4 of 18 MB".into(), 0.2);
            on.step("Copying");
            fine()
        });
        let told = bench.until(&id, JobState::Done);
        // Half a second, or much more while the computer is busy with something else.
        let most = begun.elapsed().as_millis() as usize / 200;
        let stages: Vec<&str> = told.iter().map(|j| j.stage.as_str()).collect();
        assert_eq!(&stages[..3], ["Waiting", "Starting", "Making the copy"]);
        assert_eq!(&stages[stages.len() - 2..], ["Copying", ""]);
        let progress = told.iter().filter(|j| j.progress.is_some()).count();
        assert!((1..=most).contains(&progress), "{progress} times instead of {most} at most");
    }

    #[test]
    fn twenty_that_are_over_stay_and_an_older_failure_goes_with_what_it_left() {
        let bench = Bench::new();
        let (oldest, thrown_away) = bench.add("oldest", |_, _| Err(Failure::try_again("No.")));
        let mut last = String::new();
        for n in 0..KEPT {
            assert!(!thrown_away.load(Ordering::Relaxed));
            assert_eq!(bench.queue.all().iter().filter(|j| j.id == oldest).count(), 1);
            last = bench.add(&n.to_string(), |_, _| fine()).0;
            bench.until(&last, JobState::Done);
        }
        // The thread takes it out a moment after it has told of the last one.
        let until = Instant::now() + Duration::from_secs(5);
        while !thrown_away.load(Ordering::Relaxed) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let left = bench.queue.all();
        assert_eq!(left.len(), KEPT);
        assert!(left.iter().all(|j| j.id != oldest) && left.last().unwrap().id == last);
        assert!(thrown_away.load(Ordering::Relaxed));
        assert!(bench.queue.retry(&oldest).is_err());
    }

    #[test]
    fn dismissing_takes_away_what_a_failed_job_left_but_no_job_under_way() {
        let bench = Bench::new();
        let (failed, thrown_away) = bench.add("failed", |_, _| Err(Failure::try_again("No.")));
        let (open, wait) = gate();
        let (running, _) = bench.add("running", wait);
        bench.until(&running, JobState::Running);
        bench.queue.dismiss(&failed).unwrap();
        assert!(thrown_away.load(Ordering::Relaxed));
        assert!(bench.queue.dismiss(&running).is_err());
        assert!(bench.queue.dismiss(&failed).is_ok(), "gone is gone");
        open.send(()).unwrap();
        bench.until(&running, JobState::Done);
        bench.queue.dismiss(&running).unwrap();
        assert!(bench.queue.all().is_empty());
    }

    #[test]
    fn closing_ends_what_runs_and_starts_nothing_more() {
        let bench = Bench::new();
        let (_open, wait) = gate();
        let (running, thrown_away) = bench.add("running", wait);
        bench.add("waiting", |_, _| panic!("not any more"));
        bench.until(&running, JobState::Running);
        let at = Instant::now();
        bench.queue.close();
        assert!(at.elapsed() < Duration::from_secs(1));
        assert!(thrown_away.load(Ordering::Relaxed), "its half file is gone by now");
        let late = NewJob {
            kind: "save_file".into(),
            clip_ids: Vec::new(),
            webhook_id: None,
            title: String::new(),
            request: "late".into(),
            work: Box::new(Task { doing: Box::new(|_, _| fine()), tries: 0, thrown_away, is_copy: false }),
        };
        assert_eq!(bench.queue.add(late).unwrap_err(), "LumaClip is closing.");
        // Nothing to wait for the second time.
        bench.queue.close();
    }
}
