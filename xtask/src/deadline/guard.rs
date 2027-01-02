//! Containing a run where its processes can't be held one by one (no pidfds: Unix other than Linux,
//! Linux before 5.3 or with them blocked; or a `/proc` of another PID namespace). There a **guard**, a small `/bin/sh` of its own, leads a
//! process group the run is started in ([`Guard::start`]), so what the run starts is in it too.
//!
//! - **The guard signals its own group** (`kill 0`), so no pid or group id is ever named that may be
//!   another's by now, also when the run's direct child has been reaped already.
//! - **It is told over a socket only xtask holds.** `ok` ends the guard alone ([`Guard::release`]: the
//!   run ended by itself, and what it left behind lives on). Anything else kills the group, the end
//!   of the stream included: when xtask dies, however it does, the run dies with it. That replaces
//!   Ctrl-C, which no longer reaches the run through xtask's own group.
//! - **The signals a group is usually stopped or ended with don't stop or end the guard**, SIGSTOP and
//!   SIGKILL aside. The terminal stops all of a background group when one of its processes reads from
//!   it, say.
//!
//! What it doesn't do: a process that moves to another group or session gets away. Ctrl-Z stops
//! xtask but not the run, Ctrl-C ends the run with SIGKILL rather than SIGINT, and a run that reads
//! from the terminal is stopped until its time is up.

use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::kill::{AFTER_KILL, Waited, wait_for};

/// Only builtins, so it needs no `PATH`. The `echo` says it is ready, and `read` fails at the end of
/// the stream.
const SCRIPT: &str = "trap '' HUP INT QUIT TERM TSTP TTIN TTOU USR1 USR2 ALRM PIPE; echo; \
     IFS= read -r c && case $c in ok) exit 0;; esac; kill -s KILL 0";
/// How long it may take to be ready.
const START: Duration = Duration::from_secs(10);
const SIGKILL: i32 = 9;

/// The leader of a run's process group. Dropped without [`Guard::release`], it kills the group.
pub(super) struct Guard {
    child: Child,
    /// The socket it is told over; `None` once it was told.
    tell: Option<UnixStream>,
}

impl Guard {
    /// Start a guard and have `run` start in its group; why not, when it can't be.
    pub(super) fn start(run: &mut Command) -> Result<Self, String> {
        let failed = |e: std::io::Error| format!("its guard process didn't start: {e}");
        let (mut tell, end) = UnixStream::pair().map_err(failed)?;
        tell.set_read_timeout(Some(START)).map_err(failed)?;
        let ready = end.try_clone().map_err(failed)?;
        let child = Command::new("/bin/sh")
            .args(["-c", SCRIPT])
            // an inherited `SHELLOPTS=errexit`, say, would end it before the kill
            .env_clear()
            .process_group(0)
            .stdin(OwnedFd::from(end))
            .stdout(OwnedFd::from(ready))
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        let ready = tell.read_exact(&mut [0]);
        let guard = Self { child, tell: Some(tell) };
        ready.map_err(failed)?;
        // 0 would be a group of the run's own
        let group = i32::try_from(guard.pid()).ok().filter(|p| *p > 0).ok_or("its guard process has no usable pid")?;
        run.process_group(group);
        Ok(guard)
    }

