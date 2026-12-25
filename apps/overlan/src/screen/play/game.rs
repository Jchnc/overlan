//! The inspector of a game: its buttons, its cover and facts, what is
//! missing before it can start, how it is played with friends, its updates
//! and DLCs, and its file.

use std::path::Path;

use iced::widget::{column, container, row};
use iced::{Alignment, Element, Length, Padding};
use overlan_ui::icon::Icon;
use overlan_ui::theme::color;
use overlan_ui::theme::metrics::{Metrics, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XL, SPACE_XM};
use overlan_ui::widget::button::{Variant, button};
use overlan_ui::widget::cover::cover;
use overlan_ui::widget::kit::{Tone, chip};
use overlan_ui::widget::menu::more_button;
use overlan_ui::widget::plane::{Material, card, plane};
use overlan_ui::widget::property::{Fact, fact, facts, help};
use overlan_ui::widget::route::route_mark;
use overlan_ui::widget::say;
use overlan_ui::widget::section::{divider, section};
use overlan_ui::widget::segmented::segmented;
use overlan_ui::widget::toggle::{toggle, toggle_disabled};
use overlan_ui::widget::tooltip::{Position, explain_with, tip};

use super::{Msg, Setup, State, busy_note, game_readiness, megabytes, mode_look, note_line};
use crate::i18n::{Key, Lang};
use crate::play::catalog::{Console, Together};
use crate::play::launch::Way;
use crate::play::library::Game;
use crate::play::switch::content::{Extras, Update};
use crate::play::switch::{Missing, unpacked};
use crate::screen::shell::{Subject, inspector, wrapped};
use crate::screen::{Ctx, tint_of};

/// One way to play, as offered on the page.
struct Option_ {
    icon: Icon,
    title: Key,
    body: String,
    way: Way,
    button: Key,
    recommended: bool,
}

/// The ways to play `console` with friends and alone, best first.
fn options(lang: Lang, game: &Game) -> Vec<Option_> {
    let console = game.runs_on();
    let players = game.max_players().to_string();
    let friends = game.share_players().saturating_sub(1).max(1).to_string();
    let mut list = Vec::new();
    match console.together() {
        Together::Rollback => {
            let (icon, title, text) = if console == Console::Gba {
                (Icon::Cable, Key::PlayCreate, Key::PlayTogetherGba)
            } else if console == Console::Ds {
                (Icon::Wifi, Key::PlayCreate, Key::PlayTogetherDs)
            } else {
                (Icon::Users, Key::PlayCreate, Key::PlayTogetherRollback)
            };
            list.push(Option_ {
                icon,
                title,
                body: lang.tf(text, &[("n", &players)]),
                way: Way::Host,
                button: Key::PlayCreate,
                recommended: true,
            });
            if console.can_share() {
                list.push(Option_ {
                    icon: Icon::Monitor,
                    title: Key::PlayChoiceShare,
                    body: lang.tf(Key::PlayChoiceShareText, &[("n", &friends)]),
                    way: Way::Share,
                    button: Key::WayShareButton,
                    recommended: false,
                });
            }
        }
        Together::Share => list.push(Option_ {
            icon: Icon::Monitor,
            title: Key::PlayCreate,
            body: lang.tf(
                Key::PlayTogetherShare,
                &[("n", &game.share_players().to_string())],
            ),
            way: Way::Share,
            button: Key::PlayCreate,
            recommended: true,
        }),
        // The game itself finds the others: starting is the same as alone.
        Together::Lan => {
            // Where the window can be shared, one room does both: friends
            // with the game join its local wireless play with their own
            // Ryubing (the shared one is set up for it too), and the others
            // play on its screen.
            if console.can_share() {
                list.push(Option_ {
                    icon: Icon::Network,
                    title: Key::PlayCreate,
                    body: lang.tf(
                        Key::PlayTogetherSwitch,
                        &[("n", &game.share_players().to_string())],
                    ),
                    way: Way::Share,
                    button: Key::PlayCreate,
                    recommended: true,
                });
            } else {
                list.push(Option_ {
                    icon: Icon::Network,
                    title: Key::WayLocalWireless,
                    body: lang.tf(Key::PlayTogetherLan, &[("n", &players)]),
                    way: Way::Host,
                    button: Key::WaySoloButton,
                    recommended: true,
                });
            }
        }
        Together::Adhoc => list.push(Option_ {
            icon: Icon::Signal,
            title: Key::PlayCreate,
            body: lang.tf(Key::PlayTogetherAdhoc, &[("n", &players)]),
            way: Way::Host,
            button: Key::PlayCreate,
            recommended: true,
        }),
        Together::Alone => {}
    }
    list.push(Option_ {
        icon: Icon::User,
        title: Key::PlaySolo,
        body: lang.t(Key::PlayChoiceSoloText).to_owned(),
        way: Way::Alone,
        button: Key::WaySoloButton,
        // Alone it is the only way: nothing to recommend it over.
        recommended: false,
    });
    list
}

