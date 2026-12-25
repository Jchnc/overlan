//! Headless snapshots of every screen and state.
//!
//! Each scene builds an [`App`] from fake service snapshots and library
//! fixtures, then lays out and draws its view with the software renderer
//! (no window, no GPU, no service). By default every scene is drawn once at
//! the smallest window size, which catches panics and layout bugs. With
//! `OVERLAN_SNAPSHOTS=1` every scene is also rasterized at several window
//! sizes into `target/ui-snapshots/<scene>-<width>x<height>.png` for review:
//!
//! ```text
//! OVERLAN_SNAPSHOTS=1 cargo test -p overlan snapshots -- --nocapture
//! ```
//!
//! `OVERLAN_SNAPSHOTS=<filter>` limits the PNGs to the scenes whose name
//! contains the filter.
// Panicking is how tests fail.
#![allow(clippy::expect_used)]

mod effects;
mod library;
mod start;

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use iced::advanced::renderer::Headless;
use iced::advanced::{clipboard, mouse};
use iced::{Event, Point, Size, Theme, window};
use iced_runtime::user_interface::{Cache, UserInterface};
use overlan_ipc::{
    ChatMessage, ConnectionPrefs, DirectState, FailureCode, Hosting, InviteInfo, Member, PathChoice,
    PathInfo, PathKind, PathNote, PathRole, Quality, Role, RouteInfo, RouteReason, SelfInfo, ServerStats,
    Snapshot, Status, Transport, TransportChoice, UpdateInfo,
};
use overlan_lobby::{Mode, Offer};
use overlan_ui::theme;
use overlan_ui::widget::toast;

use super::{App, ImportUpdate, Link, Message, Toast};
use crate::action::{Dialog, MenuTarget, Purpose, Tab};
use crate::i18n::{Key, Lang};
use crate::ipc::LinkIssue;
use crate::play::catalog::Console;
use crate::play::import::{Progress, Reason, Report};
use crate::play::join::Choice;
use crate::play::library::Game;
use crate::play::settings::PlaySettings;
use crate::play::switch;
use crate::prefs::Prefs;
use crate::screen::play::problem::{Fix, Problem};
use crate::screen::{play, settings};

#[path = "snapshots/settings.rs"]
mod settings_scenes;

/// The window sizes the PNGs are drawn at: the smallest the window allows,
/// a common laptop size, full HD and 1440p.
const SIZES: [(f32, f32); 4] = [
    (900.0, 620.0),
    (1296.0, 859.0),
    (1920.0, 1080.0),
    (2560.0, 1440.0),
];

/// Unix seconds of the fixtures' "now" (2026-12-17).
const NOW: u64 = 1_797_465_600;

// ----- fixtures ----------------------------------------------------------

fn me() -> SelfInfo {
    SelfInfo {
        node_id: 1,
        name: "Jean".into(),
        address: Ipv4Addr::new(10, 77, 0, 2),
        role: Role::Owner,
    }
}

pub(super) fn snapshot(status: Status) -> Snapshot {
    Snapshot {
        service_version: "0.13.0".into(),
        status,
        network_name: Some("Viernes de juegos".into()),
        me: Some(me()),
        transport: (status == Status::Connected).then_some(Transport::Udp),
        reports: false,
        server_quality: Quality {
            rtt_ms: Some(38),
            loss_pct: Some(0),
            jitter_ms: Some(2),
        },
        server_address: Some(SocketAddr::from(([203, 0, 113, 10], 5443))),
        public_address: Some(SocketAddr::from(([198, 51, 100, 7], 51_820))),
        nat_strict: Some(false),
        members: Vec::new(),
        hosting: None,
        chat: Vec::new(),
        problem: None,
        update: None,
        update_channel: Some(overlan_ipc::UpdateChannel::Stable),
        connection: Some(ConnectionPrefs::default()),
        udp_retry_in_secs: None,
    }
}

fn path(kind: PathKind, role: PathRole, rtt: u32) -> PathInfo {
    PathInfo {
        kind,
        detail: (kind == PathKind::Direct).then(|| "198.51.100.20:41000".into()),
        role,
        score_ms: Some(rtt + 2),
        quality: Quality {
            rtt_ms: Some(rtt),
            loss_pct: Some(0),
            jitter_ms: Some(1),
        },
        dead: false,
    }
}

pub(super) fn member(index: u32, name: &str, online: bool) -> Member {
    let direct = index % 3 != 2;
    let kind = if direct { PathKind::Direct } else { PathKind::Relay };
    let rtt = 12 + index * 7 % 90;
    Member {
        node_id: 10 + index,
        name: name.into(),
        address: Ipv4Addr::new(10, 77, 0, u8::try_from(10 + index).unwrap_or(250)),
        role: Role::Member,
        online,
        last_seen: NOW - u64::from(index) * 3_700,
        hosting: None,
        path: online.then_some(kind),
        quality: if online {
            Quality {
                rtt_ms: Some(rtt),
                loss_pct: Some(0),
                jitter_ms: Some(2),
            }
        } else {
            Quality::default()
        },
        server_rtt_ms: online.then_some(40),
        paths: if online {
            vec![
                path(kind, PathRole::Main, rtt),
                path(PathKind::Relay, PathRole::Standby, rtt + 30),
            ]
        } else {
            Vec::new()
        },
        route: online.then_some(RouteInfo {
            reason: RouteReason::Fastest,
            hold_left_secs: 0,
            recent_switches: 0,
            since_switch_secs: Some(600),
        }),
        direct: if direct {
            DirectState::Open
        } else {
            DirectState::BothStrict
        },
        nat_strict: Some(!direct),
        racing: false,
        up_to_date: Some(true),
        version: Some("0.14.0".into()),
        note: None,
    }
}

const NAMES: [&str; 40] = [
    "Ana", "Bruno", "Carla", "Diego", "Elena", "Fede", "Gabi", "Hugo", "Inés", "Javi", "Karla", "Luis",
    "Marta", "Nico", "Olga", "Pablo", "Quique", "Rosa", "Sergio", "Tere", "Ulises", "Vero", "Walter",
    "Ximena", "Yago", "Zoe", "Alba", "Beto", "Cami", "Dani", "Eva", "Fito", "Gala", "Héctor", "Iker",
    "Juana", "Kike", "Lola", "Mateo", "Nora",
];

