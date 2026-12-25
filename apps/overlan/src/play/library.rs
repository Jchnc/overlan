//! The user's games: found by scanning their games folder.
//!
//! A game is any file with a known extension (see [`Console`]). Titles come
//! from the file name without the usual dump tags ("(USA)", "[!]"…).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::archive::{self, Inside};
use super::catalog::{Console, Together};
use super::disc;
use super::players::{self, Players};
use super::switch::content::{self, Extras};
use super::switch::{self, unpacked};

/// How deep the scan goes into sub-folders.
const MAX_DEPTH: usize = 4;
/// Stop after this many games (a mistaken folder like the whole disk).
const MAX_GAMES: usize = 5000;

/// One game file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Game {
    pub(crate) path: PathBuf,
    pub(crate) title: String,
    pub(crate) console: Console,
    pub(crate) size: u64,
    /// How it is played together (most games: as their console is).
    pub(crate) together: Together,
    /// The game inside, when `path` is a `.zip` or `.7z` archive (unpacked
    /// before playing, see [`archive`]).
    pub(crate) archive: Option<Inside>,
    /// How many players it takes.
    pub(crate) players: Players,
    /// A Switch game's update and DLCs (see [`content`]); `None` for other
    /// consoles and Switch games that could not be read.
    pub(crate) extras: Option<Extras>,
    /// A Switch game that runs in Lichii instead of Ryubing: the user chose
    /// it, or nothing else opens its file.
    pub(crate) lichii: bool,
}

impl Game {
    /// The console whose emulator runs it: its own, but for a Switch game in
    /// Lichii, the Switch 2's.
    pub(crate) fn runs_on(&self) -> Console {
        if self.lichii && self.console == Console::Switch && Self::HAS_LICHII {
            Console::Switch2
        } else {
            self.console
        }
    }

    const HAS_LICHII: bool = cfg!(windows);

    /// Whether the user can pick the emulator: a Switch game Ryubing opens
    /// too.
    pub(crate) fn picks_emulator(&self) -> bool {
        Self::HAS_LICHII && self.console == Console::Switch && !switch::opens_without_keys(&self.path)
    }

    /// Picks Lichii, or Ryubing, for it.
    pub(crate) fn pick_lichii(&mut self, lichii: bool) {
        self.lichii = lichii || switch::opens_without_keys(&self.path);
        self.together = self.runs_on().together();
    }

    /// Whether it needs the user's Switch keys and system software to start.
    pub(crate) fn needs_switch_files(&self) -> bool {
        self.console.is_switch() && !switch::opens_without_keys(&self.path)
    }

    /// The most players the game takes (what its room waits for).
    pub(crate) fn max_players(&self) -> u8 {
        self.players.max(self.runs_on())
    }

    /// The most players on one shared screen, the host included.
    pub(crate) fn share_players(&self) -> u8 {
        self.players.screen(self.runs_on())
    }

    /// The key the user's own number of players for this game is kept under.
    pub(crate) fn choice_key(&self) -> String {
        players::choice_key(self.console, &self.title)
    }

    /// The file to start: the game itself, or the one unpacked from its
    /// archive (`None` until it is unpacked).
    pub(crate) fn playable(&self, data: &Path) -> Option<PathBuf> {
        match &self.archive {
            None => Some(self.path.clone()),
            Some(inside) => archive::unpacked(data, &self.path, inside),
        }
    }
}

/// Finds the games under `root` (blocking: run it off the UI thread),
/// sorted by console and title. `choices` are the numbers of players the
/// user set and `lichii` the Switch games they picked Lichii for, by
/// [`Game::choice_key`]. Switch updates and DLCs are joined to their games,
/// read with the keys in `data` (the app's data folder).
pub(crate) fn scan(
    root: &Path,
    data: Option<&Path>,
    choices: &BTreeMap<String, u8>,
    lichii: &BTreeSet<String>,
) -> Vec<Game> {
    let mut games = Vec::new();
    match unpacked::find(root) {
        // The folder chosen is a game itself.
        Some(main) => games.push(unpacked_game(main)),
        None => visit(root, 0, &mut games),
    }
    content::sort_out(&mut games, data);
    for game in &mut games {
        let stem = if unpacked::is_unpacked(&game.path) {
            game.title.clone().into()
        } else {
            game.path.file_stem().unwrap_or_default().to_string_lossy()
        };
        let chosen = choices.get(&game.choice_key()).copied();
        game.players = Players::of(game.console, &stem, chosen);
        if game.console == Console::Switch {
            game.pick_lichii(lichii.contains(&game.choice_key()));
        }
    }
    games.sort_by_key(|g| (g.console, g.title.to_lowercase()));
    games
}

