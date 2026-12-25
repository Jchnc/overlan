//! Overlan Play's own settings, edited from the app: the same file the
//! player reads and writes from its in-game menu (`play-settings.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::catalog::Console;

/// How the shared picture is encoded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Quality {
    /// Adapts to each friend's connection.
    #[default]
    Auto,
    High,
    Medium,
    /// Fewer bits and 30 pictures a second, for weak connections.
    Low,
}

impl Quality {
    pub(crate) const ALL: [Self; 4] = [Self::Auto, Self::High, Self::Medium, Self::Low];
}

/// How the picture is scaled to the window (see the player's `filter.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Filter {
    Original,
    Smooth,
    Crt,
    Lcd,
}

impl Filter {
    /// Where a viewer of a shared screen keeps its choice.
    pub(crate) const VIEWER: &'static str = "viewer";

    /// What a console's menu offers: the LCD grid only on handhelds.
    pub(crate) fn choices(console: Console) -> &'static [Self] {
        if matches!(console, Console::GameBoy | Console::Gba | Console::Ds) {
            &[Self::Original, Self::Smooth, Self::Crt, Self::Lcd]
        } else {
            &[Self::Original, Self::Smooth, Self::Crt]
        }
    }

    /// The filter a console (or the viewer, `None`) starts with: the look it
    /// always had.
    pub(crate) fn default_for(console: Option<Console>) -> Self {
        match console {
            Some(Console::N64 | Console::GameCube | Console::Ps2) | None => Self::Smooth,
            Some(_) => Self::Original,
        }
    }
}

/// The player's settings. Missing fields take their defaults, as in the
/// player; fields only the player knows (controller mappings, a viewer's
/// stream choice, the advanced panel...) are kept as they are on save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PlaySettings {
    /// 0 to 100.
    pub(crate) volume: u8,
    pub(crate) muted: bool,
    pub(crate) quality: Quality,
    /// The players and their ping stay on screen while playing.
    pub(crate) show_players: bool,
    /// The number of players the user set for a game (see
    /// `Game::choice_key`), where it differs from what the app knows.
    pub(crate) game_players: BTreeMap<String, u8>,
    /// The picture filter chosen per console id (and `"viewer"` for a shared
    /// screen), where it differs from the console's default.
    pub(crate) filters: BTreeMap<String, Filter>,
    /// The Switch DLCs the user switched off, by title id (see
    /// `switch::content::addon_key`): the rest are played with.
    pub(crate) disabled_dlc: BTreeSet<String>,
    /// The Switch games the user picked Lichii for (see `Game::choice_key`):
    /// the rest open in Ryubing.
    pub(crate) lichii_games: BTreeSet<String>,
    /// Everything else in the file, written back untouched.
    #[serde(flatten)]
    pub(crate) others: serde_json::Map<String, serde_json::Value>,
}

impl Default for PlaySettings {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            quality: Quality::Auto,
            show_players: true,
            game_players: BTreeMap::new(),
            filters: BTreeMap::new(),
            disabled_dlc: BTreeSet::new(),
            lichii_games: BTreeSet::new(),
            others: serde_json::Map::new(),
        }
    }
}

impl PlaySettings {
    /// The filter in use for `console` (`None`: a shared screen's viewer).
    pub(crate) fn filter(&self, console: Option<Console>) -> Filter {
        let key = console.map_or(Filter::VIEWER, Console::id);
        self.filters
            .get(key)
            .copied()
            .unwrap_or_else(|| Filter::default_for(console))
    }

    /// Chooses the filter for `console`; the console's default is not stored,
    /// so a later change of default reaches whoever never picked one.
    pub(crate) fn set_filter(&mut self, console: Option<Console>, filter: Filter) {
        let key = console.map_or(Filter::VIEWER, Console::id).to_owned();
        if filter == Filter::default_for(console) {
            self.filters.remove(&key);
        } else {
            self.filters.insert(key, filter);
        }
    }

    /// Reads the settings; anything missing or damaged gives the defaults.
    pub(crate) fn load(data: &Path) -> Self {
        std::fs::read(super::launch::settings_file(data))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .map(|mut settings| {
                settings.volume = settings.volume.min(100);
                settings
            })
            .unwrap_or_default()
    }