fn members(n: usize) -> Vec<Member> {
    NAMES
        .iter()
        .take(n)
        .enumerate()
        .map(|(i, name)| {
            let i = u32::try_from(i).unwrap_or(0);
            member(i, name, i % 4 != 3)
        })
        .collect()
}

fn game(title: &str, console: Console) -> Game {
    Game {
        path: PathBuf::from(format!("D:/Juegos/{title}.{}", console.badge().to_lowercase())),
        title: title.into(),
        console,
        size: 64 * 1024 * 1024,
        together: console.together(),
        archive: None,
        players: crate::play::players::Players::default(),
        extras: None,
        lichii: false,
    }
}

fn library() -> Vec<Game> {
    vec![
        game("Contra", Console::Nes),
        game("Super Mario Bros. 3", Console::Nes),
        game("Super Mario Kart", Console::Snes),
        game("Street Fighter II Turbo", Console::Snes),
        game("Sonic the Hedgehog 2", Console::Genesis),
        game("Pokémon Edición Roja", Console::GameBoy),
        game("Pokémon Esmeralda", Console::Gba),
        game("Mario Kart DS", Console::Ds),
        game("New Super Mario Bros.", Console::Ds),
        game("Crash Team Racing", Console::Ps1),
        game("Mario Kart 64", Console::N64),
        game("Super Smash Bros. Melee", Console::GameCube),
        game(
            "Tekken Tag Tournament: Edición Especial Extendida para Coleccionistas",
            Console::Ps2,
        ),
        game("Mario Kart 8 Deluxe", Console::Switch),
        #[cfg(windows)]
        game("Mario Kart World", Console::Switch2),
    ]
}

/// An app connected to the service, on the main screen.
fn main_app(lang: Lang, members_count: usize) -> App {
    let mut snapshot = snapshot(Status::Connected);
    snapshot.members = members(members_count);
    app_with(lang, Some(snapshot))
}

pub(super) fn app_with(lang: Lang, snapshot: Option<Snapshot>) -> App {
    let prefs = Prefs {
        language: Some(lang),
        diagnostics_noticed: true,
        ..Prefs::default()
    };
    let mut app = App::with(prefs, None, None, PlaySettings::default());
    app.link = Link::Up;
    app.snapshot = snapshot;
    app.settings.sync(app.snapshot.as_ref());
    app
}

/// A library with games, every console installed.
fn with_library(app: &mut App) {
    app.prefs.games_dir = Some(PathBuf::from("D:/Juegos"));
    app.prefs.play_picked = true;
    app.play.games = library();
    app.play.installed = Console::ALL.into_iter().collect();
    app.play
        .bios
        .insert(Console::Ps2, "SCPH-70012 (USA) v2.00".into());
    app.play.switch = switch::Status {
        keys: Some(0x13),
        firmware: None,
    };
    app.tab = Tab::Library;
}

fn open_game(app: &mut App, console: Console) {
    let index = app.play.games.iter().position(|g| g.console == console);
    if let Some(index) = index {
        app.play.update(play::Msg::Open(index));
    }
}

fn toast_on(app: &mut App, kind: toast::Kind, text: &str) {
    app.toast = Some(Toast {
        id: 1,
        kind,
        text: text.into(),
    });
}

/// A shared game running from the app, with `names` seated in its room.
fn hosting_game(app: &mut App, names: &[&str]) {
    // Any program that ends at once, on every system: this one, listing its tests.
    let child = std::process::Command::new(std::env::current_exe().expect("this program"))
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("a child process");
    let mut running = super::playing::Running::new(child, "Mario Party Superstars".into());
    running.hosting = true;
    running.players = names
        .iter()
        .enumerate()
        .map(|(i, name)| overlan_lobby::Member {
            player: u8::try_from(i + 1).unwrap_or(1),
            name: (*name).into(),
            screen: false,
        })
        .collect();
    app.running = Some(running);
}

/// A library with a cover for Mario Kart 64 and Super Smash Bros. Melee: a
/// wide and a square picture, drawn here.
fn with_covers(app: &mut App) {
    // Scenes are drawn in parallel: one of them writes the pictures.
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITING.lock().expect("no scene failed to write a cover");
    with_library(app);
    app.tab = Tab::Members;
    for (title, width, height, tint) in [
        ("Mario Kart 64", 512, 360, [190, 60, 60]),
        ("Super Smash Bros. Melee", 400, 400, [210, 140, 60]),
    ] {
        let art = std::env::temp_dir().join(format!("overlan-snapshot-{}-{title}.png", std::process::id()));
        if !art.exists() {
            image::RgbImage::from_fn(width, height, |x, y| {
                let light = u8::try_from((x + y) * 90 / (width + height)).unwrap_or(0);
                image::Rgb(tint.map(|channel: u8| channel.saturating_sub(light)))
            })
            .save(&art)
            .expect("the cover is written");
        }
        let game = app.play.games.iter().find(|game| game.title == title);
        if let Some(path) = game.map(|game| game.path.clone()) {
            let cover = crate::play::covers::Cover {
                backdrop: art.clone(),
                art,
                tint,
            };
            app.play.covers.insert(path, cover);
        }
    }
}

/// The network of the design: seven people, two games and a chat.
fn friday(lang: Lang) -> App {
    let mut app = main_app(lang, 7);
    with_covers(&mut app);
    if let Some(s) = &mut app.snapshot {
        s.server_quality.rtt_ms = Some(18);
        s.chat = chat(9);
        let [ana, bruno, ..] = s.members.as_mut_slice() else {
            return app;
        };
        ana.hosting = Some(Hosting {
            game: "Mario Kart 64".into(),
            port: Some(overlan_lobby::ROOM_PORT),
        });
        bruno.hosting = Some(Hosting {
            game: "Minecraft".into(),
            port: Some(25_565),
        });
    }
    app
}

