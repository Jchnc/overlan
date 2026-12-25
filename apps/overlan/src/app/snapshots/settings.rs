//! The scenes of Settings, Admin and their confirmations, named after the
//! states of the design.

use overlan_diag as diag;
use overlan_ipc::{ReportInfo, ReportKind};

use super::*;
use crate::format::unix_now;
use crate::play::covers::Cover;
use crate::play::settings::Filter;
use crate::screen::settings::{Item, Msg, Page};
use crate::screen::{admin, reports};

const DAY: u64 = 86_400;

/// The network of the drawings in English, with a talk in the chat.
fn network() -> App {
    let mut app = main_app(Lang::En, 7);
    with_library(&mut app);
    if let Some(s) = &mut app.snapshot {
        s.chat = chat(9);
        s.reports = true;
        for message in &mut s.chat {
            message.at = (unix_now() - 1_800) * 1000 + message.id * 60_000;
        }
    }
    with_covers(&mut app);
    app
}

/// A cover for every game but the last two, drawn here: two colors and a
/// disc, in the shapes covers come in.
fn with_covers(app: &mut App) {
    let dir = std::env::temp_dir().join(format!("overlan-snapshot-covers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a folder for the covers");
    let games = app.play.games.len();
    for (index, game) in app.play.games.iter().take(games - 2).enumerate() {
        let file = dir.join(format!("{index}.png"));
        if !file.exists() {
            let (width, height) = [(140, 200), (200, 140), (180, 180)][index % 3];
            let hue = u8::try_from(index * 19 % 200).unwrap_or(0);
            let picture = image::RgbImage::from_fn(width, height, |x, y| {
                let far = (x.abs_diff(width / 2)).pow(2) + (y.abs_diff(height / 2)).pow(2);
                if far < 2_000 {
                    image::Rgb([235, 220, 120])
                } else {
                    let shade = u8::try_from(y * 90 / height).unwrap_or(0);
                    image::Rgb([40 + hue, 90 + shade, 230 - hue])
                }
            });
            // Another worker may write the same file: put it in place whole.
            let own = dir.join(format!("{index}-{:?}.png", std::thread::current().id()));
            picture.save(&own).expect("a cover");
            std::fs::rename(&own, &file).expect("the cover in place");
        }
        app.play.covers.insert(
            game.path.clone(),
            Cover {
                art: file.clone(),
                backdrop: file,
                tint: [80, 135, 190],
            },
        );
    }
}

/// The settings open at `page`, with `item` chosen.
fn at(page: Page, item: Option<Item>) -> App {
    let mut app = network();
    app.tab = Tab::Settings;
    app.settings.open(page);
    choose(&mut app, item);
    app
}

fn choose(app: &mut App, item: Option<Item>) {
    if let Some(item) = item {
        let _ = app.update(Message::Settings(Msg::Choose(item)));
    }
}

/// Like [`at`], with the list showing in a small window too.
fn list_at(page: Page, item: Item) -> App {
    let mut app = at(page, Some(item));
    app.settings.close_detail();
    app
}

fn update(ready: bool) -> UpdateInfo {
    UpdateInfo {
        version: "0.24.0".into(),
        notes: "Better latency in DS games.\nSeveral fixes.".into(),
        ready,
    }
}

/// The page of the updates while `purpose` is under way.
fn updating(offer: Option<UpdateInfo>, purpose: Option<Purpose>) -> App {
    let item = if purpose == Some(Purpose::SetUpdateChannel) {
        Item::Channel
    } else {
        Item::Status
    };
    let mut app = list_at(Page::Updates, item);
    if let Some(s) = &mut app.snapshot {
        s.update = offer;
    }
    app.dismissed_update = Some("0.24.0".into());
    if let Some(purpose) = purpose {
        app.pending
            .issue(overlan_ipc::RequestKind::CheckForUpdates, purpose);
    }
    app
}

fn over_tcp(chosen: TransportChoice) -> App {
    let mut app = list_at(Page::Network, Item::Transport);
    if let Some(s) = &mut app.snapshot {
        s.transport = Some(Transport::Tcp);
        s.udp_retry_in_secs = Some(45);
        s.connection = Some(ConnectionPrefs {
            transport: chosen,
            path: PathChoice::Auto,
        });
    }
    app
}

fn console(console: Console, change: impl Fn(&mut App)) -> App {
    let mut app = list_at(Page::Consoles, Item::Console(console));
    change(&mut app);
    app
}

/// The owner tools open at `view`.
fn owner(view: admin::View) -> App {
    let mut app = network();
    app.tab = Tab::Manage;
    let _ = app.admin.update(admin::Msg::Show(view), Lang::En);
    app
}

fn invites() -> Vec<InviteInfo> {
    vec![
        InviteInfo {
            id: 1,
            label: "Nico".into(),
            expires_at: unix_now() + 5 * DAY + 60,
        },
        InviteInfo {
            id: 2,
            label: "Una etiqueta de invitación muy larga para ver si se corta bien".into(),
            expires_at: unix_now() + 600,
        },
    ]
}

fn with_stats(mut app: App) -> App {
    app.admin.set_stats(ServerStats {
        uptime_secs: 3 * DAY + 4 * 3_600,
        online: 7,
        relayed_bytes: 1_500_000_000,
    });
    app
}

fn report_info(id: &str, member: &str, kind: ReportKind, game: &str, ago: u64) -> ReportInfo {
    ReportInfo {
        id: id.into(),
        node_id: 11,
        member: member.into(),
        at: unix_now() - ago,
        kind,
        game: game.into(),
        dump_bytes: 0,
    }
}

/// The reports of the drawings, with one of them open.
fn reports(open: Option<(&str, String)>) -> App {
    let mut app = owner(admin::View::Reports);
    app.admin.set_reports(
        0,
        9,
        vec![
            report_info(
                "crash",
                "Bruno",
                ReportKind::Crash,
                "Crash Team Racing",
                2 * 3_600,
            ),
            report_info("game", "Ana", ReportKind::Session, "Mario Kart 64", DAY),
            report_info("problem", "Fede", ReportKind::Problem, "", 3 * DAY),
            report_info(
                "unreadable",
                "Gabi",
                ReportKind::Session,
                "Super Mario Kart",
                4 * DAY,
            ),
        ],
    );
    if let Some((id, json)) = open {
        app.admin.report_opened(id.into(), json, Vec::new());
    }
    app
}

fn crash_report() -> String {
    let mut report = diag::Report::new(diag::Kind::Crash);
    report.game = "Crash Team Racing".into();
    report.console = Some("PlayStation".into());
    report.crash = Some(diag::Crash {
        cause: "Access violation".into(),
        code: Some("0xC0000005".into()),
        at: Some("opengl32.dll".into()),
        uptime_secs: 14 * 60,
        in_driver: Some("opengl32.dll".into()),
        last_fps: Some(59.0),
        ..diag::Crash::default()
    });
    report.machine.os = "Windows 11".into();
    report.machine.pads = vec!["Xbox Controller".into()];
    report.versions.play = "0.23.3".into();
    report.log_tail = Some(
        "video: OpenGL 4.6, 640x480, vsync on\nroom: 3 players\nerror: access violation in opengl32.dll"
            .into(),
    );
    serde_json::to_string(&report).expect("a report")
}

fn problem_report() -> String {
    let mut report = diag::Report::new(diag::Kind::Problem);
    report.problem = Some("The sound cuts out when Gabi joins".into());
    report.machine.os = "Windows 10".into();
    report.versions.play = "0.23.3".into();
    serde_json::to_string(&report).expect("a report")
}

fn waiting_for(mut app: App, purpose: Purpose) -> App {
    app.pending
        .issue(overlan_ipc::RequestKind::CheckForUpdates, purpose);
    app
}

/// A network with nobody else in it.
fn alone(mut app: App) -> App {
    if let Some(s) = &mut app.snapshot {
        s.members.clear();
        s.chat.clear();
    }
    app
}

fn moving(address: &str) -> App {
    let mut app = with_stats(owner(admin::View::Server));
    let _ = app.admin.update(admin::Msg::MoveTo(address.into()), Lang::En);
    app
}

#[allow(clippy::too_many_lines)]
fn settings_scenes() -> Vec<Scene> {
    vec![
        scene("ws-settings", || at(Page::Network, None)),
        scene("ws-settings-debug", || {
            let mut app = at(Page::Diagnostics, Some(Item::Debug));
            app.prefs.debug = true;
            app
        }),
        scene("ws-settings-debug-es", || {
            let mut app = at(Page::Diagnostics, Some(Item::Debug));
            app.lang = Lang::Es;
            app
        }),
        scene("ws-settings-es", || {
            let mut app = at(Page::Network, None);
            app.lang = Lang::Es;
            app
        }),
        scene("ws-settings-member", || {
            let mut app = at(Page::Network, Some(Item::NetworkName));
            if let Some(me) = app.snapshot.as_mut().and_then(|s| s.me.as_mut()) {
                me.role = Role::Member;
            }
            app
        }),
        scene("ws-settings-path-detail", || at(Page::Network, Some(Item::Path))),
        scene("ws-settings-repair", || at(Page::Network, Some(Item::Repair))),
        scene("ws-settings-alone", || alone(at(Page::Network, None))),
        scene("ws-settings-many", || {
            let mut app = at(Page::Network, Some(Item::Path));
            if let Some(s) = &mut app.snapshot {
                s.members = members(40);
                s.members[0].path = Some(PathKind::Shortcut);
            }
            app
        }),
        scene("ws-settings-profile", || at(Page::Profile, None)),
        scene("ws-settings-profile-role", || at(Page::Profile, Some(Item::Role))),
        scene("ws-settings-profile-address", || {
            at(Page::Profile, Some(Item::Address))
        }),
        scene("ws-settings-network-tcp", || over_tcp(TransportChoice::Auto)),
        scene("ws-settings-network-tcp-chosen", || {
            over_tcp(TransportChoice::Tcp)
        }),
        scene("ws-settings-general", || at(Page::General, None)),
        scene("ws-settings-games", || at(Page::Games, None)),
        scene("ws-settings-games-es", || {
            let mut app = at(Page::Games, Some(Item::Folder));
            app.lang = Lang::Es;
            app
        }),
        scene("ws-settings-games-filter", || {
            let mut app = at(Page::Games, Some(Item::Filter(Some(Console::Gba))));
            app.play_settings.set_filter(Some(Console::Gba), Filter::Lcd);
            app
        }),
        scene("ws-settings-games-crt", || {
            let mut app = at(Page::Games, Some(Item::Filter(None)));
            app.play_settings.set_filter(None, Filter::Crt);
            app
        }),
        scene("ws-settings-games-players", || {
            at(Page::Games, Some(Item::ShowPlayers))
        }),
        scene("ws-settings-games-volume", || at(Page::Games, Some(Item::Volume))),
        scene("ws-settings-games-quality", || {
            at(Page::Games, Some(Item::Quality))
        }),
        scene("ws-settings-games-covers", || at(Page::Games, Some(Item::Covers))),
        scene("ws-settings-consoles", || {
            console(Console::N64, |app| {
                for missing in [Console::GameBoy, Console::Psp, Console::Wii] {
                    app.play.installed.remove(&missing);
                }
            })
        }),
        scene("ws-settings-consoles-detail", || {
            at(Page::Consoles, Some(Item::Console(Console::Snes)))
        }),
        scene("ws-settings-consoles-installing", || {
            console(Console::Wii, |app| {
                app.play.installed.remove(&Console::Wii);
                app.play.installing.insert(Console::Wii);
            })
        }),
        scene("ws-settings-consoles-bios", || {
            console(Console::Ps2, |app| app.play.bios.clear())
        }),
        scene("ws-settings-consoles-bios-detail", || {
            let mut app = at(Page::Consoles, Some(Item::Console(Console::Ps2)));
            app.play.bios.clear();
            app.lang = Lang::Es;
            app
        }),
        scene("ws-settings-consoles-bios-ready", || {
            console(Console::Ps2, |_| {})
        }),
        scene("ws-settings-consoles-switch", || {
            console(Console::Switch, |app| app.play.switch = switch::Status::default())
        }),
        #[cfg(windows)]
        scene("ws-settings-consoles-nsw2", || console(Console::Switch2, |_| {})),
        scene("ws-settings-consoles-switch-setup", || {
            console(Console::Switch, |app| {
                app.play.switch = switch::Status::default();
                app.play.setting_up_switch = true;
            })
        }),
        scene("ws-settings-updates", || updating(None, None)),
        scene("ws-settings-updates-checking", || {
            updating(None, Some(Purpose::CheckUpdate))
        }),
        scene("ws-settings-updates-downloading", || {
            updating(Some(update(false)), None)
        }),
        scene("ws-settings-updates-ready", || updating(Some(update(true)), None)),
        scene("ws-settings-updates-installing", || {
            updating(Some(update(true)), Some(Purpose::ApplyUpdate))
        }),
        scene("ws-settings-updates-switching", || {
            updating(None, Some(Purpose::SetUpdateChannel))
        }),
        scene("ws-settings-updates-nightly", || {
            let mut app = list_at(Page::Updates, Item::Channel);
            if let Some(s) = &mut app.snapshot {
                s.update_channel = Some(overlan_ipc::UpdateChannel::Nightly);
            }
            app
        }),
        scene("ws-settings-troubleshooting", || at(Page::Diagnostics, None)),
        scene("ws-settings-troubleshooting-report", || {
            at(Page::Diagnostics, Some(Item::Report))
        }),
        scene("ws-settings-about", || at(Page::About, None)),
        scene("ws-settings-about-credit", || {
            at(Page::About, Some(Item::Credit(3)))
        }),
    ]
}

fn admin_scenes() -> Vec<Scene> {
    vec![
        scene("ws-admin", || {
            let mut app = owner(admin::View::Invites);
            app.admin.set_invites(invites());
            app.admin.invite_created(
                3,
                "Marta".into(),
                "OVL1-7K2P-9QXA-M4TD".into(),
                unix_now() + 7 * DAY,
            );
            app
        }),
        scene("ws-admin-long-code", || {
            let mut app = owner(admin::View::Invites);
            app.lang = Lang::Es;
            let code = format!("OVL1-{}", "7K2P9QXAM4TD".repeat(13));
            app.admin
                .invite_created(3, "Tío Pepe".into(), code, unix_now() + 7 * DAY);
            let _ = app.admin.update(admin::Msg::ChooseInvite(3), Lang::Es);
            app
        }),
        scene("ws-admin-no-invites", || {
            let mut app = owner(admin::View::Invites);
            app.admin.set_invites(Vec::new());
            app
        }),
        scene("ws-admin-invites-loading", || {
            waiting_for(owner(admin::View::Invites), Purpose::ListInvites)
        }),
        scene("ws-admin-invites-failed", || owner(admin::View::Invites)),
        scene("ws-admin-members", || owner(admin::View::Members)),
        scene("ws-admin-members-detail", || {
            let mut app = owner(admin::View::Members);
            let _ = app.admin.update(admin::Msg::ChooseMember(12), Lang::En);
            app
        }),
        scene("ws-admin-members-empty", || alone(owner(admin::View::Members))),
        scene("ws-admin-server", || with_stats(owner(admin::View::Server))),
        scene("ws-admin-server-detail", || {
            let mut app = with_stats(owner(admin::View::Server));
            let _ = app
                .admin
                .update(admin::Msg::ChooseFigure(admin::Figure::Relayed), Lang::En);
            app
        }),
        scene("ws-admin-server-loading", || {
            waiting_for(owner(admin::View::Server), Purpose::Stats)
        }),
        scene("ws-admin-server-no-data", || owner(admin::View::Server)),
        scene("ws-admin-server-address", || moving("203.0.113.10")),
        scene("ws-admin-reports", || {
            let mut app = owner(admin::View::Reports);
            app.admin.set_reports(0, 0, Vec::new());
            app
        }),
        scene("ws-admin-reports-loading", || {
            waiting_for(owner(admin::View::Reports), Purpose::ListReports(0))
        }),
        scene("ws-admin-reports-no-data", || owner(admin::View::Reports)),
        scene("ws-admin-reports-list", || reports(None)),
        scene("ws-admin-report-crash", || {
            reports(Some(("crash", crash_report())))
        }),
        scene("ws-admin-report-problem", || {
            reports(Some(("problem", problem_report())))
        }),
        scene("ws-admin-report-unreadable", || {
            reports(Some(("unreadable", "{\"schema\":".into())))
        }),
    ]
}

pub(super) fn scenes() -> Vec<Scene> {
    let mut list = settings_scenes();
    list.extend(admin_scenes());
    list.extend([
        scene("ws-state-leave", || {
            let mut app = list_at(Page::Network, Item::Leave);
            app.dialog = Some(Dialog::LeaveNetwork);
            app
        }),
        scene("ws-state-remove", || {
            let mut app = owner(admin::View::Members);
            app.dialog = Some(Dialog::RemoveMember {
                node_id: 10,
                name: "Ana".into(),
            });
            app
        }),
        scene("ws-state-move-server", || {
            let mut app = moving("203.0.113.10:443");
            app.dialog = Some(Dialog::MoveServer {
                endpoints: vec![SocketAddr::from(([203, 0, 113, 10], 443))],
            });
            app
        }),
    ]);
    list
}

#[test]
fn the_chosen_report_shows_beside_the_list() {
    let app = reports(Some(("problem", problem_report())));
    let state: &reports::State = app.admin.reports();
    assert_eq!(state.open_id(), Some("problem"));
}

/// What a click at `at` in the smallest window makes `app` say.
fn click(app: &mut App, at: Point) -> Vec<Message> {
    load_fonts();
    let size = Size::new(SIZES[0].0, SIZES[0].1);
    app.window = size;
    let mut renderer = futures::executor::block_on(<iced::Renderer as Headless>::new(
        theme::font::BODY,
        iced::Pixels(16.0),
        Some("tiny-skia"),
    ))
    .expect("the software renderer is always available");
    let mut ui = UserInterface::build(app.view(), size, Cache::default(), &mut renderer);
    let mut messages = Vec::new();
    let button = mouse::Button::Left;
    let _ = ui.update(
        &[
            Event::Mouse(mouse::Event::ButtonPressed(button)),
            Event::Mouse(mouse::Event::ButtonReleased(button)),
        ],
        mouse::Cursor::Available(at),
        &mut renderer,
        &mut clipboard::Null,
        &mut messages,
    );
    messages
}

#[test]
fn a_control_in_a_line_works_without_choosing_the_line() {
    let mut app = at(Page::Games, None);
    let on_the_text = click(&mut app, Point::new(600.0, 288.0));
    assert!(
        matches!(
            on_the_text.as_slice(),
            [Message::Settings(Msg::Choose(Item::Covers))]
        ),
        "{on_the_text:?}"
    );
    let on_the_toggle = click(&mut app, Point::new(842.0, 304.0));
    assert!(
        matches!(on_the_toggle.as_slice(), [Message::Settings(Msg::Covers(false))]),
        "{on_the_toggle:?}"
    );
}
