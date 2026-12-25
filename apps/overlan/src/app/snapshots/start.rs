//! The first start, the states of the service and the connection, the strips
//! along the top, the chat page, the search and the menus.

use iced::advanced::renderer::Headless;
use iced::{Point, Rectangle, Size};
use iced_runtime::user_interface::{Cache, UserInterface};
use overlan_ipc::{ChatMessage, FailureCode, Hosting, Snapshot, Status, Transport, UpdateInfo};

use super::{NOW, Scene, Texts, app_with, chat, hover, main_app, members, scene, snapshot, with_library};
use crate::action::{MenuTarget, Purpose, Tab};
use crate::app::{App, Link, OpenMenu};
use crate::i18n::{Key, Lang};
use crate::ipc::LinkIssue;
use crate::play::catalog::Console;
use crate::screen::{onboarding, palette};

const CODE: &str = "OVL1-7K2P-9QXA-M4TD";

/// The join form as filled in by someone called `name`.
fn form(lang: Lang, code: &str, name: &str, owner: bool) -> App {
    let mut app = app_with(lang, Some(snapshot(Status::NotJoined)));
    app.onboarding.update(onboarding::Msg::Code(code.into()));
    app.onboarding.update(onboarding::Msg::Name(name.into()));
    app.onboarding.update(onboarding::Msg::Owner(owner));
    app
}

fn without_service(lang: Lang, issue: LinkIssue) -> App {
    let mut app = app_with(lang, None);
    app.link = Link::Down(issue);
    app
}

/// The people of the drawings, connected or not.
fn network(lang: Lang, status: Status, change: impl FnOnce(&mut Snapshot)) -> App {
    let mut snapshot = snapshot(status);
    snapshot.members = members(7);
    let hosts = [
        ("Mario Kart 64", Some(overlan_lobby::ROOM_PORT)),
        ("Minecraft", None),
    ];
    for (member, (game, port)) in snapshot.members.iter_mut().zip(hosts) {
        member.hosting = Some(Hosting {
            game: game.into(),
            port,
        });
    }
    change(&mut snapshot);
    app_with(lang, Some(snapshot))
}

fn update(version: &str) -> UpdateInfo {
    UpdateInfo {
        version: version.into(),
        notes: String::new(),
        ready: true,
    }
}

/// The conversation of the drawings.
fn conversation() -> Vec<ChatMessage> {
    let lines = [
        (10, "Ana", "Who's in at nine?"),
        (11, "Bruno", "Me. Finishing something in Minecraft first"),
        (12, "Carla", "Same, but I don't have the game"),
        (1, "Jean", "You don't need it, you can play watching my screen"),
        (12, "Carla", "perfect"),
        (14, "Elena", "I need to update the emulator, give me a minute"),
        (10, "Ana", "Opening a Mario Kart 64 room meanwhile"),
        (15, "Fede", "On my way"),
        (1, "Jean", "Smash after this one"),
    ];
    lines
        .iter()
        .zip(0_u64..)
        .map(|(&(from, name, text), i)| ChatMessage {
            id: i,
            from,
            from_name: name.into(),
            text: text.into(),
            at: (NOW + i * 120) * 1000,
        })
        .collect()
}

fn chat_page(lang: Lang, status: Status, change: impl FnOnce(&mut Snapshot)) -> App {
    let mut app = network(lang, status, change);
    app.tab = Tab::Chat;
    app
}

/// Names and messages as long as the app takes them.
fn long_chat() -> App {
    let name = "Maximiliano Alejandro de la Font";
    chat_page(Lang::Es, Status::Connected, |s| {
        s.network_name = Some("Los viernes de juegos de toda la familia y los amigos".into());
        s.members[0].name = name.into();
        s.members[0].hosting = Some(Hosting {
            game: "Tekken Tag Tournament: Edici\u{f3}n Especial Extendida para Coleccionistas".into(),
            port: Some(overlan_lobby::ROOM_PORT),
        });
        let line = |id: u64, text: String| ChatMessage {
            id,
            from: 10,
            from_name: name.into(),
            text,
            at: (NOW + id) * 1000,
        };
        s.chat = vec![
            line(1, "palabras ".repeat(50)),
            line(2, "w".repeat(200)),
            line(
                3,
                "Abro Tekken Tag Tournament: Edici\u{f3}n Especial Extendida para Coleccionistas".into(),
            ),
        ];
    })
}

