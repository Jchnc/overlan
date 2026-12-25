//! What a screen asks the application to do.
//!
//! Screens never talk to the service or the clipboard themselves. Their
//! `update` returns an [`Action`] and the application carries it out, which
//! keeps every screen a plain state machine.

use iced::Rectangle;
use overlan_ipc::RequestKind;

use crate::i18n::Lang;

/// The purpose of a request in flight. The application uses it to decide
/// what to do with the response, and screens use it to show progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Purpose {
    Join,
    Connect,
    Disconnect,
    Leave,
    SetName,
    RenameNetwork,
    SetHosting,
    Chat,
    Repair,
    CheckUpdate,
    SetUpdateChannel,
    ApplyUpdate,
    CreateInvite(String),
    ListInvites,
    RevokeInvite,
    RemoveMember(String),
    Stats,
    PublishMove,
    SetConnection,
    /// A queued diagnostic report is on its way to the server.
    SubmitReport,
    /// A page of the reports the server holds, from the given one.
    ListReports(u32),
    GetReport(String),
}

impl Purpose {
    pub(crate) fn is_update(&self) -> bool {
        matches!(
            self,
            Self::SetUpdateChannel | Self::ApplyUpdate | Self::CheckUpdate
        )
    }

    /// How long the service may take to answer before the request counts as
    /// lost, so no button keeps spinning forever. Joining and the slow
    /// maintenance tasks get longer.
    pub(crate) const fn timeout(&self) -> std::time::Duration {
        let seconds = match self {
            Self::Join => 120,
            // A switch can wait for an in-flight 15-minute download.
            Self::SetUpdateChannel => 17 * 60,
            Self::Repair | Self::CheckUpdate | Self::ApplyUpdate | Self::PublishMove => 90,
            // A report may be sent over a slow link in chunks.
            Self::SubmitReport => 180,
            _ => 30,
        };
        std::time::Duration::from_secs(seconds)
    }
}

/// A confirmation the user must give before something destructive happens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Dialog {
    LeaveNetwork,
    RemoveMember { node_id: u32, name: String },
    MoveServer { endpoints: Vec<std::net::SocketAddr> },
}

/// The main sections of a joined network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub(crate) enum Tab {
    #[default]
    Members,
    Library,
    Chat,
    Manage,
    Settings,
}

/// What a context menu is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuTarget {
    /// A member of the network, by node id.
    Member(u32),
    /// A game of the library, by its index.
    Game(usize),
    /// What can be added to the library.
    AddGames,
    /// A pending invite, by id.
    Invite(u32),
    /// The network this device is in (from the sidebar).
    Network,
}

/// A request from a screen to the application.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Action {
    /// Send a command to the service.
    Send(RequestKind, Purpose),
    /// Put text on the clipboard and confirm with a toast.
    Copy(String),
    /// Ask the user to confirm something first.
    Ask(Dialog),
    /// Change the interface language.
    SetLanguage(Lang),
    /// Overlan Play work, in order.
    Play(Vec<crate::screen::play::Request>),
    /// Open the context menu of `MenuTarget` next to a window rectangle (a
    /// button, or the pointer as an empty rectangle).
    OpenMenu(Rectangle, MenuTarget),
    /// Go to another section.
    Navigate(Tab),
    /// Open the page of a game, by its place in the library.
    ShowGame(usize),
    /// Fetch cover art for the library, or stop.
    SetCovers(bool),
    /// Start a chat message to someone.
    Mention(String),
    /// Allow diagnostics (or not).
    SetDiagnostics(bool),
    /// Debug mode of Overlan Play, on or off.
    SetDebug(bool),
    /// Write the debug file (with the report of this device) to the desktop.
    SaveDebug(String),
    /// Queue a member's report of a problem (their description).
    ReportProblem(String),
    /// Keep a report the owner read in a folder they pick.
    SaveReport { id: String, json: String, dump: Vec<u8> },
}
