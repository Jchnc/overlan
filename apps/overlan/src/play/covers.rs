//! Cover art for the library, from the open libretro-thumbnails collection
//! (one repository per console on GitHub, files named after the No-Intro
//! or Redump title of each game). Switch games, which it does not have, show
//! their own icon; those without one get the picture of their Wikipedia page.
//!
//! A cover is fetched once and kept under `<data>/covers/`: the art scaled
//! to a sensible size, and a dark, blurred backdrop made from it that fills
//! the tile around art of another shape. Only the game's name goes out. A
//! game without a cover gets a marker so it is not asked for again for a
//! while.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use super::catalog::Console;
use super::library::Game;
use super::switch::icon::{self, IconError};
use super::switch::unpacked;
use super::tint;

/// Where the collection is.
const BASE: &str = "https://raw.githubusercontent.com/libretro-thumbnails";
/// Where a game's Wikipedia page is looked up.
const WIKIPEDIA: &str = "https://en.wikipedia.org/w/api.php?action=query&format=json&formatversion=2\
    &redirects=1&prop=pageimages%7Cdescription&piprop=thumbnail&pithumbsize=480&pilicense=any&titles=";
/// Wikipedia answers "too many requests" (429) after a handful, for a few
/// seconds: how long to wait then, and how often to try.
const BUSY: u16 = 429;
const BUSY_WAIT: Duration = Duration::from_secs(7);
const BUSY_TRIES: u32 = 4;
/// The pictures a user can put in an unpacked game's folder.
const OWN: [&str; 3] = ["cover.png", "cover.jpg", "cover.jpeg"];
/// Largest cover accepted.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Height the art is scaled down to.
const ART_HEIGHT: u32 = 420;
/// How long a game without a cover is left alone.
const RETRY_AFTER: Duration = Duration::from_hours(14 * 24);
/// Regions tried after the file's own name, most common first.
const REGIONS: [&str; 6] = [
    "USA",
    "USA, Europe",
    "World",
    "Europe",
    "Japan",
    "USA, Europe, Brazil",
];

/// The files of a fetched cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cover {
    /// The art itself.
    pub(crate) art: PathBuf,
    /// The blurred, darkened backdrop.
    pub(crate) backdrop: PathBuf,
    /// The color that stands out in the art, to tint the card of its game.
    pub(crate) tint: [u8; 3],
}

/// Why a cover could not be fetched.
#[derive(Debug)]
pub(crate) enum CoverError {
    /// The collection has no cover for this game.
    Missing,
    /// The network or the disk failed: try again another time.
    Failed(String),
}

/// The libretro-thumbnails repositories of a console.
const fn repositories(console: Console) -> &'static [&'static str] {
    match console {
        Console::Nes => &["Nintendo_-_Nintendo_Entertainment_System"],
        Console::Snes => &["Nintendo_-_Super_Nintendo_Entertainment_System"],
        Console::Genesis => &["Sega_-_Mega_Drive_-_Genesis"],
        Console::GameBoy => &["Nintendo_-_Game_Boy", "Nintendo_-_Game_Boy_Color"],
        Console::Gba => &["Nintendo_-_Game_Boy_Advance"],
        Console::Ds => &["Nintendo_-_Nintendo_DS"],
        Console::Ps1 => &["Sony_-_PlayStation"],
        Console::N64 => &["Nintendo_-_Nintendo_64"],
        Console::GameCube => &["Nintendo_-_GameCube"],
        Console::Ps2 => &["Sony_-_PlayStation_2"],
        Console::Psp => &["Sony_-_PlayStation_Portable"],
        Console::Wii => &["Nintendo_-_Wii"],
        // The collection has no Switch games.
        Console::Switch | Console::Switch2 => &[],
    }
}

fn folder(data: &Path) -> PathBuf {
    data.join("covers")
}

/// A short, stable name for a game's files.
fn key(game: &Game) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format!("{:?}", game.console).as_bytes());
    if unpacked::is_unpacked(&game.path) {
        // The file of every such game has the same name. A picture put in
        // the folder later, or another one, is another cover.
        hasher.update(b"unpacked");
        hasher.update(game.title.as_bytes());
        if let Some(details) = own_picture(game).and_then(|own| std::fs::metadata(own).ok()) {
            hasher.update(format!("{} {:?}", details.len(), details.modified().ok()).as_bytes());
        }
    } else {
        hasher.update(stem(game).as_bytes());
    }
    overlan_lobby::to_hex(&hasher.finalize()[..8])
}