fn searching(lang: Lang, query: &str, moves: usize) -> App {
    let mut app = main_app(lang, 7);
    with_library(&mut app);
    app.tab = Tab::Members;
    let mut state = palette::State::default();
    state.update(palette::Msg::Query(query.into()), 9);
    for _ in 0..moves {
        state.update(palette::Msg::Move(1), 9);
    }
    app.palette = Some(state);
    app
}

fn menu(target: MenuTarget, at: Rectangle) -> App {
    let mut app = main_app(Lang::En, 7);
    with_library(&mut app);
    if matches!(target, MenuTarget::Member(_) | MenuTarget::Network) {
        app.tab = Tab::Chat;
    }
    if let Some(s) = &mut app.snapshot {
        s.members[0].hosting = Some(Hosting {
            game: "Mario Kart 64".into(),
            port: Some(overlan_lobby::ROOM_PORT),
        });
    }
    app.menu = Some(OpenMenu { at, target });
    app
}

fn pointer() -> Rectangle {
    Rectangle::new(Point::new(420.0, 200.0), Size::ZERO)
}

pub(super) fn scenes() -> Vec<Scene> {
    let mut list = first_start();
    list.extend(connection());
    list.extend(talking());
    list.extend(finding());
    list
}

fn first_start() -> Vec<Scene> {
    vec![
        scene("start-join", || form(Lang::En, "", "Jean", false)),
        scene("start-join-es", || form(Lang::Es, "", "Jean", false)),
        scene("start-join-code", || form(Lang::En, "HELLO-1234", "Jean", false)),
        scene("start-join-nameless", || form(Lang::Es, CODE, "", false)),
        scene("start-join-owner", || form(Lang::En, CODE, "Jean", true)),
        scene("start-join-failed", || {
            let mut app = form(Lang::En, CODE, "Jean", false);
            app.onboarding.join_failed(FailureCode::CodeRejected);
            app
        }),
        scene("start-join-failed-owner-es", || {
            let mut app = form(Lang::Es, CODE, "Maximiliano Alejandro de la Font", true);
            app.onboarding.join_failed(FailureCode::CodeRejected);
            app
        }),
        scene("start-join-unreachable", || {
            let mut app = form(Lang::En, CODE, "Jean", false);
            app.onboarding.join_failed(FailureCode::Unreachable);
            app
        }),
        scene("start-joining", || {
            let mut app = form(Lang::En, CODE, "Jean", false);
            if let Some(s) = &mut app.snapshot {
                s.status = Status::Joining;
            }
            app
        }),
        scene("start-removed", || {
            app_with(Lang::En, Some(snapshot(Status::Removed)))
        }),
    ]
}

fn connection() -> Vec<Scene> {
    vec![
        scene("start-loading", || {
            let mut app = app_with(Lang::En, None);
            app.link = Link::Starting;
            app
        }),
        scene("start-service", || {
            without_service(Lang::En, LinkIssue::NotRunning)
        }),
        scene("start-service-version", || {
            without_service(Lang::En, LinkIssue::Incompatible)
        }),
        scene("start-service-lost", || {
            without_service(Lang::Es, LinkIssue::Failed)
        }),
        scene("start-connecting", || {
            network(Lang::En, Status::Connecting, |s| s.members.clear())
        }),
        scene("start-offline", || {
            network(Lang::En, Status::Disconnected, |s| s.members.clear())
        }),
        scene("start-unreachable", || {
            network(Lang::En, Status::Connecting, |s| {
                s.problem = Some(FailureCode::Unreachable);
            })
        }),
        scene("start-adapter-es", || {
            network(Lang::Es, Status::Connecting, |s| {
                s.problem = Some(FailureCode::AdapterFailed);
            })
        }),
        scene("start-tcp", || {
            network(Lang::En, Status::Connected, |s| {
                s.transport = Some(Transport::Tcp);
            })
        }),
        scene("start-update", || {
            network(Lang::En, Status::Connected, |s| s.update = Some(update("0.24.0")))
        }),
        scene("start-updating", || {
            let mut app = network(Lang::En, Status::Connected, |s| s.update = Some(update("0.24.0")));
            app.pending
                .issue(overlan_ipc::RequestKind::ApplyUpdate, Purpose::ApplyUpdate);
            app
        }),
        scene("start-updating-es", || {
            let mut app = network(Lang::Es, Status::Connected, |s| s.update = Some(update("0.24.0")));
            app.pending
                .issue(overlan_ipc::RequestKind::ApplyUpdate, Purpose::ApplyUpdate);
            app
        }),
        scene("start-diagnostics", || {
            let mut app = network(Lang::En, Status::Connected, |_| {});
            app.prefs.diagnostics_noticed = false;
            app
        }),
        scene("start-every-strip-es", || {
            let mut app = network(Lang::Es, Status::Connecting, |s| {
                s.problem = Some(FailureCode::AdapterFailed);
                s.update = Some(update("0.24.0-nightly.20261223"));
            });
            app.prefs.diagnostics_noticed = false;
            app
        }),
    ]
}

