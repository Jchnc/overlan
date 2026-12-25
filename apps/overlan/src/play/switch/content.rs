//! Updates and downloadable content (DLC) of Switch games.
//!
//! They come as `.nsp` files like the games, and all the user does is put
//! them in the games folder: the library joins each one to its game instead
//! of listing it as a game ([`sort_out`]), and before a game starts Overlan
//! tells Ryubing what to load ([`hand_over`]): the newest update and every
//! DLC the user did not switch off. Ryubing reads that from
//! `games/<id>/updates.json` and `dlc.json` in its data folder whenever it
//! starts a game (its own search for such files only runs from its library
//! window, which Overlan never shows).
//!
//! What a file is comes from the title ids in its NCA headers: a game's
//! ends in 13 zero bits, its update is the game's plus 0x800 and its DLCs
//! the game's plus 0x1000 and up. The version comes from the "meta" NCA (its
//! `.cnmt`) and, as the game shows it ("3.0.3"), from the control NCA.
//!
//! A Switch 2 game comes in the same files. Which of the two consoles a game
//! is for is told by its program's metadata ([`super::npdm`]), never by its
//! name: what cannot be told apart stays a Switch game.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use overlan_lobby::{Addon as RoomAddon, Content};
use serde_json::json;

use super::icon;
use super::keys::{self, Keys};
use super::nca::{self, FULL_HEADER_LEN};
use super::npdm;
use super::nup;
use super::section::{self, Section};
use super::unpacked;
use crate::play::archive;
use crate::play::catalog::Console;
use crate::play::library::{self, Game};

/// The low bits of a title id that tell a game, its update and its DLCs
/// apart.
const KIND_BITS: u64 = 0x1FFF;
/// The bit of an update's title id.
const UPDATE_BIT: u64 = 0x800;
/// The bit of a DLC's title id.
const DLC_BIT: u64 = 0x1000;
/// NCA content types.
const PROGRAM: u8 = 0;
const META: u8 = 1;
const PUBLIC_DATA: u8 = 5;
/// The part of a `.cnmt` read: its title id, version and type.
const CNMT_HEAD: u64 = 0x10;
/// Files with more NCAs than this are not real.
const MAX_NCAS: usize = 512;

/// The game a title id belongs to (its own, for a game).
pub(crate) const fn base_of(id: u64) -> u64 {
    id & !KIND_BITS
}

/// How a DLC is named in the settings that switch it off.
pub(crate) fn addon_key(id: u64) -> String {
    format!("{id:016x}")
}

/// What a Switch game has on top of itself in the games folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Extras {
    /// The game's title id.
    pub(crate) id: u64,
    /// The game file's own version (0 but for cartridges made later).
    pub(crate) version: u32,
    /// That version as the game shows it.
    pub(crate) version_name: Option<String>,
    /// Its updates, newest first.
    pub(crate) updates: Vec<Update>,
    /// Its DLCs, by title id.
    pub(crate) addons: Vec<Addon>,
}

/// An update of a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Update {
    pub(crate) path: PathBuf,
    pub(crate) version: u32,
    /// The version as the game shows it.
    pub(crate) version_name: Option<String>,
    /// The key generation it needs.
    pub(crate) generation: u8,
    /// With it, the game is a Switch 2 one.
    pub(crate) switch2: bool,
}

/// A DLC of a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Addon {
    pub(crate) id: u64,
    /// For people: the file's name without the game's.
    pub(crate) name: String,
    /// The file that holds it (one file can hold several DLCs).
    pub(crate) path: PathBuf,
    /// Its NCA in that file.
    pub(crate) nca: String,
    /// The key generation it needs.
    pub(crate) generation: u8,
}

impl Extras {
    /// The update the game plays with: the newest, when it is newer than
    /// the game file itself.
    pub(crate) fn update(&self) -> Option<&Update> {
        self.updates
            .first()
            .filter(|update| update.version > self.version)
    }

    /// The version the game plays as.
    pub(crate) fn version(&self) -> u32 {
        self.update().map_or(self.version, |update| update.version)
    }

    /// That version as the game shows it, when known.
    pub(crate) fn version_name(&self) -> Option<&str> {
        match self.update() {
            Some(update) => update.version_name.as_deref(),
            None => self.version_name.as_deref(),
        }
    }

    /// Whether the user plays with `addon` (they can switch any off).
    pub(crate) fn enabled(addon: &Addon, disabled: &BTreeSet<String>) -> bool {
        !disabled.contains(&addon_key(addon.id))
    }

    /// What a room tells friends about this copy: its version and the DLCs
    /// in use.
    pub(crate) fn content(&self, disabled: &BTreeSet<String>) -> Content {
        Content {
            version: self.version(),
            version_name: self.version_name().map(str::to_owned),
            addons: self
                .addons
                .iter()
                .filter(|addon| Self::enabled(addon, disabled))
                .map(|addon| RoomAddon {
                    id: addon.id,
                    name: addon.name.clone(),
                })
                .collect(),
        }
    }
}

/// How this copy differs from the one a friend's room tells about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Mismatch {
    /// The two versions (the friend's, then this one's), when they differ.
    pub(crate) versions: Option<(String, String)>,
    /// DLCs the friend plays with and this copy does not.
    pub(crate) missing: Vec<String>,
    /// DLCs this copy plays with and the friend's does not.
    pub(crate) extra: Vec<String>,
}

