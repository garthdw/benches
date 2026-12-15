use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result, bail};
pub use benches_platform::command::Cancel;
use benches_platform::command::output;

/// The running shell's directory, as it `reported` it, else the process's, which follows the
/// shell's `cd`.
pub fn shell_directory(
    reported: &Mutex<Option<PathBuf>>,
    pid: &Mutex<Option<i32>>,
) -> Option<PathBuf> {
    let reported = reported
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    reported.or_else(|| inspect(pid, benches_platform::process_cwd))
}

/// Looks up the running process by pid, which is `None` once it has been reaped.
pub fn inspect<T>(pid: &Mutex<Option<i32>>, lookup: impl FnOnce(i32) -> Option<T>) -> Option<T> {
    // Held through the lookup so the actor can't reap the process, freeing its pid, meanwhile.
    let pid = pid.lock().unwrap_or_else(PoisonError::into_inner);
    lookup((*pid)?)
}

/// Runs the login shell with `args` in `cwd` and returns what it printed, ending the whole
/// process group if it outlasts `timeout` or `cancel` fires.
pub fn run(
    shell: &Path,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
    what: &str,
    cancel: &Cancel,
) -> Result<Output> {
    run_with_input(shell, args, cwd, &[], timeout, what, cancel)
}

/// `run`, with `input` on the command's stdin.
pub fn run_with_input(
    shell: &Path,
    args: &[String],
    cwd: &Path,
    input: &[u8],
    timeout: Duration,
    what: &str,
    cancel: &Cancel,
) -> Result<Output> {
    let mut command = Command::new(shell);
    command.args(args).current_dir(cwd);
    match output(&mut command, input, Some(timeout), cancel) {
        Ok(output) => Ok(output),
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
            bail!("“{what}” was cancelled")
        }
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            bail!("“{what}” took longer than {timeout:?}")
        }
        Err(error) => Err(error).with_context(|| format!("run “{what}” with {}", shell.display())),
    }
}

/// Runs `command` through the login shell in `cwd` until it exits, however long that takes.
pub fn run_until_exit(shell: &Path, command: &str, cwd: &Path) -> Result<()> {
    let status = Command::new(shell)
        .args(["-l", "-i", "-c", command])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .status()
        .with_context(|| format!("run {}", shell.display()))?;
    if !status.success() {
        bail!("“{command}” failed: {status}");
    }
    Ok(())
}

fn is_fish(shell: &Path) -> bool {
    shell.file_name().is_some_and(|name| name == "fish")
}

/// `word` as `shell` reads it back unchanged, whatever it holds.
pub fn quote(shell: &Path, word: &str) -> String {
    let escaped = if is_fish(shell) {
        word.replace('\\', r"\\").replace('\'', r"\'")
    } else {
        word.replace('\'', r"'\''")
    };
    format!("'{escaped}'")
}

/// Arguments for a login shell to run `command` with `words` as its arguments, then `after`.
pub fn login_args<'a>(
    shell: &Path,
    command: &str,
    after: &str,
    words: impl Iterator<Item = &'a str>,
) -> Vec<String> {
    let fish = is_fish(shell);
    let script = if fish {
        format!("{command} $argv{after}")
    } else {
        format!("{command} \"$@\"{after}")
    };
    let mut args = vec!["-l".to_owned(), "-i".to_owned(), "-c".to_owned(), script];
    if !fish {
        args.push("benches".to_owned());
    }
    args.extend(words.map(str::to_owned));
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_word_reaches_the_command_unchanged() {
        let word = r#"a 'b' \'c\\ $(echo d) `e` "f" ; g\"#;
        for shell in [
            "/bin/sh",
            "/bin/zsh",
            "/opt/homebrew/bin/fish",
            "/usr/bin/fish",
        ] {
            let shell = Path::new(shell);
            if !shell.exists() {
                continue;
            }
            let output = Command::new(shell)
                .args(["-c", &format!("printf %s {}", quote(shell, word))])
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                word,
                "{}",
                shell.display()
            );
        }
    }
}
