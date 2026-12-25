//! A problem explained in plain words, with the one button that fixes it.
//!
//! Whatever stops a game (a missing emulator, BIOS or keys, a failed start,
//! a friend's room that refuses) is told as its cause in the user's
//! language, never as the emulator's own text: that text, when there is
//! one, waits behind "Details". The same box sums up what a drop of files
//! came to when something was left out.

use std::path::PathBuf;

use iced::widget::{button as plain_button, column, container, row, space};
use iced::{Alignment, Element, Length, Padding, Pixels};
use overlan_ui::icon::Icon;
use overlan_ui::style::button::bare;
use overlan_ui::theme::color;
use overlan_ui::theme::metrics::{ICON, Metrics, SPACE_LG, SPACE_MD, SPACE_SM};
use overlan_ui::widget::button::{Variant, button};
use overlan_ui::widget::modal::boxed;
use overlan_ui::widget::plane::well;
use overlan_ui::widget::say;
use overlan_ui::widget::scroll::scroll;

use crate::i18n::{Key, Lang};
use crate::play::catalog::Console;
use crate::play::launch::Way;
use crate::play::library::Game;
use crate::screen::shell::wrapped;

/// Width of the box.
const WIDTH: f32 = 480.0;
/// Lines listed before "and N more".
const MAX_LINES: usize = 8;

/// What fixes a problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Fix {
    /// Download the console's emulator.
    Install(Console),
    /// Ask for the console's BIOS.
    PickBios(Console),
    /// Put the Switch keys and firmware in place.
    SetUpSwitch,
    /// Run the installer of the libraries Lichii needs.
    InstallRuntime(PathBuf),
    /// Choose games to add to the library.
    AddGames,
    /// Start the game again, the same way.
    Retry(Box<Game>, Way),
    /// Look for a newer Overlan.
    CheckUpdates,
}

impl Fix {
    /// The button's label.
    pub(crate) const fn label(&self) -> Key {
        match self {
            Self::Install(_) | Self::InstallRuntime(_) => Key::FixInstall,
            Self::PickBios(_) => Key::FixImportBios,
            Self::SetUpSwitch => Key::SwitchSetUp,
            Self::AddGames => Key::FixAddGame,
            Self::Retry(..) => Key::FixRetry,
            Self::CheckUpdates => Key::FixCheckUpdates,
        }
    }
}

/// How the box looks: a problem, or a summary of work done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Problem,
    Done,
}

/// A problem (or a summary) to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    pub(crate) look: Look,
    pub(crate) title: String,
    pub(crate) body: String,
    /// A heading and a list of items with why (files left out of a drop).
    pub(crate) list: Option<(String, Vec<(String, String)>)>,
    /// The technical text behind the problem.
    pub(crate) details: Option<String>,
    pub(crate) fix: Option<Fix>,
    /// The details are shown.
    pub(crate) open: bool,
}

impl Problem {
    pub(crate) fn new(title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            look: Look::Problem,
            title: title.into(),
            body: body.into(),
            list: None,
            details: None,
            fix: None,
            open: false,
        }
    }

    #[must_use]
    pub(crate) fn fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }

    #[must_use]
    pub(crate) fn details(mut self, details: impl Into<String>) -> Self {
        let details = details.into();
        self.details = (!details.trim().is_empty()).then_some(details);
        self
    }

    #[must_use]
    pub(crate) const fn look(mut self, look: Look) -> Self {
        self.look = look;
        self
    }

    #[must_use]
    pub(crate) fn list(mut self, heading: impl Into<String>, items: Vec<(String, String)>) -> Self {
        self.list = (!items.is_empty()).then(|| (heading.into(), items));
        self
    }
}

/// What the box's buttons do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Msg {
    Close,
    Fix,
    Details,
}

