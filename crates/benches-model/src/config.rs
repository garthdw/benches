//! The config as Benches starts from it.

use std::path::PathBuf;
use std::time::Duration;

use benches_core::config::{Config, Paths};

use crate::keymap::check_keys;

/// `Config::default`, except that tests must not start the developer's own shell and rc files,
/// and needn't wait for stale progress to drop.
pub fn default_config() -> Config {
    let config = Config::default();
    if cfg!(any(test, feature = "test-support")) {
        Config {
            shell: PathBuf::from("/bin/sh"),
            progress_timeout: Duration::from_secs(1),
            ..config
        }
    } else {
        config
    }
}

/// The config at launch, read before any window opens, as it decides whether they are
/// transparent. A config.toml that fails falls back to the defaults, with the reason.
pub fn load_config(paths: Option<&Paths>) -> (Config, Option<anyhow::Error>) {
    let Some(paths) = paths else {
        return (default_config(), None);
    };
    let (mut config, error) = Config::load(paths, default_config());
    let error = error.or_else(|| check_keys(&config).err());
    if error.is_some() {
        config.keys.clear();
    }
    (config, error)
}
