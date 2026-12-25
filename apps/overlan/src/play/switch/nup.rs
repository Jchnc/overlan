//! NUP files (`.nup`), the container Lichii packs a game of the user's into:
//! its program, its data, and with them its updates and DLCs. Nothing in it
//! is encrypted, so it says what it is without keys.
//!
//! A header (`NUP\x01`) points at a table that starts with one record per
//! package (the game, an update, a DLC). Each record points at a list of
//! facts about it, as type, length and value: the program's metadata, the
//! icon, the version. Only those are read here. Files written by the first
//! versions of the format number the facts one lower, which their program's
//! metadata gives away.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use super::{icon, npdm};

/// The extension of these files.
const EXTENSION: &str = "nup";
const HEADER_LEN: usize = 0x80;
const TABLE_HEADER_LEN: usize = 0x30;
const PACKAGE_LEN: usize = 0x40;
/// A game with its updates and DLCs has far fewer.
const MAX_PACKAGES: u32 = 256;
const MAX_FACTS: usize = 64;
const FACT_HEADER_LEN: u64 = 8;
/// Bigger than a real icon or program metadata.
const MAX_VALUE: u32 = 4 * 1024 * 1024;

/// Package kinds.
const BASE: u8 = 0;
const UPDATE: u8 = 1;
/// Fact types.
const PROGRAM: u16 = 1;
const CONTROL: u16 = 2;
const ICON: u16 = 3;
const VERSION: u16 = 4;

/// What a NUP file says about its game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Nup {
    /// The game's title id.
    pub(super) id: u64,
    /// The newest version packed in it.
    pub(super) version: u32,
    /// That version as the game shows it.
    pub(super) version_name: Option<String>,
    /// Its program is a Switch 2 one.
    pub(super) switch2: bool,
}

/// Whether `path` is one by its name. Only Lichii opens them.
pub(crate) fn is_nup(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case(EXTENSION))
}

/// One package's record.
struct Package {
    id: u64,
    version: u32,
    kind: u8,
    facts: u64,
    facts_len: u64,
}

/// One fact: its type (as the current format numbers it), where its value is
/// and how long.
#[derive(Clone, Copy)]
struct Fact {
    kind: u16,
    at: u64,
    len: u32,
}

/// Reads what `path` holds; `None` when it is not a readable NUP.
pub(super) fn read(path: &Path) -> Option<Nup> {
    let mut file = File::open(path).ok()?;
    let packages = packages(&mut file)?;
    let mut nup = Nup {
        id: packages
            .iter()
            .find(|package| package.kind == BASE)
            .or(packages.first())?
            .id,
        ..Nup::default()
    };
    let mut newest = None;
    for package in &packages {
        let facts = facts(&mut file, package);
        for fact in facts.iter().filter(|fact| fact.kind == PROGRAM) {
            let program = value(&mut file, *fact)?;
            nup.switch2 |= npdm::is_switch2(&program) == Some(true);
        }
        if matches!(package.kind, BASE | UPDATE) && newest.is_none_or(|seen| package.version >= seen) {
            newest = Some(package.version);
            nup.version = package.version;
            nup.version_name = version_name(&mut file, &facts);
        }
    }
    Some(nup)
}

/// The game's icon, as the file holds it.
pub(super) fn icon(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let packages = packages(&mut file)?;
    packages.iter().find_map(|package| {
        let fact = facts(&mut file, package)
            .into_iter()
            .find(|fact| fact.kind == ICON && fact.len > 0)?;
        value(&mut file, fact)
    })
}

fn packages(file: &mut File) -> Option<Vec<Package>> {
    let head = bytes(file, 0, HEADER_LEN)?;
    if head.get(..4)? != b"NUP\x01" {
        return None;
    }
    let table = u64_at(&head, 0x08)?;
    let table_head = bytes(file, table, TABLE_HEADER_LEN)?;
    if table_head.get(..4)? != b"TOC\x01" {
        return None;
    }
    let count = u32_at(&table_head, 0x04)?;
    if !(1..=MAX_PACKAGES).contains(&count) {
        return None;
    }
    let records = bytes(
        file,
        table.checked_add(TABLE_HEADER_LEN as u64)?,
        usize::try_from(count).ok()? * PACKAGE_LEN,
    )?;
    records
        .as_chunks::<PACKAGE_LEN>()
        .0
        .iter()
        .map(|record| {
            Some(Package {
                id: u64_at(record, 0x00)?,
                version: u32_at(record, 0x14)?,
                kind: *record.get(0x18)?,
                facts: u64_at(record, 0x20)?,
                facts_len: u64::from(u32_at(record, 0x28)?),
            })
        })
        .collect()
}

/// The facts of a package, up to the first that does not fit.
fn facts(file: &mut File, package: &Package) -> Vec<Fact> {
    let mut found = Vec::new();
    let Some(end) = package.facts.checked_add(package.facts_len) else {
        return found;
    };
    let mut at = package.facts;
    let mut older = false;
    while found.len() < MAX_FACTS && package.facts != 0 && at.saturating_add(FACT_HEADER_LEN) <= end {
        let Some(head) = bytes(file, at, 8) else { break };
        let (Some(kind), Some(len)) = (u16_at(&head, 0), u32_at(&head, 4)) else {
            break;
        };
        at += FACT_HEADER_LEN;
        if at.saturating_add(u64::from(len)) > end {
            break;
        }
        // The program's metadata is type 1 (0 in the first files).
        older |= kind == 0 && bytes(file, at, 4).as_deref() == Some(b"META");
        found.push(Fact { kind, at, len });
        at += u64::from(len);
    }
    if older {
        for fact in &mut found {
            // Some of them already had the control data under its number.
            if !(fact.kind == CONTROL && fact.len == icon::CONTROL_LEN) {
                fact.kind = fact.kind.saturating_add(1);
            }
        }
    }
    found
}