    /// Writes the settings through a temporary file. Only the fields this
    /// app shows are written: the rest is taken from the file as it is now,
    /// since the player may have changed it meanwhile.
    pub(crate) fn store(&self, data: &Path) -> std::io::Result<()> {
        let path = super::launch::settings_file(data);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = std::fs::read(&path)
            .ok()
            .and_then(|bytes| {
                serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&bytes).ok()
            })
            .unwrap_or_else(|| self.others.clone());
        let ours = Self {
            others: serde_json::Map::new(),
            ..self.clone()
        };
        if let serde_json::Value::Object(fields) =
            serde_json::to_value(&ours).map_err(std::io::Error::other)?
        {
            file.extend(fields);
        }
        let temporary = path.with_extension("tmp");
        std::fs::write(
            &temporary,
            serde_json::to_vec_pretty(&file).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(&temporary, &path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_survive_damage() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("overlan-play-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(PlaySettings::load(&dir), PlaySettings::default());
        let settings = PlaySettings {
            volume: 40,
            muted: true,
            quality: Quality::Low,
            show_players: false,
            ..PlaySettings::default()
        };
        settings.store(&dir)?;
        assert_eq!(PlaySettings::load(&dir), settings);
        std::fs::write(super::super::launch::settings_file(&dir), b"{ nope")?;
        assert_eq!(PlaySettings::load(&dir), PlaySettings::default());
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_filter_is_kept_only_where_it_differs_from_the_default() {
        let mut settings = PlaySettings::default();
        assert_eq!(settings.filter(Some(Console::Nes)), Filter::Original);
        assert_eq!(settings.filter(None), Filter::Smooth);
        settings.set_filter(Some(Console::Nes), Filter::Crt);
        settings.set_filter(Some(Console::N64), Filter::Smooth);
        assert_eq!(settings.filter(Some(Console::Nes)), Filter::Crt);
        assert_eq!(settings.filters.len(), 1);
        settings.set_filter(Some(Console::Nes), Filter::Original);
        assert!(settings.filters.is_empty());
    }

    #[test]
    fn the_file_matches_the_players_format() {
        let text = serde_json::to_string(&PlaySettings::default()).unwrap_or_default();
        assert_eq!(
            text,
            r#"{"volume":100,"muted":false,"quality":"auto","show_players":true,"game_players":{},"filters":{},"disabled_dlc":[],"lichii_games":[]}"#
        );
    }

    #[test]
    fn games_players_are_kept_with_the_settings() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("overlan-play-settings-games-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut settings = PlaySettings::default();
        settings.game_players.insert("nes/contra".into(), 3);
        settings.store(&dir)?;
        assert_eq!(PlaySettings::load(&dir).game_players.get("nes/contra"), Some(&3));
        settings.lichii_games.insert("switch/kart".into());
        settings.store(&dir)?;
        assert!(PlaySettings::load(&dir).lichii_games.contains("switch/kart"));
        settings.game_players.clear();
        settings.store(&dir)?;
        assert!(
            PlaySettings::load(&dir).game_players.is_empty(),
            "a choice taken back is gone"
        );
        std::fs::remove_dir_all(&dir)
    }

    #[test]
    fn fields_only_the_player_knows_survive_a_save() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("overlan-play-settings-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = super::super::launch::settings_file(&dir);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &file,
            br#"{"volume":30,"watch_quality":"saver","pad_mappings":{"0300abcd":"0300abcd,Pad,a:b1"}}"#,
        )?;
        let mut settings = PlaySettings::load(&dir);
        assert_eq!(settings.volume, 30);
        settings.volume = 80;
        settings.store(&dir)?;
        let text = std::fs::read_to_string(&file)?;
        assert!(text.contains(r#""watch_quality": "saver""#), "{text}");
        assert!(text.contains("0300abcd,Pad,a:b1"), "{text}");
        assert!(text.contains(r#""volume": 80"#), "{text}");
        std::fs::remove_dir_all(&dir)
    }
}