impl Mismatch {
    /// Compares `mine` with `theirs`; `None` when they match.
    pub(crate) fn between(theirs: &Content, mine: &Content) -> Option<Self> {
        let name = |content: &Content| {
            content
                .version_name
                .clone()
                .unwrap_or_else(|| format!("v{}", content.version))
        };
        let ids = |content: &Content| content.addons.iter().map(|a| a.id).collect::<BTreeSet<_>>();
        let (their_ids, my_ids) = (ids(theirs), ids(mine));
        let mismatch = Self {
            versions: (theirs.version != mine.version).then(|| (name(theirs), name(mine))),
            missing: theirs
                .addons
                .iter()
                .filter(|a| !my_ids.contains(&a.id))
                .map(|a| a.name.clone())
                .collect(),
            extra: mine
                .addons
                .iter()
                .filter(|a| !their_ids.contains(&a.id))
                .map(|a| a.name.clone())
                .collect(),
        };
        (mismatch != Self::default()).then_some(mismatch)
    }
}

/// What one Switch file is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Game {
        id: u64,
        version: u32,
        version_name: Option<String>,
        /// Its program is a Switch 2 one.
        switch2: bool,
    },
    Update {
        base: u64,
        version: u32,
        version_name: Option<String>,
        generation: u8,
        /// The program it brings is a Switch 2 one.
        switch2: bool,
    },
    /// One or more DLCs: title id, NCA and key generation of each.
    Addons {
        base: u64,
        items: Vec<(u64, String, u8)>,
    },
}

/// The keys to read Switch files with: `prod.keys` and `title.keys`.
struct Reader {
    keys: Keys,
    titles: Keys,
    header_key: [u8; 32],
    /// Which keys these are, to read files again when they change.
    stamp: keys::Stamp,
}

impl Reader {
    fn load(data: &Path) -> Option<Self> {
        let root = super::root(data);
        let stamp = keys::stamp(&root);
        let keys = keys::load(&root)?;
        let header_key = keys.header_key()?;
        Some(Self {
            titles: keys::load_titles(&root),
            keys,
            header_key,
            stamp,
        })
    }
}

/// What files were found to be, so a new scan reads only new or changed
/// files: by path, with the size and time of change it had and the keys it
/// was read with.
static SEEN: Mutex<Option<HashMap<PathBuf, Seen>>> = Mutex::new(None);

/// A file as it was when read: size, time of change, the keys in place (if
/// any), and what it was found to be.
type Seen = (u64, SystemTime, Option<keys::Stamp>, Option<Kind>);

/// What `path` is (blocking: it reads the file's headers, once).
fn kind_of(path: &Path, reader: Option<&Reader>) -> Option<Kind> {
    let stamp = fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
    let keyed = reader.map(|reader| reader.stamp);
    if let Some((len, modified)) = stamp {
        let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((l, m, k, kind)) = seen.as_ref().and_then(|seen| seen.get(path))
            && (*l, *m, *k) == (len, modified, keyed)
        {
            return kind.clone();
        }
    }
    let kind = match reader {
        // It needs no keys.
        _ if nup::is_nup(path) => nup::read(path).map(|nup| Kind::Game {
            id: base_of(nup.id),
            version: nup.version,
            version_name: nup.version_name,
            switch2: nup.switch2,
        }),
        _ if unpacked::is_unpacked(path) => unpacked::read(path).map(|program| Kind::Game {
            id: base_of(program.id),
            version: unpacked::version(path),
            version_name: None,
            switch2: program.switch2,
        }),
        Some(reader) => read(path, reader).or_else(|| named(path)),
        None => named(path),
    };
    if let Some((len, modified)) = stamp {
        SEEN.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(HashMap::new)
            .insert(path.to_path_buf(), (len, modified, keyed, kind.clone()));
    }
    kind
}

/// Reads what a game, update or DLC file is from its NCA headers.
fn read(path: &Path, reader: &Reader) -> Option<Kind> {
    let mut file = File::open(path).ok()?;
    let entries = nca::entries(path, &mut file).ok()?;
    let mut ncas = Vec::new();
    for entry in entries.iter().filter(|e| e.is_nca()).take(MAX_NCAS) {
        let mut header = vec![0u8; FULL_HEADER_LEN];
        section::read_at(&mut file, entry.offset, &mut header)?;
        nca::decrypt(&reader.header_key, &mut header).ok()?;
        let fields = nca::fields(&header).ok()?;
        ncas.push((entry, header, fields));
    }
    let low = |id: u64| id & KIND_BITS;
    let programs = || ncas.iter().filter(|(_, header, _)| header[0x205] == PROGRAM);
    // Whether a program of the file is a Switch 2 one.
    let switch2 = ncas
        .iter()
        .filter(|(_, header, _)| header[0x205] == PROGRAM)
        .any(|(entry, header, _)| {
            section::key(header, &reader.keys, &reader.titles, &mut file, &entries)
                .and_then(|key| {
                    Section::first(&file, entry, header, &key)?.pfs0_file("main.npdm", npdm::MAX_LEN)
                })
                .is_some_and(|metadata| npdm::is_switch2(&metadata) == Some(true))
        });
    // The version from the meta NCA of `id`.
    let mut version_of = |id: u64| -> u32 {
        ncas.iter()
            .filter(|(_, header, fields)| header[0x205] == META && fields.title_id == id)
            .find_map(|(entry, header, _)| {
                let key = section::key(header, &reader.keys, &reader.titles, &mut file, &entries)?;
                let cnmt = Section::first(&file, entry, header, &key)?.pfs0_file(".cnmt", CNMT_HEAD)?;
                Some(u32::from_le_bytes(cnmt.get(8..12)?.try_into().ok()?))
            })
            .unwrap_or(0)
    };
    // An update's program often carries the game's own title id, so only its
    // meta NCA tells the two apart. A file with the game and its update has
    // the game's meta NCA as well, and is a game.
    let metas = || {
        ncas.iter()
            .filter(|(_, header, _)| header[0x205] == META)
            .map(|(_, _, fields)| fields.title_id)
    };
    let update_meta = metas()
        .find(|&id| low(id) == UPDATE_BIT)
        .filter(|_| !metas().any(|id| low(id) < UPDATE_BIT));
    let update = programs()
        .map(|(_, _, fields)| fields.title_id)
        .find(|&id| low(id) & UPDATE_BIT != 0);
    if update_meta.is_none()
        && let Some((_, _, game)) = programs().find(|(_, _, f)| low(f.title_id) < UPDATE_BIT)
    {
        let id = base_of(game.title_id);
        let version = version_of(id);
        let version_name = icon::display_version(&mut file, &entries, &reader.keys, &reader.titles);
        return Some(Kind::Game {
            id,
            version,
            version_name,
            switch2,
        });
    }
    if let Some(id) = update_meta.or(update) {
        let generation = ncas
            .iter()
            // The update's own files, whatever id they carry; not DLCs packed
            // along, which may need newer keys than the update does.
            .filter(|(_, _, f)| base_of(f.title_id) == base_of(id) && low(f.title_id) & DLC_BIT == 0)
            .map(|(_, _, f)| f.generation)
            .max()
            .unwrap_or_default();
        let version = version_of(id);
        let version_name = icon::display_version(&mut file, &entries, &reader.keys, &reader.titles);
        return Some(Kind::Update {
            base: base_of(id),
            version,
            version_name,
            generation,
            switch2,
        });
    }
    let items: Vec<(u64, String, u8)> = ncas
        .iter()
        .filter(|(_, header, f)| header[0x205] == PUBLIC_DATA && low(f.title_id) & DLC_BIT != 0)
        .map(|(entry, _, f)| (f.title_id, entry.name.clone(), f.generation))
        .collect();
    let base = base_of(items.first()?.0);
    // One file holds the DLCs of one game.
    let items = items
        .into_iter()
        .filter(|(id, _, _)| base_of(*id) == base)
        .collect();
    Some(Kind::Addons { base, items })
}