/// The picture the user put in an unpacked game's folder.
fn own_picture(game: &Game) -> Option<PathBuf> {
    if !unpacked::is_unpacked(&game.path) {
        return None;
    }
    let folder = unpacked::folder(&game.path);
    OWN.iter()
        .map(|name| folder.join(name))
        .find(|path| path.is_file())
}

impl Files {
    fn with(self, tint: [u8; 3]) -> Cover {
        Cover {
            art: self.art,
            backdrop: self.backdrop,
            tint,
        }
    }
}

/// The game's file name without its extension.
fn stem(game: &Game) -> String {
    game.path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Where the files of a cover go.
struct Files {
    art: PathBuf,
    backdrop: PathBuf,
}

fn paths(data: &Path, game: &Game) -> (Files, PathBuf) {
    let base = folder(data).join(key(game));
    (
        Files {
            art: base.with_extension("png"),
            backdrop: base.with_extension("bg.jpg"),
        },
        base.with_extension("none"),
    )
}

/// The cover of `game`, if it was fetched before (blocking: it reads the
/// art for its color).
pub(crate) fn cached(data: &Path, game: &Game) -> Option<Cover> {
    let (files, _) = paths(data, game);
    if !files.backdrop.is_file() {
        return None;
    }
    let art = image::open(&files.art).ok()?;
    Some(files.with(tint::of(&art)))
}

/// Whether `game` should be looked up: no cover yet, and no recent
/// "not found".
pub(crate) fn wanted(data: &Path, game: &Game) -> bool {
    let (cover, missing) = paths(data, game);
    if cover.art.is_file() {
        return false;
    }
    let recent = std::fs::metadata(&missing)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_some_and(|age| age < RETRY_AFTER);
    !recent
}

/// A name without bracketed tags and underscores.
fn untagged(name: &str) -> String {
    let mut base = String::new();
    let mut depth = 0u32;
    for c in name.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '_' if depth == 0 => base.push(' '),
            c if depth == 0 => base.push(c),
            _ => {}
        }
    }
    base.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The names the collection may use for `game`, best guess first.
///
/// The file's own name comes first (good dumps are named like the
/// collection); then its title without tags, with the common regions.
pub(crate) fn candidates(game: &Game) -> Vec<String> {
    let own = stem(game);
    let mut names = vec![own.clone()];
    // The game's title too: a file named `EBOOT` or by its ID says nothing.
    for source in [own.as_str(), game.title.as_str()] {
        let base = untagged(source);
        if !base.is_empty() {
            names.extend(REGIONS.iter().map(|region| format!("{base} ({region})")));
        }
    }
    let mut seen = std::collections::HashSet::new();
    names.retain(|name| seen.insert(name.clone()));
    names
        .into_iter()
        .map(|name| {
            name.chars()
                .map(|c| if "&*/:`<>?\\|\"".contains(c) { '_' } else { c })
                .collect()
        })
        .collect()
}

/// Percent-encodes a path segment.
fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len() * 3);
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Fetches the cover of `game` (blocking: a few small requests).
pub(crate) fn fetch(data: &Path, game: &Game) -> Result<Cover, CoverError> {
    if game.console.is_switch() {
        return switch_cover(data, game);
    }
    let client = overlan_update::Client::default();
    let mut bytes = None;
    'search: for repository in repositories(game.console) {
        for name in candidates(game) {
            let url = format!("{BASE}/{repository}/master/Named_Boxarts/{}.png", encode(&name));
            match client.fetch_small(&url, MAX_BYTES) {
                Ok(found) => {
                    bytes = Some(found);
                    break 'search;
                }
                Err(overlan_update::Error::NotFound) => {}
                Err(error) => return Err(CoverError::Failed(error.to_string())),
            }
        }
    }
    let (cover, missing) = paths(data, game);
    std::fs::create_dir_all(folder(data)).map_err(|e| CoverError::Failed(e.to_string()))?;
    let Some(bytes) = bytes else {
        let _ = std::fs::write(&missing, b"");
        return Err(CoverError::Missing);
    };
    let cover = save(&bytes, cover).map_err(CoverError::Failed)?;
    let _ = std::fs::remove_file(&missing);
    Ok(cover)
}

