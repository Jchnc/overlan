//! Adding games to the library from files the user drops on the window (or
//! picks): finding out what each file is, copying the games into the games
//! folder and handing the console files (Switch keys and firmware, a BIOS)
//! to their own set-up.
//!
//! - Folders are looked through; `.zip` and `.7z` archives are looked into.
//! - A game is copied (never moved) to `<games>/<console folder>/`; a disc
//!   kept as a `.cue` with its tracks gets a folder of its own, so the
//!   tracks stay next to their sheet.
//! - A Switch 2 game kept as a folder (see [`unpacked`]) is not copied: it can
//!   be hundreds of thousands of files. The games folder gets a link to it.
//! - A game already in the library (same file name and size) is skipped.
//! - Every file is written under a temporary name and renamed when
//!   complete, so a half-copied game never shows up in the library; a
//!   cue sheet is written after its tracks.
//! - Copying can be cancelled between two blocks of a file; what was not
//!   finished is removed (at the next copy, when the app was closed).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::archive;
use super::bios::{self, BiosError};
use super::catalog::Console;
use super::library::{clean_title, console_of};
use super::switch::firmware;
use super::switch::keys::{self, KeysError};
use super::switch::{self, Setup, SetupError, link, unpacked};

/// How deep dropped folders are looked through.
const MAX_DEPTH: usize = 8;
/// The most files one drop looks at.
const MAX_FILES: usize = 10_000;
/// The block copied between two looks at the cancel flag.
const BLOCK: usize = 1024 * 1024;
/// Added to a file's name while it is being copied.
const PARTIAL: &str = ".overlan-part";
/// A temporary file untouched for this long is no copy in progress.
const STALE: Duration = Duration::from_secs(60);

/// Why a dropped file was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Not a game of a console Overlan plays.
    NotAGame,
    /// A disc track (`.bin`) without the `.cue` sheet that lists it.
    LooseTrack,
    /// A `.cue` sheet with a track that is not next to it.
    MissingTrack,
    /// An archive with no game Overlan knows inside.
    ArchiveNoGame,
    /// A `title.keys` without the `prod.keys` it goes with.
    TitleKeysAlone,
    /// The file could not be read.
    Unreadable,
}

/// What a dropped file turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    /// A game: its files, the one to start last (a cue sheet's tracks
    /// first).
    Game {
        console: Console,
        files: Vec<PathBuf>,
    },
    /// A game kept as a folder: the file that starts it.
    Unpacked(PathBuf),
    SwitchKeys(PathBuf),
    TitleKeys(PathBuf),
    Firmware(PathBuf),
    Bios(Console, PathBuf),
    Skipped(PathBuf, Reason),
}

/// One game to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Copy {
    pub(crate) title: String,
    pub(crate) console: Console,
    /// Source and destination of each file, the one to start last.
    pub(crate) files: Vec<(PathBuf, PathBuf)>,
    pub(crate) bytes: u64,
}

/// One game that stays where it is, with a link in the games folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub(crate) title: String,
    pub(crate) console: Console,
    /// The game's folder.
    pub(crate) folder: PathBuf,
    /// The folder of the games folder its link goes in.
    pub(crate) shelf: PathBuf,
}

/// What a drop will do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) copies: Vec<Copy>,
    pub(crate) links: Vec<Link>,
    /// Games already in the library, by title.
    pub(crate) duplicates: Vec<String>,
    /// Files not added, by name, and why.
    pub(crate) skipped: Vec<(String, Reason)>,
    pub(crate) keys: Option<PathBuf>,
    pub(crate) titles: Option<PathBuf>,
    pub(crate) firmware: Option<PathBuf>,
    pub(crate) bios: Vec<(Console, PathBuf)>,
}

/// How far copying is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Progress {
    pub(crate) copied: u64,
    pub(crate) total: u64,
    /// The game being copied (from 1) and how many there are.
    pub(crate) game: usize,
    pub(crate) games: usize,
    /// Games copied completely so far.
    pub(crate) added: usize,
    /// Its title (or what is being done when nothing is copied yet).
    pub(crate) current: String,
}

impl Progress {
    /// Done so far, from 0 to 1.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub(crate) fn fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.copied as f64 / self.total as f64).clamp(0.0, 1.0) as f32
        }
    }
}

