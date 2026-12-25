//! Games kept as folders: the files of a dump instead of one package.
//!
//! Most Switch 2 dumps come this way. A program is an `exefs` folder (its
//! code, `main`, and its metadata, `main.npdm`) with its data in `romfs`
//! beside it. The game itself is in `base`, or right in its folder, and each
//! update is a whole program of its own in `updates/<version>`:
//!
//! ```text
//! Some game/
//! ├── base/{exefs, romfs}
//! └── updates/917504/{exefs, romfs}
//! ```
//!
//! Lichii opens the `main` of one of them (its loader for such folders finds
//! the data by itself). Nothing in them is encrypted, so they need no keys.
//! The data can be hundreds of thousands of files: nothing here looks into
//! `romfs`.

use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::npdm;

/// The file that starts such a game.
const MAIN: &str = "main";
const METADATA: &str = "main.npdm";
/// The folders its updates are in.
const UPDATES: [&str; 2] = ["updates", "upgrade"];
/// More versions than this in one folder are not real.
const MAX_VERSIONS: usize = 64;

/// Names of Switch 2 games by program id, from Lichii's own list: a folder
/// holds no name, and is often called something short.
const NAMES: [(u64, &str); 21] = [
    (0x0400_74A0_1BF1_2000, "Donkey Kong Bananza"),
    (0x0400_7720_1BE5_0000, "Kirby Air Riders"),
    (0x0400_B7C0_0933_A000, "Pikmin 4"),
    (0x0400_D420_1C6E_A000, "Mario Tennis Fever"),
    (0x0400_E880_25B1_A000, "Star Fox"),
    (0x0400_7EF0_1F8A_E000, "Fire Emblem: Fortune's Weave"),
    (0x0400_C3F0_0006_E000, "Mario Kart World"),
    (0x0400_8E00_1F09_8000, "Nintendo Switch Sports Resort"),
    (0x0400_A3A0_1EE4_C000, "Pok\u{e9}mon Pokopia"),
    (0x0400_41E0_212A_E000, "Fast Fusion"),
    (0x0400_57C0_2159_A000, "Nintendo Switch 2 Welcome Tour"),
    (0x0400_4860_24DE_C000, "The Legend of Zelda: Ocarina of Time"),
    (0x0400_2450_21D2_C000, "Yoshi and the Mysterious Book"),
    (0x0400_DDB0_2064_8000, "Cyberpunk 2077: Ultimate Edition"),
    (0x0400_9570_209F_8000, "Hogwarts Legacy"),
    (0x0400_1520_0002_2000, "Mario Kart 8 Deluxe"),
    (0x0400_32B0_23CA_4000, "Orbitals"),
    (0x0400_9210_25B3_2000, "Sonic Frontiers"),
    (0x0400_3F40_232D_E000, "Hyrule Warriors: Age of Imprisonment"),
    (0x0400_1510_0B51_4001, "Super Mario Bros. Wonder"),
    (0x0400_F2C0_115B_6001, "The Legend of Zelda: Tears of the Kingdom"),
];

/// The names in [`NAMES`].
#[cfg(test)]
pub(crate) fn known_titles() -> impl Iterator<Item = &'static str> {
    NAMES.iter().map(|(_, name)| *name)
}

/// What a game folder's metadata says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Program {
    /// Its program id.
    pub(crate) id: u64,
    pub(crate) switch2: bool,
}

/// Whether the game at `path` is one of these: a `main` with its metadata.
pub(crate) fn is_unpacked(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == MAIN) && path.with_file_name(METADATA).is_file()
}