/// The box.
pub(crate) fn view(problem: &Problem, lang: Lang) -> Element<'_, Msg> {
    let m = &Metrics::REGULAR;
    let (icon, tone) = match problem.look {
        Look::Problem => (Icon::Alert, color::WARN),
        Look::Done => (Icon::Check, color::SUCCESS),
    };
    let title = row![
        icon.view(ICON, tone),
        wrapped(say::lead(m, problem.title.as_str()))
    ]
    .spacing(SPACE_MD)
    .align_y(Alignment::Center);
    let body = (!problem.body.is_empty()).then(|| wrapped(say::plain(m, problem.body.as_str())));
    let content = column![column![title].push(body).spacing(SPACE_SM)]
        .push(
            problem
                .list
                .as_ref()
                .map(|(heading, items)| left_out(m, lang, heading, items)),
        )
        .push(
            problem
                .details
                .as_ref()
                .map(|details| technical(m, lang, details, problem.open)),
        )
        .push(container(actions(problem, lang)).padding(Padding::ZERO.top(SPACE_SM)))
        .spacing(SPACE_MD);
    boxed(content, WIDTH)
}

/// The buttons: closing it, and the one that fixes it.
fn actions<'a>(problem: &Problem, lang: Lang) -> Element<'a, Msg> {
    let close = button(lang.t(Key::ProblemOk)).on_press(Msg::Close);
    let line = row![space::horizontal()]
        .spacing(SPACE_SM)
        .align_y(Alignment::Center);
    match &problem.fix {
        Some(fix) => line.push(close).push(
            button(lang.t(fix.label()))
                .variant(Variant::Primary)
                .on_press(Msg::Fix),
        ),
        None => line.push(close.variant(Variant::Primary)),
    }
    .into()
}

/// The files left out of a drop, each with why.
fn left_out<'a>(
    m: &Metrics,
    lang: Lang,
    heading: &'a str,
    items: &'a [(String, String)],
) -> Element<'a, Msg> {
    let mut list = column![say::small(m, heading)].spacing(SPACE_SM);
    for (name, why) in items.iter().take(MAX_LINES) {
        list = list.push(
            row![
                container(wrapped(say::strong(m, name.as_str()))).width(Length::FillPortion(2)),
                container(wrapped(say::small(m, why.as_str()).line_height(Pixels(20.0))))
                    .width(Length::FillPortion(3)),
            ]
            .spacing(SPACE_MD),
        );
    }
    if let Some(more) = items.len().checked_sub(MAX_LINES).filter(|more| *more > 0) {
        list = list.push(say::small(
            m,
            lang.tf(
                Key::ImportAndMore,
                &[("games", "\u{2026}"), ("n", &more.to_string())],
            ),
        ));
    }
    // A long list scrolls on its own, so the buttons stay in sight.
    let list = container(list).padding([SPACE_MD, 14.0]).width(Length::Fill);
    well(container(scroll(list)).max_height(280)).into()
}

/// The technical text, behind a line that opens it.
fn technical<'a>(m: &Metrics, lang: Lang, details: &'a str, open: bool) -> Element<'a, Msg> {
    let chevron = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    let toggle = plain_button(
        row![
            chevron.view(ICON, color::TEXT_2),
            say::quiet(m, lang.t(Key::ProblemDetails))
        ]
        .spacing(6)
        .align_y(Alignment::Center),
    )
    .padding(0)
    .style(bare)
    .on_press(Msg::Details);
    let log = open.then(|| {
        well(
            container(scroll(
                container(wrapped(
                    say::small(m, details)
                        .line_height(Pixels(20.0))
                        .color(color::TEXT_SOFT),
                ))
                .padding(SPACE_LG),
            ))
            .max_height(170),
        )
    });
    column![toggle].push(log).spacing(SPACE_SM).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_details_and_lists_are_left_out() {
        let problem = Problem::new("t", "b").details("  \n").list("h", Vec::new());
        assert_eq!(problem.details, None);
        assert_eq!(problem.list, None);
        let problem = Problem::new("t", "b").details("boom").fix(Fix::SetUpSwitch);
        assert_eq!(problem.details.as_deref(), Some("boom"));
        assert_eq!(problem.fix.as_ref().map(Fix::label), Some(Key::SwitchSetUp));
    }
}