/// What a drop came to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Report {
    /// Games copied: title and console.
    pub(crate) added: Vec<(String, Console)>,
    pub(crate) duplicates: Vec<String>,
    pub(crate) skipped: Vec<(String, Reason)>,
    /// Games that could not be copied: title and the error.
    pub(crate) failed: Vec<(String, String)>,
    /// The user stopped the copy.
    pub(crate) cancelled: bool,
    /// BIOS files added (console and how it went).
    pub(crate) bios: Vec<(Console, Result<usize, BiosError>)>,
    /// The Switch keys and firmware, when some were dropped.
    pub(crate) switch: Option<Result<Setup, SetupError>>,
    /// A `title.keys` was added.
    pub(crate) titles: bool,
}

impl Report {
    /// Nothing went wrong or was left out: a short note is enough.
    pub(crate) fn clean(&self) -> bool {
        self.skipped.is_empty()
            && self.failed.is_empty()
            && !self.cancelled
            && self.bios.iter().all(|(_, r)| r.is_ok())
            && !matches!(
                &self.switch,
                Some(Err(_) | Ok(Setup::NeedKeys | Setup::NeedFirmware))
            )
    }
}

/// The default games folder: `Documents/Overlan/<name>`.
pub(crate) fn default_root(name: &str) -> Option<PathBuf> {
    let documents = directories::UserDirs::new()?.document_dir()?.to_path_buf();
    Some(documents.join("Overlan").join(name))
}

/// The files of a drop: the files given and those in the folders given
/// (hidden ones left out).
pub(crate) fn gather(dropped: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for path in dropped {
        if path.is_dir() {
            walk(path, 0, &mut files);
        } else if unpacked::is_unpacked(path) {
            // The `main` of a game's folder: the newest of that game.
            files.extend(unpacked::find(unpacked::folder(path)));
        } else {
            files.push(path.clone());
        }
        if files.len() >= MAX_FILES {
            files.truncate(MAX_FILES);
            break;
        }
    }
    files
}

fn walk(dir: &Path, depth: usize, files: &mut Vec<PathBuf>) {
    // One game: what is in its folder is nobody else's business.
    if let Some(main) = unpacked::find(dir) {
        files.push(main);
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        if files.len() >= MAX_FILES {
            return;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                if depth < MAX_DEPTH {
                    walk(&path, depth + 1, files);
                }
            }
            Ok(_) => files.push(path),
            Err(_) => {}
        }
    }
}

/// The track files a cue sheet lists.
pub(crate) fn cue_tracks(cue: &Path) -> Vec<PathBuf> {
    let Ok(text) = overlan_lobby::cue_text(cue) else {
        return Vec::new();
    };
    let mut tracks: Vec<PathBuf> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("FILE") else {
            continue;
        };
        let rest = rest.trim();
        let name = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None => rest.split_whitespace().next(),
        };
        // Only files next to the sheet: a name never leaves its folder.
        let Some(name) = name.filter(|n| !n.is_empty() && !n.contains(['/', '\\']) && *n != "..") else {
            continue;
        };
        let track = cue.with_file_name(name);
        if !tracks.contains(&track) {
            tracks.push(track);
        }
    }
    tracks
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What each file is (blocking: it looks into archives and disc images).
pub(crate) fn classify(files: &[PathBuf]) -> Vec<Found> {
    // Tracks listed by a dropped cue sheet travel with it.
    let mut sheets: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
    let mut listed: HashSet<PathBuf> = HashSet::new();
    for file in files.iter().filter(|f| extension(f) == "cue") {
        let tracks: Vec<PathBuf> = cue_tracks(file).into_iter().filter(|t| t.is_file()).collect();
        listed.extend(tracks.iter().cloned());
        sheets.push((file.clone(), tracks));
    }
    let mut found = Vec::new();
    for file in files {
        if listed.contains(file) {
            continue;
        }
        found.push(classify_one(file, &sheets));
    }
    found
}