/// What a file is by the title id in its name (`[0100152000023001]`), for
/// when it cannot be read (no keys yet): enough to keep updates and DLCs
/// out of the games, not to play them.
fn named(path: &Path) -> Option<Kind> {
    let name = path.file_name()?.to_str()?;
    let id = id_in(name)?;
    Some(if id & KIND_BITS == 0 {
        Kind::Game {
            id,
            version: 0,
            version_name: None,
            switch2: false,
        }
    } else if id & DLC_BIT != 0 {
        Kind::Addons {
            base: base_of(id),
            items: Vec::new(),
        }
    } else {
        Kind::Update {
            base: base_of(id),
            version: 0,
            version_name: None,
            generation: 0,
            switch2: false,
        }
    })
}

/// Whether the file `name` is an update or a DLC, not a game, by the title id
/// in it.
pub(crate) fn named_extra(name: &str) -> bool {
    matches!(
        named(Path::new(name)),
        Some(Kind::Update { .. } | Kind::Addons { .. })
    )
}

/// The title id in a file name: 16 hex digits starting with `01` (`04` for
/// the Switch 2's own), on their own.
fn id_in(name: &str) -> Option<u64> {
    let bytes = name.as_bytes();
    (0..bytes.len().saturating_sub(15)).find_map(|at| {
        let digits = &bytes[at..at + 16];
        let alone = |i: Option<usize>| {
            i.and_then(|i| bytes.get(i))
                .is_none_or(|b| !b.is_ascii_hexdigit())
        };
        ((digits.starts_with(b"01") || digits.starts_with(b"04"))
            && digits.iter().all(u8::is_ascii_hexdigit)
            && alone(at.checked_sub(1))
            && alone(Some(at + 16)))
        .then(|| u64::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok())
        .flatten()
    })
}

/// Whether the game at `path` is a Switch 2 one (blocking, as [`kind_of`];
/// `data` is the app's data folder, where the keys are).
pub(crate) fn is_switch2(data: &Path, path: &Path) -> bool {
    matches!(
        kind_of(path, Reader::load(data).as_ref()),
        Some(Kind::Game { switch2: true, .. })
    )
}

/// Takes the updates and DLCs out of `games` and gives each Switch game
/// what it has of them and the console it is for (blocking: it reads the
/// headers of files it has not seen yet). `data` is the app's data folder, where the keys are.
pub(crate) fn sort_out(games: &mut Vec<Game>, data: Option<&Path>) {
    if !games.iter().any(|g| g.console.is_switch()) {
        return;
    }
    let reader = data.and_then(Reader::load);
    let mut updates: BTreeMap<u64, Vec<Update>> = BTreeMap::new();
    let mut addons: BTreeMap<u64, Vec<Addon>> = BTreeMap::new();
    let mut found: HashMap<PathBuf, (Extras, bool)> = HashMap::new();
    games.retain(|game| {
        if !game.console.is_switch() {
            return true;
        }
        // An archived file can be read once it is unpacked; until then its
        // name (or the name inside) has to do.
        let (file, kind) = match &game.archive {
            None => (game.path.clone(), kind_of(&game.path, reader.as_ref())),
            Some(inside) => {
                if let Some(file) = data.and_then(|data| archive::unpacked(data, &game.path, inside)) {
                    let kind = kind_of(&file, reader.as_ref());
                    (file, kind)
                } else {
                    let kind = named(Path::new(&inside.entry)).or_else(|| named(&game.path));
                    // An update or DLC cannot be played from inside its
                    // archive: kept out of the games, and not handed over.
                    if matches!(kind, Some(Kind::Update { .. } | Kind::Addons { .. })) {
                        return false;
                    }
                    (game.path.clone(), kind)
                }
            }
        };
        match kind {
            Some(Kind::Game {
                id,
                version,
                version_name,
                switch2,
            }) => {
                let extras = Extras {
                    id,
                    version,
                    version_name,
                    ..Extras::default()
                };
                found.insert(game.path.clone(), (extras, switch2));
                true
            }
            Some(Kind::Update {
                base,
                version,
                version_name,
                generation,
                switch2,
            }) => {
                updates.entry(base).or_default().push(Update {
                    path: file,
                    version,
                    version_name,
                    generation,
                    switch2,
                });
                false
            }
            Some(Kind::Addons { base, items }) => {
                let stem = game.path.file_stem().unwrap_or_default().to_string_lossy();
                let name = library::clean_title(&stem);
                let several = items.len() > 1;
                addons
                    .entry(base)
                    .or_default()
                    .extend(items.into_iter().map(|(id, nca, generation)| Addon {
                        id,
                        name: if several {
                            format!("{name} {}", id & 0xFFF)
                        } else {
                            name.clone()
                        },
                        path: file.clone(),
                        nca,
                        generation,
                    }));
                false
            }
            None => true,
        }
    });
    for list in updates.values_mut() {
        list.sort_by_key(|update| std::cmp::Reverse(update.version));
    }
    join_up(games, found, &updates, &addons);
}