/// The version as the game shows it: written out, or in its control data.
fn version_name(file: &mut File, facts: &[Fact]) -> Option<String> {
    let find = |kind| facts.iter().copied().find(|fact| fact.kind == kind);
    if let Some(text) = find(VERSION)
        .filter(|fact| fact.len <= 64)
        .and_then(|fact| value(file, fact))
        .and_then(|raw| icon::version_text(&raw))
    {
        return Some(text);
    }
    let control = find(CONTROL).filter(|fact| fact.len == icon::CONTROL_LEN)?;
    let (at, len) = icon::DISPLAY_VERSION;
    icon::version_text(&bytes(file, control.at + at, usize::try_from(len).ok()?)?)
}

fn value(file: &mut File, fact: Fact) -> Option<Vec<u8>> {
    if fact.len > MAX_VALUE {
        return None;
    }
    bytes(file, fact.at, usize::try_from(fact.len).ok()?)
}

fn bytes(file: &mut File, at: u64, len: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; len];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(&mut out).ok()?;
    Some(out)
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A package: its title id, version, kind and facts (type and value).
    type Made = (u64, u32, u8, Vec<(u16, Vec<u8>)>);

    /// A NUP of packages.
    pub(in crate::play::switch) fn nup(packages: &[Made]) -> Vec<u8> {
        let table = HEADER_LEN;
        let mut facts_at = table + TABLE_HEADER_LEN + packages.len() * PACKAGE_LEN;
        let mut records = Vec::new();
        let mut blobs = Vec::new();
        for (id, version, kind, facts) in packages {
            let blob: Vec<u8> = facts
                .iter()
                .flat_map(|(kind, value)| {
                    let mut fact = kind.to_le_bytes().to_vec();
                    fact.extend([0, 0]);
                    fact.extend(u32::try_from(value.len()).unwrap_or(0).to_le_bytes());
                    fact.extend(value);
                    fact
                })
                .collect();
            let mut record = vec![0u8; PACKAGE_LEN];
            record[..8].copy_from_slice(&id.to_le_bytes());
            record[0x14..0x18].copy_from_slice(&version.to_le_bytes());
            record[0x18] = *kind;
            record[0x20..0x28].copy_from_slice(&(facts_at as u64).to_le_bytes());
            record[0x28..0x2C].copy_from_slice(&u32::try_from(blob.len()).unwrap_or(0).to_le_bytes());
            facts_at += blob.len();
            records.extend(record);
            blobs.extend(blob);
        }
        let mut out = vec![0u8; HEADER_LEN];
        out[..4].copy_from_slice(b"NUP\x01");
        out[0x08..0x10].copy_from_slice(&(table as u64).to_le_bytes());
        let mut head = vec![0u8; TABLE_HEADER_LEN];
        head[..4].copy_from_slice(b"TOC\x01");
        head[4..8].copy_from_slice(&u32::try_from(packages.len()).unwrap_or(0).to_le_bytes());
        out.extend(head);
        out.extend(records);
        out.extend(blobs);
        out
    }

    fn written(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("overlan-nup-{name}-{}.nup", std::process::id()));
        std::fs::write(&path, bytes).unwrap_or_else(|error| panic!("{error}"));
        path
    }

    const GAME: u64 = 0x0400_1234_5678_A000;

    #[test]
    fn a_nup_tells_its_game_its_console_and_its_newest_version() {
        let file = nup(&[
            (
                GAME,
                0,
                BASE,
                vec![
                    (PROGRAM, npdm::tests::npdm(true)),
                    (VERSION, b"1.0.0".to_vec()),
                    (ICON, b"\xFF\xD8picture".to_vec()),
                ],
            ),
            (GAME | 0x800, 0x1_0000, UPDATE, vec![(VERSION, b"1.1.0".to_vec())]),
            (GAME + 0x1001, 0x9_0000, 2, Vec::new()),
        ]);
        let path = written("game", &file);
        assert_eq!(
            read(&path),
            Some(Nup {
                id: GAME,
                version: 0x1_0000,
                version_name: Some("1.1.0".into()),
                switch2: true,
            })
        );
        assert_eq!(icon(&path).as_deref(), Some(&b"\xFF\xD8picture"[..]));
        // Cut anywhere, it is read as far as it goes and nothing breaks.
        for cut in 0..file.len() {
            let short = written("cut", &file[..cut]);
            let _ = (read(&short), icon(&short));
            let _ = std::fs::remove_file(short);
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_first_files_numbered_the_facts_one_lower() {
        let file = nup(&[(
            GAME,
            0,
            BASE,
            vec![
                (PROGRAM - 1, npdm::tests::npdm(true)),
                (ICON - 1, b"\xFF\xD8old".to_vec()),
                (VERSION - 1, b"2.0".to_vec()),
            ],
        )]);
        let path = written("older", &file);
        let nup = read(&path).unwrap_or_default();
        assert_eq!((nup.switch2, nup.version_name.as_deref()), (true, Some("2.0")));
        assert_eq!(icon(&path).as_deref(), Some(&b"\xFF\xD8old"[..]));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_switch_program_in_a_nup_is_no_switch_2_game() {
        let file = nup(&[(GAME, 0, BASE, vec![(PROGRAM, npdm::tests::npdm(false))])]);
        let path = written("switch", &file);
        assert_eq!(read(&path).map(|nup| nup.switch2), Some(false));
        let _ = std::fs::remove_file(&path);
        assert_eq!(read(&path), None);
    }
}
