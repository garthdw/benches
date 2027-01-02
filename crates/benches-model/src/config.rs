//! The config as Benches starts from it.

use benches_core::config::{Config, Paths};

use crate::keymap::check_keys;

/// The config at launch, read before any window opens, as it decides whether they are
/// transparent. A config.toml that fails falls back to `defaults`, with the reason.
pub fn load_config(paths: Option<&Paths>, defaults: Config) -> (Config, Option<anyhow::Error>) {
    let Some(paths) = paths else {
        return (defaults, None);
    };
    let (mut config, error) = Config::load(paths, defaults);
    let error = error.or_else(|| check_keys(&config).err());
    if error.is_some() {
        config.keys.clear();
    }
    (config, error)
}