fn classify_one(file: &Path, sheets: &[(PathBuf, Vec<PathBuf>)]) -> Found {
    let name = file_name(file).to_lowercase();
    if name == "prod.keys" {
        return Found::SwitchKeys(file.to_path_buf());
    }
    if name == "title.keys" {
        return Found::TitleKeys(file.to_path_buf());
    }
    if !file.is_file() {
        return Found::Skipped(file.to_path_buf(), Reason::Unreadable);
    }
    if unpacked::is_unpacked(file) {
        return Found::Unpacked(file.to_path_buf());
    }
    let ext = extension(file);
    if archive::is_archive(file) {
        if ext == "zip" && firmware::is_firmware(file) {
            return Found::Firmware(file.to_path_buf());
        }
        if let Some(inside) = archive::inspect(file) {
            return Found::Game {
                console: inside.console,
                files: vec![file.to_path_buf()],
            };
        }
        if ext == "zip"
            && let Some(console) = bios::detect(file)
        {
            return Found::Bios(console, file.to_path_buf());
        }
        return Found::Skipped(file.to_path_buf(), Reason::ArchiveNoGame);
    }
    if ext == "cue" {
        let tracks = cue_tracks(file);
        if tracks.is_empty() || !tracks.iter().all(|track| track.is_file()) {
            return Found::Skipped(file.to_path_buf(), Reason::MissingTrack);
        }
    }
    if let Some(console) = console_of(file) {
        let mut files = sheets
            .iter()
            .find(|(sheet, _)| sheet == file)
            .map(|(_, tracks)| tracks.clone())
            .unwrap_or_default();
        files.push(file.to_path_buf());
        return Found::Game { console, files };
    }
    if let Some(console) = bios::detect(file) {
        return Found::Bios(console, file.to_path_buf());
    }
    let reason = if ext == "bin" {
        Reason::LooseTrack
    } else {
        Reason::NotAGame
    };
    Found::Skipped(file.to_path_buf(), reason)
}

/// Removes what a copy left under its temporary name when the app was closed
/// (or the PC turned off) before it ended.
fn remove_stale(root: &Path) {
    let mut files = Vec::new();
    walk(root, 0, &mut files);
    for path in files.iter().filter(|path| file_name(path).ends_with(PARTIAL)) {
        let age = fs::metadata(path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.elapsed().ok());
        if age.is_some_and(|age| age > STALE)
            && let Err(error) = fs::remove_file(path)
        {
            tracing::warn!(%error, path = %path.display(), "cannot remove an unfinished copy");
        }
    }
}

/// The games already in the folder: file name (lowercase) and size.
pub(crate) fn existing(root: &Path) -> HashSet<(String, u64)> {
    let mut files = Vec::new();
    walk(root, 0, &mut files);
    files
        .into_iter()
        .filter_map(|path| {
            let size = fs::metadata(&path).ok()?.len();
            Some((file_name(&path).to_lowercase(), size))
        })
        .collect()
}

/// Where a game goes and whether it is already there (pure: decides from
/// `known`, the files already in the games folder by name and size, and
/// `taken`, a test for names already in use).
pub(crate) fn plan(
    found: Vec<Found>,
    root: &Path,
    known: &HashSet<(String, u64)>,
    taken: &dyn Fn(&Path) -> bool,
) -> Plan {
    let mut plan = Plan::default();
    let mut seen: HashSet<(String, u64)> = HashSet::new();
    let mut claimed: HashSet<PathBuf> = HashSet::new();
    for item in found {
        match item {
            Found::SwitchKeys(path) => {
                plan.keys.get_or_insert(path);
            }
            Found::TitleKeys(path) => {
                plan.titles.get_or_insert(path);
            }
            Found::Firmware(path) => {
                plan.firmware.get_or_insert(path);
            }
            Found::Bios(console, path) => plan.bios.push((console, path)),
            Found::Skipped(path, reason) => plan.skipped.push((file_name(&path), reason)),
            Found::Unpacked(main) => {
                let title = unpacked::title(&main);
                let folder = unpacked::folder(&main).to_path_buf();
                let console = match unpacked::read(&main) {
                    Some(program) if program.switch2 => Console::Switch2,
                    _ => Console::Switch,
                };
                if folder.starts_with(root) || plan.links.iter().any(|link| link.folder == folder) {
                    plan.duplicates.push(title);
                    continue;
                }
                plan.links.push(Link {
                    title,
                    console,
                    folder,
                    shelf: root.join(console.folder()),
                });
            }
            Found::Game { console, files } => {
                let Some(main) = files.last().cloned() else {
                    continue;
                };
                let title = clean_title(&main.file_stem().unwrap_or_default().to_string_lossy());
                let sizes: Vec<u64> = files
                    .iter()
                    .map(|f| fs::metadata(f).map(|m| m.len()).unwrap_or_default())
                    .collect();
                let key = (
                    file_name(&main).to_lowercase(),
                    sizes.last().copied().unwrap_or_default(),
                );
                let inside_root = main.starts_with(root);
                if inside_root || known.contains(&key) || !seen.insert(key) {
                    plan.duplicates.push(title);
                    continue;
                }
                let base = root.join(console.folder());
                let dests = destinations(&base, &files, &|p| taken(p) || claimed.contains(p));
                claimed.extend(dests.iter().cloned());
                plan.copies.push(Copy {
                    title,
                    console,
                    files: files.into_iter().zip(dests).collect(),
                    bytes: sizes.iter().sum(),
                });
            }
        }
    }
    plan
}