/// How "Play" starts a game: alone, except on the Switch, where the game
/// itself finds friends (and starting is the same either way).
pub(crate) const fn play_way(console: Console) -> Way {
    match console.together() {
        Together::Lan => Way::Host,
        _ => Way::Alone,
    }
}

/// The room "Create a game" opens, for consoles that have one.
pub(super) const fn together_way(console: Console) -> Option<Way> {
    match console.together() {
        Together::Rollback | Together::Adhoc => Some(Way::Host),
        Together::Share => Some(Way::Share),
        Together::Lan if console.can_share() => Some(Way::Share),
        Together::Lan | Together::Alone => None,
    }
}

/// An inspector at least this wide shows the cover at its full size.
const WIDE_FROM: f32 = 700.0;
/// A narrower one than this puts the buttons of its cards under their text.
const BESIDE_FROM: f32 = 600.0;
/// The widest an explanation grows, for lines that are easy to read.
const READABLE: f32 = 640.0;
/// Where the text of a card starts: past its icon.
const TEXT_FROM: f32 = 62.0;

/// The inspector of the game at `index`. `back` when it is a page of its
/// own.
pub(super) fn view<'a>(
    state: &'a State,
    ctx: &Ctx<'_>,
    index: usize,
    game: &'a Game,
    setup: Setup<'a>,
    data: Option<&Path>,
    back: bool,
) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let console = game.console;
    let mut body = column![summary(state, ctx, game)]
        .push(missing(state, ctx, game.runs_on(), state.files_missing(game)))
        .push((game.runs_on() == Console::Switch2).then(|| experimental(ctx, game.console)))
        .spacing(m.gap);
    if console.max_players() > 1 {
        body = body.push(players_picker(ctx, game, index));
    }
    if game.picks_emulator() {
        body = body.push(emulator_picker(ctx, game, index));
    }
    body = body.push(section(
        m,
        lang.t(Key::GameHowToPlay),
        ways(ctx, index, game, setup),
    ));
    if console.is_switch() {
        body = body.push(section(
            m,
            lang.t(Key::ExtrasTitle),
            extras_card(ctx, state, game),
        ));
    }
    body = body.push(section(
        m,
        lang.t(Key::PropFile),
        file_card(ctx, index, game, data),
    ));

    let (tone, status) = game_readiness(state, game);
    let tone = if tone == Tone::Warn {
        color::WARN
    } else {
        color::TEXT_2
    };
    inspector(
        &ctx.frame,
        Subject {
            mark: None,
            title: game.title.clone(),
            line: vec![
                (lang.t(status).to_owned(), tone),
                (console.name().to_owned(), color::TEXT_2),
            ],
            actions: actions(state, ctx, index, game, setup),
            back: back.then(|| (lang.t(Key::NavLibrary).to_owned(), Msg::Back)),
        },
        body,
    )
}