fn visit(dir: &Path, depth: usize, games: &mut Vec<Game>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if games.len() >= MAX_GAMES {
            return;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        // Links are only followed to a game kept as a folder (how one is added
        // without copying it), so a scan never goes in circles.
        if !hidden && (kind.is_dir() || kind.is_symlink() && path.is_dir()) {
            if let Some(main) = unpacked::find(&path) {
                games.push(unpacked_game(main));
                continue;
            }
            if kind.is_symlink() {
                continue;
            }
        }
        if kind.is_dir() {
            if depth < MAX_DEPTH && !hidden {
                visit(&path, depth + 1, games);
            }
            continue;
        }
        let stem = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if archive::is_archive(&path) {
            if let Some(inside) = archive::inspect(&path) {
                games.push(Game {
                    title: clean_title(&stem),
                    console: inside.console,
                    size: inside.size,
                    together: inside.console.together(),
                    archive: Some(inside),
                    players: Players::default(),
                    extras: None,
                    lichii: false,
                    path,
                });
            }
            continue;
        }
        let Some(console) = console_of(&path) else {
            continue;
        };
        let size = std::fs::metadata(overlan_lobby::content_file(&path))
            .map(|m| m.len())
            .unwrap_or_default();
        games.push(Game {
            title: title_of(&path, console, &stem),
            path,
            console,
            size,
            together: console.together(),
            archive: None,
            players: Players::default(),
            extras: None,
            lichii: false,
        });
    }
}

/// The game that starts with `main`, kept as a folder: a Switch one until its
/// metadata is read (see [`content::sort_out`]).
fn unpacked_game(main: PathBuf) -> Game {
    Game {
        title: unpacked::title(&main),
        console: Console::Switch,
        size: fs::metadata(&main).map(|m| m.len()).unwrap_or_default(),
        together: Console::Switch.together(),
        archive: None,
        players: Players::default(),
        extras: None,
        lichii: false,
        path: main,
    }
}

/// The console of a game file (not an archive) from its extension, looking
/// inside the disc images several consoles share (blocking: it may read
/// the disc's header).
pub(crate) fn console_of(path: &Path) -> Option<Console> {
    let by_extension = path
        .extension()
        .and_then(|e| e.to_str())
        .and_then(Console::for_extension)?;
    Some(disc::console(path, by_extension))
}

/// The title to show for a game file: its name without dump tags, or, for
/// the consoles whose games say their own name (a PSP's `PARAM.SFO`, a Wii
/// disc's header), that name when the file's is no help (`EBOOT`, or only
/// the game's ID).
fn title_of(path: &Path, console: Console, stem: &str) -> String {
    let named = clean_title(stem);
    let own = match console {
        Console::Psp => disc::psp_title(path),
        Console::Wii if is_game_id(stem) => disc::nintendo_title(path),
        _ => None,
    };
    own.unwrap_or(named)
}

/// Whether a file name is only a Wii game's ID (`RMCE01`).
fn is_game_id(stem: &str) -> bool {
    stem.len() == 6 && stem.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// A game's name from its file name: no bracketed tags, no underscores, no
/// dashes left at its ends by a dropped tag.
pub(crate) fn clean_title(stem: &str) -> String {
    let mut title = String::with_capacity(stem.len());
    let mut depth = 0usize;
    for c in stem.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '_' if depth == 0 => title.push(' '),
            _ if depth == 0 => title.push(c),
            _ => {}
        }
    }
    let mut words: Vec<_> = title.split_whitespace().collect();
    while words.last() == Some(&"-") {
        words.pop();
    }
    let title = words
        .into_iter()
        .skip_while(|w| *w == "-")
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() { stem.to_owned() } else { title }
}

