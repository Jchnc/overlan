//! User interface preferences, stored as a small JSON file.
//!
//! Only interface choices live here (today: the language). Keys, tokens and
//! anything secret belong to the service and never touch this file.

use std::io;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::i18n::Lang;

const FILE_NAME: &str = "ui.json";

/// Preferences of the interface.
// Independent switches, each saved on its own.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Prefs {
    /// The language the user picked, if any.
    pub(crate) language: Option<Lang>,
    /// The folder Overlan Play scans for games.
    pub(crate) games_dir: Option<std::path::PathBuf>,
    /// The first-run console picker of Overlan Play was answered.
    pub(crate) play_picked: bool,
    /// Fetch cover art for the games (only their names go out).
    pub(crate) covers: bool,
    /// Overlan Play and the app send diagnostics (summaries of games,
    /// crashes) to the network's owner.
    pub(crate) diagnostics: bool,
    /// The one-time notice about diagnostics was seen.
    pub(crate) diagnostics_noticed: bool,
    /// Overlan Play says more in its log and keeps pictures of shared games,
    /// for the debug file.
    pub(crate) debug: bool,
    /// Draw the subtle light effects.
    pub(crate) effects: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            language: None,
            games_dir: None,
            play_picked: false,
            covers: true,
            diagnostics: true,
            diagnostics_noticed: false,
            debug: false,
            effects: true,
        }
    }
}

impl Prefs {
    /// Reads the preferences at `path`. A missing, unreadable or malformed
    /// file yields the defaults: preferences must never stop the app.
    pub(crate) fn load_from(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, path = %path.display(), "ignoring malformed preferences");
                Self::default()
            }),
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(%error, path = %path.display(), "cannot read preferences");
                }
                Self::default()
            }
        }
    }

    /// Writes the preferences to `path`, creating its directory. The file is
    /// replaced atomically so a crash cannot leave it half-written.
    pub(crate) fn save_to(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let staging = path.with_extension("json.tmp");
        std::fs::write(&staging, json)?;
        std::fs::rename(&staging, path)
    }
}

/// Where the preferences file lives: `OVERLAN_CONFIG_DIR` (development
/// override) or the per-user configuration directory.
pub(crate) fn default_path() -> Option<PathBuf> {
    let dir = match std::env::var_os("OVERLAN_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => ProjectDirs::from("", "Overlan", "Overlan")?
            .config_dir()
            .to_path_buf(),
    };
    Some(dir.join(FILE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-prefs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn preferences_round_trip() {
        let dir = temp_dir("round-trip");
        let path = dir.join(FILE_NAME);
        let prefs = Prefs {
            language: Some(Lang::Es),
            games_dir: Some(PathBuf::from("games")),
            play_picked: true,
            covers: false,
            diagnostics: false,
            diagnostics_noticed: true,
            debug: true,
            effects: false,
        };
        prefs.save_to(&path).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Prefs::load_from(&path), prefs);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_file_yields_defaults() {
        let path = temp_dir("missing").join(FILE_NAME);
        assert_eq!(Prefs::load_from(&path), Prefs::default());
    }

    #[test]
    fn malformed_file_yields_defaults() {
        let dir = temp_dir("malformed");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, b"{ not json").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Prefs::load_from(&path), Prefs::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_fields_and_missing_fields_are_tolerated() {
        let dir = temp_dir("lenient");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let path = dir.join(FILE_NAME);
        std::fs::write(&path, br#"{"theme":"light","advanced":true,"language":"es"}"#)
            .unwrap_or_else(|e| panic!("{e}"));
        let expected = Prefs {
            language: Some(Lang::Es),
            ..Prefs::default()
        };
        assert_eq!(Prefs::load_from(&path), expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn saving_replaces_an_existing_file() {
        let dir = temp_dir("replace");
        let path = dir.join(FILE_NAME);
        Prefs {
            language: Some(Lang::En),
            ..Prefs::default()
        }
        .save_to(&path)
        .unwrap_or_else(|e| panic!("{e}"));
        Prefs {
            language: Some(Lang::Es),
            ..Prefs::default()
        }
        .save_to(&path)
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(Prefs::load_from(&path).language, Some(Lang::Es));
        let _ = std::fs::remove_dir_all(dir);
    }
}
