//! The Nintendo Switch: Ryubing, the user's keys and firmware, and checks
//! that a game can start before the emulator is opened. The Switch 2 shares
//! all but the emulator, which is Lichii (see [`lichii`]).
//!
//! Unlike the other consoles, Switch games do not run in Overlan Play.
//! Ryubing runs them in its own window, with its data in `<data>/switch`.
//! The Switch's keys and system software ("firmware") are the user's own,
//! dumped from their console: Overlan finds them in the games folder (or
//! asks for them), checks they belong together and puts them where Ryubing
//! looks. Playing with friends uses the games' own local wireless play,
//! carried by the Overlan network (see [`ryubing`]).

pub(crate) mod content;
pub(crate) mod firmware;
pub(crate) mod icon;
pub(crate) mod keys;
pub(crate) mod lichii;
pub(crate) mod link;
mod nca;
mod npdm;
pub(crate) mod nup;
pub(crate) mod ryubing;
mod section;
pub(crate) mod session;
pub(crate) mod unpacked;

use std::fs;
use std::path::{Path, PathBuf};

use self::firmware::{Firmware, FirmwareError};
use self::keys::KeysError;

/// How deep the games folder is searched for keys and firmware.
const MAX_DEPTH: usize = 3;
/// Entries looked at in one folder.
const MAX_ENTRIES: usize = 2000;

/// Ryubing's data folder.
pub(crate) fn root(data: &Path) -> PathBuf {
    data.join("switch")
}

/// What the Switch has of the user's system files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Status {
    /// The newest key generation of the keys in place.
    pub(crate) keys: Option<u8>,
    pub(crate) firmware: Option<Firmware>,
}

/// What stops Switch games from starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missing {
    Keys,
    Firmware,
    /// The firmware needs newer keys than those in place.
    NewerKeys,
}

impl Status {
    pub(crate) fn missing(&self) -> Option<Missing> {
        match (self.keys, &self.firmware) {
            (None, _) => Some(Missing::Keys),
            (Some(_), None) => Some(Missing::Firmware),
            (Some(have), Some(firmware)) if firmware.generation > have => Some(Missing::NewerKeys),
            _ => None,
        }
    }

    /// The firmware's version, when known.
    pub(crate) fn version(&self) -> Option<&str> {
        self.firmware.as_ref()?.version.as_deref()
    }
}

/// What is in place now.
pub(crate) fn status(data: &Path) -> Status {
    let root = root(data);
    Status {
        keys: keys::load(&root).and_then(|k| k.newest()),
        firmware: firmware::installed(&root),
    }
}

/// Keys and firmware files found in a folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Found {
    keys: Option<PathBuf>,
    firmware: Option<PathBuf>,
}

/// A file and when it was last changed.
type Dated = (std::time::SystemTime, PathBuf);

/// Looks for `prod.keys` and a firmware `.zip` in the games folder (and
/// its sub-folders). With several keys, those that open the newest files
/// win; with several firmwares, the newest file.
fn find(folder: &Path) -> Found {
    let (mut keys, mut firmwares) = (Vec::new(), Vec::new());
    visit(folder, 0, &mut keys, &mut firmwares);
    let latest = |files: Vec<Dated>| files.into_iter().max().map(|(_, path)| path);
    Found {
        keys: keys
            .into_iter()
            .max_by_key(|(modified, path)| (keys::newest_in(path), *modified))
            .map(|(_, path)| path),
        firmware: latest(firmwares),
    }
}

fn visit(dir: &Path, depth: usize, keys: &mut Vec<Dated>, firmwares: &mut Vec<Dated>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten().take(MAX_ENTRIES) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if kind.is_dir() {
            if depth < MAX_DEPTH && !name.starts_with('.') {
                visit(&path, depth + 1, keys, firmwares);
            }
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if name == "prod.keys" {
            keys.push((modified, path));
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip"))
            && firmware::is_firmware(&path)
        {
            firmwares.push((modified, path));
        }
    }
}

/// What setting the Switch up came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setup {
    /// Keys and firmware are in place.
    Done(Status),
    /// No keys were found: the user has to pick their `prod.keys`.
    NeedKeys,
    /// No firmware was found: the user has to pick the `.zip`.
    NeedFirmware,
}

/// Why setting the Switch up failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupError {
    Keys(KeysError),
    Firmware(FirmwareError),
}