/// Gives each Switch game what was `found` in its file, its `updates` and
/// `addons` (by the game's id), and the console it is for.
fn join_up(
    games: &mut [Game],
    mut found: HashMap<PathBuf, (Extras, bool)>,
    updates: &BTreeMap<u64, Vec<Update>>,
    addons: &BTreeMap<u64, Vec<Addon>>,
) {
    for game in games.iter_mut().filter(|game| game.console.is_switch()) {
        let (extras, mut switch2) = found
            .remove(&game.path)
            .map_or((None, false), |(extras, switch2)| (Some(extras), switch2));
        if let Some(mut extras) = extras {
            extras.updates = updates.get(&extras.id).cloned().unwrap_or_default();
            extras.addons = own_addons(addons, extras.id, &game.title);
            // An update can turn a Switch game into its Switch 2 edition.
            switch2 |= extras.update().is_some_and(|update| update.switch2);
            game.extras = Some(extras);
        }
        // What cannot be told apart is a Switch game.
        game.console = if switch2 && cfg!(windows) {
            Console::Switch2
        } else {
            Console::Switch
        };
        game.together = game.console.together();
    }
}

/// The DLCs of the game `id`, called `title`, by title id.
fn own_addons(addons: &BTreeMap<u64, Vec<Addon>>, id: u64, title: &str) -> Vec<Addon> {
    let mut own: Vec<Addon> = addons.get(&id).cloned().unwrap_or_default();
    // The same DLC in two files counts once.
    own.sort_by_key(|addon| addon.id);
    own.dedup_by_key(|addon| addon.id);
    for addon in &mut own {
        addon.name = without_title(&addon.name, title);
    }
    own
}

/// A DLC's name without the game's in front ("Mario Kart 8 Deluxe -
/// Booster Course Pass" is "Booster Course Pass" on the game's page).
fn without_title(name: &str, title: &str) -> String {
    let rest = name
        .get(..title.len())
        .filter(|start| start.eq_ignore_ascii_case(title))
        .map_or(name, |_| &name[title.len()..]);
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || "-:\u{2013}\u{2014}|".contains(c));
    if rest.is_empty() {
        name.to_owned()
    } else {
        rest.to_owned()
    }
}

/// Why an update cannot be played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateError {
    /// It needs newer keys than those in place.
    KeysTooOld,
}

/// Checks the update the game plays with against the keys in place
/// (`newest`, their newest generation). Those keys cannot read the version of
/// an update that needs newer ones (it stays 0), so it is not the one
/// [`Extras::update`] gives, and stops the start all the same.
pub(crate) fn check(extras: &Extras, newest: Option<u8>) -> Result<(), UpdateError> {
    let unread = extras.updates.iter().filter(|update| update.version == 0);
    if extras
        .update()
        .into_iter()
        .chain(unread)
        .any(|update| Some(update.generation) > newest)
    {
        return Err(UpdateError::KeysTooOld);
    }
    Ok(())
}

/// The files Lichii has to read for the game's update and the DLCs not
/// `disabled`, which it takes as they are. One file can hold several DLCs: it
/// comes along while any of them is on. DLCs that need newer keys than those
/// in place (`newest`) stay off.
pub(crate) fn files(extras: &Extras, disabled: &BTreeSet<String>, newest: Option<u8>) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = extras
        .update()
        .map(|update| update.path.clone())
        .into_iter()
        .collect();
    for addon in &extras.addons {
        if Extras::enabled(addon, disabled)
            && Some(addon.generation) <= newest
            && !files.contains(&addon.path)
        {
            files.push(addon.path.clone());
        }
    }
    files
}

