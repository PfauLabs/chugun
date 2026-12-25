//! The user settings of the store.

use std::env;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chugun_action::files::read_if_present;
use serde::Deserialize;

use crate::plan::Cap;

const GIB: u64 = 1 << 30;
const DAY: Duration = Duration::from_hours(24);

/// `config.toml` of the user. Each field has a default, so the file is optional.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    /// Collect in the background after builds.
    pub auto: bool,
    /// Compress the store and the target directories in the background too.
    pub compress: bool,
    /// Days that a record stays after its last use, or after an edit replaced it.
    pub keep_days: u32,
    /// The size limit of the store.
    pub cap_gb: u64,
    /// The free space that the volume of the store keeps.
    pub floor_gb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto: true,
            compress: true,
            keep_days: 3,
            cap_gb: 100,
            floor_gb: 20,
        }
    }
}

impl Config {
    /// The config file, with `CHUGUN_STORE_CAP_GB` and `CHUGUN_STORE_FLOOR_GB` in place of its
    /// limits.
    ///
    /// # Errors
    /// Returns a message when a value cannot be read. A collection must not run on a guess.
    pub(crate) fn load() -> Result<Self, String> {
        let mut config = match file() {
            Some(path) => read(&path)?,
            None => Self::default(),
        };
        for (name, value) in [
            ("CHUGUN_STORE_CAP_GB", &mut config.cap_gb),
            ("CHUGUN_STORE_FLOOR_GB", &mut config.floor_gb),
        ] {
            if let Ok(text) = env::var(name) {
                *value = text
                    .trim()
                    .parse()
                    .map_err(|_| format!("{name} must be a whole number of GiB, not `{text}`"))?;
            }
        }
        Ok(config)
    }

    #[must_use]
    pub(crate) fn keep(&self) -> Duration {
        DAY.saturating_mul(self.keep_days)
    }

    #[must_use]
    pub(crate) fn cap(&self) -> Cap {
        Cap {
            store: self.cap_gb.saturating_mul(GIB),
            floor: self.floor_gb.saturating_mul(GIB),
        }
    }
}

fn read(path: &Path) -> Result<Config, String> {
    let text = read_if_present(path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text.unwrap_or_default()).map_err(|e| format!("{}: {e}", path.display()))
}

fn file() -> Option<PathBuf> {
    let var = |name: &str| {
        env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("CHUGUN_CONFIG").or_else(|| {
        let base = var("XDG_CONFIG_HOME").or_else(|| Some(env::home_dir()?.join(".config")))?;
        Some(base.join("chugun/config.toml"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_sets_some_values_and_an_unknown_name_is_an_error() {
        let config: Config = toml::from_str("keep_days = 7\nauto = false\n").unwrap();
        let expected = Config {
            auto: false,
            keep_days: 7,
            ..Config::default()
        };
        assert_eq!(config, expected);
        assert!(toml::from_str::<Config>("keep = 7\n").is_err());
        assert!(toml::from_str::<Config>("keep_days = -1\n").is_err());
    }
}
