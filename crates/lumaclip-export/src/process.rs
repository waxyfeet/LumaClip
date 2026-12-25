//! Starting FFmpeg so that it gives way to a running game and never outlives LumaClip.

use std::io::{self, Read};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Duration;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

/// How many processor threads one FFmpeg may use for a step that runs on the processor:
/// half of them, and never so many that a game notices, or so few that a copy takes ages.
pub(crate) fn threads() -> usize {
    let all = std::thread::available_parallelism().map_or(4, |n| n.get());
    (all / 2).clamp(2, 6)
}

/// Starts `command` without a window and below a game's priority.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    let child = command
        .creation_flags((CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS).0)
        .stdin(Stdio::null())
        .spawn()?;
    static JOB: OnceLock<Option<Job>> = OnceLock::new();
    let joined = match JOB.get_or_init(|| Job::new().ok()) {
        Some(job) => job.add(&child).is_ok(),
        None => false,
    };
    if !joined {
        // It still runs and is still cancelled as usual; only a LumaClip that is killed
        // would leave it running until it is done.
        tracing::warn!("FFmpeg could not be tied to LumaClip's own lifetime");
    }
    Ok(child)
}

/// Runs `command` to its end and collects what it prints.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?.wait_with_output()
}

/// The same for what can take long. `stop` ends the program, and then there is an error.
pub(crate) fn output_unless(stop: &AtomicBool, command: &mut Command) -> io::Result<Output> {
    if stop.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut child = spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    std::thread::scope(|s| {
        // Both are emptied all the time: a program whose words nobody takes stands still.
        let stdout = s.spawn(|| everything(out));
        let stderr = s.spawn(|| everything(err));
        let status = loop {
            if stop.load(Ordering::Relaxed) {
                let _ = child.kill();
                child.wait()?;
                return Err(io::ErrorKind::Interrupted.into());
            }
            match child.try_wait()? {
                Some(status) => break status,
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let [stdout, stderr] = [stdout, stderr].map(|words| words.join().unwrap_or_default());
        Ok(Output { status, stdout, stderr })
    })
}

fn everything(from: Option<impl Read>) -> Vec<u8> {
    let mut all = Vec::new();
    if let Some(mut from) = from {
        let _ = from.read_to_end(&mut all);
    }
    all
}

/// Programs in a job end when the last handle to it is closed. LumaClip holds the only one
/// and never closes it, so Windows does, whichever way LumaClip ends.
struct Job(HANDLE);

// A handle may be used from any thread.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    fn new() -> windows::core::Result<Self> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            let job = Self(CreateJobObjectW(None, None)?);
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )?;
            Ok(job)
        }
    }

    fn add(&self, child: &Child) -> windows::core::Result<()> {
        unsafe { AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Something harmless that runs for ten seconds.
    fn ten_seconds() -> Command {
        let mut ping = Command::new("ping");
        ping.args(["-n", "11", "127.0.0.1"]).stdout(Stdio::null());
        ping
    }

    #[test]
    fn a_program_in_a_job_ends_when_the_job_goes_away() {
        let job = Job::new().unwrap();
        let mut child = ten_seconds().spawn().unwrap();
        job.add(&child).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert!(child.try_wait().unwrap().is_none(), "should still be running");
        // What Windows does with LumaClip's handles when LumaClip ends.
        unsafe { windows::Win32::Foundation::CloseHandle(job.0).unwrap() };
        let since = Instant::now();
        child.wait().unwrap();
        assert!(since.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_started_program_runs_below_normal_priority_and_can_be_stopped() {
        use windows::Win32::System::Threading::GetPriorityClass;
        let mut child = spawn(&mut ten_seconds()).unwrap();
        let priority = unsafe { GetPriorityClass(HANDLE(child.as_raw_handle())) };
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(priority, BELOW_NORMAL_PRIORITY_CLASS.0);
    }

    #[test]
    fn what_a_program_prints_is_collected() {
        let talker = || {
            let mut cmd = Command::new("cmd");
            cmd.args(["/c", "echo hello& echo oops>&2& exit 3"]);
            cmd
        };
        for out in [output(&mut talker()), output_unless(&AtomicBool::new(false), &mut talker())] {
            let out = out.unwrap();
            assert_eq!(out.status.code(), Some(3));
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hello");
            assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "oops");
        }
    }

    #[test]
    fn a_program_that_nobody_waits_for_is_ended() {
        let stop = AtomicBool::new(false);
        let since = Instant::now();
        std::thread::scope(|s| {
            let waiting = s.spawn(|| output_unless(&stop, &mut ten_seconds()));
            std::thread::sleep(Duration::from_millis(200));
            assert!(!waiting.is_finished());
            stop.store(true, Ordering::Relaxed);
            assert!(waiting.join().unwrap().is_err());
        });
        assert!(since.elapsed() < Duration::from_secs(5));
        assert!(output_unless(&stop, &mut Command::new("not there")).is_err(), "it is not even begun");
    }
}