/// Tells Ryubing (data folder `root`) to load the game's update and the
/// DLCs not `disabled`, in the files its own manager writes. DLCs that need
/// newer keys than those in place (`newest`) stay off: the game would fail
/// on them.
pub(crate) fn hand_over(
    root: &Path,
    extras: &Extras,
    disabled: &BTreeSet<String>,
    newest: Option<u8>,
) -> io::Result<()> {
    let dir = root.join("games").join(format!("{:016x}", extras.id));
    fs::create_dir_all(&dir)?;
    let mut containers: BTreeMap<&Path, Vec<serde_json::Value>> = BTreeMap::new();
    for addon in &extras.addons {
        let enabled = Extras::enabled(addon, disabled) && Some(addon.generation) <= newest;
        containers.entry(&addon.path).or_default().push(json!({
            "path": format!("/{}", addon.nca),
            "title_id": addon.id,
            "is_enabled": enabled,
        }));
    }
    let dlc: Vec<_> = containers
        .into_iter()
        .map(|(path, ncas)| json!({ "path": path.to_string_lossy(), "dlc_nca_list": ncas }))
        .collect();
    write_json(&dir.join("dlc.json"), &json!(dlc))?;
    let updates = dir.join("updates.json");
    match extras.update() {
        Some(update) => write_json(
            &updates,
            &json!({
                "selected": update.path.to_string_lossy(),
                "paths": extras.updates.iter().map(|u| u.path.to_string_lossy()).collect::<Vec<_>>(),
            }),
        ),
        None => match fs::remove_file(&updates) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
    }
}