/// The local copy of a game a friend offers: same console and size, then
/// the same fingerprint (blocking: it reads the candidates, and unpacks an
/// archived one into `data` to look inside).
///
/// # Errors
///
/// None was found, but one that could be it cannot be unpacked.
pub(crate) fn find_copy<'a>(
    games: &'a [Game],
    console: Option<Console>,
    size: u64,
    fingerprint: &str,
    data: &Path,
) -> std::io::Result<Option<&'a Game>> {
    let mut failed = None;
    let found = games
        .iter()
        .filter(|g| g.size == size && console.is_none_or(|c| c == g.console))
        .find(|g| {
            let file = match &g.archive {
                None => Some(g.path.clone()),
                Some(inside) => archive::unpack(data, &g.path, inside)
                    .map_err(|error| {
                        tracing::warn!(%error, archive = %g.path.display(), "cannot unpack to compare");
                        failed = Some(error);
                    })
                    .ok(),
            };
            file.is_some_and(|file| overlan_lobby::fingerprint(&file).is_ok_and(|f| f == fingerprint))
        });
    match failed {
        Some(error) if found.is_none() => Err(error),
        _ => Ok(found),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_lose_their_tags() {
        assert_eq!(clean_title("Super Mario Kart (USA) [!]"), "Super Mario Kart");
        assert_eq!(
            clean_title("Pokemon_-_Emerald_Version_(U)"),
            "Pokemon - Emerald Version"
        );
        assert_eq!(clean_title("(Unl)"), "(Unl)");
        // The dashes that stood between dropped tags go too, not the title's own.
        assert_eq!(
            clean_title("[0100152000022000] - (v3) - Mario Kart 8 Deluxe - [US]"),
            "Mario Kart 8 Deluxe"
        );
        assert_eq!(
            clean_title("Spider-Man - Web of Fire"),
            "Spider-Man - Web of Fire"
        );
        assert_eq!(clean_title("[a] - [b]"), "[a] - [b]");
    }

    #[test]
    fn a_scan_knows_each_games_players_and_the_users_choices() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("overlan-library-players-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        fs::write(root.join("Contra (USA).nes"), b"a")?;
        fs::write(root.join("Gauntlet II (USA).nes"), b"b")?;
        fs::write(root.join("Homebrew Thing.nes"), b"c")?;
        let choices = BTreeMap::from([("nes/gauntletii".to_owned(), 3)]);
        let games = scan(&root, None, &choices, &BTreeSet::new());
        let players: Vec<_> = games
            .iter()
            .map(|g| (g.title.as_str(), g.max_players(), g.players.is_exact()))
            .collect();
        assert_eq!(
            players,
            [
                ("Contra", 2, true),
                ("Gauntlet II", 3, true),
                ("Homebrew Thing", 4, false)
            ]
        );
        fs::remove_dir_all(&root)
    }

    #[cfg(windows)]
    #[test]
    fn a_switch_game_runs_in_the_emulator_picked_for_it() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("overlan-library-lichii-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        for name in ["Kart.nsp", "Smash.nsp", "Packed.nup", "Mario.nes"] {
            fs::write(root.join(name), b"x")?;
        }
        let picked = BTreeSet::from(["switch/kart".to_owned(), "nes/mario".to_owned()]);
        let games = scan(&root, None, &BTreeMap::new(), &picked);
        let of = |title: &str| {
            games
                .iter()
                .find(|game| game.title == title)
                .unwrap_or_else(|| panic!("{title}"))
        };
        assert_eq!(of("Kart").choice_key(), "switch/kart");
        assert_eq!(of("Kart").runs_on(), Console::Switch2);
        assert_eq!(of("Kart").together, Together::Share);
        assert_eq!(of("Kart").max_players(), 4, "those of one shared screen");
        assert_eq!(of("Smash").max_players(), 8);
        assert!(of("Kart").picks_emulator());
        assert_eq!(of("Smash").runs_on(), Console::Switch);
        // Only Lichii opens it, so there is nothing to pick.
        assert_eq!(of("Packed").console, Console::Switch);
        assert_eq!(of("Packed").runs_on(), Console::Switch2);
        assert!(!of("Packed").picks_emulator() && !of("Packed").needs_switch_files());
        assert_eq!(of("Mario").runs_on(), Console::Nes);
        fs::remove_dir_all(&root)
    }

    #[test]
    fn scanning_finds_known_games_in_sub_folders() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("overlan-library-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("SNES"))?;
        fs::create_dir_all(root.join(".hidden"))?;
        fs::write(root.join("SNES").join("Zelda (USA).sfc"), b"zelda")?;
        fs::write(root.join("Emerald.gba"), b"emerald")?;
        fs::write(root.join("notes.txt"), b"x")?;
        fs::write(root.join(".hidden").join("Secret.nes"), b"x")?;
        let games = scan(&root, None, &BTreeMap::new(), &BTreeSet::new());
        let found: Vec<_> = games.iter().map(|g| (g.title.as_str(), g.console)).collect();
        assert_eq!(found, vec![("Zelda", Console::Snes), ("Emerald", Console::Gba)]);

        let print = overlan_lobby::fingerprint(&root.join("Emerald.gba"))?;
        assert_eq!(
            find_copy(&games, Some(Console::Gba), 7, &print, &root)?.map(|g| g.title.as_str()),
            Some("Emerald")
        );
        assert!(find_copy(&games, Some(Console::Gba), 8, &print, &root)?.is_none());
        assert!(find_copy(&games, Some(Console::Snes), 7, &print, &root)?.is_none());
        // A copy that cannot be looked at is not "you do not have it".
        let broken = Game {
            path: root.join("Broken.zip"),
            archive: Some(archive::Inside {
                console: Console::Snes,
                entry: "Kart.sfc".into(),
                size: 7,
            }),
            console: Console::Snes,
            size: 7,
            ..games[0].clone()
        };
        fs::write(&broken.path, b"not a zip")?;
        assert!(find_copy(&[broken], Some(Console::Snes), 7, &print, &root).is_err());
        fs::remove_dir_all(&root)
    }
}