fn talking() -> Vec<Scene> {
    vec![
        scene("start-chat", || {
            chat_page(Lang::En, Status::Connected, |s| s.chat = conversation())
        }),
        hover("start-chat-hover", Point::new(500.0, 492.0), || {
            chat_page(Lang::En, Status::Connected, |s| s.chat = conversation())
        }),
        scene("start-chat-empty", || {
            chat_page(Lang::En, Status::Connected, |_| {})
        }),
        scene("start-chat-one", || {
            chat_page(Lang::Es, Status::Connected, |s| s.chat = chat(1))
        }),
        scene("start-chat-offline", || {
            chat_page(Lang::En, Status::Disconnected, |s| s.chat = conversation())
        }),
        scene("start-chat-40", || {
            chat_page(Lang::Es, Status::Connected, |s| {
                s.members = members(40);
                s.chat = chat(40);
            })
        }),
        scene("start-chat-alone", || {
            chat_page(Lang::Es, Status::Connected, |s| s.members.clear())
        }),
        scene("start-chat-long", long_chat),
    ]
}

fn finding() -> Vec<Scene> {
    vec![
        scene("start-search", || searching(Lang::En, "", 0)),
        scene("start-search-es", || searching(Lang::Es, "", 2)),
        scene("start-search-found", || searching(Lang::En, "ar", 1)),
        scene("start-search-long", || searching(Lang::Es, "e", 1)),
        scene("start-search-nothing", || searching(Lang::En, "zzzz", 0)),
        scene("start-menu-member", || menu(MenuTarget::Member(10), pointer())),
        scene("start-menu-game", || {
            let mut app = menu(MenuTarget::Game(0), pointer());
            let index = app.play.games.iter().position(|g| g.console == Console::N64);
            if let (Some(index), Some(open)) = (index, &mut app.menu) {
                open.target = MenuTarget::Game(index);
            }
            app
        }),
        scene("start-menu-add-games", || {
            menu(
                MenuTarget::AddGames,
                Rectangle::new(Point::new(662.0, 24.0), Size::new(120.0, 32.0)),
            )
        }),
        scene("start-menu-network", || {
            menu(
                MenuTarget::Network,
                Rectangle::new(Point::new(10.0, 8.0), Size::new(204.0, 52.0)),
            )
        }),
    ]
}

/// How many times `app` shows `text` in a window without games in its
/// sidebar.
fn times_shown(app: &mut App, text: &str) -> usize {
    let size = Size::new(900.0, 620.0);
    app.window = size;
    let mut renderer = futures::executor::block_on(<iced::Renderer as Headless>::new(
        overlan_ui::theme::font::BODY,
        iced::Pixels(16.0),
        Some("tiny-skia"),
    ))
    .expect("the software renderer is always available");
    let mut ui = UserInterface::build(app.view(), size, Cache::default(), &mut renderer);
    let mut texts = Texts::default();
    ui.operate(&renderer, &mut texts);
    texts.0.iter().filter(|shown| *shown == text).count()
}

#[test]
fn an_open_room_is_offered_once_where_its_host_names_the_game() {
    let join = Lang::En.t(Key::PlayJoin);
    let line = |id: u64, from: u32, text: &str| ChatMessage {
        id,
        from,
        from_name: "Someone".into(),
        text: text.into(),
        at: (NOW + id) * 1000,
    };
    let offers = |lines: Vec<ChatMessage>, open: bool| {
        let mut app = chat_page(Lang::En, Status::Connected, |s| {
            s.chat = lines;
            if !open {
                s.members[0].hosting = None;
            }
        });
        times_shown(&mut app, join)
    };
    let said = || {
        vec![
            line(1, 10, "Mario Kart 64?"),
            line(2, 10, "opening a mario kart 64 room"),
            line(3, 11, "Mario Kart 64, coming"),
        ]
    };
    assert_eq!(offers(said(), true), 1);
    assert_eq!(offers(said(), false), 0, "nobody hosts");
    assert_eq!(
        offers(vec![line(1, 11, "Mario Kart 64")], true),
        0,
        "not the host"
    );
}