/// The network of the design while this device hosts a room.
fn friday_hosting(lang: Lang, names: &[&str]) -> App {
    let mut app = friday(lang);
    if let Some(s) = &mut app.snapshot {
        s.members[0].hosting = None;
        s.members[1].hosting = None;
    }
    hosting_game(&mut app, names);
    if let Some(running) = &mut app.running {
        running.title = "Super Smash Bros. Melee".into();
        if let Some(last) = running.players.last_mut() {
            last.screen = true;
        }
    }
    app
}

/// The box that asks how to join a friend's game, for a room of `mode`
/// with the game of `console` (with `copy` of it in the library).
fn joining(lang: Lang, console: &str, mode: Mode, screens: bool, copy: bool) -> App {
    let mut app = main_app(lang, 7);
    with_library(&mut app);
    let offer = Offer {
        title: "Super Mario Kart".into(),
        console: Some(console.into()),
        game: "print".into(),
        size: 4,
        core: "core".into(),
        mode,
        open: true,
        version: overlan_lobby::VERSION,
        players: 1,
        max_players: 4,
        started: false,
        members: Vec::new(),
        rejoin: false,
        screens,
        content: None,
    };
    let found = Console::from_id(console)
        .filter(|_| copy)
        .map(|console| game("Super Mario Kart", console));
    app.choosing = Some(Choice::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 88, 0, 2)),
        &offer,
        found.ok_or(crate::play::join::Unavailable::NoCopy),
        &std::collections::BTreeSet::new(),
    ));
    app
}

/// What Mario Kart 8 Deluxe has in a well-stocked games folder: two
/// updates and three DLCs, the last made for newer keys than the test's.
fn kart_extras() -> switch::content::Extras {
    use switch::content::{Addon, Extras, Update};
    let folder = Path::new("D:/Juegos/Switch");
    let update = |name: &str, version: u32, shown: &str| Update {
        path: folder.join(name),
        version,
        version_name: Some(shown.into()),
        generation: 0x10,
        switch2: false,
    };
    let addon = |n: u64, name: &str, generation: u8| Addon {
        id: 0x0100_1520_0002_3000 + n,
        name: name.into(),
        path: folder.join("Mario Kart 8 Deluxe - Booster Course Pass [0100152000023001].nsp"),
        nca: format!("{n}.nca"),
        generation,
    };
    Extras {
        id: 0x0100_1520_0002_2000,
        version: 0,
        version_name: Some("1.0.0".into()),
        updates: vec![
            update(
                "Mario Kart 8 Deluxe [0100152000022800][v196608].nsp",
                0x30000,
                "3.0.3",
            ),
            update(
                "Mario Kart 8 Deluxe [0100152000022800][v131072].nsp",
                0x20000,
                "2.4.0",
            ),
        ],
        addons: vec![
            addon(1, "Booster Course Pass - Wave 1", 0x10),
            addon(2, "Booster Course Pass - Wave 2", 0x10),
            addon(3, "Booster Course Pass - Wave 6", 0x14),
        ],
    }
}

/// A library whose Switch game has updates and DLCs.
fn with_kart_extras(app: &mut App) {
    with_library(app);
    for game in &mut app.play.games {
        if game.console == Console::Switch {
            game.extras = Some(kart_extras());
        }
    }
}

/// The box to join a Switch room whose host plays a newer version, with a
/// DLC this copy has switched off.
fn joining_other_version(lang: Lang) -> App {
    let mut app = main_app(lang, 7);
    with_library(&mut app);
    let host = kart_extras();
    let mut mine = game("Mario Kart 8 Deluxe", Console::Switch);
    mine.extras = Some(switch::content::Extras {
        updates: host.updates[1..].to_vec(),
        ..kart_extras()
    });
    let offer = Offer {
        title: "Mario Kart 8 Deluxe".into(),
        console: Some("switch".into()),
        game: "Mario Kart 8 Deluxe.nsp:4".into(),
        size: 4,
        core: "program:Ryujinx".into(),
        mode: Mode::Share,
        open: true,
        version: overlan_lobby::VERSION,
        players: 2,
        max_players: 4,
        started: false,
        members: Vec::new(),
        rejoin: false,
        screens: false,
        content: Some(host.content(&std::collections::BTreeSet::new())),
    };
    let off = std::collections::BTreeSet::from([switch::content::addon_key(0x0100_1520_0002_3002)]);
    app.choosing = Some(Choice::new(
        std::net::IpAddr::V4(Ipv4Addr::new(10, 88, 0, 2)),
        &offer,
        Ok(mine),
        &off,
    ));
    app
}

fn chat(n: usize) -> Vec<ChatMessage> {
    let lines = [
        "¿Quién se conecta hoy a las nueve?",
        "Yo! abro sala de Mario Kart 64 en cuanto llegue",
        "Me tiene que actualizar el emulador, un momento",
        "Este mensaje es bastante más largo de lo normal para ver cómo se reparte el texto en varias líneas sin cortarse ni salirse de la burbuja del chat 🎮🎮",
        "listo 👍",
    ];
    (0..n)
        .map(|i| {
            let author = u32::try_from(i % 3).unwrap_or(0);
            ChatMessage {
                id: i as u64,
                from: if author == 0 { 1 } else { 10 + author },
                from_name: if author == 0 {
                    "Jean".into()
                } else {
                    NAMES[author as usize].into()
                },
                text: lines[i % lines.len()].into(),
                at: (NOW - 3_600 + i as u64 * 60) * 1000,
            }
        })
        .collect()
}

// ----- scenes ------------------------------------------------------------

