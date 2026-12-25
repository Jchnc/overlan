//! Tools for when something does not work.

use iced::widget::{column, container, row};
use iced::{Alignment, Element, Length, Pixels};
use overlan_ui::icon::Icon;
use overlan_ui::theme::color;
use overlan_ui::theme::metrics::{SPACE_LG, SPACE_SM};
use overlan_ui::widget::input::field_for;
use overlan_ui::widget::plane::well;
use overlan_ui::widget::rich::rich_card;
use overlan_ui::widget::say;
use overlan_ui::widget::toggle::toggle;

use super::connection::{repair, repair_detail};
use super::parts::{Detail, Line, Page, group};
use super::profile::primary_when;
use super::{APP_VERSION, Item, Msg};
use crate::i18n::Key;

pub(super) fn groups<'a>(page: &Page<'a, '_>) -> Vec<Element<'a, Msg>> {
    let (lang, m) = (page.lang(), page.m());
    let copy = page
        .button(Key::DiagnosticsCopy)
        .icon(Icon::Copy)
        .on_press(Msg::CopyReport);
    let debug = row![
        page.button(Key::DebugSave)
            .icon(Icon::Download)
            .on_press(Msg::SaveDebug),
        toggle(page.prefs.debug, Msg::Debug),
    ]
    .spacing(SPACE_SM)
    .align_y(Alignment::Center);
    vec![
        group(
            page,
            None,
            None,
            vec![
                Line::new(Item::Report, lang.t(Key::DiagnosticsSection))
                    .note(m, lang.t(Key::DiagnosticsText))
                    .control(copy),
                Line::new(Item::Repair, lang.t(Key::RepairTitle))
                    .note(m, lang.t(Key::RepairText))
                    .control(repair(page)),
                Line::new(Item::Debug, lang.t(Key::DebugToggle))
                    .note(m, lang.t(Key::DebugText))
                    .control(debug)
                    .keep(),
            ],
        ),
        group(
            page,
            Some(Key::DiagSection),
            None,
            vec![
                Line::new(Item::Diagnostics, lang.t(Key::DiagToggle))
                    .note(m, lang.t(Key::DiagToggleHelp))
                    .control(toggle(page.prefs.diagnostics, Msg::Diagnostics))
                    .keep(),
                Line::new(Item::Problem, lang.t(Key::ReportProblem)).detail(problem(page)),
            ],
        ),
    ]
}

/// The field to say what went wrong, under its explanation.
fn problem<'a>(page: &Page<'a, '_>) -> Element<'a, Msg> {
    let (lang, m) = (page.lang(), page.m());
    let can_send = !page.state.problem.trim().is_empty();
    let form = row![
        field_for(m, lang.t(Key::ReportProblemPlaceholder), &page.state.problem)
            .on_input(Msg::ProblemText)
            .on_submit_maybe(can_send.then_some(Msg::SendProblem)),
        page.button(Key::ReportProblemSend)
            .variant(primary_when(can_send))
            .on_press_maybe(can_send.then_some(Msg::SendProblem)),
    ]
    .spacing(SPACE_SM)
    .align_y(Alignment::Center);
    column![
        say::small(m, lang.t(Key::ReportProblemHelp))
            .wrapping(iced::widget::text::Wrapping::WordOrGlyph)
            .width(Length::Fill),
        form,
    ]
    .spacing(10)
    .into()
}

pub(super) fn detail<'a>(page: &Page<'a, '_>, item: Item) -> Detail<'a> {
    let (lang, m) = (page.lang(), page.m());
    match item {
        Item::Repair => repair_detail(page),
        Item::Diagnostics => Detail::new(
            Icon::Shield,
            lang.t(Key::DiagSection),
            lang.t(if page.prefs.diagnostics {
                Key::SwitchedOn
            } else {
                Key::SwitchedOff
            }),
            vec![rich_card(m, lang.t(Key::DiagToggleHelp))],
        ),
        Item::Debug => Detail::new(
            Icon::Stethoscope,
            lang.t(Key::DebugToggle),
            lang.t(if page.prefs.debug {
                Key::SwitchedOn
            } else {
                Key::SwitchedOff
            }),
            vec![rich_card(m, lang.t(Key::DebugHelp))],
        ),
        Item::Problem => Detail::new(
            Icon::Chat,
            lang.t(Key::ReportProblem),
            lang.t(Key::ReportProblemPlaceholder),
            vec![rich_card(m, lang.t(Key::ReportProblemHelp))],
        ),
        _ => {
            let report = crate::report::build(page.snapshot, APP_VERSION);
            let text = say::small(m, report.trim_end().to_owned())
                .line_height(Pixels(20.0))
                .color(color::TEXT_SOFT)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph);
            Detail::new(
                Icon::Stethoscope,
                lang.t(Key::DiagnosticsSection),
                lang.t(Key::ReportName),
                vec![well(container(text).padding(SPACE_LG).width(Length::Fill)).into()],
            )
        }
    }
}
