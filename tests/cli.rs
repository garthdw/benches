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