/// The `main` to start of the game in `dir`, if it is one's folder: of its
/// newest version that has data, or else of the game itself.
pub(crate) fn find(dir: &Path) -> Option<PathBuf> {
    // `exefs` alone is one too, when that is what the user points at.
    let own = main_in(dir).or_else(|| main_in(&dir.join("exefs")));
    let base = || main_in(&dir.join("base").join("exefs"));
    let mut versions = versions(dir);
    versions.sort_by_key(|(version, _)| std::cmp::Reverse(*version));
    versions
        .iter()
        .find(|(_, folder)| folder.join("romfs").is_dir())
        .map(|(_, folder)| folder)
        .and_then(|folder| main_in(&folder.join("exefs")))
        .or(own)
        .or_else(base)
        .or_else(|| {
            versions
                .iter()
                .find_map(|(_, folder)| main_in(&folder.join("exefs")))
        })
}

fn main_in(exefs: &Path) -> Option<PathBuf> {
    let main = exefs.join(MAIN);
    (main.is_file() && exefs.join(METADATA).is_file()).then_some(main)
}

/// The updates in a game's folder: their version and folder.
fn versions(dir: &Path) -> Vec<(u32, PathBuf)> {
    UPDATES
        .iter()
        .filter_map(|name| fs::read_dir(dir.join(name)).ok())
        .flat_map(|entries| entries.flatten().take(MAX_VERSIONS))
        .filter_map(|entry| {
            let version = entry.file_name().to_str()?.parse().ok()?;
            Some((version, entry.path()))
        })
        .collect()
}

/// The version of the update `main` belongs to (0 for the game itself).
pub(crate) fn version(main: &Path) -> u32 {
    let folder = main.parent().and_then(Path::parent);
    let updates = folder.and_then(Path::parent).and_then(Path::file_name);
    if !updates.is_some_and(|name| UPDATES.iter().any(|known| name.eq_ignore_ascii_case(known))) {
        return 0;
    }
    folder
        .and_then(Path::file_name)
        .and_then(|name| name.to_str()?.parse().ok())
        .unwrap_or(0)
}

/// The game's own folder, which holds `main` somewhere below.
pub(crate) fn folder(main: &Path) -> &Path {
    let up = |path: &Path, names: &[&str]| -> bool {
        path.file_name()
            .is_some_and(|name| names.iter().any(|known| name.eq_ignore_ascii_case(known)))
    };
    let Some(mut folder) = main.parent() else {
        return main;
    };
    if up(folder, &["exefs"]) {
        folder = folder.parent().unwrap_or(folder);
    }
    if version(main) != 0 {
        // `<game>/updates/<version>`
        folder = folder.parent().and_then(Path::parent).unwrap_or(folder);
    } else if up(folder, &["base"]) {
        folder = folder.parent().unwrap_or(folder);
    }
    folder
}

/// What the metadata beside `main` says (blocking: it reads a small file).
pub(crate) fn read(main: &Path) -> Option<Program> {
    let mut metadata = Vec::new();
    File::open(main.with_file_name(METADATA))
        .ok()?
        .take(npdm::MAX_LEN)
        .read_to_end(&mut metadata)
        .ok()?;
    Some(Program {
        id: npdm::program_id(&metadata)?,
        switch2: npdm::is_switch2(&metadata)?,
    })
}

/// The game's name: the one its id is known by, or its folder's without what
/// says that it is an update.
pub(crate) fn title(main: &Path) -> String {
    if let Some(program) = read(main)
        && let Some((_, name)) = NAMES.iter().find(|(id, _)| *id == program.id)
    {
        return (*name).to_owned();
    }
    let folder = folder(main).file_name().unwrap_or_default().to_string_lossy();
    let title = crate::play::library::clean_title(&folder);
    let mut words: Vec<&str> = title.split_whitespace().collect();
    while words.len() > 1 && words.last().is_some_and(|word| says_version(word)) {
        words.pop();
    }
    words.join(" ")
}