/// Puts the keys and firmware in place (blocking): the files given, or
/// else those found in the games folder, or else what is already there. The
/// folder may still hold the files of an earlier set-up: those never replace
/// newer ones, while a file given always counts.
pub(crate) fn set_up(
    data: &Path,
    games: Option<&Path>,
    keys_file: Option<PathBuf>,
    firmware_file: Option<PathBuf>,
) -> Result<Setup, SetupError> {
    let root = root(data);
    let mut found = games.map(find).unwrap_or_default();
    let in_place = keys::load(&root).and_then(|keys| keys.newest());
    found
        .keys
        .take_if(|file| in_place.is_some() && keys::newest_in(file) < in_place);
    let keys = match keys_file.or(found.keys) {
        Some(file) => keys::import(&root, &file).map_err(SetupError::Keys)?,
        None => match keys::load(&root) {
            Some(keys) => keys,
            None => return Ok(Setup::NeedKeys),
        },
    };
    let given = firmware_file.is_some();
    match firmware_file.or(found.firmware) {
        Some(file) => {
            firmware::install(&root, &file, &keys, given).map_err(SetupError::Firmware)?;
        }
        None if firmware::installed(&root).is_none() => return Ok(Setup::NeedFirmware),
        None => {}
    }
    Ok(Setup::Done(status(data)))
}

/// Why a Switch game cannot start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GameError {
    /// Keys or firmware are missing.
    Missing(Missing),
    /// The game needs newer keys than those in place.
    KeysTooOld,
    /// The keys do not open the game (or the file is damaged).
    Unreadable,
}

/// Whether nothing in the game is encrypted: such files are for Lichii alone.
pub(crate) fn opens_without_keys(game: &Path) -> bool {
    nup::is_nup(game) || unpacked::is_unpacked(game)
}