/// A scene: its name, where the mouse rests (for tooltips) and how to
/// build it.
type Scene = (&'static str, Option<Point>, Box<dyn Fn() -> App>);

fn scene(name: &'static str, build: impl Fn() -> App + 'static) -> Scene {
    (name, None, Box::new(build))
}

/// A scene with the mouse resting at `at` (in the smallest window).
fn hover(name: &'static str, at: Point, build: impl Fn() -> App + 'static) -> Scene {
    (name, Some(at), Box::new(build))
}

#[allow(clippy::too_many_lines)]
fn scenes() -> Vec<Scene> {
    let mut list = vec![
        scene("loading", || {
            let mut app = app_with(Lang::Es, None);
            app.link = Link::Starting;
            app
        }),
        scene("unavailable-not-running", || {
            let mut app = app_with(Lang::Es, None);
            app.link = Link::Down(LinkIssue::NotRunning);
            app
        }),
        scene("onboarding", || {
            app_with(Lang::Es, Some(snapshot(Status::NotJoined)))
        }),
        scene("onboarding-en", || {
            app_with(Lang::En, Some(snapshot(Status::NotJoined)))
        }),
        scene("onboarding-joining", || {
            app_with(Lang::Es, Some(snapshot(Status::Joining)))
        }),
        scene("onboarding-failed", || {
            let mut app = app_with(Lang::Es, Some(snapshot(Status::NotJoined)));
            app.onboarding.join_failed(FailureCode::CodeRejected);
            app
        }),
        scene("removed", || app_with(Lang::Es, Some(snapshot(Status::Removed)))),
        scene("members-0", || main_app(Lang::Es, 0)),
        scene("members-1", || main_app(Lang::Es, 1)),
        scene("members-7", || main_app(Lang::Es, 7)),
        scene("members-7-en", || main_app(Lang::En, 7)),
        scene("members-40", || main_app(Lang::Es, 40)),
        scene("members-long-names", || {
            let mut app = main_app(Lang::Es, 3);
            if let Some(s) = &mut app.snapshot {
                s.members[0].name = "Maximiliano Alejandro de la Fuente Rodríguez".into();
                s.members[1].name = "🎮🔥 Dani 🔥🎮".into();
                s.members[2].name = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWW".into();
                s.network_name = Some("La red de los viernes por la noche con los primos".into());
            }
            app
        }),
        scene("friday", || friday(Lang::En)),
        scene("friday-es", || friday(Lang::Es)),
        scene("friday-long-games", || {
            let mut app = friday(Lang::Es);
            if let Some(s) = &mut app.snapshot {
                let room = Some(overlan_lobby::ROOM_PORT);
                let games = [
                    "Mario Party Superstars",
                    "The Legend of Zelda: Four Swords Adventures",
                ];
                for (member, game) in s.members.iter_mut().zip(games) {
                    member.hosting = Some(Hosting {
                        game: game.into(),
                        port: room,
                    });
                }
            }
            app
        }),
        scene("friday-person", || {
            let mut app = friday(Lang::En);
            app.members.open(10);
            app
        }),
        scene("friday-person-relay", || {
            let mut app = friday(Lang::Es);
            app.members.open(12);
            app
        }),
        scene("friday-person-measuring", || {
            let mut app = friday(Lang::Es);
            if let Some(s) = &mut app.snapshot {
                let gabi = &mut s.members[6];
                gabi.path = None;
                gabi.paths.clear();
                gabi.route = None;
                gabi.quality = Quality::default();
            }
            app.members.open(16);
            app
        }),
        scene("friday-room", || {
            friday_hosting(Lang::En, &["Jean", "Ana", "Bruno"])
        }),
        scene("friday-room-page", || {
            let mut app = friday_hosting(Lang::Es, &["Jean", "Ana", "Bruno"]);
            app.members.show_room();
            app
        }),
        scene("friday-room-opening", || friday_hosting(Lang::Es, &[])),
        scene("friday-form", || {
            let mut app = friday(Lang::Es);
            let _ = app.update(Message::Members(crate::screen::members::Msg::OpenForm));
            let _ = app.update(Message::Members(crate::screen::members::Msg::Announce));
            app
        }),
        hover("friday-hover", Point::new(560.0, 215.0), || friday(Lang::En)),
        scene("members-long-name-page", || {
            let mut app = friday(Lang::Es);
            if let Some(s) = &mut app.snapshot {
                s.members[0].name = "Maximiliano Alejandro de la Fuente Rodríguez".into();
                s.members[0].hosting = Some(Hosting {
                    game: "Tekken Tag Tournament: Edición Especial Extendida para Coleccionistas".into(),
                    port: Some(overlan_lobby::ROOM_PORT),
                });
            }
            app.members.open(10);
            app
        }),
        scene("members-hosting", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.members[0].hosting = Some(Hosting {
                    game: "Mario Kart 64".into(),
                    port: Some(overlan_lobby::ROOM_PORT),
                });
                s.members[1].hosting = Some(Hosting {
                    game: "Minecraft".into(),
                    port: Some(25_565),
                });
                s.hosting = Some(Hosting {
                    game: "Age of Empires II".into(),
                    port: None,
                });
            }
            app
        }),
        scene("hosting-players", || {
            let mut app = main_app(Lang::Es, 3);
            hosting_game(&mut app, &["Jean", "Dani"]);
            app
        }),
        scene("hosting-players-en", || {
            let mut app = main_app(Lang::En, 3);
            hosting_game(&mut app, &["Jean", "Dani", ""]);
            if let Some(running) = &mut app.running
                && let Some(last) = running.players.last_mut()
            {
                last.screen = true;
            }
            app
        }),
        scene("members-detail", || {
            let mut app = main_app(Lang::Es, 7);
            app.members.open(10);
            app
        }),
        scene("members-empty-offline", || {
            let mut app = main_app(Lang::Es, 0);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Disconnected;
                s.transport = None;
            }
            app
        }),
        scene("members-detail-forced-path", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.connection = Some(ConnectionPrefs {
                    transport: TransportChoice::Auto,
                    path: PathChoice::Direct,
                });
                s.members[2].note = Some(PathNote::DirectBothStrict);
            }
            app.members.open(12);
            app
        }),
        scene("members-detail-offline", || {
            let mut app = main_app(Lang::Es, 7);
            app.members.open(13);
            app
        }),
        scene("members-host-form", || {
            let mut app = main_app(Lang::Es, 7);
            let _ = app.update(Message::Members(crate::screen::members::Msg::OpenForm));
            app
        }),
        scene("connecting", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Connecting;
                s.transport = None;
                for m in &mut s.members {
                    m.online = false;
                    m.path = None;
                }
            }
            app
        }),
        scene("offline", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Disconnected;
                s.transport = None;
            }
            app
        }),
        scene("server-unreachable", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Connecting;
                s.problem = Some(FailureCode::Unreachable);
            }
            app
        }),
        scene("tcp-fallback", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.transport = Some(Transport::Tcp);
                s.udp_retry_in_secs = Some(45);
            }
            app
        }),
        scene("update-ready", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.update = Some(UpdateInfo {
                    version: "0.14.0".into(),
                    notes: "Mejoras de latencia".into(),
                    ready: true,
                });
            }
            app
        }),
        scene("update-installing", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.update = Some(UpdateInfo {
                    version: "0.14.0".into(),
                    notes: String::new(),
                    ready: true,
                });
            }
            app.pending
                .issue(overlan_ipc::RequestKind::ApplyUpdate, Purpose::ApplyUpdate);
            app
        }),
        scene("diagnostics-notice", || {
            let mut app = main_app(Lang::Es, 7);
            app.prefs.diagnostics_noticed = false;
            app
        }),
        scene("chat-empty", || {
            let mut app = main_app(Lang::Es, 7);
            app.tab = Tab::Chat;
            app
        }),
        scene("chat-long", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.chat = chat(40);
            }
            app.tab = Tab::Chat;
            app
        }),
        scene("admin", || {
            let mut app = main_app(Lang::Es, 7);
            app.tab = Tab::Manage;
            app.admin.set_invites(vec![
                InviteInfo {
                    id: 1,
                    label: "Primo Andrés".into(),
                    expires_at: NOW + 86_400,
                },
                InviteInfo {
                    id: 2,
                    label: "Una etiqueta de invitación muy larga para ver si se corta bien".into(),
                    expires_at: NOW + 600,
                },
            ]);
            app.admin.set_stats(ServerStats {
                uptime_secs: 3 * 86_400 + 7_200,
                online: 5,
                relayed_bytes: 3_400_000_000,
            });
            app
        }),
        scene("admin-invite-created", || {
            let mut app = main_app(Lang::Es, 7);
            app.tab = Tab::Manage;
            app.admin
                .invite_created(3, "Tío Pepe".into(), "OVL-7K2P-9QXA-M4TD".into(), NOW + 86_400);
            app
        }),
        scene("dialog-leave", || {
            let mut app = main_app(Lang::Es, 7);
            app.dialog = Some(Dialog::LeaveNetwork);
            app
        }),
        scene("dialog-remove", || {
            let mut app = main_app(Lang::Es, 7);
            app.tab = Tab::Manage;
            app.dialog = Some(Dialog::RemoveMember {
                node_id: 10,
                name: "Maximiliano Alejandro de la Fuente".into(),
            });
            app
        }),
        scene("palette", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.tab = Tab::Members;
            app.palette = Some(crate::screen::palette::State::default());
            app
        }),
        scene("menu-member", || {
            let mut app = main_app(Lang::Es, 7);
            app.menu = Some(super::OpenMenu {
                at: iced::Rectangle::new(Point::new(860.0, 560.0), Size::new(30.0, 30.0)),
                target: MenuTarget::Member(10),
            });
            app
        }),
        scene("menu-network", || {
            let mut app = main_app(Lang::Es, 7);
            app.menu = Some(super::OpenMenu {
                at: iced::Rectangle::new(Point::new(10.0, 40.0), Size::new(200.0, 40.0)),
                target: MenuTarget::Network,
            });
            app
        }),
        scene("toast-ok", || {
            let mut app = main_app(Lang::Es, 7);
            toast_on(&mut app, toast::Kind::Ok, "Copiado");
            app
        }),
        scene("toast-error-long", || {
            let mut app = main_app(Lang::Es, 7);
            toast_on(
                &mut app,
                toast::Kind::Err,
                "El servicio no respondió a tiempo. Revisa que Overlan siga abierto e inténtalo de nuevo en unos segundos.",
            );
            app
        }),
        scene("library-no-folder", || {
            let mut app = main_app(Lang::Es, 7);
            app.tab = Tab::Library;
            app
        }),
        scene("library-empty-folder", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.games.clear();
            app
        }),
        scene("library-scanning", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.games.clear();
            app.play.update(play::Msg::Event(play::Event::Scanning));
            app
        }),
        scene("library-picker", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.prefs.play_picked = false;
            app.play.installed.clear();
            app
        }),
        scene("library", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app
        }),
        scene("library-en", || {
            let mut app = main_app(Lang::En, 7);
            with_library(&mut app);
            app
        }),
        scene("library-list", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.update(play::Msg::View(play::View::List));
            app
        }),
        scene("library-cards", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.update(play::Msg::View(play::View::Cards));
            app
        }),
        scene("library-search-none", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.update(play::Msg::Search("zzzz".into()));
            app
        }),
        scene("library-friends-rooms", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            if let Some(s) = &mut app.snapshot {
                s.members[0].hosting = Some(Hosting {
                    game: "Mario Kart 64".into(),
                    port: Some(overlan_lobby::ROOM_PORT),
                });
            }
            app
        }),
        scene("library-friends-rooms-busy", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            hosting_game(&mut app, &[]);
            if let Some(s) = &mut app.snapshot {
                s.members[0].hosting = Some(Hosting {
                    game: "Mario Kart 64".into(),
                    port: Some(overlan_lobby::ROOM_PORT),
                });
            }
            app
        }),
        scene("library-not-installed", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.installed.clear();
            app.play.installing.insert(Console::N64);
            app.play.bios.clear();
            app.play.switch = switch::Status::default();
            app
        }),
        scene("library-importing", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.importing = Some(Progress {
                copied: 300 * 1024 * 1024,
                total: 1_200 * 1024 * 1024,
                game: 2,
                games: 5,
                added: 1,
                current: "The Legend of Zelda: Ocarina of Time (USA) (Rev 1)".into(),
            });
            app
        }),
        scene("library-importing-checking", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.importing = Some(Progress {
                current: String::new(),
                ..Progress::default()
            });
            app
        }),
        scene("library-drop-hover", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.hovering = true;
            app
        }),
        scene("library-drop-hover-empty", || {
            let mut app = main_app(Lang::Es, 7);
            app.tab = Tab::Library;
            app.hovering = true;
            app
        }),
        scene("import-summary-problems", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.import_cancel = Some(std::sync::Arc::default());
            let report = Report {
                added: vec![("Contra".into(), Console::Nes)],
                duplicates: vec!["Super Mario Kart".into(), "Mario Kart 64".into()],
                skipped: vec![
                    ("notas.txt".into(), Reason::NotAGame),
                    ("Crash (Track 2).bin".into(), Reason::LooseTrack),
                    ("fotos.zip".into(), Reason::ArchiveNoGame),
                ],
                failed: vec![("Gran Turismo 4".into(), "No queda espacio en el disco".into())],
                ..Report::default()
            };
            let _ = app.import_update(ImportUpdate::Done(Box::new(report)));
            app
        }),
        scene("import-summary-duplicates", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.import_cancel = Some(std::sync::Arc::default());
            let report = Report {
                duplicates: vec!["Super Mario Kart".into()],
                ..Report::default()
            };
            let _ = app.import_update(ImportUpdate::Done(Box::new(report)));
            app
        }),
        scene("join-choice-screen", || {
            joining(Lang::Es, "snes", Mode::Rollback, true, false)
        }),
        scene("join-choice-copy", || {
            joining(Lang::En, "snes", Mode::Rollback, true, true)
        }),
        scene("join-choice-old-host", || {
            joining(Lang::En, "gba", Mode::Link, false, false)
        }),
        scene("join-choice-psp", || {
            joining(Lang::Es, "psp", Mode::Lan, false, true)
        }),
        scene("join-choice-share", || {
            joining(Lang::En, "n64", Mode::Share, false, false)
        }),
        scene("join-choice-switch", || {
            joining(Lang::Es, "switch", Mode::Share, false, false)
        }),
        scene("join-choice-switch-copy", || {
            joining(Lang::En, "switch", Mode::Share, false, true)
        }),
        scene("join-choice-switch-other-version", || {
            joining_other_version(Lang::Es)
        }),
        scene("join-choice-switch-other-version-en", || {
            joining_other_version(Lang::En)
        }),
        scene("library-switch-extras", || {
            let mut app = main_app(Lang::Es, 7);
            with_kart_extras(&mut app);
            app
        }),
        scene("game-switch-extras", || {
            let mut app = main_app(Lang::Es, 7);
            with_kart_extras(&mut app);
            open_game(&mut app, Console::Switch);
            app
        }),
        scene("game-switch-extras-open", || {
            let mut app = main_app(Lang::Es, 7);
            with_kart_extras(&mut app);
            app.play
                .disabled_dlc
                .insert(switch::content::addon_key(0x0100_1520_0002_3002));
            open_game(&mut app, Console::Switch);
            app.play.update(play::Msg::Extras(true));
            app
        }),
        scene("game-switch-extras-open-en", || {
            let mut app = main_app(Lang::En, 7);
            with_kart_extras(&mut app);
            open_game(&mut app, Console::Switch);
            app.play.update(play::Msg::Extras(true));
            app
        }),
        scene("problem-bios", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            let mut problem = Problem::new(
                "Falta la BIOS de PlayStation 2",
                "Para jugar a PlayStation 2 hace falta la BIOS de tu consola. Elige el archivo y Overlan lo guarda.",
            );
            problem.fix = Some(Fix::PickBios(Console::Ps2));
            problem.details =
                Some("bios dir: C:/Users/x/AppData/Local/Overlan/Overlan/data/play/bios/ps2 (empty)".into());
            problem.open = true;
            app.problem = Some(problem);
            app
        }),
    ];
    for console in Console::ALL {
        let name: &'static str =
            Box::leak(format!("game-{}", console.badge().to_lowercase()).into_boxed_str());
        list.push(scene(name, move || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            open_game(&mut app, console);
            app
        }));
    }
    list.extend([
        scene("game-ps2-no-bios", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.bios.clear();
            open_game(&mut app, Console::Ps2);
            app
        }),
        scene("game-switch-no-keys", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.switch = switch::Status::default();
            open_game(&mut app, Console::Switch);
            app
        }),
        #[cfg(windows)]
        scene("game-nsw2-not-installed", || {
            let mut app = main_app(Lang::En, 7);
            with_library(&mut app);
            app.play.installed.remove(&Console::Switch2);
            open_game(&mut app, Console::Switch2);
            app
        }),
        #[cfg(windows)]
        scene("game-switch-lichii", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            open_game(&mut app, Console::Switch);
            let index = app.play.open_game().unwrap_or_default();
            app.play.update(play::Msg::Lichii(index, true));
            app
        }),
        scene("game-n64-not-installed", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.installed.remove(&Console::N64);
            open_game(&mut app, Console::N64);
            app
        }),
        scene("game-n64-installing", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.installed.remove(&Console::N64);
            app.play.installing.insert(Console::N64);
            open_game(&mut app, Console::N64);
            app
        }),
        scene("game-n64-offline", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Disconnected;
            }
            open_game(&mut app, Console::N64);
            app
        }),
        scene("game-unpacking", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.unpacking = true;
            open_game(&mut app, Console::Snes);
            app
        }),
        scene("game-ds-en", || {
            let mut app = main_app(Lang::En, 7);
            with_library(&mut app);
            open_game(&mut app, Console::Ds);
            app
        }),
    ]);
    for page in [
        settings::Page::Profile,
        settings::Page::Network,
        settings::Page::General,
        settings::Page::Games,
        settings::Page::Consoles,
        settings::Page::Updates,
        settings::Page::Diagnostics,
        settings::Page::About,
    ] {
        let name: &'static str = Box::leak(format!("settings-{page:?}").to_lowercase().into_boxed_str());
        list.push(scene(name, move || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.tab = Tab::Settings;
            app.settings.open(page);
            app
        }));
    }
    list.extend([
        scene("settings-network-forced", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.connection = Some(ConnectionPrefs {
                    transport: TransportChoice::Tcp,
                    path: PathChoice::Relay,
                });
                s.transport = Some(Transport::Tcp);
                s.problem = None;
                s.members[1].note = Some(PathNote::RelayServerDown);
            }
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Network);
            app
        }),
        scene("settings-network-old-service", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.connection = None;
            }
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Network);
            app
        }),
        scene("settings-updates-available", || {
            let mut app = main_app(Lang::Es, 7);
            if let Some(s) = &mut app.snapshot {
                s.update = Some(UpdateInfo {
                    version: "0.14.0".into(),
                    notes: "Mejor latencia en partidas de DS.\nCorrecciones varias.".into(),
                    ready: false,
                });
            }
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Updates);
            app
        }),
        scene("settings-updates-nightly", || {
            let mut app = main_app(Lang::En, 7);
            if let Some(s) = &mut app.snapshot {
                s.update_channel = Some(overlan_ipc::UpdateChannel::Nightly);
            }
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Updates);
            app
        }),
        scene("settings-updates-switching", || {
            let mut app = main_app(Lang::Es, 7);
            app.pending.issue(
                overlan_ipc::RequestKind::SetUpdateChannel {
                    channel: overlan_ipc::UpdateChannel::Nightly,
                },
                Purpose::SetUpdateChannel,
            );
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Updates);
            app
        }),
        scene("settings-updates-checking", || {
            let mut app = main_app(Lang::Es, 7);
            app.pending
                .issue(overlan_ipc::RequestKind::CheckForUpdates, Purpose::CheckUpdate);
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Updates);
            app
        }),
        scene("settings-consoles-missing", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.installed.remove(&Console::GameCube);
            app.play.installing.insert(Console::GameCube);
            app.play.bios.clear();
            app.play.switch = switch::Status::default();
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Consoles);
            app
        }),
        scene("settings-consoles-switch-setting-up", || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app.play.setting_up_switch = true;
            app.tab = Tab::Settings;
            app.settings.open(settings::Page::Consoles);
            app
        }),
    ]);
    list.extend(library::scenes());
    list.extend(settings_scenes::scenes());
    // Tooltips, placed for the smallest window (900 x 620).
    list.extend([
        hover("tip-router-edge", Point::new(783.0, 217.0), || {
            main_app(Lang::Es, 7)
        }),
        hover("tip-host-cta", Point::new(718.0, 131.0), || main_app(Lang::Es, 7)),
        hover("tip-mode", Point::new(608.0, 246.0), || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            app
        }),
        hover("tip-create-offline", Point::new(767.0, 50.0), || {
            let mut app = main_app(Lang::Es, 7);
            with_library(&mut app);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Disconnected;
            }
            open_game(&mut app, Console::N64);
            app
        }),
    ]);
    list.extend(start::scenes());
    list
}