    /// Its pid, which is its group's id too.
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    fn alive(&mut self) -> Result<(), String> {
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!("its guard process had ended ({status})")),
            Err(e) => Err(format!("its guard process had ended ({e})")),
        }
    }

    /// Once it has ended: whether the kernel reaped it, as it does when xtask ignores `SIGCHLD`.
    pub(super) fn reaped_by_kernel(&mut self) -> Option<bool> {
        match wait_for(&mut self.child, Duration::ZERO) {
            Waited::Exited(_) => Some(false),
            Waited::Reaped => Some(true),
            Waited::Running => None,
        }
    }

    /// The run ended by itself: end the guard, and nothing else in its group.
    pub(super) fn release(mut self) {
        if let Some(mut tell) = self.tell.take() {
            // when it fails the guard is gone already
            let _ = tell.write_all(b"ok\n");
            let _ = wait_for(&mut self.child, AFTER_KILL);
        }
    }

    /// Kill the group and reap the guard; why it wasn't, when it wasn't.
    pub(super) fn kill(&mut self) -> Result<(), String> {
        let tell = self.tell.take();
        self.alive()?;
        let told = tell.ok_or("its guard process can't be told")?.write_all(b"kill\n");
        match (wait_for(&mut self.child, AFTER_KILL), told) {
            (Waited::Exited(status), Ok(())) if status.signal() == Some(SIGKILL) => Ok(()),
            // the kernel reaps xtask's children when it ignores SIGCHLD
            (Waited::Reaped, Ok(())) => Ok(()),
            (Waited::Exited(status), _) => Err(format!("its guard process ended without killing it ({status})")),
            (Waited::Reaped, Err(e)) => Err(format!("its guard process couldn't be told: {e}")),
            (Waited::Running, _) => Err(format!("its guard process hadn't killed it after {} s", AFTER_KILL.as_secs())),
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.tell.is_some() {
            let _ = self.kill();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::super::kill::kill_run;
    #[cfg(target_os = "linux")]
    use super::super::kill::{
        Os, kill_run_with,
        tests::{NoPidfds, OuterProc},
    };
    use super::super::tests::{Lifeline, MIN, scratch, sh};
    use super::super::{Clock, Contained, Ended, LIST_MAX_BYTES, Output, list_run, spawn_contained, watch_into};
    use super::*;

    /// A test's scratch directory, removed also when the test fails: that ends what it started.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            Self(scratch(name))
        }

        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A background process for a script, which holds the [`Lifeline`] at `pipe` open. It creates
    /// `<pipe>.up` and runs until the pipe is removed, a minute at most.
    fn background(pipe: &Path) -> (Lifeline, String) {
        let script = format!(
            "sh -c ': > \"$0.up\"; i=0; \
             while [ -e \"$0\" ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done' '{0}' 3>'{0}' >/dev/null 2>&1 &",
            pipe.display()
        );
        (Lifeline::new(pipe), script)
    }

    /// A script's wait for the [`background`] process at `pipe` to have started.
    fn until_up(pipe: &Path) -> String {
        format!("while [ ! -e '{}.up' ]; do sleep 0.1; done", pipe.display())
    }

    fn watch_guarded(script: &str, limit: Duration) -> Ended {
        let sink: super::super::Sink = std::sync::Arc::new(|_, _| {});
        let mut run = sh(script);
        // should its guard not start, a script that signals its group still doesn't signal the tests'
        run.process_group(0);
        watch_into(run, limit, Clock::Start, Output::Capture, sink, Duration::from_millis(300), true).unwrap().ended
    }

    /// The case with no pidfds: cargo is the direct child and the hung test one of its descendants.
    /// All of the run goes, one that outlived its parent too, and nothing of xtask's own group.
    #[test]
    fn a_timed_out_run_is_killed_with_its_process_group() {
        let dir = Scratch::new("guard-hung");
        let [(hung, start_hung), (orphan, start_orphan), (own, start_own)] = ["hung", "orphan", "own"].map(|name| background(&dir.join(name)));
        assert!(sh(&start_own).status().unwrap().success());
        // what cargo starts: the hung test binary
        let test = dir.join("test.sh");
        std::fs::write(&test, format!("{start_hung} wait")).unwrap();
        let script = format!("({start_orphan}); sh '{}' & wait", test.display());
        let ended = watch_guarded(&script, Duration::from_secs(2));
        let Ended::TimedOut(_, note) = ended else { panic!("{ended:?}") };
        assert!(note.starts_with("killed it and all that was in its process group") && !note.contains("still alive"), "{note}");
        assert!(hung.ends(), "the hung grandchild: {note}");
        assert!(orphan.ends(), "the one whose parent had exited: {note}");
        assert!(own.runs(), "a process of xtask's own group runs on");
    }

    /// As the terminal does when a process of a background group reads from it.
    #[test]
    fn a_run_whose_process_group_was_stopped_is_killed() {
        let dir = Scratch::new("guard-stopped");
        let pipe = dir.join("left");
        let (left, start) = background(&pipe);
        let script = format!("{start} {}; kill -s TTIN 0; wait", until_up(&pipe));
        let ended = watch_guarded(&script, Duration::from_secs(2));
        let Ended::TimedOut(_, note) = ended else { panic!("{ended:?}") };
        assert!(note.starts_with("killed it and all that was in its process group"), "{note}");
        assert!(left.ends(), "{note}");
    }

    /// The direct child has exited and been reaped, so nothing of the run could be signalled by pid.
    #[test]
    fn what_a_reaped_run_left_in_its_group_is_killed() {
        let dir = Scratch::new("guard-left");
        let (left, start) = background(&dir.join("left"));
        // the leftover holds the output open, so the list never ends
        let script = start.replace(">/dev/null", "");
        let Err(e) = list_run(sh(&script), Duration::from_secs(2), LIST_MAX_BYTES, true) else { panic!("it ended") };
        assert!(e.contains("killed what it left in its process group"), "{e}");
        assert!(left.ends());
    }

    /// When xtask dies, however it does, its end of the socket closes.
    #[test]
    fn the_run_dies_when_the_guard_hears_no_more_from_xtask() {
        let dir = Scratch::new("guard-eof");
        let (left, start) = background(&dir.join("left"));
        let (mut child, mut run) = spawn_contained(&mut sh(&format!("{start} wait")), true).unwrap();
        assert!(left.runs());
        let guard = run.guard.as_mut().unwrap();
        drop(guard.tell.take());
        assert!(left.ends());
        for child in [&mut child, &mut guard.child] {
            assert!(matches!(wait_for(child, AFTER_KILL), Waited::Exited(s) if s.signal() == Some(SIGKILL)));
        }
    }

    #[test]
    fn what_a_finished_run_left_behind_lives_on() {
        let dir = Scratch::new("guard-done");
        let pipe = dir.join("left");
        let (left, start) = background(&pipe);
        let ended = watch_guarded(&format!("{start} {}", until_up(&pipe)), MIN);
        assert!(matches!(ended, Ended::Exited(s) if s.success()), "{ended:?}");
        // long enough for a guard that took its release for a kill
        std::thread::sleep(Duration::from_millis(300));
        assert!(left.runs());
    }

    /// Where `/proc` is another PID namespace's or no pidfd can be had, what the run started ends with
    /// its guard's group; with no guard either it runs on, and the report says so.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_whose_processes_cannot_be_held_is_killed_by_its_guard_or_reported() {
        let dir = Scratch::new("guard-blind");
        let blind: [(&str, &mut dyn Os); 2] = [("proc", &mut OuterProc), ("pidfds", &mut NoPidfds)];
        for (name, os) in blind {
            let (left, start) = background(&dir.join(name));
            let (mut child, mut run) = spawn_contained(&mut sh(&format!("{start} wait")), true).unwrap();
            assert!(left.runs());
            let note = kill_run_with(Some(&mut child), &mut run, os);
            assert!(note.starts_with("killed it and all that was in its process group"), "{name}: {note}");
            assert!(left.ends(), "{name}: {note}");

            let (left, start) = background(&dir.join(&format!("{name}-unguarded")));
            let (mut child, mut run) = spawn_contained(&mut sh(&format!("{start} wait")), false).unwrap();
            run.unguarded = Some("refused by the test".to_owned());
            assert!(left.runs());
            let note = kill_run_with(Some(&mut child), &mut run, os);
            assert!(matches!(wait_for(&mut child, AFTER_KILL), Waited::Exited(s) if s.signal() == Some(SIGKILL)), "{name}: {note}");
            assert!(left.runs(), "{name}: {note}");
            assert!(note.contains("weren't signalled") && note.contains("its process group wasn't killed (refused by the test)"), "{name}: {note}");
        }
    }

    /// The direct child is still killed when the guard can't do it, and the report says what wasn't.
    #[test]
    fn a_guard_that_died_is_reported_and_the_child_killed() {
        let (mut child, mut run) = spawn_contained(&mut sh("exec sleep 60"), true).unwrap();
        let Contained { guard: Some(guard), .. } = &mut run else { panic!("no guard: {:?}", run.unguarded) };
        guard.child.kill().unwrap();
        guard.child.wait().unwrap();
        let note = kill_run(Some(&mut child), &mut run);
        assert!(note.contains("its process group wasn't killed (its guard process had ended"), "{note}");
        assert!(matches!(wait_for(&mut child, AFTER_KILL), Waited::Exited(s) if s.signal() == Some(SIGKILL)));
    }
}