/// A Switch game's cover: the picture in its folder, or its own icon, read
/// with the user's keys (no download), or else the one of its Wikipedia
/// page. Without keys yet nothing is noted, so it is tried again once they
/// are in place.
fn switch_cover(data: &Path, game: &Game) -> Result<Cover, CoverError> {
    let (cover, missing) = paths(data, game);
    std::fs::create_dir_all(folder(data)).map_err(|e| CoverError::Failed(e.to_string()))?;
    let own = own_picture(game).and_then(|path| std::fs::read(path).ok());
    let found = match (own, &game.archive) {
        (Some(bytes), _) => Ok(bytes),
        (None, Some(_)) => Err(IconError::Missing),
        (None, None) => icon::icon(data, &game.path),
    };
    let found = match found {
        Err(IconError::Missing) => wikipedia_cover(&game.title)?.ok_or(IconError::Missing),
        found => found,
    };
    match found {
        Ok(bytes) => {
            let cover = save(&bytes, cover).map_err(CoverError::Failed)?;
            let _ = std::fs::remove_file(&missing);
            Ok(cover)
        }
        Err(IconError::NoKeys) => Err(CoverError::Failed("no Switch keys yet".to_owned())),
        Err(IconError::Missing) => {
            let _ = std::fs::write(&missing, b"");
            Err(CoverError::Missing)
        }
    }
}