/// The texts a view shows.
#[derive(Default)]
struct Texts(Vec<String>);

impl iced::advanced::widget::Operation for Texts {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
        operate(self);
    }

    fn text(&mut self, _id: Option<&iced::advanced::widget::Id>, _bounds: iced::Rectangle, text: &str) {
        self.0.push(text.to_owned());
    }
}

#[test]
fn friends_rooms_say_why_they_cannot_be_joined() {
    let shows_why = |running: bool| {
        let mut app = main_app(Lang::En, 7);
        with_library(&mut app);
        if running {
            hosting_game(&mut app, &[]);
        }
        if let Some(s) = &mut app.snapshot {
            s.members[0].hosting = Some(Hosting {
                game: "Mario Kart 64".into(),
                port: Some(overlan_lobby::ROOM_PORT),
            });
        }
        let mut renderer = futures::executor::block_on(<iced::Renderer as Headless>::new(
            theme::font::BODY,
            iced::Pixels(16.0),
            Some("tiny-skia"),
        ))
        .expect("the software renderer is always available");
        let size = Size::new(1296.0, 859.0);
        let mut ui = UserInterface::build(app.view(), size, Cache::default(), &mut renderer);
        let mut texts = Texts::default();
        ui.operate(&renderer, &mut texts);
        texts.0.iter().any(|t| t == Lang::En.t(Key::PlayBusy))
    };
    assert!(shows_why(true));
    assert!(!shows_why(false), "nothing in the way: no note");
}

