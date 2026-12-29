//! Running a command that another thread can cancel, ending its whole process group, as Benches
//! and its plugins both do.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// Lets another thread end a running command, which `output` watches through a clone. Each
/// serves one `output`: once that finishes, a later `output` with it is cancelled as it starts.
#[derive(Clone, Default)]
pub struct Cancel(Arc<Mutex<Stage>>);

#[derive(Default)]
enum Stage {
    #[default]
    Starting,
    /// The command's process group.
    Running(libc::pid_t),
    /// Waiting on a process that isn't its own to end, such as a persistent plugin, which this
    /// tells to stop waiting instead.
    Waiting(Box<dyn FnOnce() + Send>),
    /// Cancelled or finished, so a late `cancel` signals nothing.
    Done,
}

impl Cancel {
    /// Kills the command's process group, or stops it from starting if it hasn't yet.
    pub fn cancel(&self) -> io::Result<()> {
        // Signalled under the lock, which `output` takes before it reaps the group's leader and
        // so frees the group's id for reuse.
        let mut stage = self.lock();
        match std::mem::replace(&mut *stage, Stage::Done) {
            Stage::Running(group) => signal_group(group).map(drop),
            Stage::Waiting(stop) => {
                stop();
                Ok(())
            }
            Stage::Starting | Stage::Done => Ok(()),
        }
    }

    /// Runs `work`, calling `stop` should this be cancelled meanwhile, unless it already was,
    /// which returns `None`.
    pub fn waiting<T>(
        &self,
        stop: impl FnOnce() + Send + 'static,
        work: impl FnOnce() -> T,
    ) -> Option<T> {
        {
            let mut stage = self.lock();
            if !matches!(*stage, Stage::Starting) {
                return None;
            }
            *stage = Stage::Waiting(Box::new(stop));
        }
        let done = work();
        *self.lock() = Stage::Done;
        Some(done)
    }

    /// Records the command's process group, unless it was cancelled before it started.
    fn start(&self, group: libc::pid_t) -> bool {
        let mut stage = self.lock();
        let starting = matches!(*stage, Stage::Starting);
        if starting {
            *stage = Stage::Running(group);
        }
        starting
    }

    /// Says whether the command was cancelled, after which `cancel` signals nothing.
    fn finish(&self) -> bool {
        !matches!(
            std::mem::replace(&mut *self.lock(), Stage::Done),
            Stage::Running(_)
        )
    }

