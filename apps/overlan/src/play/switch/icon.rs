//! A Switch game's own icon and version, read from the game file with the
//! user's keys: the Switch games have no covers in the collection the
//! other consoles use, but every game carries its icon.
//!
//! Both are in the romfs of the game's "control" NCA: the icon is a JPEG
//! (`icon_AmericanEnglish.dat` and one per language), the version a string
//! in `control.nacp`. See [`super::section`] for how the romfs is reached.

use std::fs::File;
use std::path::Path;

use super::keys::{self, Keys};
use super::nca::{self, Entry, FULL_HEADER_LEN};
use super::nup;
use super::section::{self, Section};

/// A real icon is far smaller.
const MAX_ICON: u64 = 512 * 1024;
/// Content type of a control NCA.
const CONTROL: u8 = 2;
/// The language looked for first.
const PREFERRED: &[u8] = b"icon_AmericanEnglish.dat";
/// Where `control.nacp` keeps the version as the game shows it.
pub(super) const DISPLAY_VERSION: (u64, u64) = (0x3060, 0x10);
/// The size of `control.nacp`.
pub(super) const CONTROL_LEN: u32 = 0x4000;

/// Why there is no icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IconError {
    /// No keys in place yet: try again once there are.
    NoKeys,
    /// The game has none this reader can reach (or the file is damaged).
    Missing,
}

/// The game's icon (JPEG bytes). Blocking: it reads the game file.
pub(crate) fn icon(data: &Path, game: &Path) -> Result<Vec<u8>, IconError> {
    if nup::is_nup(game) {
        return nup::icon(game).ok_or(IconError::Missing);
    }
    if super::unpacked::is_unpacked(game) {
        // Its icon is in the package the folder was made from.
        return Err(IconError::Missing);
    }
    let root = super::root(data);
    let keys = keys::load(&root).ok_or(IconError::NoKeys)?;
    let titles = keys::load_titles(&root);
    read(game, &keys, &titles).ok_or(IconError::Missing)
}

pub(super) fn read(game: &Path, keys: &Keys, titles: &Keys) -> Option<Vec<u8>> {
    let mut file = File::open(game).ok()?;
    let entries = nca::entries(game, &mut file).ok()?;
    let icon = control_file(&mut file, &entries, keys, titles, find_icon, None, MAX_ICON)?;
    icon.starts_with(&[0xFF, 0xD8]).then_some(icon)
}

/// The version of a game or update as it shows it ("3.0.3"), from its
/// control NCA (`file` holds `entries`).
pub(super) fn display_version(
    file: &mut File,
    entries: &[Entry],
    keys: &Keys,
    titles: &Keys,
) -> Option<String> {
    let pick = |files: &[(&[u8], u64, u64)]| files.iter().position(|(name, _, _)| *name == b"control.nacp");
    let raw = control_file(
        file,
        entries,
        keys,
        titles,
        pick,
        Some(DISPLAY_VERSION),
        DISPLAY_VERSION.1,
    )?;
    version_text(&raw)
}

/// A version as it is written in a game's files: text up to its first zero.
pub(super) fn version_text(raw: &[u8]) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let version = std::str::from_utf8(&raw[..end]).ok()?.trim();
    (!version.is_empty() && version.chars().all(|c| c.is_ascii_graphic())).then(|| version.to_owned())
}

/// A file of the romfs of the game's control NCA (see
/// [`Section::romfs_file`]).
fn control_file(
    file: &mut File,
    entries: &[Entry],
    keys: &Keys,
    titles: &Keys,
    pick: impl Fn(&[(&[u8], u64, u64)]) -> Option<usize>,
    range: Option<(u64, u64)>,
    max: u64,
) -> Option<Vec<u8>> {
    let header_key = keys.header_key()?;
    for entry in entries.iter().filter(|e| e.is_nca()) {
        let mut header = vec![0u8; FULL_HEADER_LEN];
        section::read_at(file, entry.offset, &mut header)?;
        if nca::decrypt(&header_key, &mut header).is_err() || header[0x205] != CONTROL {
            continue;
        }
        let key = section::key(&header, keys, titles, file, entries)?;
        return Section::first(file, entry, &header, &key)?.romfs_file(pick, range, max);
    }
    None
}

/// The icon in a romfs's files: the preferred language, or else any icon.
fn find_icon(files: &[(&[u8], u64, u64)]) -> Option<usize> {
    files
        .iter()
        .position(|(name, _, _)| *name == PREFERRED)
        .or_else(|| {
            files
                .iter()
                .position(|(name, _, _)| name.starts_with(b"icon_") && name.ends_with(b".dat"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preferred_icon_wins_over_others() {
        let files: [(&[u8], u64, u64); 3] = [
            (b"control.nacp", 0, 0x4000),
            (b"icon_Japanese.dat", 0x4000, 100),
            (b"icon_AmericanEnglish.dat", 0x5000, 200),
        ];
        assert_eq!(find_icon(&files), Some(2));
        assert_eq!(find_icon(&files[..2]), Some(1));
        assert_eq!(find_icon(&files[..1]), None);
    }
}