/// Where the files of one game go inside `base`: next to each other, under
/// a free name (" (2)" and on). A game of several files (a cue sheet and its
/// tracks) gets a folder of its own named after the sheet.
fn destinations(base: &Path, files: &[PathBuf], taken: &dyn Fn(&Path) -> bool) -> Vec<PathBuf> {
    let Some(main) = files.last() else {
        return Vec::new();
    };
    let stem = main
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    if files.len() > 1 {
        let folder = (1..=999)
            .map(|n| base.join(numbered(&stem, n)))
            .find(|dir| !taken(dir))
            .unwrap_or_else(|| base.join(&stem));
        return files.iter().map(|f| folder.join(file_name(f))).collect();
    }
    let ext = main.extension().map(|e| e.to_string_lossy().into_owned());
    let name = |n: usize| match &ext {
        Some(ext) => format!("{}.{ext}", numbered(&stem, n)),
        None => numbered(&stem, n),
    };
    let dest = (1..=999)
        .map(|n| base.join(name(n)))
        .find(|p| !taken(p))
        .unwrap_or_else(|| base.join(name(1)));
    vec![dest]
}

fn numbered(stem: &str, n: usize) -> String {
    if n <= 1 {
        stem.to_owned()
    } else {
        format!("{stem} ({n})")
    }
}

/// The temporary name a file is copied under.
pub(crate) fn partial(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(PARTIAL);
    dest.with_file_name(name)
}

/// Copies `source` to `dest` under a temporary name, then renames it.
/// Returns `Ok(false)` when cancelled (nothing is left behind).
pub(crate) fn copy_file(
    source: &Path,
    dest: &Path,
    cancel: &AtomicBool,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<bool> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = partial(dest);
    let result = (|| {
        let mut input = File::open(source)?;
        let mut output = File::create(&part)?;
        let mut buffer = vec![0u8; BLOCK];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            output.write_all(&buffer[..read])?;
            on_bytes(read as u64);
        }
        output.flush()?;
        drop(output);
        if dest.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "the destination exists",
            ));
        }
        fs::rename(&part, dest)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(&part);
    }
    result
}

/// Copies the planned games (blocking), reporting progress.
pub(crate) fn copy_games(
    copies: &[Copy],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Progress),
    report: &mut Report,
) {
    let mut now = Progress {
        copied: 0,
        total: copies.iter().map(|c| c.bytes).sum(),
        game: 0,
        games: copies.len(),
        added: 0,
        current: String::new(),
    };
    for copy in copies {
        now.game += 1;
        now.current.clone_from(&copy.title);
        progress(&now);
        let mut done: Vec<&Path> = Vec::new();
        let mut outcome = Ok(true);
        for (source, dest) in &copy.files {
            outcome = copy_file(source, dest, cancel, &mut |bytes| {
                now.copied += bytes;
                progress(&now);
            });
            match outcome {
                Ok(true) => done.push(dest),
                _ => break,
            }
        }
        match outcome {
            Ok(true) => {
                tracing::info!(game = %copy.title, "game added to the library");
                report.added.push((copy.title.clone(), copy.console));
                now.added += 1;
                progress(&now);
            }
            other => {
                // A game without all its files is no game: take back its
                // tracks (and its folder, when it was made for it).
                for dest in done {
                    let _ = fs::remove_file(dest);
                }
                if copy.files.len() > 1
                    && let Some(folder) = copy.files.last().and_then(|(_, d)| d.parent())
                {
                    let _ = fs::remove_dir(folder);
                }
                match other {
                    Ok(_) => {
                        report.cancelled = true;
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(%error, game = %copy.title, "cannot copy the game");
                        report.failed.push((copy.title.clone(), error.to_string()));
                    }
                }
            }
        }
    }
}