    fn lock(&self) -> MutexGuard<'_, Stage> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs `command` in a process group of its own with `input` on its stdin, and returns what it
/// printed once it exits. Should it outlast `timeout` or `cancel` fire, the whole group is
/// killed, failing with `TimedOut` or `Interrupted`.
pub fn output(
    command: &mut Command,
    input: &[u8],
    timeout: Option<Duration>,
    cancel: &Cancel,
) -> io::Result<Output> {
    // Read once the command exits, without waiting for every other process holding them to
    // close them, as a pipe's reader would: one the command left running, or one that another
    // thread forked meanwhile, as macOS has no `pipe2` to make a pipe close-on-exec at once.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    // A file for the reason the output is one: a pipe's write end could leak into a fork.
    let stdin = if input.is_empty() {
        Stdio::null()
    } else {
        let mut file = tempfile::tempfile()?;
        file.write_all(input)?;
        file.rewind()?;
        file.into()
    };
    // `setsid` starts a new process group (`pgid == pid`) and detaches any controlling terminal,
    // so interactive shells (`zsh -l -i`, etc.) never stop with `SIGTTIN`/`SIGTTOU`.
    // SAFETY: `setsid` is async-signal-safe and takes no pointers or locks.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command
        .stdin(stdin)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let group = libc::pid_t::try_from(child.id()).map_err(io::Error::other)?;
    let started = cancel.start(group);
    let (sender, exits) = mpsc::channel();
    if started {
        thread::spawn(move || sender.send(wait_for_exit(group)));
    }
    let exit = match timeout {
        _ if !started => None,
        Some(timeout) => exits.recv_timeout(timeout).ok(),
        None => exits.recv().ok(),
    };
    let exited = matches!(exit, Some(Ok(())));
    let cancelled = cancel.finish();
    // Also after a cancel, whose single `killpg` can miss a process being forked.
    let killed = if cancelled || !exited {
        kill_group(group)
    } else {
        Ok(())
    };
    // The waiting thread must be done before the reap frees the leader's pid for reuse.
    exits.iter().for_each(drop);
    let status = child.wait()?;
    killed?;
    // A cancel's kill also ends the command, which isn't then taken for its own exit.
    if cancelled {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if !exited {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"));
    }
    Ok(Output {
        status,
        stdout: read_from_start(&mut stdout)?,
        stderr: read_from_start(&mut stderr)?,
    })
}

/// Blocks until the child `pid` exits, leaving it unreaped, so its process group's id stays
/// reserved while the group may still be signalled.
pub fn wait_for_exit(pid: libc::pid_t) -> io::Result<()> {
    loop {
        // SAFETY: zeroes are a valid `siginfo_t`.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: `waitid` writes one `siginfo_t`.
        let waited = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if waited == 0 {
            if matches!(
                info.si_code,
                libc::CLD_EXITED | libc::CLD_KILLED | libc::CLD_DUMPED
            ) {
                return Ok(());
            }
            // On macOS, `waitid(WEXITED | WNOWAIT)` can return immediately with `CLD_STOPPED`
            // even without `WSTOPPED`; sleep before retrying so a stopped child doesn't spin.
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// SIGKILLs every process in `group`. The caller must not have reaped the group's leader yet, as
/// a reaped leader's group id can be reused by a new, unrelated group.
///
/// macOS's `killpg` can miss a process the group is forking as it runs, so there it repeats until
/// only zombies are left, which macOS refuses to signal. Linux's `fork` fails in a process that a
/// group kill has reached, and Linux signals zombies, so there one SIGKILL is enough.
pub fn kill_group(group: libc::pid_t) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(1);
    while signal_group(group)? && cfg!(target_os = "macos") {
        if Instant::now() > deadline {
            return Err(io::Error::other("a process outlived SIGKILL"));
        }
        // Killed processes take a moment to become zombies.
        thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

/// SIGKILLs `group` once, saying whether it had a process that could be signalled.
fn signal_group(group: libc::pid_t) -> io::Result<bool> {
    // SAFETY: `killpg` only sends a signal.
    if unsafe { libc::killpg(group, libc::SIGKILL) } == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ESRCH | libc::EPERM) => Ok(false),
        _ => Err(error),
    }
}

pub fn read_from_start(file: &mut File) -> io::Result<Vec<u8>> {
    let mut printed = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut printed)?;
    Ok(printed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn killing_a_group_leaves_its_exited_leader_to_be_reaped() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 3"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        wait_for_exit(pid).unwrap();
        kill_group(pid).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(3));
    }

    #[test]
    fn an_exited_command_is_not_reaped_while_a_cancel_could_signal_it() {
        let directory = tempfile::tempdir().unwrap();
        let release = directory.path().join("release");
        let cancel = Cancel::default();
        let running = thread::spawn({
            let (release, cancel) = (release.clone(), cancel.clone());
            move || {
                let mut command = Command::new("/bin/sh");
                command
                    .args(["-c", "until [ -e \"$0\" ]; do sleep 0.01; done"])
                    .arg(release);
                output(&mut command, &[], Some(Duration::from_secs(10)), &cancel)
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        // Held from before the command exits, as by a `cancel` about to signal the group.
        let (stage, group) = loop {
            let stage = cancel.lock();
            if let Stage::Running(group) = *stage {
                break (stage, group);
            }
            drop(stage);
            assert!(Instant::now() < deadline, "the command never started");
            thread::sleep(Duration::from_millis(1));
        };
        std::fs::write(&release, "").unwrap();
        wait_for_exit(group).unwrap();
        // Time for `output` to see the exit too, and reap the command if it wrongly would.
        thread::sleep(Duration::from_millis(100));
        wait_for_exit(group).expect("the command was reaped");
        drop(stage);
        assert!(running.join().unwrap().unwrap().status.success());
    }

    #[test]
    fn a_stopped_command_times_out_instead_of_hanging() {
        let cancel = Cancel::default();
        let (sender, receiver) = mpsc::channel();
        let running = thread::spawn({
            let cancel = cancel.clone();
            move || {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", "kill -STOP $$"]);
                sender
                    .send(output(
                        &mut command,
                        &[],
                        Some(Duration::from_millis(100)),
                        &cancel,
                    ))
                    .ok();
            }
        });
        let error = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("output hung on a stopped command")
            .unwrap_err();
        running.join().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