// ----- drawing -----------------------------------------------------------

/// Lays out and draws `app` at `size`; with `png`, rasterizes it there.
fn draw(app: &mut App, size: Size, cursor: Option<Point>, png: Option<&Path>) {
    app.window = size;
    let theme: Theme = theme::overlan();
    let mut renderer = futures::executor::block_on(<iced::Renderer as Headless>::new(
        theme::font::BODY,
        iced::Pixels(16.0),
        Some("tiny-skia"),
    ))
    .expect("the software renderer is always available");
    let mut ui = UserInterface::build(app.view(), size, Cache::default(), &mut renderer);
    let mut events = vec![Event::Window(window::Event::RedrawRequested(
        std::time::Instant::now(),
    ))];
    if let Some(position) = cursor {
        events.push(Event::Mouse(mouse::Event::CursorMoved { position }));
    }
    let cursor = cursor.map_or(mouse::Cursor::Unavailable, mouse::Cursor::Available);
    let mut messages: Vec<Message> = Vec::new();
    let _ = ui.update(
        &events,
        cursor,
        &mut renderer,
        &mut clipboard::Null,
        &mut messages,
    );
    if cursor.position().is_some() {
        // Tooltips open after a real-time delay: wait it out, then let the
        // widgets see a new frame.
        std::thread::sleep(overlan_ui::widget::tooltip::DELAY + Duration::from_millis(20));
        let _ = ui.update(
            &[Event::Window(window::Event::RedrawRequested(
                std::time::Instant::now(),
            ))],
            cursor,
            &mut renderer,
            &mut clipboard::Null,
            &mut messages,
        );
    }
    let base = iced::theme::Base::base(&theme);
    ui.draw(
        &mut renderer,
        &theme,
        &iced::advanced::renderer::Style {
            text_color: base.text_color,
        },
        cursor,
    );
    let Some(file) = png else { return };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let physical = Size::new(size.width as u32, size.height as u32);
    let rgba = renderer.screenshot(physical, 1.0, base.background_color);
    let image = image::RgbaImage::from_raw(physical.width, physical.height, rgba)
        .expect("the screenshot fills the image");
    image.save(file).expect("the snapshot is written");
}