fn write_json(path: &Path, value: &serde_json::Value) -> io::Result<()> {
    super::ryubing::write_atomic(path, &serde_json::to_vec_pretty(value).map_err(io::Error::other)?)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;
    use crate::play::players::Players;
    use crate::play::switch::nca::tests::{KEY, padded, pfs0, sealed_as};

    const GAME: u64 = 0x0100_1520_0002_2000;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("overlan-content-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).ok();
        dir
    }

    fn reader() -> Reader {
        let keys = Keys::parse(&format!("header_key = {}", overlan_lobby::to_hex(&KEY)));
        Reader {
            header_key: KEY,
            titles: Keys::default(),
            keys,
            stamp: keys::Stamp::default(),
        }
    }

    /// An NSP of NCAs: name, content type, title id and generation.
    fn nsp(path: &Path, ncas: &[(&str, u8, u64, u8)]) -> io::Result<()> {
        let files: Vec<(&str, Vec<u8>)> = ncas
            .iter()
            .map(|&(name, kind, id, generation)| (name, padded(&sealed_as(generation, id, kind))))
            .collect();
        File::create(path)?.write_all(&pfs0(&files))
    }

    fn game(path: PathBuf, title: &str) -> Game {
        Game {
            path,
            title: title.into(),
            console: Console::Switch,
            size: 1,
            together: Console::Switch.together(),
            archive: None,
            players: Players::default(),
            extras: None,
            lichii: false,
        }
    }

    #[test]
    fn files_say_what_they_are_by_their_title_ids() -> io::Result<()> {
        let dir = temp("kinds");
        let reader = reader();
        let base = dir.join("base.nsp");
        nsp(&base, &[("m.nca", META, GAME, 0), ("p.nca", PROGRAM, GAME, 0)])?;
        assert!(matches!(read(&base, &reader), Some(Kind::Game { id: GAME, .. })));
        let update = dir.join("update.nsp");
        nsp(
            &update,
            &[
                ("p.nca", PROGRAM, GAME | 0x800, 0x10),
                ("c.nca", 2, GAME | 0x800, 0x11),
            ],
        )?;
        assert_eq!(
            read(&update, &reader),
            Some(Kind::Update {
                base: GAME,
                version: 0,
                version_name: None,
                generation: 0x11,
                switch2: false,
            })
        );
        // Super Smash Bros. Ultimate's: the program has the game's own id.
        let update = dir.join("update-with-the-games-id.nsp");
        nsp(
            &update,
            &[("p.nca", PROGRAM, GAME, 7), ("m.nca", META, GAME | 0x800, 7)],
        )?;
        assert_eq!(
            read(&update, &reader),
            Some(Kind::Update {
                base: GAME,
                version: 0,
                version_name: None,
                generation: 7,
                switch2: false,
            })
        );
        let both = dir.join("game-with-its-update.nsp");
        nsp(
            &both,
            &[
                ("up.nca", PROGRAM, GAME, 7),
                ("um.nca", META, GAME | 0x800, 7),
                ("gp.nca", PROGRAM, GAME, 2),
                ("gm.nca", META, GAME, 2),
            ],
        )?;
        assert!(matches!(read(&both, &reader), Some(Kind::Game { id: GAME, .. })));
        // A DLC packed with the update says nothing of the update's keys.
        let with_dlc = dir.join("update-with-a-dlc.nsp");
        nsp(
            &with_dlc,
            &[
                ("p.nca", PROGRAM, GAME, 7),
                ("m.nca", META, GAME | 0x800, 7),
                ("d.nca", PUBLIC_DATA, GAME | 0x1001, 0x11),
            ],
        )?;
        assert!(matches!(
            read(&with_dlc, &reader),
            Some(Kind::Update {
                base: GAME,
                generation: 7,
                ..
            })
        ));
        let dlc = dir.join("dlc.nsp");
        nsp(
            &dlc,
            &[
                ("a.nca", PUBLIC_DATA, GAME + 0x1001, 2),
                ("b.nca", PUBLIC_DATA, GAME + 0x1002, 3),
            ],
        )?;
        assert_eq!(
            read(&dlc, &reader),
            Some(Kind::Addons {
                base: GAME,
                items: vec![
                    (GAME + 0x1001, "a.nca".into(), 2),
                    (GAME + 0x1002, "b.nca".into(), 3)
                ]
            })
        );
        fs::remove_dir_all(dir)
    }

    /// Reads real files: the keys file in `OVERLAN_TEST_KEYS` and the
    /// games, updates or DLCs in `OVERLAN_TEST_SWITCH_FILES` (separated by
    /// `;`).
    #[test]
    #[ignore = "needs a real Switch keys file and game files"]
    #[allow(clippy::print_stdout)] // a report for the person running it
    fn real_files() {
        let (Some(keys_file), Some(files)) = (
            std::env::var_os("OVERLAN_TEST_KEYS"),
            std::env::var("OVERLAN_TEST_SWITCH_FILES").ok(),
        ) else {
            panic!("set OVERLAN_TEST_KEYS and OVERLAN_TEST_SWITCH_FILES");
        };
        let keys = Keys::parse(&fs::read_to_string(keys_file).unwrap_or_default());
        let reader = Reader {
            header_key: keys.header_key().unwrap_or_else(|| panic!("no header key")),
            titles: Keys::default(),
            keys,
            stamp: keys::Stamp::default(),
        };
        for file in files.split(';') {
            let kind = read(Path::new(file), &reader);
            println!("{file}: {kind:?}");
            assert!(kind.is_some(), "{file} could not be read");
        }
    }

    #[test]
    fn names_tell_the_kind_when_nothing_can_be_read() {
        assert!(matches!(
            named(Path::new("Mario Kart 8 Deluxe [0100152000022000][v0].nsp")),
            Some(Kind::Game { id: GAME, .. })
        ));
        assert!(matches!(
            named(Path::new("MK8D Update [0100152000022800][v196608].nsp")),
            Some(Kind::Update { base: GAME, .. })
        ));
        assert!(matches!(
            named(Path::new("MK8D DLC [0100152000023001].nsp")),
            Some(Kind::Addons { base: GAME, .. })
        ));
        assert!(matches!(
            named(Path::new("Update [0400123456780800].nsp")),
            Some(Kind::Update {
                base: 0x0400_1234_5678_0000,
                ..
            })
        ));
        assert_eq!(named(Path::new("Mario Kart 8 Deluxe.nsp")), None);
        // Longer runs of digits are not title ids.
        assert_eq!(id_in("x0100152000022000aa"), None);
        assert_eq!(id_in("x01001520000220000"), None);
    }

    #[test]
    fn the_library_keeps_games_and_joins_updates_and_dlcs_to_them() -> io::Result<()> {
        let dir = temp("library");
        nsp(&dir.join("Kart.nsp"), &[("p.nca", PROGRAM, GAME, 0)])?;
        nsp(
            &dir.join("Kart Update.nsp"),
            &[("p.nca", PROGRAM, GAME | 0x800, 0)],
        )?;
        nsp(
            &dir.join("Mario Kart 8 Deluxe - Booster Course Pass.nsp"),
            &[("d.nca", PUBLIC_DATA, GAME + 0x1001, 0)],
        )?;
        // Another game's DLC with no game here: kept out, joined to nothing.
        nsp(
            &dir.join("Other DLC.nsp"),
            &[("d.nca", PUBLIC_DATA, 0x0100_0000_0001_1001, 0)],
        )?;
        let reader = reader();
        let mut games: Vec<Game> = [
            "Kart.nsp",
            "Kart Update.nsp",
            "Mario Kart 8 Deluxe - Booster Course Pass.nsp",
            "Other DLC.nsp",
        ]
        .iter()
        .map(|name| game(dir.join(name), "Mario Kart 8 Deluxe"))
        .collect();
        games.push(Game {
            console: Console::Snes,
            ..game(dir.join("Kart.sfc"), "Super Mario Kart")
        });

        // As `sort_out` does, with the test keys.
        let kinds: Vec<_> = games
            .iter()
            .map(|g| (g.path.clone(), read(&g.path, &reader)))
            .collect();
        let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
        let map = seen.get_or_insert_with(HashMap::new);
        for (path, kind) in kinds {
            let meta = fs::metadata(&path).ok();
            if let Some(meta) = meta {
                map.insert(path, (meta.len(), meta.modified()?, None, kind));
            }
        }
        drop(seen);
        sort_out(&mut games, None);

        let names: Vec<_> = games
            .iter()
            .map(|g| g.path.file_name().map(|f| f.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, [Some("Kart.nsp".to_owned()), Some("Kart.sfc".to_owned())]);
        let extras = games[0].extras.clone().unwrap_or_default();
        assert_eq!(extras.id, GAME);
        assert_eq!(extras.updates.len(), 1);
        assert_eq!(extras.addons.len(), 1);
        assert_eq!(extras.addons[0].name, "Booster Course Pass");
        assert_eq!(extras.addons[0].nca, "d.nca");
        assert_eq!(games[1].extras, None);
        fs::remove_dir_all(dir)
    }

    fn extras(dir: &Path) -> Extras {
        Extras {
            id: GAME,
            version: 0,
            version_name: Some("1.0.0".into()),
            updates: vec![
                Update {
                    path: dir.join("v3.nsp"),
                    version: 0x30000,
                    version_name: Some("3.0.3".into()),
                    generation: 0x10,
                    switch2: false,
                },
                Update {
                    path: dir.join("v2.nsp"),
                    version: 0x20000,
                    version_name: Some("2.4.0".into()),
                    generation: 0x0a,
                    switch2: false,
                },
            ],
            addons: vec![
                Addon {
                    id: GAME + 0x1001,
                    name: "Wave 1".into(),
                    path: dir.join("pass.nsp"),
                    nca: "a.nca".into(),
                    generation: 0x0a,
                },
                Addon {
                    id: GAME + 0x1002,
                    name: "Wave 2".into(),
                    path: dir.join("pass.nsp"),
                    nca: "b.nca".into(),
                    generation: 0x12,
                },
            ],
        }
    }

    const AREA_KEY: [u8; 16] = [0x21; 16];
    const SECTION_KEY: [u8; 16] = [0x43; 16];

    /// A program's NCA whose files (`main.npdm` for the Switch 2 or not) are
    /// encrypted as the real ones are, with made-up keys.
    fn program_nca(id: u64, switch2: bool) -> Vec<u8> {
        use aes::Aes128;
        use aes::cipher::generic_array::GenericArray;
        use aes::cipher::{BlockEncrypt as _, KeyInit as _};

        let files = pfs0(&[
            ("main", vec![1, 2, 3]),
            ("main.npdm", crate::play::switch::npdm::tests::npdm(switch2)),
        ]);
        let encrypt = |key: &[u8; 16], block: [u8; 16]| -> [u8; 16] {
            let mut block = GenericArray::from(block);
            Aes128::new(GenericArray::from_slice(key)).encrypt_block(&mut block);
            block.into()
        };
        let mut nca = vec![0u8; FULL_HEADER_LEN];
        nca[0x200..0x204].copy_from_slice(b"NCA3");
        nca[0x205] = PROGRAM;
        nca[0x210..0x218].copy_from_slice(&id.to_le_bytes());
        nca[0x220] = 1;
        // Its one section starts right after the header, its files 0x200 in.
        nca[0x240..0x244].copy_from_slice(&6u32.to_le_bytes());
        nca[0x320..0x330].copy_from_slice(&encrypt(&AREA_KEY, SECTION_KEY));
        nca[0x403] = 2;
        nca[0x404] = 3;
        nca[0x440..0x448].copy_from_slice(&0x200u64.to_le_bytes());
        nca[0x540..0x548].copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        nca::tests::seal(&mut nca);
        let mut section = vec![0u8; 0x200];
        section.extend(files);
        section.resize(section.len().next_multiple_of(16), 0);
        for (index, block) in section.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let mut counter = [0u8; 16];
            counter[..8].copy_from_slice(&0x0102_0304_0506_0708u64.to_be_bytes());
            counter[8..].copy_from_slice(&(0xC0 + index as u64).to_be_bytes());
            for (byte, mask) in block.iter_mut().zip(encrypt(&SECTION_KEY, counter)) {
                *byte ^= mask;
            }
        }
        nca.extend(section);
        nca
    }

    #[test]
    fn a_games_program_tells_which_switch_it_is_for() -> io::Result<()> {
        let dir = temp("switch2");
        let games_dir = dir.join("games");
        fs::create_dir_all(&games_dir)?;
        let system = super::super::root(&dir).join("system");
        fs::create_dir_all(&system)?;
        fs::write(
            system.join("prod.keys"),
            format!(
                "header_key = {}\nkey_area_key_application_00 = {}\n",
                overlan_lobby::to_hex(&KEY),
                overlan_lobby::to_hex(&AREA_KEY)
            ),
        )?;
        let new: u64 = 0x0400_0000_0001_0000;
        let write = |name: &str, id: u64, switch2: bool| {
            fs::write(games_dir.join(name), pfs0(&[("p.nca", program_nca(id, switch2))]))
        };
        // The names say the opposite of what the files are.
        write("A Switch game.nsp", new, true)?;
        write("A Switch 2 game [NSW2].nsp", GAME, false)?;
        write("An update.nsp", new | 0x800, true)?;
        // One whose program cannot be read stays a Switch game.
        nsp(
            &games_dir.join("Unreadable.nsp"),
            &[("p.nca", PROGRAM, GAME + 0x2000, 0)],
        )?;
        fs::write(
            games_dir.join("Packed.nup"),
            nup::tests::nup(&[(
                new + 0x2000,
                0,
                0,
                vec![(1, crate::play::switch::npdm::tests::npdm(true))],
            )]),
        )?;
        let games = library::scan(&games_dir, Some(&dir), &BTreeMap::new(), &BTreeSet::new());
        let found: BTreeMap<String, Console> = games
            .iter()
            .map(|game| (game.title.clone(), game.console))
            .collect();
        let switch2 = if cfg!(windows) {
            Console::Switch2
        } else {
            Console::Switch
        };
        assert_eq!(found["A Switch game"], switch2);
        assert_eq!(found["A Switch 2 game"], Console::Switch);
        assert_eq!(found["Unreadable"], Console::Switch);
        assert_eq!(found.get("Packed").copied(), cfg!(windows).then_some(switch2));
        let first = games.iter().find(|game| game.title == "A Switch game");
        assert_eq!(first.map(|game| game.together), Some(switch2.together()));
        let updates = first
            .and_then(|game| game.extras.as_ref())
            .map(|e| e.updates.len());
        assert_eq!(updates, Some(1), "its update is joined to it");
        assert!(!found.contains_key("An update"));
        assert!(is_switch2(&dir, &games_dir.join("A Switch game.nsp")));
        // Without the keys nothing tells them apart but a NUP, which needs none.
        fs::remove_file(system.join("prod.keys"))?;
        let games = library::scan(&games_dir, Some(&dir), &BTreeMap::new(), &BTreeSet::new());
        let still: Vec<&str> = games
            .iter()
            .filter(|game| game.console != Console::Switch)
            .map(|game| game.title.as_str())
            .collect();
        assert_eq!(still, if cfg!(windows) { vec!["Packed"] } else { vec![] });
        fs::remove_dir_all(dir)
    }

    #[test]
    fn ryubing_is_told_the_newest_update_and_the_dlcs_left_on() -> io::Result<()> {
        let dir = temp("hand-over");
        let extras = extras(&dir);
        let off = BTreeSet::from([addon_key(GAME + 0x1001)]);
        hand_over(&dir, &extras, &off, Some(0x12))?;
        let folder = dir.join("games").join("0100152000022000");
        let read = |name: &str| -> serde_json::Value {
            serde_json::from_slice(&fs::read(folder.join(name)).unwrap_or_default()).unwrap_or_default()
        };
        let updates = read("updates.json");
        assert_eq!(updates["selected"], json!(dir.join("v3.nsp").to_string_lossy()));
        assert_eq!(updates["paths"].as_array().map(Vec::len), Some(2));
        let dlc = read("dlc.json");
        assert_eq!(dlc[0]["path"], json!(dir.join("pass.nsp").to_string_lossy()));
        let ncas = &dlc[0]["dlc_nca_list"];
        assert_eq!(ncas[0]["path"], json!("/a.nca"));
        assert_eq!(ncas[0]["title_id"], json!(GAME + 0x1001));
        assert_eq!(ncas[0]["is_enabled"], json!(false));
        assert_eq!(ncas[1]["is_enabled"], json!(true));

        // Keys too old for the second DLC: it stays off. No update: none.
        let plain = Extras {
            updates: Vec::new(),
            ..extras.clone()
        };
        hand_over(&dir, &plain, &BTreeSet::new(), Some(0x11))?;
        assert!(!folder.join("updates.json").exists());
        let ncas = &read("dlc.json")[0]["dlc_nca_list"];
        assert_eq!(
            (ncas[0]["is_enabled"].clone(), ncas[1]["is_enabled"].clone()),
            (json!(true), json!(false))
        );
        assert_eq!(check(&extras, Some(0x0f)), Err(UpdateError::KeysTooOld));
        assert_eq!(check(&extras, Some(0x10)), Ok(()));
        // Lichii reads the same choice as files.
        let (update, pass) = (dir.join("v3.nsp"), dir.join("pass.nsp"));
        assert_eq!(files(&extras, &off, Some(0x12)), [update.clone(), pass]);
        assert_eq!(files(&extras, &off, Some(0x11)), [update], "both waves are off");
        fs::remove_dir_all(dir)
    }

    #[test]
    fn a_friends_copy_is_compared_by_version_and_dlcs() {
        let dir = PathBuf::from("games");
        let host = extras(&dir).content(&BTreeSet::new());
        assert_eq!(host.version, 0x30000);
        assert_eq!(host.version_name.as_deref(), Some("3.0.3"));
        assert_eq!(Mismatch::between(&host, &host), None);

        let older = Extras {
            updates: extras(&dir).updates[1..].to_vec(),
            ..extras(&dir)
        };
        let mine = older.content(&BTreeSet::from([addon_key(GAME + 0x1002)]));
        let mismatch = Mismatch::between(&host, &mine).unwrap_or_default();
        assert_eq!(mismatch.versions, Some(("3.0.3".into(), "2.4.0".into())));
        assert_eq!(mismatch.missing, ["Wave 2"]);
        assert_eq!(mismatch.extra, Vec::<String>::new());

        // An update older than the game file is not used.
        let newer_cartridge = Extras {
            version: 0x40000,
            version_name: Some("4.0.0".into()),
            ..extras(&dir)
        };
        assert_eq!(newer_cartridge.update(), None);
        assert_eq!(newer_cartridge.version_name(), Some("4.0.0"));
    }

    #[test]
    fn dlc_names_lose_the_games_name() {
        assert_eq!(
            without_title("Mario Kart 8 Deluxe - Booster Course Pass", "Mario Kart 8 Deluxe"),
            "Booster Course Pass"
        );
        assert_eq!(
            without_title("Booster Pass", "Mario Kart 8 Deluxe"),
            "Booster Pass"
        );
        assert_eq!(
            without_title("Mario Kart 8 Deluxe", "Mario Kart 8 Deluxe"),
            "Mario Kart 8 Deluxe"
        );
        // A title that ends inside a letter of the name is no prefix.
        assert_eq!(without_title("\u{d1}and\u{fa}", "N"), "\u{d1}and\u{fa}");
    }

    #[test]
    fn an_update_the_keys_cannot_read_stops_the_start() {
        // What `read` makes of an update sealed with newer keys: its
        // generation, from the header, and no version.
        let unread = Update {
            path: "v4.nsp".into(),
            version: 0,
            version_name: None,
            generation: 0x12,
            switch2: false,
        };
        let mut extras = Extras {
            updates: vec![unread.clone()],
            ..extras(Path::new("games"))
        };
        assert_eq!(check(&extras, Some(0x11)), Err(UpdateError::KeysTooOld));
        assert_eq!(check(&extras, Some(0x12)), Ok(()));
        // Next to an older one that can be read, too.
        extras.updates = self::extras(Path::new("games")).updates;
        extras.updates.push(unread);
        assert_eq!(check(&extras, Some(0x11)), Err(UpdateError::KeysTooOld));
    }

    #[test]
    fn new_keys_read_the_files_again() -> io::Result<()> {
        let dir = temp("new-keys");
        let system = super::super::root(&dir).join("system");
        fs::create_dir_all(&system)?;
        let keys = |header: &[u8; 32]| {
            format!(
                "header_key = {}\nkey_area_key_application_00 = 000102030405060708090a0b0c0d0e0f\n",
                overlan_lobby::to_hex(header)
            )
        };
        let file = dir.join("Kart.nsp");
        nsp(&file, &[("p.nca", PROGRAM, GAME, 0)])?;
        fs::write(system.join("prod.keys"), keys(&[9; 32]))?;
        assert_eq!(kind_of(&file, Reader::load(&dir).as_ref()), None);
        fs::write(system.join("prod.keys"), keys(&KEY) + "\n")?;
        assert!(matches!(
            kind_of(&file, Reader::load(&dir).as_ref()),
            Some(Kind::Game { id: GAME, .. })
        ));
        fs::remove_dir_all(dir)
    }
}