/// The buttons of the head: "Create a game" leads and "Play" is the second
/// one, except for the games played alone. "Play" also installs what is
/// missing first, or says what is.
fn actions<'a>(
    state: &State,
    ctx: &Ctx<'_>,
    index: usize,
    game: &Game,
    setup: Setup<'_>,
) -> Vec<Element<'a, Msg>> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let free = setup.running.is_none() && !setup.unpacking;
    // The button that brings what is missing is the main one then.
    let ready = game_readiness(state, game).1 == Key::StatusReady;
    let main = if ready {
        Variant::Primary
    } else {
        Variant::Secondary
    };
    let together = together_way(game.runs_on());
    let play = button(lang.t(Key::WaySoloButton))
        .icon(Icon::Play)
        .metrics(m)
        .on_press_maybe(free.then_some(Msg::Start(index, play_way(game.runs_on()))));
    let mut actions = Vec::new();
    if let Some(together) = together {
        let folded = ctx.frame.folds_inspector();
        let play = play.folded(folded);
        actions.push(if folded {
            tip(play, lang.t(Key::WaySoloButton), Position::Bottom)
        } else {
            play.into()
        });
        // A room needs the network: friends could not join it offline.
        let create = button(lang.t(Key::PlayCreate))
            .icon(Icon::Users)
            .variant(main)
            .metrics(m)
            .on_press_maybe((free && setup.online).then_some(Msg::Start(index, together)));
        actions.push(if free && !setup.online {
            tip(create, lang.t(Key::PlayNeedsConnection), Position::Bottom)
        } else {
            create.into()
        });
    } else {
        actions.push(play.variant(main).into());
    }
    actions.push(more_button(lang.t(Key::MenuMore), move |at| Msg::Menu(at, index)));
    actions
}

/// The cover and what the game is.
fn summary<'a>(state: &'a State, ctx: &Ctx<'_>, game: &'a Game) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let console = game.console;
    let (tone, status) = game_readiness(state, game);
    let max = game.max_players();
    let players = if max == 1 {
        lang.t(Key::PlayersOne).to_owned()
    } else if game.players.is_exact() {
        lang.tf(Key::PlayersExact, &[("n", &max.to_string())])
    } else {
        lang.tf(Key::PlayersUpTo, &[("n", &max.to_string())])
    };
    let (icon, mode, help) = mode_look(game.runs_on());
    let wide = ctx.frame.inspector >= WIDE_FROM;
    let (width, height, pad, gap) = match wide {
        true if ctx.frame.large() => (248.0, 248.0, SPACE_XM, SPACE_XL),
        true => (220.0, 220.0, SPACE_XM, SPACE_XL),
        false => (148.0, 160.0, SPACE_LG, SPACE_LG),
    };
    let facts = facts(
        m,
        vec![
            Fact {
                value: say::strong(m, lang.t(status))
                    .color(if tone == Tone::Warn {
                        color::WARN
                    } else {
                        color::TEXT
                    })
                    .align_x(Alignment::End)
                    .into(),
                ..fact(m, lang.t(Key::PropStatus), "", "")
            },
            fact(m, lang.t(Key::PropConsole), console.name(), ""),
            fact(m, lang.t(Key::PropPlayers), players, ""),
            Fact {
                value: explain_with(
                    say::strong(m, lang.t(mode)).align_x(Alignment::End),
                    Some(icon),
                    lang.t(mode),
                    lang.t(help),
                    Position::Bottom,
                ),
                ..fact(m, lang.t(Key::PropOnline), "", "")
            },
        ],
        1,
        if wide { SPACE_LG } else { 0.0 },
    );
    let art = state.covers.get(&game.path).map(|cover| cover.art.as_path());
    card(
        container(
            row![cover(art, width, height), container(facts).width(Length::Fill)]
                .spacing(gap)
                .align_y(Alignment::Center),
        )
        .padding(pad)
        .width(Length::Fill),
    )
    .tint(tint_of(state, &game.title))
    .into()
}