fn load_fonts() {
    let mut fonts = iced::advanced::graphics::text::font_system()
        .write()
        .expect("the font system is not poisoned");
    for file in theme::font::FILES {
        fonts.load_font(std::borrow::Cow::Borrowed(file));
    }
}

/// Where the PNGs go: `target/ui-snapshots` of the workspace.
fn out_dir() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"),
        PathBuf::from,
    );
    target.join("ui-snapshots")
}

/// How many scenes are drawn at the same time.
const WORKERS: usize = 6;

#[test]
fn every_scene_renders() {
    load_fonts();
    let wanted = std::env::var("OVERLAN_SNAPSHOTS").ok();
    let dir = out_dir();
    if wanted.is_some() {
        std::fs::create_dir_all(&dir).expect("the snapshot folder is created");
    }
    let (wanted, dir) = (wanted.as_deref(), dir.as_path());
    std::thread::scope(|scope| {
        for worker in 0..WORKERS {
            scope.spawn(move || draw_scenes(worker, wanted, dir));
        }
    });
}

/// Draws every [`WORKERS`]th scene, starting at `first`.
fn draw_scenes(first: usize, wanted: Option<&str>, dir: &Path) {
    // Tasks the updates return are dropped, but some start timers.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let _guard = runtime.enter();
    for (name, cursor, build) in scenes().into_iter().skip(first).step_by(WORKERS) {
        let write = wanted.is_some_and(|filter| filter == "1" || name.contains(filter));
        if write {
            for (width, height) in SIZES {
                let file = dir.join(format!("{name}-{width}x{height}.png"));
                draw(&mut build(), Size::new(width, height), cursor, Some(&file));
            }
        } else {
            let (width, height) = SIZES[0];
            draw(&mut build(), Size::new(width, height), cursor, None);
        }
    }
}