/// Puts links to the games kept as folders in the games folder (blocking).
fn link_games(links: &[Link], report: &mut Report) {
    for game in links {
        // Characters a file name cannot have.
        let name: String = game
            .title
            .chars()
            .map(|c| if "<>:\"/\\|?*".contains(c) { ' ' } else { c })
            .collect();
        let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
        let place = (1..=999)
            .map(|n| game.shelf.join(numbered(&name, n)))
            .find(|place| fs::symlink_metadata(place).is_err() || link::leads_to(place, &game.folder));
        let Some(place) = place else { continue };
        if fs::symlink_metadata(&place).is_ok() {
            report.duplicates.push(game.title.clone());
            continue;
        }
        let made = fs::create_dir_all(&game.shelf).and_then(|()| link::make(&place, &game.folder));
        match made {
            Ok(()) => {
                tracing::info!(game = %game.title, "game folder linked into the library");
                report.added.push((game.title.clone(), game.console));
            }
            Err(error) => {
                tracing::warn!(%error, game = %game.title, "cannot link the game's folder");
                report.failed.push((game.title.clone(), error.to_string()));
            }
        }
    }
}

/// Hands the console files of a drop to their set-up (blocking).
pub(crate) fn set_up_files(data: &Path, plan: &Plan, report: &mut Report) {
    for (console, path) in &plan.bios {
        report.bios.push((*console, bios::import(data, *console, path)));
    }
    if plan.keys.is_some() || plan.firmware.is_some() {
        report.switch = Some(switch::set_up(
            data,
            None,
            plan.keys.clone(),
            plan.firmware.clone(),
        ));
    }
    if let Some(titles) = &plan.titles {
        let root = switch::root(data);
        if keys::load(&root).is_some() {
            match keys::import_titles(&root, titles) {
                Ok(()) => report.titles = true,
                Err(KeysError::NotKeys | KeysError::Disk) => {
                    report.skipped.push((file_name(titles), Reason::Unreadable));
                }
            }
        } else {
            report.skipped.push((file_name(titles), Reason::TitleKeysAlone));
        }
    }
}