/// What is missing before the console's games can start, with the button
/// that brings it.
pub(super) fn missing<'a>(
    state: &State,
    ctx: &Ctx<'_>,
    console: Console,
    files: Option<Missing>,
) -> Option<Element<'a, Msg>> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let main = |label: String, icon| button(label).icon(icon).variant(Variant::Primary).metrics(m);
    if !state.installed.contains(&console) {
        let installing = state.installing.contains(&console);
        let action = if installing {
            button(lang.t(Key::StatusInstalling))
                .metrics(m)
                .loading(ctx.seconds)
        } else {
            main(
                lang.tf(
                    Key::PlayInstall,
                    &[
                        ("console", console.name()),
                        ("size", &megabytes(console.core().file().size)),
                    ],
                ),
                Icon::Download,
            )
            .on_press(Msg::Install(console))
        };
        return Some(prerequisite(
            ctx,
            Icon::Download,
            lang.tf(Key::GameNeedsConsole, &[("console", console.name())]),
            lang.t(Key::PlayInstallNote).to_owned(),
            action.into(),
        ));
    }
    if state.needs_bios(console) {
        return Some(prerequisite(
            ctx,
            Icon::Key,
            lang.t(Key::BiosNeededTitle).to_owned(),
            lang.tf(Key::BiosNeededText, &[("console", console.name())]),
            main(lang.t(Key::BiosPick).to_owned(), Icon::Folder)
                .on_press(Msg::PickBios(console))
                .into(),
        ));
    }
    let (title, body) = match files? {
        Missing::NewerKeys => (Key::SwitchNewerTitle, Key::SwitchNewerText),
        Missing::Keys | Missing::Firmware => (Key::SwitchNeededTitle, Key::SwitchNeededText),
    };
    let action = if state.setting_up_switch {
        button(lang.t(Key::SwitchSetUp)).metrics(m).loading(ctx.seconds)
    } else {
        main(lang.t(Key::SwitchSetUp).to_owned(), Icon::Folder).on_press(Msg::SetUpSwitch)
    };
    Some(prerequisite(
        ctx,
        Icon::Key,
        lang.t(title).to_owned(),
        lang.t(body).to_owned(),
        action.into(),
    ))
}

/// Says what to expect of Lichii for a game of `console`.
fn experimental<'a>(ctx: &Ctx<'_>, console: Console) -> Element<'a, Msg> {
    let text = if console == Console::Switch2 {
        Key::Switch2Experimental
    } else {
        Key::LichiiExperimental
    };
    note_line(ctx, ctx.lang.t(text))
}

/// A card tinted in amber: what is missing, and its button.
fn prerequisite<'a>(
    ctx: &Ctx<'_>,
    icon: Icon,
    title: String,
    body: String,
    action: Element<'a, Msg>,
) -> Element<'a, Msg> {
    let m = &ctx.frame.m;
    let mark = plane(
        Material::Block,
        container(icon.glyph(18.0, color::WARN)).center(Length::Fixed(44.0)),
    )
    .radius(11.0);
    let texts = column![wrapped(say::lead(m, title)), wrapped(say::quiet(m, body))].width(Length::Fill);
    let line = row![mark, texts].spacing(SPACE_LG).align_y(Alignment::Center);
    let content: Element<'a, Msg> = if ctx.frame.inspector < BESIDE_FROM {
        column![line, container(action).align_right(Length::Fill)]
            .spacing(SPACE_MD)
            .into()
    } else {
        line.push(action).into()
    };
    plane(
        Material::Tinted(color::WARN),
        container(content)
            .padding(Padding::new(SPACE_MD).right(SPACE_LG))
            .width(Length::Fill),
    )
    .into()
}

/// The emulator a Switch game runs in.
fn emulator_picker<'a>(ctx: &Ctx<'_>, game: &Game, index: usize) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let choices = [Console::Switch, Console::Switch2]
        .map(|console| (console.core().name.to_owned(), console == Console::Switch2));
    picker(
        ctx,
        Key::PropEmulator,
        lang.t(Key::EmulatorPickHelp),
        segmented(choices, &game.lichii, move |lichii| Msg::Lichii(index, lichii)),
    )
}

/// Lets the user say how many players this game takes, when the app does not
/// know or is wrong: automatic, or a number up to the console's top.
fn players_picker<'a>(ctx: &Ctx<'_>, game: &Game, index: usize) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let choices = std::iter::once((lang.t(Key::PlayersAuto).to_owned(), None))
        .chain((1..=game.runs_on().max_players()).map(|n| (n.to_string(), Some(n))));
    picker(
        ctx,
        Key::PropPlayers,
        lang.t(Key::PlayersPickHelp),
        segmented(choices, &game.players.chosen(), move |n| Msg::Players(index, n)),
    )
}

