//! Runs the built executable, for what depends on how it was started.

use std::path::Path;
use std::process::{Command, Output};

use benches_core::test_support::write_executable;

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

/// `cargo test` leaves this executable in place of the one `cargo build` made.
#[cfg(debug_assertions)]
#[test]
fn a_debug_build_searches_the_source_trees_plugins() {
    let home = tempfile::tempdir().unwrap();
    let args = ["plugin", "invoke", "missing", "list"];
    let output = run(Path::new(EXE), home.path(), &args);
    let message = String::from_utf8_lossy(&output.stderr);
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/plugins");
    assert!(message.contains(source), "{message}");
}

#[test]
fn the_users_shell_looks_for_what_a_plugin_requires() {
    let home = tempfile::tempdir().unwrap();
    let plugin = home.path().join(".config/benches/plugins/stub");
    std::fs::create_dir_all(&plugin).unwrap();
    let manifest = "name = \"stub\"\nexec = \"run\"\nrequires = [\"missing\"]\n";
    std::fs::write(plugin.join("plugin.toml"), manifest).unwrap();
    write_executable(&plugin.join("run"), "#!/bin/sh\n");
    let shell = home.path().join("shell");
    write_executable(&shell, "#!/bin/sh\ntouch \"$HOME/started\"\nexit 1\n");

    let output = Command::new(EXE)
        .args(["plugin", "invoke", "stub", "list"])
        .env("HOME", home.path())
        .env("SHELL", &shell)
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("requires: missing"), "{message}");
    assert!(home.path().join("started").exists());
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
fn version_prints_the_version_without_opening_the_app() {
    let home = tempfile::tempdir().unwrap();
    for args in [
        &["config", "--version"][..],
        &["--version"],
        &["-V"],
        &["--window-size", "800x600", "--version"],
    ] {
        let output = run(Path::new(EXE), home.path(), args);
        assert!(output.status.success(), "{args:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            concat!("benches ", env!("CARGO_PKG_VERSION"), "\n"),
            "{args:?}"
        );
    }
}

#[test]
fn a_flag_as_the_value_of_an_option_is_not_that_flag() {
    let home = tempfile::tempdir().unwrap();
    for flag in ["--help", "--version"] {
        let args = ["plugin", "invoke", "missing", "list", "--arg", flag];
        let output = run(Path::new(EXE), home.path(), &args);
        assert_eq!(output.status.code(), Some(1), "{flag}");
        assert!(output.stdout.is_empty(), "{flag}");
    }
}