/// Everything a drop does (blocking): looks at the files, sets up the
/// console files and copies the games into `root`.
pub(crate) fn run(
    dropped: &[PathBuf],
    root: &Path,
    data: Option<&Path>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&Progress),
) -> Report {
    let found = classify(&gather(dropped));
    remove_stale(root);
    let known = existing(root);
    let plan = plan(found, root, &known, &|p: &Path| p.exists() || partial(p).exists());
    let mut report = Report {
        duplicates: plan.duplicates.clone(),
        skipped: plan.skipped.clone(),
        ..Report::default()
    };
    if let Some(data) = data {
        set_up_files(data, &plan, &mut report);
    }
    link_games(&plan.links, &mut report);
    copy_games(&plan.copies, cancel, progress, &mut report);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-import-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).ok();
        dir
    }

    #[cfg(windows)]
    #[test]
    fn a_game_kept_as_a_folder_is_linked_and_stays_where_it_is() -> io::Result<()> {
        use crate::play::library::scan;

        let dir = temp("unpacked");
        let (root, dump) = (dir.join("games"), dir.join("dumps").join("Some game 1.8.0"));
        fs::create_dir_all(&root)?;
        let game = dump.join("Some game update");
        let version = game.join("updates").join("917504");
        unpacked::tests::program(&version, true, false)?;
        let add = |path: &Path| {
            run(
                &[path.to_path_buf()],
                &root,
                None,
                &AtomicBool::new(false),
                &mut |_| {},
            )
        };
        // From the folder above, as people drop it.
        let report = add(&dump);
        assert_eq!(report.added, [("Some game".to_owned(), Console::Switch2)]);
        assert!(report.clean(), "{report:?}");
        // Again, from another place in it: it is there already.
        for path in [version.join("exefs"), version.join("exefs").join("main")] {
            let report = add(&path);
            assert!(report.added.is_empty(), "{report:?}");
        }
        let games = scan(
            &root,
            None,
            &std::collections::BTreeMap::new(),
            &std::collections::BTreeSet::new(),
        );
        let found: Vec<_> = games.iter().map(|g| (g.title.as_str(), g.console)).collect();
        assert_eq!(found, [("Some game", Console::Switch2)]);
        assert!(games[0].path.is_file() && !games[0].needs_switch_files());
        // Taking the link away leaves the game.
        fs::remove_dir(root.join("Switch 2").join("Some game"))?;
        assert!(version.join("exefs").join("main").is_file());
        fs::remove_dir_all(dir)
    }

    #[test]
    fn dropped_files_are_told_apart() -> io::Result<()> {
        let dir = temp("classify");
        let drop = dir.join("drop");
        fs::create_dir_all(drop.join("sub"))?;
        fs::write(drop.join("Zelda (USA).sfc"), b"zelda")?;
        fs::write(drop.join("sub").join("Emerald.gba"), b"emerald")?;
        fs::write(drop.join("notes.txt"), b"x")?;
        fs::write(drop.join("track.bin"), b"x")?;
        fs::write(drop.join("prod.keys"), b"header_key = 00")?;
        fs::write(drop.join("Crash.cue"), "FILE \"Crash (Track 1).bin\" BINARY\n")?;
        fs::write(drop.join("Crash (Track 1).bin"), b"crash")?;
        let mut zip = zip::ZipWriter::new(File::create(drop.join("Mario.zip"))?);
        zip.start_file("Mario.nes", zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"mario")?;
        zip.finish()?;
        let mut empty = zip::ZipWriter::new(File::create(drop.join("Photos.zip"))?);
        empty.start_file("me.jpg", zip::write::SimpleFileOptions::default())?;
        empty.write_all(b"jpg")?;
        empty.finish()?;

        let files = gather(std::slice::from_ref(&drop));
        let found = classify(&files);
        let has = |want: &Found| found.contains(want);
        assert!(has(&Found::Game {
            console: Console::Snes,
            files: vec![drop.join("Zelda (USA).sfc")]
        }));
        assert!(has(&Found::Game {
            console: Console::Gba,
            files: vec![drop.join("sub").join("Emerald.gba")]
        }));
        assert!(has(&Found::Game {
            console: Console::Nes,
            files: vec![drop.join("Mario.zip")]
        }));
        assert!(has(&Found::Game {
            console: Console::Ps1,
            files: vec![drop.join("Crash (Track 1).bin"), drop.join("Crash.cue")]
        }));
        assert!(has(&Found::SwitchKeys(drop.join("prod.keys"))));
        assert!(has(&Found::Skipped(drop.join("notes.txt"), Reason::NotAGame)));
        assert!(has(&Found::Skipped(drop.join("track.bin"), Reason::LooseTrack)));
        assert!(has(&Found::Skipped(
            drop.join("Photos.zip"),
            Reason::ArchiveNoGame
        )));
        // The cue's track is not listed on its own.
        assert_eq!(found.len(), 8);
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn games_go_to_their_console_folder_once() {
        let root = PathBuf::from("games");
        let found = vec![
            Found::Game {
                console: Console::Snes,
                files: vec![PathBuf::from("drop/Zelda (USA).sfc")],
            },
            Found::Game {
                console: Console::Gba,
                files: vec![PathBuf::from("drop/Emerald.gba")],
            },
            Found::Game {
                console: Console::Ps1,
                files: vec![PathBuf::from("drop/Crash 1.bin"), PathBuf::from("drop/Crash.cue")],
            },
            Found::Game {
                console: Console::Nes,
                files: vec![root.join("NES").join("Mario.nes")],
            },
            Found::Skipped(PathBuf::from("drop/notes.txt"), Reason::NotAGame),
            Found::Bios(Console::Ps2, PathBuf::from("drop/scph.bin")),
            Found::Firmware(PathBuf::from("drop/fw.zip")),
        ];
        // A missing file has size 0: the library has a 0-byte Emerald.
        let known = HashSet::from([("emerald.gba".to_owned(), 0)]);
        let taken = |p: &Path| p == root.join("SNES").join("Zelda (USA).sfc");
        let plan = plan(found, &root, &known, &taken);
        assert_eq!(plan.copies.len(), 2);
        assert_eq!(plan.copies[0].title, "Zelda");
        assert_eq!(
            plan.copies[0].files[0].1,
            root.join("SNES").join("Zelda (USA) (2).sfc")
        );
        let crash = root.join("PlayStation").join("Crash");
        assert_eq!(
            plan.copies[1].files,
            vec![
                (PathBuf::from("drop/Crash 1.bin"), crash.join("Crash 1.bin")),
                (PathBuf::from("drop/Crash.cue"), crash.join("Crash.cue")),
            ]
        );
        assert_eq!(plan.duplicates, vec!["Emerald".to_owned(), "Mario".to_owned()]);
        assert_eq!(plan.skipped, vec![("notes.txt".to_owned(), Reason::NotAGame)]);
        assert_eq!(plan.bios, vec![(Console::Ps2, PathBuf::from("drop/scph.bin"))]);
        assert_eq!(plan.firmware, Some(PathBuf::from("drop/fw.zip")));
    }

    #[test]
    fn the_same_game_dropped_twice_is_copied_once() {
        let game = Found::Game {
            console: Console::Snes,
            files: vec![PathBuf::from("a/Zelda.sfc")],
        };
        let again = Found::Game {
            console: Console::Snes,
            files: vec![PathBuf::from("b/Zelda.sfc")],
        };
        let plan = plan(vec![game, again], Path::new("games"), &HashSet::new(), &|_| false);
        assert_eq!(plan.copies.len(), 1);
        assert_eq!(plan.duplicates, vec!["Zelda".to_owned()]);
    }

    #[test]
    fn a_copy_appears_only_when_complete() -> io::Result<()> {
        let dir = temp("copy");
        let source = dir.join("big.nsp");
        fs::write(&source, vec![7u8; BLOCK * 2 + 10])?;
        let dest = dir.join("games").join("Switch").join("big.nsp");

        let cancel = AtomicBool::new(true);
        assert!(!copy_file(&source, &dest, &cancel, &mut |_| {})?);
        assert!(!dest.exists() && !partial(&dest).exists());

        cancel.store(false, Ordering::Relaxed);
        let mut seen = Vec::new();
        assert!(copy_file(&source, &dest, &cancel, &mut |n| {
            // While copying, only the temporary file exists.
            assert!(!dest.exists());
            seen.push(n);
        })?);
        assert_eq!(seen.iter().sum::<u64>(), fs::metadata(&source)?.len());
        assert_eq!(fs::read(&dest)?, fs::read(&source)?);
        assert!(!partial(&dest).exists());
        // Never over an existing file.
        assert!(copy_file(&source, &dest, &cancel, &mut |_| {}).is_err());
        assert!(source.exists());
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_drop_copies_reports_and_skips() -> io::Result<()> {
        let dir = temp("run");
        let drop = dir.join("drop");
        let root = dir.join("games");
        fs::create_dir_all(&drop)?;
        fs::create_dir_all(root.join("SNES"))?;
        fs::write(drop.join("Zelda.sfc"), b"zelda")?;
        fs::write(drop.join("Contra.nes"), b"contra")?;
        fs::write(drop.join("readme.txt"), b"x")?;
        fs::write(root.join("SNES").join("Zelda.sfc"), b"zelda")?;
        let cancel = AtomicBool::new(false);
        let mut last = Progress::default();
        let report = run(
            &[
                drop.join("Zelda.sfc"),
                drop.join("Contra.nes"),
                drop.join("readme.txt"),
            ],
            &root,
            None,
            &cancel,
            &mut |p| last = p.clone(),
        );
        assert_eq!(report.added, vec![("Contra".to_owned(), Console::Nes)]);
        assert_eq!(report.duplicates, vec!["Zelda".to_owned()]);
        assert_eq!(report.skipped, vec![("readme.txt".to_owned(), Reason::NotAGame)]);
        assert!(!report.clean());
        assert_eq!(last.copied, 6);
        assert!((last.fraction() - 1.0).abs() < f32::EPSILON);
        assert_eq!(fs::read(root.join("NES").join("Contra.nes"))?, b"contra");
        assert!(drop.join("Contra.nes").exists(), "copied, never moved");
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_cancelled_disc_leaves_nothing_behind() -> io::Result<()> {
        let dir = temp("cancel");
        fs::write(dir.join("t1.bin"), b"one")?;
        fs::write(dir.join("Disc.cue"), b"FILE \"t1.bin\" BINARY")?;
        let folder = dir.join("games").join("PlayStation").join("Disc");
        let copies = vec![Copy {
            title: "Disc".into(),
            console: Console::Ps1,
            files: vec![
                (dir.join("t1.bin"), folder.join("t1.bin")),
                (dir.join("Disc.cue"), folder.join("Disc.cue")),
            ],
            bytes: 23,
        }];
        let cancel = AtomicBool::new(false);
        let mut report = Report::default();
        // Cancel as soon as the first track is complete.
        copy_games(
            &copies,
            &cancel,
            &mut |p| {
                if p.copied >= 3 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
            &mut report,
        );
        assert!(report.cancelled && report.added.is_empty());
        assert!(!folder.exists());
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn cue_sheets_list_only_files_beside_them() -> io::Result<()> {
        let dir = temp("cue");
        let cue = dir.join("Game.cue");
        fs::write(
            &cue,
            "FILE \"Game (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\nFILE Track2.bin BINARY\nFILE \"../evil.bin\" BINARY\n",
        )?;
        assert_eq!(
            cue_tracks(&cue),
            vec![dir.join("Game (Track 1).bin"), dir.join("Track2.bin")]
        );
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_cue_in_an_old_encoding_keeps_its_tracks() -> io::Result<()> {
        let dir = temp("latin");
        fs::write(dir.join("Pok\u{e9}mon.bin"), b"disc")?;
        let cue = dir.join("Pokemon.cue");
        fs::write(&cue, b"FILE \"Pok\xE9mon.bin\" BINARY\n  TRACK 01 MODE2/2352\n")?;
        assert_eq!(
            classify(&gather(std::slice::from_ref(&dir))),
            vec![Found::Game {
                console: Console::Ps1,
                files: vec![dir.join("Pok\u{e9}mon.bin"), cue]
            }]
        );
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_cue_without_its_tracks_is_left_out() -> io::Result<()> {
        let dir = temp("trackless");
        for text in [
            "FILE \"Gone.bin\" BINARY\n",
            "FILE \"Here.bin\" BINARY\nFILE \"Gone.bin\" BINARY\n",
            "REM nothing\n",
        ] {
            fs::write(dir.join("Here.bin"), b"x")?;
            let cue = dir.join("Disc.cue");
            fs::write(&cue, text)?;
            let found = classify(std::slice::from_ref(&cue));
            assert!(
                matches!(found.as_slice(), [Found::Skipped(path, _)] if *path == cue),
                "{text}: {found:?}"
            );
        }
        fs::remove_dir_all(&dir)
    }

    #[test]
    fn a_copy_cut_short_by_closing_the_app_is_cleaned_up() -> io::Result<()> {
        let dir = temp("stale");
        let snes = dir.join("games").join("SNES");
        fs::create_dir_all(&snes)?;
        fs::write(dir.join("Zelda.sfc"), b"zelda")?;
        fs::write(dir.join("Kart.sfc"), b"kart")?;
        let stale = partial(&snes.join("Zelda.sfc"));
        fs::write(&stale, b"ze")?;
        File::options()
            .write(true)
            .open(&stale)?
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))?;
        // Another copy of the app may be writing this one now.
        let busy = partial(&snes.join("Kart.sfc"));
        fs::write(&busy, b"ka")?;
        let report = run(
            &[dir.join("Zelda.sfc"), dir.join("Kart.sfc")],
            &dir.join("games"),
            None,
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert_eq!(report.added.len(), 2);
        assert!(!stale.exists());
        assert_eq!(fs::read(snes.join("Zelda.sfc"))?, b"zelda");
        assert!(busy.exists());
        assert!(snes.join("Kart (2).sfc").exists());
        fs::remove_dir_all(&dir)
    }
}