/// A choice on a line: what it is about, with its explanation, and the
/// options.
fn picker<'a>(
    ctx: &Ctx<'_>,
    name: Key,
    help: &'a str,
    options: impl Into<Element<'a, Msg>>,
) -> Element<'a, Msg> {
    let name = ctx.lang.t(name);
    row![
        row![
            say::quiet(&ctx.frame.m, name),
            explain_with(
                Icon::Help.view(13.0, color::MUTED),
                Some(Icon::Info),
                name,
                help,
                Position::Top,
            ),
        ]
        .spacing(SPACE_SM)
        .align_y(Alignment::Center),
        options.into(),
    ]
    .spacing(SPACE_LG)
    .align_y(Alignment::Center)
    .wrap()
    .vertical_spacing(SPACE_SM)
    .into()
}

/// A line of a card of explanations: an icon, a title, what it means and
/// something at the right.
pub(super) fn kind<'a>(
    m: &Metrics,
    icon: Icon,
    title: String,
    body: Element<'a, Msg>,
    end: Option<Element<'a, Msg>>,
) -> Element<'a, Msg> {
    container(
        row![
            route_mark(icon, false),
            container(column![wrapped(say::strong(m, title)), body].max_width(READABLE)).width(Length::Fill),
        ]
        .push(end)
        .spacing(14)
        .align_y(Alignment::Center),
    )
    .padding([SPACE_MD, SPACE_LG])
    .width(Length::Fill)
    .into()
}

/// The line between two parts of a card, under their text.
pub(super) fn text_divider<'a>() -> Element<'a, Msg> {
    container(divider())
        .padding(Padding::ZERO.left(TEXT_FROM).right(SPACE_LG))
        .into()
}

/// How the game is played with friends and alone, and why not when it
/// cannot be now.
fn ways<'a>(ctx: &Ctx<'_>, index: usize, game: &Game, setup: Setup<'_>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let console = game.runs_on();
    let free = setup.running.is_none() && !setup.unpacking;
    let mut list = column![];
    for (position, option) in options(lang, game).into_iter().enumerate() {
        if position > 0 {
            list = list.push(text_divider());
        }
        // The head has the buttons of the main ways: only another one
        // brings its own.
        let from_head = option.way == Way::Alone
            || option.way == play_way(console)
            || Some(option.way) == together_way(console);
        let end = if !from_head {
            Some(
                button(lang.t(option.button))
                    .metrics(m)
                    .on_press_maybe((free && setup.online).then_some(Msg::Start(index, option.way)))
                    .into(),
            )
        } else if option.recommended {
            Some(chip(m, Tone::Neutral, lang.t(Key::Recommended), false))
        } else {
            None
        };
        list = list.push(kind(
            m,
            option.icon,
            lang.t(option.title).to_owned(),
            wrapped(say::quiet(m, option.body.replace("**", ""))),
            end,
        ));
    }
    // Consoles without a way to play together say why, instead of hiding it.
    if console.together() == Together::Alone {
        list = list.push(text_divider());
        list = list.push(kind(
            m,
            Icon::Users,
            lang.t(Key::PlayWithFriends).to_owned(),
            wrapped(say::quiet(
                m,
                lang.tf(Key::PlayTogetherNone, &[("console", console.name())]),
            )),
            None,
        ));
    }
    let why = busy_note(ctx, setup).or_else(|| {
        (!setup.online && together_way(console).is_some())
            .then(|| note_line(ctx, lang.t(Key::PlayNeedsConnection)))
    });
    column![card(list)].push(why).spacing(10).into()
}