/// Checks the game can start with the keys and firmware in place
/// (blocking: it reads the game's headers).
pub(crate) fn check_game(data: &Path, game: &Path) -> Result<(), GameError> {
    // Nothing in it is encrypted.
    if opens_without_keys(game) {
        return Ok(());
    }
    let status = status(data);
    if let Some(missing) = status.missing() {
        return Err(GameError::Missing(missing));
    }
    let Some(keys) = keys::load(&root(data)) else {
        return Err(GameError::Missing(Missing::Keys));
    };
    let Some(header_key) = keys.header_key() else {
        return Err(GameError::Missing(Missing::Keys));
    };
    match nca::game(game, &header_key) {
        Ok(header) if Some(header.generation) > keys.newest() => Err(GameError::KeysTooOld),
        Err(nca::Error::WrongKey) => Err(GameError::Unreadable),
        // Fine, or a layout this check does not know (a compressed dump,
        // say): the emulator decides.
        Ok(_) | Err(nca::Error::Format) => Ok(()),
        Err(nca::Error::Io(error)) => {
            tracing::debug!(%error, "cannot read the game's headers");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::switch::firmware::tests_support::firmware_zip;
    use crate::play::switch::keys::tests::SAMPLE;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-switch-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).ok();
        dir
    }

    fn test_keys() -> String {
        let hex = overlan_lobby::to_hex(&nca::tests::KEY);
        SAMPLE.replace(
            "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
            &hex,
        )
    }

    /// Checks real files: the keys file in `OVERLAN_TEST_KEYS`, a firmware
    /// zip in `OVERLAN_TEST_FIRMWARE` and a game in `OVERLAN_TEST_GAME`.
    #[test]
    #[ignore = "needs a real Switch keys file, firmware and game"]
    #[allow(clippy::print_stdout)] // a report for the person running it
    fn real_files() {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let (Some(keys_file), Some(firmware_file), Some(game)) = (
            var("OVERLAN_TEST_KEYS"),
            var("OVERLAN_TEST_FIRMWARE"),
            var("OVERLAN_TEST_GAME"),
        ) else {
            panic!("set OVERLAN_TEST_KEYS, OVERLAN_TEST_FIRMWARE and OVERLAN_TEST_GAME");
        };
        let root = temp("real");
        let keys = keys::import(&root, &keys_file).unwrap_or_else(|e| panic!("keys: {e:?}"));
        let header_key = keys.header_key().unwrap_or_else(|| panic!("no header key"));
        println!("keys up to generation {:?}", keys.newest());
        match nca::game(&game, &header_key) {
            Ok(header) => println!(
                "game {:016x} needs generation {}",
                header.title_id, header.generation
            ),
            Err(error) => println!("game: {error:?}"),
        }
        println!(
            "firmware: {:?}",
            firmware::install(&root, &firmware_file, &keys, true).map(|f| f.generation)
        );
        let titles = keys::load_titles(&root);
        let icon = icon::read(&game, &keys, &titles);
        println!("icon: {:?} bytes", icon.as_ref().map(Vec::len));
        if let (Some(icon), Some(out)) = (icon, var("OVERLAN_TEST_ICON_OUT")) {
            fs::write(out, icon).ok();
        }
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn what_is_missing_comes_in_order() {
        let mut status = Status::default();
        assert_eq!(status.missing(), Some(Missing::Keys));
        status.keys = Some(0x13);
        assert_eq!(status.missing(), Some(Missing::Firmware));
    }

    #[test]
    fn setting_up_uses_the_files_in_the_games_folder() -> std::io::Result<()> {
        let dir = temp("setup");
        let games = dir.join("games");
        let data = dir.join("data");
        fs::create_dir_all(games.join("Switch"))?;
        assert_eq!(set_up(&data, Some(&games), None, None), Ok(Setup::NeedKeys));

        fs::write(games.join("Switch").join("prod.keys"), test_keys())?;
        assert_eq!(set_up(&data, Some(&games), None, None), Ok(Setup::NeedFirmware));

        firmware_zip(&games.join("Firmware 19.0.1.zip"), 0x12)?;
        let done = set_up(&data, Some(&games), None, None);
        let Ok(Setup::Done(status)) = done else {
            panic!("not set up: {done:?}");
        };
        assert_eq!(status.missing(), None);
        assert_eq!(status.version(), Some("19.0.1"));
        // Done once, the games folder is no longer needed.
        assert!(matches!(set_up(&data, None, None, None), Ok(Setup::Done(_))));
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_firmware_newer_than_the_keys_is_refused() -> std::io::Result<()> {
        let dir = temp("newer");
        fs::write(dir.join("prod.keys"), test_keys())?;
        firmware_zip(&dir.join("Firmware 23.0.1.zip"), 0x16)?;
        assert_eq!(
            set_up(&dir.join("data"), Some(&dir), None, None),
            Err(SetupError::Firmware(FirmwareError::KeysTooOld {
                needed: 0x16,
                have: 0x13
            }))
        );
        fs::remove_dir_all(&dir)
    }

    /// Test keys whose newest generation is `newest`.
    fn keys_up_to(newest: &str) -> String {
        test_keys().replace("application_13", &format!("application_{newest}"))
    }

    #[test]
    fn setting_up_again_never_puts_older_files_back() -> std::io::Result<()> {
        let dir = temp("older");
        let games = dir.join("games");
        let data = dir.join("data");
        fs::create_dir_all(&games)?;
        // The first set-up's files, still in the games folder.
        fs::write(games.join("prod.keys"), keys_up_to("10"))?;
        firmware_zip(&games.join("Firmware 17.0.0.zip"), 0x10)?;
        assert!(matches!(
            set_up(&data, Some(&games), None, None),
            Ok(Setup::Done(_))
        ));
        // Newer ones, dropped on the window.
        let dropped = dir.join("dropped");
        fs::create_dir_all(&dropped)?;
        fs::write(dropped.join("prod.keys"), keys_up_to("13"))?;
        let firmware = dropped.join("Firmware 19.0.1.zip");
        firmware_zip(&firmware, 0x12)?;
        let newer = set_up(&data, None, Some(dropped.join("prod.keys")), Some(firmware));
        assert!(matches!(newer, Ok(Setup::Done(_))));

        let again = set_up(&data, Some(&games), None, None);
        let Ok(Setup::Done(status)) = again else {
            panic!("not set up: {again:?}");
        };
        assert_eq!(status.keys, Some(0x13));
        assert_eq!(status.version(), Some("19.0.1"));
        // The user's own pick is always taken.
        let picked = set_up(&data, None, Some(games.join("prod.keys")), None);
        assert!(picked.is_ok());
        assert_eq!(super::status(&data).keys, Some(0x10));
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn the_newest_keys_in_the_games_folder_are_used() -> std::io::Result<()> {
        let dir = temp("several");
        for (folder, newest) in [("a", "10"), ("b", "13"), ("c", "11")] {
            fs::create_dir_all(dir.join(folder))?;
            fs::write(dir.join(folder).join("prod.keys"), keys_up_to(newest))?;
        }
        let data = dir.join("data");
        assert_eq!(set_up(&data, Some(&dir), None, None), Ok(Setup::NeedFirmware));
        assert_eq!(status(&data).keys, Some(0x13));
        fs::remove_dir_all(&dir)
    }
}
