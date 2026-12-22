//! Runs the built executable, for what depends on how it was started.

use std::path::Path;
use std::process::{Command, Output};

const EXE: &str = env!("CARGO_BIN_EXE_benches");

fn run(exe: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(exe)
        .args(args)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap()
}

#[test]
fn a_symlink_finds_the_plugins_installed_with_its_target() {
    let home = tempfile::tempdir().unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let link = bin.join("benches");
    std::os::unix::fs::symlink(EXE, &link).unwrap();

    // The error lists the folders searched.
    let args = ["plugin", "invoke", "missing", "list"];
    let direct = run(Path::new(EXE), home.path(), &args);
    let linked = run(&link, home.path(), &args);
    let message = String::from_utf8_lossy(&direct.stderr);
    assert!(message.contains("no plugin named “missing”"), "{message}");
    assert_eq!(String::from_utf8_lossy(&linked.stderr), message);
    assert_eq!(linked.status.code(), Some(1));
}

#[test]
fn help_prints_the_commands_without_opening_the_app() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["--help"][..],
        &["-h"],
        &["--window-size", "800x600", "--help"],
        &["config", "--help"],
        &["plugin", "invoke", "--help"],
    ] {
        let output = run(Path::new(EXE), home.path(), args);
        let help = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{args:?}");
        for line in ["--window-size", "config init", "plugin invoke"] {
            assert!(help.contains(line), "{args:?} lacks {line}: {help}");
        }
    }
}

#[test]
fn help_as_the_value_of_an_option_is_not_a_request_for_help() {
    let home = tempfile::tempdir().unwrap();
    let args = ["plugin", "invoke", "missing", "list", "--arg", "--help"];
    let output = run(Path::new(EXE), home.path(), &args);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
}