/// A Switch game's updates and DLCs: a line that says what the game plays
/// with (or how to add them), and, opened, each file with a switch per DLC.
fn extras_card<'a>(ctx: &Ctx<'_>, state: &'a State, game: &'a Game) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let extras = game
        .extras
        .as_ref()
        .filter(|e| !e.updates.is_empty() || !e.addons.is_empty());
    let Some(extras) = extras else {
        return card(kind(
            m,
            Icon::Download,
            lang.t(Key::ExtrasNone).to_owned(),
            wrapped(say::quiet(m, lang.t(Key::ExtrasHowTo))),
            None,
        ))
        .into();
    };
    let disabled = &state.disabled_dlc;
    let keys = state.switch.keys;
    let title = match extras.version_name() {
        Some(version) => lang.tf(Key::ExtrasVersion, &[("version", version)]),
        None => lang.t(Key::ExtrasOriginal).to_owned(),
    };
    let on = extras
        .addons
        .iter()
        .filter(|addon| Extras::enabled(addon, disabled) && Some(addon.generation) <= keys)
        .count();
    let update = lang.t(if extras.update().is_some() {
        Key::ExtrasUpdated
    } else {
        Key::ExtrasNotUpdated
    });
    let dlc = if extras.addons.is_empty() {
        lang.t(Key::ExtrasNoDlc).to_owned()
    } else {
        lang.tf(
            Key::ExtrasDlcOn,
            &[("on", &on.to_string()), ("n", &extras.addons.len().to_string())],
        )
    };
    let open = state.extras_open;
    let toggle_list = button(lang.t(if open { Key::ExtrasHide } else { Key::ExtrasShow }))
        .icon(if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        })
        .metrics(m)
        .on_press(Msg::Extras(!open));
    let mut list = column![kind(
        m,
        Icon::Download,
        title,
        wrapped(say::quiet(m, format!("{update} \u{b7} {dlc}"))),
        Some(toggle_list.into()),
    )];
    if open {
        list = extras.updates.iter().fold(list, |list, update| {
            list.push(text_divider())
                .push(update_row(ctx, extras, update, keys))
        });
        for addon in &extras.addons {
            let usable = Some(addon.generation) <= keys;
            let switch: Element<'a, Msg> = if usable {
                let id = addon.id;
                toggle(Extras::enabled(addon, disabled), move |on| Msg::Dlc(id, on))
            } else {
                toggle_disabled(false)
            };
            list = list.push(text_divider()).push(file_row(
                m,
                addon.name.clone(),
                &addon.path,
                (!usable).then(|| lang.t(Key::ExtrasDlcNeedsKeys)),
                Some(switch),
            ));
        }
    }
    card(list).into()
}

/// One update file, and whether the game plays with it.
fn update_row<'a>(ctx: &Ctx<'_>, extras: &Extras, update: &'a Update, keys: Option<u8>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    let name = update
        .version_name
        .clone()
        .unwrap_or_else(|| format!("v{}", update.version));
    let in_use = extras.update().map(|update| &update.path);
    let needs_keys = keys.is_some_and(|keys| update.generation > keys);
    let mark: Option<Element<'a, Msg>> = if in_use == Some(&update.path) {
        Some(chip(m, Tone::Accent, lang.t(Key::ExtrasInUse), false))
    } else if in_use.is_none() || needs_keys {
        let why = if needs_keys {
            Key::ExtrasDlcNeedsKeys
        } else {
            Key::ExtrasUpdateUnused
        };
        Some(say::small(m, lang.t(why)).into())
    } else {
        None
    };
    file_row(
        m,
        lang.tf(Key::ExtrasUpdateRow, &[("version", &name)]),
        &update.path,
        None,
        mark,
    )
}

/// One update or DLC: its name, its file (and why it is off, when it has
/// to be) and its mark or switch, lined up under the card's first line.
fn file_row<'a>(
    m: &Metrics,
    name: String,
    path: &Path,
    warning: Option<&'a str>,
    control: Option<Element<'a, Msg>>,
) -> Element<'a, Msg> {
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let texts = column![wrapped(say::strong(m, name)), wrapped(say::small(m, file))]
        .push(warning.map(|warning| wrapped(say::small(m, warning).color(color::WARN))))
        .width(Length::Fill);
    container(
        row![texts]
            .push(control)
            .spacing(SPACE_LG)
            .align_y(Alignment::Center),
    )
    .padding(Padding::from([10.0, SPACE_LG]).left(TEXT_FROM))
    .width(Length::Fill)
    .into()
}