/// The picture of the Wikipedia page of the game called `title`: its box art
/// or key art. `None` when no page of that name is about a game.
fn wikipedia_cover(title: &str) -> Result<Option<Vec<u8>>, CoverError> {
    /// One game at a time, whichever thread asks.
    static TURN: Mutex<()> = Mutex::new(());

    let failed = |error: overlan_update::Error| CoverError::Failed(error.to_string());
    let names = pages(title);
    if names.is_empty() {
        return Ok(None);
    }
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let client = overlan_update::Client::new(overlan_update::Rules::wikipedia());
    let url = format!("{WIKIPEDIA}{}", encode(&names.join("|")));
    let answer = patiently(&client, &url).map_err(failed)?;
    let Some(picture) = page_picture(&answer) else {
        return Ok(None);
    };
    match patiently(&client, &picture) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(overlan_update::Error::NotFound) => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

/// Fetches `url`, waiting while the server says it is asked too often.
fn patiently(client: &overlan_update::Client, url: &str) -> Result<Vec<u8>, overlan_update::Error> {
    let mut tries = 1;
    loop {
        match client.fetch_small(url, MAX_BYTES) {
            Err(overlan_update::Error::Status(BUSY)) if tries < BUSY_TRIES => {
                tries += 1;
                std::thread::sleep(BUSY_WAIT);
            }
            answer => return answer,
        }
    }
}

/// The names the page of `title` may have.
fn pages(title: &str) -> Vec<String> {
    let title = untagged(title);
    // What a page's name cannot have.
    let title = title.replace(['|', '#', '<', '>', '{', '}'], " ");
    let title = title.trim();
    if title.is_empty() {
        return Vec::new();
    }
    let mut names = vec![title.to_owned(), format!("{title} (video game)")];
    // An edition has no page of its own.
    if let Some((game, edition)) = title.rsplit_once(':')
        && edition.ends_with("Edition")
    {
        names.push(game.trim().to_owned());
    }
    names
}

/// The picture of the first page in Wikipedia's answer that is about one
/// game: not a series (its picture is a logo) nor anything else of that name.
fn page_picture(answer: &[u8]) -> Option<String> {
    let answer: serde_json::Value = serde_json::from_slice(answer).ok()?;
    answer["query"]["pages"].as_array()?.iter().find_map(|page| {
        let about = page["description"].as_str()?.to_lowercase();
        let one_game = about.contains("video game")
            && !["series", "franchise", "character"]
                .iter()
                .any(|word| about.contains(word));
        one_game
            .then(|| page["thumbnail"]["source"].as_str())
            .flatten()
            .map(str::to_owned)
    })
}

/// Writes the scaled art and its backdrop to `files`.
fn save(bytes: &[u8], files: Files) -> Result<Cover, String> {
    use image::imageops::FilterType;

    let art = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let art = if art.height() > ART_HEIGHT {
        art.resize(u32::MAX, ART_HEIGHT, FilterType::Triangle)
    } else {
        art
    };
    // A tiny copy scaled back up is a soft blur; darkening it keeps the
    // art in front.
    let mut backdrop = art
        .resize_exact(12, 16, FilterType::Triangle)
        .resize_exact(120, 160, FilterType::Triangle)
        .blur(4.0)
        .to_rgb8();
    for pixel in backdrop.pixels_mut() {
        for channel in &mut pixel.0 {
            // Darker: 42% of a channel always fits in a channel.
            *channel = u8::try_from(u16::from(*channel) * 42 / 100).unwrap_or(u8::MAX);
        }
    }
    let temporary = files.art.with_extension("tmp");
    art.save_with_format(&temporary, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    backdrop
        .save_with_format(&files.backdrop, image::ImageFormat::Jpeg)
        .map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &files.art).map_err(|e| e.to_string())?;
    Ok(files.with(tint::of(&art)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(file: &str, console: Console) -> Game {
        Game {
            path: PathBuf::from(file),
            title: String::new(),
            console,
            size: 1,
            together: console.together(),
            archive: None,
            players: crate::play::players::Players::default(),
            extras: None,
            lichii: false,
        }
    }

    #[test]
    fn names_start_with_the_file_then_try_regions() {
        let names = candidates(&game("Super Smash Bros. (U) [!].z64", Console::N64));
        assert_eq!(names[0], "Super Smash Bros. (U) [!]");
        assert_eq!(names[1], "Super Smash Bros. (USA)");
        let names = candidates(&game("Super_Bomberman_3.smc", Console::Snes));
        assert!(names.contains(&"Super Bomberman 3 (Europe)".to_owned()));
        let names = candidates(&game("Kirby & The Amazing Mirror (USA).gba", Console::Gba));
        assert_eq!(names[0], "Kirby _ The Amazing Mirror (USA)");
    }

    #[test]
    fn a_page_is_taken_only_when_it_is_about_one_game() {
        let page = |about: &str| {
            format!(
                r#"{{"query":{{"pages":[{{"title":"X","missing":true}},
                {{"title":"X","description":"{about}","thumbnail":{{"source":"https://upload.wikimedia.org/x.png"}}}}]}}}}"#
            )
        };
        let picture = |about: &str| page_picture(page(about).as_bytes());
        assert_eq!(
            picture("2025 video game").as_deref(),
            Some("https://upload.wikimedia.org/x.png")
        );
        assert_eq!(picture("Video game series"), None);
        assert_eq!(picture("Species of bird"), None);
        assert_eq!(page_picture(b"<html>"), None);
        assert_eq!(
            pages("Cyberpunk 2077: Ultimate Edition [v2]"),
            [
                "Cyberpunk 2077: Ultimate Edition",
                "Cyberpunk 2077: Ultimate Edition (video game)",
                "Cyberpunk 2077"
            ]
        );
        assert_eq!(pages(" (USA)"), Vec::<String>::new());
    }

    #[test]
    fn unpacked_games_do_not_share_a_cover_and_take_the_users_own() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("overlan-covers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let unpacked = |name: &str| -> std::io::Result<Game> {
            let folder = dir.join(name);
            unpacked::tests::program(&folder, true, false)?;
            let mut game = game("", Console::Switch2);
            game.path = folder.join("exefs").join("main");
            name.clone_into(&mut game.title);
            Ok(game)
        };
        let (one, two) = (unpacked("One")?, unpacked("Two")?);
        assert_ne!(key(&one), key(&two));

        let before = key(&one);
        let picture = image::RgbImage::from_pixel(30, 40, image::Rgb([200, 30, 30]));
        picture
            .save(dir.join("One").join("cover.png"))
            .map_err(std::io::Error::other)?;
        assert_ne!(key(&one), before, "a new picture is a new cover");
        assert!(wanted(&dir, &one));
        let cover = fetch(&dir, &one).map_err(|e| std::io::Error::other(format!("{e:?}")))?;
        assert_eq!(cached(&dir, &one), Some(cover));
        std::fs::remove_dir_all(&dir)
    }

    /// Fetches the covers of the games whose names Overlan knows.
    #[test]
    #[ignore = "asks Wikipedia"]
    #[allow(clippy::print_stdout)] // a report for the person running it
    fn real_covers() {
        for title in unpacked::known_titles() {
            match wikipedia_cover(title) {
                Ok(Some(bytes)) => match image::load_from_memory(&bytes) {
                    Ok(art) => println!("{title}: {}x{}", art.width(), art.height()),
                    Err(error) => println!("{title}: CANNOT READ {error}"),
                },
                other => println!("{title}: {:?}", other.map(|_| "none")),
            }
        }
    }

    #[test]
    fn names_are_encoded_for_the_url() {
        assert_eq!(
            encode("Kirby _ Mirror (USA, Europe)"),
            "Kirby%20_%20Mirror%20%28USA%2C%20Europe%29"
        );
    }
}