/// "update", "v1.8.0", "1.8.0": not part of a name.
fn says_version(word: &str) -> bool {
    let word = word.to_lowercase();
    if ["update", "updated", "base", "exefs"].contains(&word.as_str()) {
        return true;
    }
    let number = word.strip_prefix('v').unwrap_or(&word);
    (number.contains('.') || number.len() < word.len())
        && !number.is_empty()
        && number
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io;

    use super::*;

    /// A program in `folder`, with data unless `bare`.
    pub(crate) fn program(folder: &Path, switch2: bool, bare: bool) -> io::Result<()> {
        fs::create_dir_all(folder.join("exefs"))?;
        fs::write(folder.join("exefs").join(MAIN), b"NSO0")?;
        fs::write(folder.join("exefs").join(METADATA), npdm::tests::npdm(switch2))?;
        if !bare {
            fs::create_dir_all(folder.join("romfs"))?;
            fs::write(folder.join("romfs").join("main"), b"not a program")?;
        }
        Ok(())
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-unpacked-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_newest_version_with_data_is_the_one_to_start() -> io::Result<()> {
        let dir = temp("versions");
        let game = dir.join("Some game 1.8.0");
        program(&game.join("base"), true, false)?;
        let base = game.join("base").join("exefs").join("main");
        assert_eq!(find(&game), Some(base.clone()));
        assert_eq!((folder(&base), version(&base)), (game.as_path(), 0));
        program(&game.join("updates").join("65536"), true, false)?;
        program(&game.join("updates").join("917504"), true, false)?;
        // One without data would start and find nothing.
        program(&game.join("updates").join("983040"), true, true)?;
        fs::create_dir_all(game.join("updates").join("old"))?;
        let newest = game.join("updates").join("917504").join("exefs").join("main");
        assert_eq!(find(&game), Some(newest.clone()));
        assert_eq!((folder(&newest), version(&newest)), (game.as_path(), 917_504));
        assert!(is_unpacked(&newest));
        assert!(!is_unpacked(&game.join("base").join("romfs").join("main")));
        fs::remove_dir_all(dir)
    }

    /// Looks at the games folder in `OVERLAN_TEST_GAMES` as the library does.
    #[test]
    #[ignore = "needs a real game kept as a folder"]
    #[allow(clippy::print_stdout)] // a report for the person running it
    fn real_folder() {
        let Some(root) = std::env::var_os("OVERLAN_TEST_GAMES").map(PathBuf::from) else {
            panic!("set OVERLAN_TEST_GAMES");
        };
        let begun = std::time::Instant::now();
        let none = std::collections::BTreeMap::new();
        for game in crate::play::library::scan(&root, None, &none, &std::collections::BTreeSet::new()) {
            println!(
                "{} | {:?} | version {} | needs keys: {} | {}",
                game.title,
                game.console,
                version(&game.path),
                game.needs_switch_files(),
                game.path.display()
            );
        }
        println!("in {:?}", begun.elapsed());
    }

    #[test]
    fn only_the_program_is_enough() -> io::Result<()> {
        let dir = temp("exefs");
        let game = dir.join("Some game");
        program(&game, false, false)?;
        let main = game.join("exefs").join("main");
        // The game's folder, or `exefs` itself.
        assert_eq!(find(&game), Some(main.clone()));
        assert_eq!(find(&game.join("exefs")), Some(main.clone()));
        assert_eq!(folder(&main), game);
        assert_eq!(find(&dir), None, "the folder above is no game");
        assert_eq!(find(&game.join("romfs")), None);
        assert_eq!(read(&main).map(|program| program.switch2), Some(false));
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_game_is_named_by_its_id_or_its_folder() -> io::Result<()> {
        let dir = temp("names");
        for (folder, name) in [
            ("Some game 1.8.0 update", "Some game"),
            ("Some game v2 [0400]", "Some game"),
            ("Persona 5", "Persona 5"),
            ("1.8.0", "1.8.0"),
        ] {
            program(&dir.join(folder), true, false)?;
            assert_eq!(title(&dir.join(folder).join("exefs").join("main")), name);
        }
        let main = dir.join("Persona 5").join("exefs").join("main");
        fs::write(
            main.with_file_name(METADATA),
            npdm::tests::with_id(true, 0x0400_C3F0_0006_E000),
        )?;
        assert_eq!(title(&main), "Mario Kart World");
        fs::remove_dir_all(dir)
    }
}