// ----- keyboard ----------------------------------------------------------

fn press(app: &mut App, key: iced::keyboard::key::Named) {
    let _ = app.update(Message::Key(
        iced::keyboard::Key::Named(key),
        iced::keyboard::Modifiers::default(),
    ));
}

#[test]
fn enter_confirms_the_dialog_and_escape_closes_what_is_on_top() {
    use iced::keyboard::key::Named;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let _guard = runtime.enter();

    let mut app = main_app(Lang::En, 3);
    app.dialog = Some(Dialog::LeaveNetwork);
    press(&mut app, Named::Enter);
    assert_eq!(app.dialog, None, "Enter confirms the dialog");

    let mut app = main_app(Lang::En, 3);
    app.problem = Some(Problem::new("Title", "Body"));
    press(&mut app, Named::Enter);
    assert!(app.problem.is_none(), "Enter closes a problem without a fix");

    let mut app = main_app(Lang::En, 3);
    app.palette = Some(crate::screen::palette::State::default());
    app.dialog = Some(Dialog::LeaveNetwork);
    press(&mut app, Named::Escape);
    assert!(app.palette.is_none(), "Escape closes the command menu first");
    assert!(app.dialog.is_some());
    press(&mut app, Named::Escape);
    assert_eq!(app.dialog, None);
}

#[test]
fn escape_closes_the_box_that_asks_how_to_join() {
    use iced::keyboard::key::Named;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let _guard = runtime.enter();

    let mut app = joining(Lang::En, "snes", Mode::Rollback, true, false);
    assert!(app.choosing.is_some());
    press(&mut app, Named::Escape);
    assert!(app.choosing.is_none());
}

#[test]
fn a_message_seen_under_the_members_does_not_count_as_unread() {
    let unread = |height: f32| {
        let mut app = main_app(Lang::En, 3);
        app.motion.focused = true;
        app.window = Size::new(1296.0, height);
        app.on_chat(ChatMessage {
            from: 10,
            ..chat(1).remove(0)
        });
        app.unread_chat
    };
    assert_eq!(unread(859.0), 0, "the chat shows under the list");
    assert_eq!(unread(700.0), 1, "no room for the chat");
}

#[test]
fn a_message_nobody_looks_at_stays_unread_until_the_chat_shows() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a runtime");
    let _guard = runtime.enter();
    let message = || ChatMessage {
        from: 10,
        ..chat(1).remove(0)
    };
    let mut app = main_app(Lang::En, 3);
    app.window = Size::new(1296.0, 859.0);
    // The chat is under the list, but the window is behind another one.
    app.motion.focused = false;
    app.on_chat(message());
    assert_eq!(app.unread_chat, 1, "an unfocused window shows nothing to anyone");
    let _ = app.update(Message::Focused(true));
    assert_eq!(
        app.unread_chat, 0,
        "back in front, the chat under the list is read"
    );

    // No room for the chat under the list: coming back does not read it.
    let mut app = main_app(Lang::En, 3);
    app.window = Size::new(1296.0, 700.0);
    app.motion.focused = true;
    app.on_chat(message());
    let _ = app.update(Message::Focused(true));
    assert_eq!(app.unread_chat, 1);
    // A taller window brings the chat in view, and with it what it holds.
    let _ = app.update(Message::Resized(Size::new(1296.0, 859.0)));
    assert_eq!(app.unread_chat, 0);

    // The page of the chat reads it too, but only in a window in use.
    let mut app = main_app(Lang::En, 3);
    app.tab = Tab::Chat;
    app.on_chat(message());
    assert_eq!(app.unread_chat, 1);
    let _ = app.update(Message::Focused(true));
    assert_eq!(app.unread_chat, 0);

    // So do the settings and the owner tools where they have room for it.
    for (tab, height, unread) in [
        (Tab::Settings, 700.0, 1),
        (Tab::Settings, 1440.0, 0),
        (Tab::Manage, 859.0, 1),
        (Tab::Manage, 1440.0, 0),
    ] {
        let mut app = main_app(Lang::En, 3);
        app.window = Size::new(2560.0, height);
        app.motion.focused = true;
        app.tab = tab;
        app.on_chat(message());
        assert_eq!(app.unread_chat, unread, "{tab:?} {height}");
    }
}

#[test]
fn mentioning_someone_stays_where_the_chat_already_shows() {
    let tab = |height: f32| {
        let mut app = main_app(Lang::En, 3);
        app.window = Size::new(1296.0, height);
        let _ = app.update(Message::Chat(crate::screen::chat::Msg::Mention("Ana".into())));
        app.current_tab()
    };
    assert_eq!(tab(859.0), Tab::Members);
    assert_eq!(tab(700.0), Tab::Chat);
}
