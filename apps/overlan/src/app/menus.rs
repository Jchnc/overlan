//! What each context menu offers.
//!
//! Menus are built when drawn, from the current state, so an action that
//! no longer applies (a room that closed, a member who left) is never
//! offered.

use std::net::IpAddr;

use overlan_ipc::{Role, Status};
use overlan_ui::icon::Icon;
use overlan_ui::widget::menu::Entry;

use super::{App, Message};
use crate::action::{MenuTarget, Tab};
use crate::i18n::Key;
use crate::play::catalog::Together;
use crate::play::launch::Way;
use crate::screen::{admin, chat, members, play, settings};

impl App {
    /// The entries of the menu of `target`, or `None` when it is gone.
    pub(super) fn menu_entries(&self, target: MenuTarget) -> Option<Vec<Entry<Message>>> {
        match target {
            MenuTarget::Member(node) => self.member_menu(node),
            MenuTarget::Game(index) => self.game_menu(index),
            MenuTarget::AddGames => Some(vec![
                Entry::item(
                    Icon::Plus,
                    self.lang.t(Key::AddGameFiles),
                    Message::Play(play::Msg::PickGames),
                ),
                Entry::item(
                    Icon::Folder,
                    self.lang.t(Key::AddGameFolder),
                    Message::Play(play::Msg::PickGameFolder),
                ),
            ]),
            MenuTarget::Invite(id) => Some(vec![Entry::danger(
                Icon::Trash,
                self.lang.t(Key::RevokeTip),
                Message::Admin(admin::Msg::Revoke(id)),
            )]),
            MenuTarget::Network => self.network_menu(),
        }
    }

    fn member_menu(&self, node: u32) -> Option<Vec<Entry<Message>>> {
        let lang = self.lang;
        let snapshot = self.snapshot.as_ref()?;
        let member = snapshot.members.iter().find(|m| m.node_id == node)?;
        let mut entries = Vec::new();
        if play::has_room(member)
            && let Some(hosting) = &member.hosting
        {
            entries.push(Entry::item(
                Icon::Gamepad,
                lang.tf(Key::PlayJoinGame, &[("game", &hosting.game)]),
                Message::Play(play::Msg::Join(IpAddr::V4(member.address))),
            ));
        }
        entries.push(Entry::item(
            Icon::Copy,
            lang.t(Key::CopyAddress),
            Message::CopyText(members::copy_text(member)),
        ));
        entries.push(Entry::item(
            Icon::Info,
            lang.t(Key::MenuDetails),
            Message::ShowMember(node),
        ));
        entries.push(Entry::item(
            Icon::Chat,
            lang.t(Key::MenuMention),
            Message::Chat(chat::Msg::Mention(member.name.clone())),
        ));
        if self.is_owner() && member.role != Role::Owner {
            entries.push(Entry::Separator);
            entries.push(Entry::danger(
                Icon::UserMinus,
                lang.t(Key::MenuRemove),
                Message::Admin(admin::Msg::Remove {
                    node_id: node,
                    name: member.name.clone(),
                }),
            ));
        }
        Some(entries)
    }

    fn game_menu(&self, index: usize) -> Option<Vec<Entry<Message>>> {
        let lang = self.lang;
        let game = self.play.games.get(index)?;
        let console = game.runs_on();
        let start = |way| Message::Play(play::Msg::Start(index, way));
        let mut entries = Vec::new();
        if !self.play.installed.contains(&console) {
            entries.push(Entry::item(
                Icon::Download,
                lang.tf(Key::MenuInstallConsole, &[("console", console.name())]),
                Message::Play(play::Msg::Install(console)),
            ));
        } else if self.play.needs_bios(console) {
            entries.push(Entry::item(
                Icon::Key,
                lang.t(Key::BiosPick),
                Message::Play(play::Msg::PickBios(console)),
            ));
        } else if self.play.files_missing(game).is_some() {
            entries.push(Entry::item(
                Icon::Key,
                lang.t(Key::SwitchSetUp),
                Message::Play(play::Msg::SetUpSwitch),
            ));
        } else if console.together() == Together::Lan {
            // The game finds the others itself: one way to start.
            entries.push(Entry::item(
                Icon::Play,
                lang.t(Key::WaySoloButton),
                start(Way::Host),
            ));
            // One room for both: friends with the game join it with their
            // own Ryubing, the others watch the screen.
            if console.can_share() {
                entries.push(Entry::item(
                    Icon::Users,
                    lang.t(Key::PlayCreate),
                    start(Way::Share),
                ));
            }
        } else {
            match console.together() {
                Together::Rollback => {
                    entries.push(Entry::item(
                        Icon::Users,
                        lang.t(Key::PlayCreate),
                        start(Way::Host),
                    ));
                    if console.can_share() {
                        entries.push(Entry::item(
                            Icon::Monitor,
                            lang.t(Key::PlayChoiceShare),
                            start(Way::Share),
                        ));
                    }
                }
                Together::Share => {
                    entries.push(Entry::item(
                        Icon::Monitor,
                        lang.t(Key::PlayCreate),
                        start(Way::Share),
                    ));
                }
                Together::Adhoc => entries.push(Entry::item(
                    Icon::Users,
                    lang.t(Key::PlayCreate),
                    start(Way::Host),
                )),
                Together::Alone | Together::Lan => {}
            }
            entries.push(Entry::item(Icon::User, lang.t(Key::PlaySolo), start(Way::Alone)));
        }
        entries.push(Entry::Separator);
        if console.max_players() > 1 {
            entries.push(Entry::item(
                Icon::Users,
                lang.t(Key::MenuPlayers),
                Message::Play(play::Msg::Open(index)),
            ));
        }
        entries.push(Entry::item(
            Icon::Info,
            lang.t(Key::MenuDetails),
            Message::Play(play::Msg::Open(index)),
        ));
        entries.push(Entry::item(
            Icon::Folder,
            lang.t(Key::MenuReveal),
            Message::Play(play::Msg::Reveal(index)),
        ));
        Some(entries)
    }

    fn network_menu(&self) -> Option<Vec<Entry<Message>>> {
        let lang = self.lang;
        let snapshot = self.snapshot.as_ref()?;
        let power = match snapshot.status {
            Status::Connected => Key::PowerDisconnect,
            Status::Connecting => Key::PowerCancel,
            _ => Key::PowerConnect,
        };
        let mut entries = vec![Entry::item(Icon::Power, lang.t(power), Message::TogglePower)];
        if let Some(me) = &snapshot.me {
            entries.push(Entry::item(
                Icon::Copy,
                lang.t(Key::MenuCopyMyAddress),
                Message::CopyText(me.address.to_string()),
            ));
        }
        entries.push(Entry::Separator);
        entries.push(Entry::item(
            Icon::Wrench,
            lang.t(Key::RepairButton),
            Message::Settings(settings::Msg::Repair),
        ));
        entries.push(Entry::item(
            Icon::Gear,
            lang.t(Key::MenuNetworkSettings),
            Message::Settings(settings::Msg::Open(settings::Page::Network)),
        ));
        entries.push(Entry::item(
            Icon::Users,
            lang.t(Key::NavMembers),
            Message::Navigate(Tab::Members),
        ));
        entries.push(Entry::Separator);
        entries.push(Entry::switch(
            Icon::Sliders,
            lang.t(Key::MenuEffects),
            self.prefs.effects,
            Message::Effects(!self.prefs.effects),
        ));
        Some(entries)
    }
}