/// The game's file: its name, size, archive state and where it is.
fn file_card<'a>(ctx: &Ctx<'_>, index: usize, game: &'a Game, data: Option<&Path>) -> Element<'a, Msg> {
    let lang = ctx.lang;
    let m = &ctx.frame.m;
    // A game kept as a folder is that folder, not the file that starts it.
    let kept_as_folder = unpacked::is_unpacked(&game.path);
    let own = if kept_as_folder {
        unpacked::folder(&game.path)
    } else {
        &game.path
    };
    let file = game
        .archive
        .as_ref()
        .map_or_else(
            || own.file_name().map(|f| f.to_string_lossy().into_owned()),
            |inside| Some(inside.entry.clone()),
        )
        .unwrap_or_default();
    let line = |label: Element<'a, Msg>, value: String| {
        container(
            row![
                container(label).width(104),
                wrapped(say::plain(m, value).color(color::TEXT))
            ]
            .spacing(SPACE_MD),
        )
        .padding([7.0, 0.0])
    };
    let label = |key| Element::from(say::quiet(m, lang.t(key)));
    let mut list = column![line(label(Key::PropFile), file)];
    if !kept_as_folder {
        list = list.push(line(label(Key::PropSize), crate::format::bytes(lang, game.size)));
    }
    list = list.push(line(
        label(Key::PropEmulator),
        game.runs_on().core().name.to_owned(),
    ));
    if game.archive.is_some() {
        let unpacked = data.is_some_and(|data| game.playable(data).is_some());
        let state = if unpacked {
            Key::ArchiveUnpacked
        } else {
            Key::ArchivePacked
        };
        list = list.push(line(
            help(lang.t(Key::PropArchive), lang.t(Key::PropArchiveHelp)),
            lang.t(state).to_owned(),
        ));
    }
    let reveal = button(lang.t(Key::MenuReveal))
        .icon(Icon::Folder)
        .metrics(m)
        .on_press(Msg::Reveal(index));
    let content: Element<'a, Msg> = if ctx.frame.inspector < BESIDE_FROM {
        column![list, container(reveal).padding([SPACE_SM, 0.0])].into()
    } else {
        row![list.width(Length::Fill), reveal]
            .spacing(SPACE_LG)
            .align_y(Alignment::Center)
            .into()
    };
    card(
        container(content)
            .padding([SPACE_SM, SPACE_LG])
            .width(Length::Fill),
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::play::players::Players;

    fn game(console: Console) -> Game {
        Game {
            path: "game".into(),
            title: "Game".into(),
            console,
            size: 1,
            together: console.together(),
            archive: None,
            players: Players::default(),
            extras: None,
            lichii: false,
        }
    }

    fn ways(console: Console) -> Vec<(Way, Key)> {
        options(Lang::En, &game(console))
            .into_iter()
            .map(|o| (o.way, o.title))
            .collect()
    }

    #[test]
    fn the_switch_opens_one_room_for_friends_with_and_without_the_game() {
        if cfg!(windows) {
            assert_eq!(
                ways(Console::Switch),
                [(Way::Share, Key::PlayCreate), (Way::Alone, Key::PlaySolo)]
            );
            assert_eq!(together_way(Console::Switch), Some(Way::Share));
        } else {
            assert_eq!(
                ways(Console::Switch),
                [(Way::Host, Key::WayLocalWireless), (Way::Alone, Key::PlaySolo)]
            );
            assert_eq!(together_way(Console::Switch), None);
        }
        // "Play" still starts Ryubing on its own, whose local wireless play
        // finds friends without a room.
        assert_eq!(play_way(Console::Switch), Way::Host);
    }

    #[test]
    fn rollback_consoles_say_that_friends_without_the_game_can_watch() {
        for console in [Console::Snes, Console::Gba, Console::Ds] {
            let first = options(Lang::En, &game(console)).remove(0);
            assert_eq!(first.way, Way::Host);
            assert!(first.body.contains("watching your screen"), "{console:?}");
            let es = options(Lang::Es, &game(console)).remove(0);
            assert!(es.body.contains("viendo tu pantalla"), "{console:?}");
        }
    }
}
