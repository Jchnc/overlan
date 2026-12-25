//! Application state, update loop and view dispatch.

mod importing;
mod menus;
mod playing;
mod reporting;
#[cfg(test)]
mod snapshots;
mod switching;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use iced::keyboard::{self, key::Named};
use iced::widget::container;
use iced::{Element, Event, Length, Rectangle, Size, Subscription, Task, Theme, clipboard, event, window};
use overlan_ipc::{
    AdminCommand, ChatMessage, Endpoint, Event as ServiceEvent, Failure, FailureCode, InviteInfo,
    RequestKind, Response, Role, ServerStats, ServiceMessage, Snapshot, Status, UpdateInfo,
};
use overlan_ui::anim::{self, Clock};
use overlan_ui::fx;
use overlan_ui::theme;
use overlan_ui::theme::color;
use overlan_ui::widget::menu::menu_layer;
use overlan_ui::widget::modal::{confirm, modal};
use overlan_ui::widget::toast::{self, toast_layer};

use crate::action::{Action, Dialog, MenuTarget, Purpose, Tab};
use crate::i18n::{Key, Lang};
use crate::ipc::{self, Handle, LinkIssue, Tracker};
use crate::motion::{self, Motion};
use crate::play::bios::BiosError;
use crate::play::catalog::Console;
use crate::play::components::InstallError;
use crate::play::covers::Cover;
use crate::play::join::Choice;
use crate::play::launch::Way;
use crate::play::library::Game;
use crate::play::settings::PlaySettings;
use crate::play::switch::{self as switch, Setup, SetupError};
use crate::prefs::{self, Prefs};
use crate::screen::{self, Ctx, admin, chat, members, onboarding, palette, play, settings};

use self::importing::ImportUpdate;
use self::playing::{JoinError, PlayFound, RoomWatch, Running};
pub(crate) use self::reporting::MAX_PROBLEM_CHARS;
use self::switching::{SwitchFile, SwitchReady, SwitchStartError};

/// How long a short toast stays visible.
const TOAST_DURATION: Duration = Duration::from_millis(2800);
/// The longest a toast stays, however long its text.
const TOAST_MAX: Duration = Duration::from_secs(10);

/// How long a toast stays: longer texts take longer to read (about 15
/// characters a second past the first 40).
fn toast_duration(text: &str) -> Duration {
    let extra = text.chars().count().saturating_sub(40);
    let extra = u64::try_from(extra).unwrap_or(u64::MAX).saturating_mul(66);
    (TOAST_DURATION + Duration::from_millis(extra)).min(TOAST_MAX)
}
/// The size the window opens at.
const WINDOW_SIZE: Size = Size::new(1280.0, 820.0);

/// Opens the window and runs the application until it closes.
pub(crate) fn run() -> iced::Result {
    let mut application = iced::application(App::new, App::update, App::view)
        .title(App::title)
        .theme(App::theme)
        .subscription(App::subscription)
        .default_font(theme::font::BODY)
        .antialiasing(true)
        .window(window::Settings {
            size: WINDOW_SIZE,
            min_size: Some(Size::new(900.0, 620.0)),
            icon: overlan_ui::brand::window_icon(),
            // Matches `StartupWMClass` of the Linux menu entry.
            #[cfg(target_os = "linux")]
            platform_specific: window::settings::PlatformSpecific {
                application_id: "overlan".to_owned(),
                ..window::settings::PlatformSpecific::default()
            },
            ..window::Settings::default()
        });
    for file in theme::font::FILES {
        application = application.font(file);
    }
    application.run()
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    Frame(Instant),
    Ipc(ipc::Event),
    Onboarding(onboarding::Msg),
    Members(members::Msg),
    Chat(chat::Msg),
    Admin(admin::Msg),
    Settings(settings::Msg),
    Play(play::Msg),
    Palette(palette::Msg),
    /// The folder dialog closed.
    FolderPicked(Option<PathBuf>),
    /// What of Overlan Play is in place was read (at start-up).
    PlayFound(Option<Box<PlayFound>>),
    PlayInstalled(Console, Result<(), InstallError>),
    /// A background update of an outdated emulator finished.
    PlayUpdated(Console, Result<(), InstallError>),
    /// The BIOS dialog closed (`None`) or the picked file was added.
    BiosAdded(Console, Option<Result<String, BiosError>>),
    JoinResolved(IpAddr, Result<Box<Choice>, JoinError>),
    /// A button of the box that asks how to join a friend's game.
    Choose(play::choose::Msg),
    /// A game kept in an archive was unpacked (or could not be).
    GameUnpacked(Box<Game>, Way, Result<PathBuf, String>),
    /// Setting the Switch up went this far (with what is in place now).
    SwitchSetUp(Box<switch::Status>, Result<Setup, SetupError>),
    /// The dialog for a Switch file closed.
    SwitchFilePicked(SwitchFile, Option<PathBuf>),
    /// A Switch or Switch 2 game was checked and its emulator prepared (or
    /// not).
    SwitchPrepared(Box<Game>, Way, Result<SwitchReady, SwitchStartError>),
    /// The games folder was scanned (by which scan).
    LibraryScanned(u64, Vec<Game>),
    /// A game's cover was fetched (or it has none).
    CoverFetched(PathBuf, Option<Cover>),
    /// Files are dragged over the window (`true`) or left it.
    FilesHovered(bool),
    /// A file was dropped on the window.
    FileDropped(PathBuf),
    /// The files dropped together have all arrived.
    DropSettled,
    /// The dialog to add games closed.
    GamesPicked(Option<Vec<PathBuf>>),
    /// News from copying games into the library.
    Import(ImportUpdate),
    /// A button of the problem box.
    Problem(play::problem::Msg),
    /// Checks whether the running game has closed.
    PlayTick,
    /// The room of the game with this process id answered who is in it (or
    /// could not be reached).
    RoomMembers(u32, Option<Vec<overlan_lobby::Member>>),
    /// The room announced while no game of this app runs answered (or not).
    RoomChecked(bool),
    /// Time to look for a diagnostic report to hand to the service.
    ReportTick,
    Navigate(Tab),
    /// Open a member's details in Members.
    ShowMember(u32),
    /// Go to the room this device hosts.
    ShowRoom,
    /// Copy a text to the clipboard.
    CopyText(String),
    OpenMenu(Rectangle, MenuTarget),
    CloseMenu,
    OpenPalette,
    /// Connect or disconnect this device.
    TogglePower,
    /// Close the running game.
    StopGame,
    /// A key the focused widget did not use.
    Key(keyboard::Key, keyboard::Modifiers),
    /// The mouse's back button: leave the open page.
    GoBack,
    Resized(Size),
    /// The window got the focus or lost it.
    Focused(bool),
    /// Whether the system shows animations.
    Motion(bool),
    /// Turn the effects on or off.
    Effects(bool),
    /// Forget a removed membership.
    LeaveRemoved,
    ConfirmDialog,
    CloseDialog,
    DismissProblem,
    InstallUpdate,
    DismissUpdate,
    ToastExpired(u64),
    /// A request got no answer in time.
    RequestTimedOut(u64),
    /// A queued report was read from disk, ready to hand to the service.
    ReportRead(overlan_diag::Entry, Result<overlan_ipc::ReportUpload, String>),
    /// A report put together off the UI thread, for the queue; `true` when
    /// the member asked for it (they are told it is queued).
    QueueReport(Box<overlan_diag::Report>, bool),
    /// The folder for a saved report was picked (or the dialog closed).
    ReportFolder(Option<PathBuf>, String, String, Vec<u8>),
    /// The debug file was written (`None`: it could not be).
    DebugSaved(Option<PathBuf>),
    /// The one-time notice about diagnostics was read; `true` turns them off.
    DiagnosticsNotice(bool),
}

/// State of the connection to the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Link {
    /// No attempt has finished yet.
    Starting,
    Up,
    Down(LinkIssue),
}

/// Which screen to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    Loading,
    Unavailable(LinkIssue),
    Onboarding,
    Removed,
    Main,
}

/// Picks the screen from the link state and the last known status.
pub(crate) fn route(link: Link, status: Option<Status>) -> Route {
    match (link, status) {
        (Link::Down(issue), _) => Route::Unavailable(issue),
        (Link::Starting | Link::Up, None) | (Link::Starting, Some(_)) => Route::Loading,
        (Link::Up, Some(Status::NotJoined | Status::Joining)) => Route::Onboarding,
        (Link::Up, Some(Status::Removed)) => Route::Removed,
        (Link::Up, Some(_)) => Route::Main,
    }
}

#[derive(Debug)]
struct Toast {
    id: u64,
    kind: toast::Kind,
    text: String,
}

/// A context menu that is open.
#[derive(Debug, Clone, Copy, PartialEq)]
struct OpenMenu {
    at: Rectangle,
    target: MenuTarget,
}

pub(crate) struct App {
    lang: Lang,
    prefs: Prefs,
    prefs_path: Option<PathBuf>,
    endpoint: Endpoint,
    clock: Clock,
    link: Link,
    handle: Option<Handle>,
    snapshot: Option<Snapshot>,
    pending: Tracker<Purpose>,
    tab: Tab,
    window: Size,
    /// Whether something may move by itself.
    motion: Motion,
    onboarding: onboarding::State,
    members: members::State,
    chat: chat::State,
    admin: admin::State,
    settings: settings::State,
    play: play::State,
    palette: Option<palette::State>,
    menu: Option<OpenMenu>,
    /// Overlan Play's per-user data folder.
    play_data: Option<PathBuf>,
    /// Overlan Play's own settings (sound, shared picture).
    play_settings: PlaySettings,
    running: Option<Running>,
    /// The room announced while no game of this app runs.
    room: RoomWatch,
    /// The latest scan of the games folder: an earlier one is ignored.
    scan: u64,
    /// A friend's room that does not answer is asked again until then.
    join_until: Option<Instant>,
    /// A game to start once its console is installed.
    pending_start: Option<(Game, Way)>,
    /// How the last game was started (to start it again after a failure).
    last_start: Option<(Game, Way)>,
    /// A problem shown with the button that fixes it.
    problem: Option<play::problem::Problem>,
    /// How to join a friend's game, asked while the user decides.
    choosing: Option<Choice>,
    /// Files are being dragged over the window.
    hovering: bool,
    /// Files of a drop still arriving.
    dropped: Vec<PathBuf>,
    /// Set to stop the copy of games in progress.
    import_cancel: Option<Arc<AtomicBool>>,
    /// Files dropped while a copy was in progress.
    import_queue: Vec<PathBuf>,
    /// The games folder made for the copy in progress.
    created_folder: Option<PathBuf>,
    /// A game is being unpacked from its archive.
    unpacking: bool,
    /// A Switch game is being made ready to start.
    preparing: bool,
    dialog: Option<Dialog>,
    toast: Option<Toast>,
    toast_seq: u64,
    unread_chat: u32,
    dismissed_problem: Option<FailureCode>,
    /// The version whose notice the user sent away with "Later".
    dismissed_update: Option<String>,
    /// Diagnostic reports waiting for the service (see `reporting.rs`).
    reports: reporting::Queue,
}

impl App {
    pub(crate) fn new() -> (Self, Task<Message>) {
        let prefs_path = prefs::default_path();
        let prefs = prefs_path.as_deref().map(Prefs::load_from).unwrap_or_default();
        let play_data = crate::play::data_dir();
        let play_settings = play_data.as_deref().map(PlaySettings::load).unwrap_or_default();
        let mut app = Self::with(prefs, prefs_path, play_data, play_settings);
        let task = app.start_play();
        (app, task)
    }

    /// The state before anything is known, with the given preferences and
    /// Overlan Play folder (no file is read).
    fn with(
        prefs: Prefs,
        prefs_path: Option<PathBuf>,
        play_data: Option<PathBuf>,
        play_settings: PlaySettings,
    ) -> Self {
        let reports = reporting::Queue::new(play_data.as_deref());
        let mut play = play::State::default();
        play.disabled_dlc.clone_from(&play_settings.disabled_dlc);
        Self {
            lang: prefs.language.unwrap_or_else(Lang::detect),
            prefs,
            prefs_path,
            endpoint: ipc::endpoint(),
            clock: Clock::new(),
            link: Link::Starting,
            handle: None,
            snapshot: None,
            pending: Tracker::new(),
            tab: Tab::default(),
            window: WINDOW_SIZE,
            motion: Motion::default(),
            onboarding: onboarding::State::new(),
            members: members::State::default(),
            chat: chat::State::default(),
            admin: admin::State::default(),
            settings: settings::State::default(),
            play,
            palette: None,
            menu: None,
            play_data,
            play_settings,
            running: None,
            room: RoomWatch::default(),
            scan: 0,
            join_until: None,
            pending_start: None,
            last_start: None,
            problem: None,
            choosing: None,
            hovering: false,
            dropped: Vec::new(),
            import_cancel: None,
            import_queue: Vec::new(),
            created_folder: None,
            unpacking: false,
            preparing: false,
            dialog: None,
            toast: None,
            toast_seq: 0,
            unread_chat: 0,
            dismissed_problem: None,
            dismissed_update: None,
            reports,
        }
    }

    fn title(&self) -> String {
        match self.snapshot.as_ref().and_then(|s| s.network_name.as_deref()) {
            Some(network) if self.route() == Route::Main => format!("{network} \u{2014} Overlan"),
            _ => "Overlan".to_owned(),
        }
    }

    fn theme(_state: &Self) -> Theme {
        theme::overlan()
    }

    fn subscription(&self) -> Subscription<Message> {
        let service = ipc::subscription(&self.endpoint).map(Message::Ipc);
        let mut subscriptions = vec![
            service,
            event::listen_with(key_event),
            event::listen_with(window_event),
            window::resize_events().map(|(_id, size)| Message::Resized(size)),
        ];
        if self.animating() {
            subscriptions.push(anim::frames().map(Message::Frame));
        }
        // Reports wait for the end of a game, so their clock runs when none
        // does as well: a slow one, which costs nothing.
        subscriptions.push(iced::time::every(reporting::LOOK_EVERY).map(|_| Message::ReportTick));
        if self.running.is_some() || self.lone_room() {
            subscriptions.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::PlayTick));
        }
        Subscription::batch(subscriptions)
    }

    /// Whether something visible is animated. Frames are only requested
    /// then, so an idle window does not redraw continuously.
    fn animating(&self) -> bool {
        let busy_status = matches!(self.status(), Some(Status::Connecting | Status::Joining));
        let screen_animates = matches!(self.route(), Route::Loading | Route::Unavailable(_));
        let downloading = self.current_tab() == Tab::Settings
            && self.settings.page() == settings::Page::Updates
            && self
                .snapshot
                .as_ref()
                .and_then(|s| s.update.as_ref())
                .is_some_and(|update| !update.ready);
        screen_animates
            || busy_status
            || downloading
            || self.pending.any(|_| true)
            || self.play.busy()
            || self.unpacking
    }

    fn status(&self) -> Option<Status> {
        self.snapshot.as_ref().map(|snapshot| snapshot.status)
    }

    fn route(&self) -> Route {
        route(self.link, self.status())
    }

    fn is_owner(&self) -> bool {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.me.as_ref())
            .is_some_and(|me| me.role == Role::Owner)
    }

    /// The visible tab: the owner-only tab falls back to the members tab.
    fn current_tab(&self) -> Tab {
        if self.tab == Tab::Manage && !self.is_owner() {
            Tab::Members
        } else {
            self.tab
        }
    }

    // ----- update -------------------------------------------------------

    pub(crate) fn update(&mut self, message: Message) -> Task<Message> {
        let (page, subject, hosting) = (self.page_key(), self.subject_key(), self.hosts_room());
        let task = self.handle(message);
        if self.hosts_room() != hosting {
            self.members.room_changed();
        }
        // Only while connected: the list of a network not yet synced is empty.
        if let Some(snapshot) = self.snapshot.as_ref().filter(|s| s.status == Status::Connected) {
            self.members.prune(&snapshot.members);
        }
        fx::set(self.prefs.effects && self.motion.wanted, self.motion.focused);
        // Whatever made the chat show (a resize, the way back from a page, the
        // window coming back to the front) has read what it holds.
        if self.chat_seen() {
            self.unread_chat = 0;
        }
        let top =
            |area| iced::widget::operation::snap_to(area, iced::widget::scrollable::RelativeOffset::START);
        let mut tasks = vec![task];
        if self.page_key() != page {
            tasks.push(top(screen::shell::PAGE));
        }
        if self.subject_key() != subject {
            tasks.push(top(screen::shell::INSPECTOR));
        }
        Task::batch(tasks)
    }

    /// What the inspector is about; choosing something in a list leaves the
    /// list where it is.
    fn subject_key(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.page_key().hash(&mut hasher);
        self.play.open_game().hash(&mut hasher);
        self.members.selected().hash(&mut hasher);
        self.hosts_room().hash(&mut hasher);
        self.settings.item().hash(&mut hasher);
        self.admin.subject().hash(&mut hasher);
        hasher.finish()
    }

    /// Which page is shown: the tab, and the page of the settings and the
    /// view of the owner tools.
    fn page_key(&self) -> (Tab, settings::Page, admin::View) {
        (self.current_tab(), self.settings.page(), self.admin.view())
    }

    #[allow(clippy::too_many_lines)]
    fn handle(&mut self, message: Message) -> Task<Message> {
        // Escape closes an open context menu and nothing else.
        if matches!(message, Message::Key(keyboard::Key::Named(Named::Escape), _))
            && self.menu.take().is_some()
        {
            return Task::none();
        }
        // Anything the user does, or a resize, closes an open context menu.
        if !matches!(
            message,
            Message::Frame(_)
                | Message::Ipc(_)
                | Message::PlayTick
                | Message::RoomMembers(..)
                | Message::ReportTick
                | Message::QueueReport(..)
                | Message::ToastExpired(_)
                | Message::RequestTimedOut(_)
                | Message::CoverFetched(..)
                | Message::RoomChecked(_)
                | Message::LibraryScanned(..)
                | Message::FilesHovered(_)
                | Message::Import(ImportUpdate::Progress(_))
                | Message::OpenMenu(..)
                | Message::Focused(_)
                | Message::Motion(_)
                // The menu stays to show the switch in its new place.
                | Message::Effects(_)
        ) {
            self.menu = None;
        }
        match message {
            Message::Frame(now) => {
                self.clock.tick(now);
                Task::none()
            }
            Message::Ipc(event) => self.on_ipc(event),
            Message::Onboarding(msg) => {
                let action = self.onboarding.update(msg);
                self.perform_all(action)
            }
            Message::Members(msg) => {
                let action = self.members.update(msg);
                self.perform_all(action)
            }
            Message::Chat(chat::Msg::Mention(name)) => self.mention(name),
            Message::Chat(msg) => {
                let writes = matches!(msg, chat::Msg::At);
                let action = self.chat.update(msg);
                let task = self.perform_all(action);
                if writes {
                    Task::batch([task, iced::widget::operation::focus(chat::INPUT)])
                } else {
                    task
                }
            }
            Message::Admin(msg) => {
                let action = self.admin.update(msg, self.lang);
                self.perform_all(action)
            }
            Message::Settings(msg) => self.settings_message(msg),
            Message::Play(msg) => {
                let action = self.play.update(msg);
                self.perform_all(action)
            }
            Message::Palette(palette::Msg::Close) => {
                self.palette = None;
                Task::none()
            }
            Message::Palette(msg) => self.palette_message(msg),
            Message::FolderPicked(folder) => self.folder_picked(folder),
            Message::PlayFound(found) => self.play_found(found.map(|found| *found)),
            Message::PlayInstalled(console, result) => self.installed(console, result),
            Message::PlayUpdated(console, result) => {
                match result {
                    Ok(()) => tracing::info!(console = console.name(), "emulator updated"),
                    // The earlier build keeps serving; the next start tries again.
                    Err(error) => tracing::warn!(console = console.name(), ?error, "emulator update failed"),
                }
                Task::none()
            }
            Message::BiosAdded(console, result) => self.bios_added(console, result),
            Message::JoinResolved(address, result) => self.join_resolved(address, result),
            Message::GameUnpacked(game, way, result) => self.game_unpacked(*game, way, result),
            Message::SwitchSetUp(status, result) => self.switch_set_up(*status, result),
            Message::SwitchFilePicked(file, path) => self.switch_file_picked(file, path),
            Message::SwitchPrepared(game, way, result) => self.switch_prepared(*game, way, result),
            Message::LibraryScanned(scan, games) => self.library_scanned(scan, games),
            Message::CoverFetched(path, cover) => {
                self.play
                    .update(play::Msg::Event(play::Event::Cover(path, cover)));
                Task::none()
            }
            Message::Focused(focused) => {
                self.motion.focused = focused;
                if focused {
                    // It may have been changed while the window was not in use.
                    Task::perform(playing::blocking(motion::wanted), |wanted| {
                        Message::Motion(wanted.unwrap_or(false))
                    })
                } else {
                    Task::none()
                }
            }
            Message::Motion(wanted) => {
                self.motion.wanted = wanted;
                Task::none()
            }
            Message::Effects(on) => {
                self.prefs.effects = on;
                self.save_prefs();
                Task::none()
            }
            Message::PlayTick => self.play_tick(),
            Message::RoomMembers(game, members) => self.room_members(game, members),
            Message::RoomChecked(open) => self.room_checked(open),
            Message::ReportTick => self.report_tick(),
            Message::ReportRead(entry, read) => self.report_read(&entry, read),
            Message::QueueReport(report, asked) => self.queue_report(&report, asked),
            Message::ReportFolder(folder, id, json, dump) => self.write_report(folder, &id, &json, &dump),
            Message::DebugSaved(path) => self.debug_saved(path.as_deref()),
            Message::DiagnosticsNotice(off) => {
                self.prefs.diagnostics_noticed = true;
                if off {
                    self.prefs.diagnostics = false;
                    self.diagnostics_off();
                }
                self.save_prefs();
                Task::none()
            }
            Message::FilesHovered(on) => self.files_hovered(on),
            Message::FileDropped(path) => {
                if self.route() == Route::Main {
                    self.file_dropped(path)
                } else {
                    Task::none()
                }
            }
            Message::DropSettled => self.drop_settled(),
            Message::GamesPicked(files) => self.import(files.unwrap_or_default()),
            Message::Import(update) => self.import_update(update),
            Message::Problem(msg) => self.problem_message(msg),
            Message::Choose(msg) => self.choose_message(msg),
            // Pressing the current tab again goes back to its list.
            Message::Navigate(tab) if tab == self.current_tab() => self.go_back(),
            Message::Navigate(tab) => self.navigate(tab),
            Message::ShowMember(node) => {
                self.members.open(node);
                self.navigate(Tab::Members)
            }
            Message::ShowRoom => {
                self.members.show_room();
                self.navigate(Tab::Members)
            }
            Message::CopyText(text) => self.perform(Action::Copy(text)),
            Message::OpenMenu(at, target) => {
                self.menu = Some(OpenMenu { at, target });
                Task::none()
            }
            // The banner binds InstallUpdate to the rendered offer before
            // dispatch. An unbound event must never authorize a new offer.
            Message::CloseMenu | Message::InstallUpdate => Task::none(),
            Message::OpenPalette => self.open_palette(),
            Message::TogglePower => match self.status() {
                Some(Status::Connected | Status::Connecting) => {
                    self.send(RequestKind::Disconnect, Purpose::Disconnect)
                }
                Some(Status::Disconnected) => self.send(RequestKind::Connect, Purpose::Connect),
                _ => Task::none(),
            },
            Message::StopGame => self.play_request(play::Request::Stop),
            Message::Key(key, modifiers) => self.on_key(&key, modifiers),
            Message::GoBack => {
                if self.palette.is_some() || self.dialog.is_some() {
                    Task::none()
                } else {
                    self.go_back()
                }
            }
            Message::Resized(size) => {
                self.window = size;
                Task::none()
            }
            Message::LeaveRemoved => self.send(RequestKind::Leave, Purpose::Leave),
            Message::ConfirmDialog => self.confirm_dialog(),
            Message::CloseDialog => {
                self.dialog = None;
                Task::none()
            }
            Message::DismissProblem => {
                self.dismissed_problem = self.snapshot.as_ref().and_then(|snapshot| snapshot.problem);
                Task::none()
            }
            Message::DismissUpdate => {
                self.dismissed_update = self
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.update.as_ref())
                    .map(|update| update.version.clone());
                Task::none()
            }
            Message::RequestTimedOut(id) => self.request_timed_out(id),
            Message::ToastExpired(id) => {
                if self.toast.as_ref().is_some_and(|toast| toast.id == id) {
                    self.toast = None;
                }
                Task::none()
            }
        }
    }

    fn problem_message(&mut self, msg: play::problem::Msg) -> Task<Message> {
        match msg {
            play::problem::Msg::Close => {
                self.problem = None;
                Task::none()
            }
            play::problem::Msg::Details => {
                if let Some(problem) = &mut self.problem {
                    problem.open = !problem.open;
                }
                Task::none()
            }
            play::problem::Msg::Fix => match self.problem.take().and_then(|p| p.fix) {
                Some(fix) => self.fix_problem(fix),
                None => Task::none(),
            },
        }
    }

    /// Keyboard shortcuts: Ctrl+K opens the command menu, Escape closes
    /// whatever is on top, Enter confirms it, the arrows move in the command
    /// menu.
    fn on_key(&mut self, key: &keyboard::Key, modifiers: keyboard::Modifiers) -> Task<Message> {
        if self.route() != Route::Main {
            return Task::none();
        }
        match key {
            keyboard::Key::Character(c) if modifiers.command() && c.as_str().eq_ignore_ascii_case("k") => {
                if self.palette.is_some() {
                    self.palette = None;
                    Task::none()
                } else {
                    self.open_palette()
                }
            }
            keyboard::Key::Named(Named::Escape) => {
                if self.palette.take().is_some()
                    || self.dialog.take().is_some()
                    || self.problem.take().is_some()
                    || self.choosing.take().is_some()
                {
                    return Task::none();
                }
                self.go_back()
            }
            // Enter presses the main button of the dialog or problem box on
            // top (the command menu handles its own).
            keyboard::Key::Named(Named::Enter) if self.palette.is_none() => {
                if self.dialog.is_some() {
                    self.confirm_dialog()
                } else if let Some(problem) = &self.problem {
                    let msg = if problem.fix.is_some() {
                        play::problem::Msg::Fix
                    } else {
                        play::problem::Msg::Close
                    };
                    self.problem_message(msg)
                } else if let Some(pick) = self.choosing.as_ref().and_then(Choice::recommended) {
                    self.choose_message(play::choose::Msg::Pick(pick))
                } else {
                    Task::none()
                }
            }
            keyboard::Key::Named(Named::ArrowDown) if self.palette.is_some() => {
                self.palette_message(palette::Msg::Move(1))
            }
            keyboard::Key::Named(Named::ArrowUp) if self.palette.is_some() => {
                self.palette_message(palette::Msg::Move(-1))
            }
            _ => Task::none(),
        }
    }

    /// Leaves the open game or member page for its list.
    fn go_back(&mut self) -> Task<Message> {
        match self.current_tab() {
            Tab::Library => {
                self.play.update(play::Msg::Back);
            }
            Tab::Members => self.members.close(),
            Tab::Settings => self.settings.close_detail(),
            Tab::Manage => self.admin.close_detail(),
            Tab::Chat => {}
        }
        Task::none()
    }

    fn open_palette(&mut self) -> Task<Message> {
        if self.route() != Route::Main {
            return Task::none();
        }
        self.palette = Some(palette::State::default());
        iced::widget::operation::focus(palette::INPUT)
    }

    fn palette_message(&mut self, msg: palette::Msg) -> Task<Message> {
        let owner = self.is_owner();
        let Some(state) = &mut self.palette else {
            return Task::none();
        };
        let items = palette::items(
            self.lang,
            state.query(),
            &self.play.games,
            self.snapshot.as_ref().map_or(&[][..], |s| s.members.as_slice()),
            owner,
        );
        let moved = matches!(msg, palette::Msg::Move(_));
        match state.update(msg, items.len()) {
            // Keep the highlighted result in view in a long list.
            None if moved && items.len() > 1 => {
                #[allow(clippy::cast_precision_loss)]
                let y = state.selected() as f32 / (items.len() - 1) as f32;
                iced::widget::operation::snap_to(
                    palette::LIST,
                    iced::widget::scrollable::RelativeOffset { x: 0.0, y },
                )
            }
            None => Task::none(),
            Some(choice) => {
                self.palette = None;
                match items.get(choice) {
                    Some(item) => self.run_palette(item.target),
                    None => Task::none(),
                }
            }
        }
    }

    fn run_palette(&mut self, target: palette::Target) -> Task<Message> {
        match target {
            palette::Target::Tab(tab) => self.navigate(tab),
            palette::Target::Game(index) => {
                self.play.update(play::Msg::Open(index));
                self.navigate(Tab::Library)
            }
            palette::Target::Member(node) => {
                self.members.open(node);
                self.navigate(Tab::Members)
            }
            palette::Target::Settings(page) => {
                self.settings.open(page);
                self.navigate(Tab::Settings)
            }
            palette::Target::Invite => {
                self.admin.focus_invite();
                self.navigate(Tab::Manage)
            }
            palette::Target::CopyAddress => match self.snapshot.as_ref().and_then(|s| s.me.as_ref()) {
                Some(me) => self.perform(Action::Copy(me.address.to_string())),
                None => Task::none(),
            },
            palette::Target::CheckUpdates => self.send(RequestKind::CheckForUpdates, Purpose::CheckUpdate),
            palette::Target::ChooseFolder => self.play_request(play::Request::PickFolder),
            palette::Target::Rescan => self.play_request(play::Request::Rescan),
        }
    }

    fn settings_message(&mut self, msg: settings::Msg) -> Task<Message> {
        let action = self
            .settings
            .update(msg, self.snapshot.as_ref(), &mut self.play_settings);
        if self.settings.take_play_changed()
            && let Some(data) = &self.play_data
            && let Err(error) = self.play_settings.store(data)
        {
            tracing::warn!(%error, "cannot save the game settings");
        }
        self.perform_all(action)
    }

    fn perform_all(&mut self, actions: impl IntoIterator<Item = Action>) -> Task<Message> {
        let tasks: Vec<_> = actions.into_iter().map(|action| self.perform(action)).collect();
        Task::batch(tasks)
    }

    fn perform(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Send(command, purpose) => self.send(command, purpose),
            Action::Copy(text) => Task::batch([
                clipboard::write(text),
                self.show_toast(toast::Kind::Ok, Key::Copied),
            ]),
            Action::Ask(dialog) => {
                self.dialog = Some(dialog);
                Task::none()
            }
            Action::SetLanguage(lang) => {
                self.set_language(lang);
                Task::none()
            }
            Action::Play(requests) => {
                let tasks: Vec<_> = requests.into_iter().map(|r| self.play_request(r)).collect();
                Task::batch(tasks)
            }
            Action::OpenMenu(at, target) => {
                self.menu = Some(OpenMenu { at, target });
                Task::none()
            }
            Action::Navigate(tab) => self.navigate(tab),
            Action::ShowGame(index) => self.run_palette(palette::Target::Game(index)),
            Action::Mention(name) => self.mention(name),
            Action::ReportProblem(description) => self.report_problem(&description),
            Action::SaveReport { id, json, dump } => Self::save_report(id, json, dump),
            Action::SetDiagnostics(on) => {
                self.prefs.diagnostics = on;
                self.prefs.diagnostics_noticed = true;
                if !on {
                    self.diagnostics_off();
                }
                self.save_prefs();
                Task::none()
            }
            Action::SetDebug(on) => {
                self.prefs.debug = on;
                self.save_prefs();
                Task::none()
            }
            Action::SaveDebug(report) => self.save_debug(report),
            Action::SetCovers(on) => {
                self.prefs.covers = on;
                self.save_prefs();
                self.load_covers()
            }
        }
    }

    /// Starts a message to someone.
    fn mention(&mut self, name: String) -> Task<Message> {
        let action = self.chat.update(chat::Msg::Mention(name));
        // In the chat on this page when there is one.
        let task = if self.chat_docked() {
            Task::none()
        } else {
            self.perform_all(action)
        };
        Task::batch([task, iced::widget::operation::focus(chat::INPUT)])
    }

    /// Someone looks at the chat this moment: the window is in use and its
    /// page shows the chat.
    fn chat_seen(&self) -> bool {
        let frame = screen::shell::Frame::new(self.window);
        self.motion.focused
            && match self.current_tab() {
                Tab::Chat => true,
                Tab::Members => self.chat_docked(),
                Tab::Library => frame.tall() && (!frame.narrow || self.play.open_game().is_some()),
                Tab::Settings => settings::docks_chat(&self.settings, &frame),
                Tab::Manage => self
                    .snapshot
                    .as_ref()
                    .is_some_and(|snapshot| admin::docks_chat(&self.admin, &frame, snapshot)),
            }
    }

    /// The page of members shows the chat beside its own content.
    fn chat_docked(&self) -> bool {
        self.current_tab() == Tab::Members
            && members::docks_chat(
                &self.members,
                &screen::shell::Frame::new(self.window),
                self.snapshot.as_ref(),
            )
    }

    /// This app runs a game friends can join.
    fn hosts_room(&self) -> bool {
        self.running.as_ref().is_some_and(|running| running.hosting)
    }

    fn set_language(&mut self, lang: Lang) {
        self.lang = lang;
        self.prefs.language = Some(lang);
        self.save_prefs();
    }

    pub(super) fn save_prefs(&self) {
        if let Some(path) = &self.prefs_path
            && let Err(error) = self.prefs.save_to(path)
        {
            tracing::warn!(%error, "cannot save preferences");
        }
    }

    fn navigate(&mut self, tab: Tab) -> Task<Message> {
        self.tab = tab;
        match tab {
            Tab::Chat => {
                self.unread_chat = 0;
                Task::none()
            }
            Tab::Manage => self.perform_all(admin::State::refresh()),
            Tab::Settings => {
                self.settings.sync(self.snapshot.as_ref());
                // The player changes these from its own menu too.
                if let Some(data) = &self.play_data {
                    self.play_settings = PlaySettings::load(data);
                }
                Task::none()
            }
            Tab::Members => {
                if self.chat_docked() {
                    self.unread_chat = 0;
                }
                Task::none()
            }
            Tab::Library => Task::none(),
        }
    }

    fn confirm_dialog(&mut self) -> Task<Message> {
        match self.dialog.take() {
            Some(Dialog::LeaveNetwork) => self.send(RequestKind::Leave, Purpose::Leave),
            Some(Dialog::RemoveMember { node_id, name }) => self.send(
                RequestKind::Admin {
                    request: AdminCommand::RemoveMember { node_id },
                },
                Purpose::RemoveMember(name),
            ),
            Some(Dialog::MoveServer { endpoints }) => self.send(
                RequestKind::Admin {
                    request: AdminCommand::PublishMove { endpoints },
                },
                Purpose::PublishMove,
            ),
            None => Task::none(),
        }
    }

    // ----- requests and responses --------------------------------------

    fn send(&mut self, command: RequestKind, purpose: Purpose) -> Task<Message> {
        if purpose.is_update() && self.pending.any(Purpose::is_update) {
            return Task::none();
        }
        let Some(handle) = &self.handle else {
            self.request_lost(&purpose);
            return self.show_toast(toast::Kind::Err, Key::ServiceLost);
        };
        let timeout = purpose.timeout();
        let request = self.pending.issue(command, purpose);
        let id = request.id;
        if handle.send(request) {
            Task::perform(tokio::time::sleep(timeout), move |()| {
                Message::RequestTimedOut(id)
            })
        } else {
            self.handle = None;
            self.requests_lost();
            self.show_toast(toast::Kind::Err, Key::ServiceLost)
        }
    }

    /// The connection that would have answered the requests in flight is gone.
    fn requests_lost(&mut self) {
        for purpose in self.pending.drain() {
            self.request_lost(&purpose);
        }
    }

    /// A request got no answer and never will: what waited for it is kept.
    fn request_lost(&mut self, purpose: &Purpose) {
        match purpose {
            Purpose::SubmitReport => self.report_answered(reporting::Outcome::Later),
            Purpose::Chat => self.chat.not_sent(),
            _ => {}
        }
    }

    /// Gives up on a request the service never answered: its spinner stops
    /// and the user is told. A late answer is then ignored.
    fn request_timed_out(&mut self, id: u64) -> Task<Message> {
        let Some(purpose) = self.pending.resolve(id) else {
            return Task::none();
        };
        tracing::warn!(?purpose, "request timed out");
        self.request_lost(&purpose);
        if purpose == Purpose::SubmitReport {
            return Task::none();
        }
        if purpose == Purpose::Join {
            self.onboarding.join_failed(FailureCode::Unreachable);
            return Task::none();
        }
        self.show_toast(toast::Kind::Err, Key::RequestTimedOut)
    }

    fn on_ipc(&mut self, event: ipc::Event) -> Task<Message> {
        match event {
            ipc::Event::Connected(handle) => {
                self.handle = Some(handle);
                self.link = Link::Up;
                Task::none()
            }
            ipc::Event::Disconnected(issue) => {
                self.handle = None;
                self.requests_lost();
                self.dialog = None;
                self.menu = None;
                self.palette = None;
                self.link = Link::Down(issue);
                Task::none()
            }
            ipc::Event::Message(message) => self.on_service_message(message),
        }
    }

    fn on_service_message(&mut self, message: ServiceMessage) -> Task<Message> {
        match message {
            // The greeting is consumed while connecting.
            ServiceMessage::Hello { .. } => Task::none(),
            ServiceMessage::Response { id, response } => self.on_response(id, response),
            ServiceMessage::Event(ServiceEvent::State(snapshot)) => self.apply_snapshot(*snapshot),
            ServiceMessage::Event(ServiceEvent::Chat(message)) => {
                self.on_chat(message);
                Task::none()
            }
        }
    }

    fn on_response(&mut self, id: u64, response: Response) -> Task<Message> {
        let purpose = self.pending.resolve(id);
        match response {
            Response::State(snapshot) => self.apply_snapshot(*snapshot),
            Response::Ok => self.on_ok(purpose),
            Response::Invite { id, code, expires_at } => {
                if let Some(Purpose::CreateInvite(label)) = purpose {
                    self.admin.invite_created(id, label, code, expires_at);
                }
                Task::none()
            }
            Response::Invites { invites } => self.set_invites(invites),
            Response::Stats(stats) => self.set_stats(stats),
            Response::Reports { total, entries } => {
                if let Some(Purpose::ListReports(skip)) = purpose {
                    self.admin.set_reports(skip, total, entries);
                }
                Task::none()
            }
            Response::Report { id, json, dump } => {
                self.admin.report_opened(id, json, dump);
                Task::none()
            }
            Response::Update { update } => self.on_update_checked(purpose.as_ref(), update.as_ref()),
            Response::Error(failure) => self.on_failure(purpose.as_ref(), &failure),
        }
    }

    fn set_invites(&mut self, invites: Vec<InviteInfo>) -> Task<Message> {
        self.admin.set_invites(invites);
        Task::none()
    }

    fn set_stats(&mut self, stats: ServerStats) -> Task<Message> {
        self.admin.set_stats(stats);
        Task::none()
    }

    fn on_update_checked(&mut self, purpose: Option<&Purpose>, update: Option<&UpdateInfo>) -> Task<Message> {
        if purpose != Some(&Purpose::CheckUpdate) {
            return Task::none();
        }
        match update {
            None => self.show_toast(toast::Kind::Ok, Key::UpdatesUpToDate),
            Some(update) => {
                let text = self.lang.tf(Key::UpdatesFound, &[("version", &update.version)]);
                self.show_text_toast(toast::Kind::Ok, text)
            }
        }
    }

    fn on_ok(&mut self, purpose: Option<Purpose>) -> Task<Message> {
        match purpose {
            Some(Purpose::SubmitReport) => {
                self.report_answered(reporting::Outcome::Sent);
                Task::none()
            }
            Some(Purpose::Chat) => {
                self.chat.sent();
                Task::none()
            }
            Some(Purpose::ApplyUpdate) => self.show_toast(toast::Kind::Ok, Key::UpdateStarting),
            Some(Purpose::SetName) => self.show_toast(toast::Kind::Ok, Key::SettingsNameSaved),
            Some(Purpose::RenameNetwork) => self.show_toast(toast::Kind::Ok, Key::NetworkRenamed),
            Some(Purpose::Repair) => self.show_toast(toast::Kind::Ok, Key::RepairDone),
            Some(Purpose::RemoveMember(name)) => {
                let text = self.lang.tf(Key::MemberRemoved, &[("name", &name)]);
                self.show_text_toast(toast::Kind::Ok, text)
            }
            Some(Purpose::PublishMove) => {
                self.admin.move_published();
                self.show_toast(toast::Kind::Ok, Key::MoveDone)
            }
            Some(Purpose::RevokeInvite) => {
                self.send(admin_command(AdminCommand::ListInvites), Purpose::ListInvites)
            }
            _ => Task::none(),
        }
    }

    fn on_failure(&mut self, purpose: Option<&Purpose>, failure: &Failure) -> Task<Message> {
        tracing::warn!(code = ?failure.code, detail = %failure.detail, ?purpose, "request failed");
        if purpose == Some(&Purpose::SetUpdateChannel) {
            return self.show_toast(toast::Kind::Err, Key::ChannelFailed);
        }
        if purpose == Some(&Purpose::SubmitReport) {
            // Nothing for the user to do: it is sent again later (or never, if refused).
            self.report_answered(match failure.code {
                FailureCode::InvalidInput => reporting::Outcome::Refused,
                FailureCode::Busy => reporting::Outcome::Soon,
                _ => reporting::Outcome::Later,
            });
            return Task::none();
        }
        if purpose == Some(&Purpose::Join) {
            self.onboarding.join_failed(failure.code);
            return Task::none();
        }
        if purpose == Some(&Purpose::Chat) {
            self.chat.not_sent();
        }
        let text = self.lang.failure(failure.code).to_owned();
        self.show_text_toast(toast::Kind::Err, text)
    }

    // ----- state from the service --------------------------------------

    fn apply_snapshot(&mut self, snapshot: Snapshot) -> Task<Message> {
        let previous = self.snapshot.take();
        let first = previous.is_none();
        if previous
            .as_ref()
            .is_some_and(|old| old.update_channel != snapshot.update_channel)
        {
            self.dismissed_update = None;
        }
        if previous.as_ref().map(|old| old.problem) != Some(snapshot.problem) {
            self.dismissed_problem = None;
        }

        let was_joining = previous
            .as_ref()
            .is_some_and(|old| matches!(old.status, Status::NotJoined | Status::Joining));
        let is_joined = !matches!(
            snapshot.status,
            Status::NotJoined | Status::Joining | Status::Removed
        );
        if was_joining && is_joined {
            self.onboarding.joined();
        }
        if snapshot.status == Status::NotJoined {
            self.forget_network();
        }

        self.snapshot = Some(snapshot);
        if self.tab != Tab::Settings {
            self.settings.sync(self.snapshot.as_ref());
        }
        if first { self.watch_room() } else { Task::none() }
    }

    /// Resets everything that belongs to a network the device just left.
    fn forget_network(&mut self) {
        self.tab = Tab::default();
        self.members = members::State::default();
        self.chat = chat::State::default();
        self.admin = admin::State::default();
        self.unread_chat = 0;
        self.menu = None;
        self.palette = None;
    }

    fn on_chat(&mut self, message: ChatMessage) {
        let Some(snapshot) = &mut self.snapshot else {
            return;
        };
        if snapshot.chat.iter().any(|m| m.id == message.id) {
            return;
        }
        let mine = snapshot.me.as_ref().is_some_and(|me| me.node_id == message.from);
        snapshot.chat.push(message);
        if !mine && !self.chat_seen() {
            self.unread_chat = self.unread_chat.saturating_add(1);
        }
    }

    // ----- toasts --------------------------------------------------------

    fn show_toast(&mut self, kind: toast::Kind, key: Key) -> Task<Message> {
        let text = self.lang.t(key).to_owned();
        self.show_text_toast(kind, text)
    }

    fn show_text_toast(&mut self, kind: toast::Kind, text: String) -> Task<Message> {
        self.toast_seq += 1;
        let id = self.toast_seq;
        let duration = toast_duration(&text);
        self.toast = Some(Toast { id, kind, text });
        Task::perform(tokio::time::sleep(duration), move |()| Message::ToastExpired(id))
    }

    // ----- view ----------------------------------------------------------

    fn ctx(&self) -> Ctx<'_> {
        Ctx {
            lang: self.lang,
            seconds: self.clock.seconds(),
            pending: &self.pending,
            window: self.window,
            frame: screen::shell::Frame::new(self.window),
        }
    }

    pub(crate) fn view(&self) -> Element<'_, Message> {
        let toast = self
            .toast
            .as_ref()
            .map(|toast| toast::toast(toast.kind, toast.text.clone()));
        let base = match (self.route(), &self.snapshot) {
            (Route::Main, Some(snapshot)) => self.main_view(&self.ctx(), snapshot),
            _ => self.standalone_screen(),
        };
        let base = toast_layer(base, toast);
        let menu = self
            .menu
            .and_then(|open| self.menu_entries(open.target).map(|entries| (open.at, entries)));
        let base = menu_layer(base, menu, self.window, Message::CloseMenu);
        let base = match &self.palette {
            Some(state) => {
                let menu = palette::view(
                    state,
                    &self.ctx(),
                    &self.play,
                    self.snapshot.as_ref().map_or(&[][..], |s| s.members.as_slice()),
                    self.is_owner(),
                );
                let scrim = iced::widget::mouse_area(
                    container(iced::widget::space())
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .style(overlan_ui::style::container::scrim),
                )
                .on_press(Message::Palette(palette::Msg::Close));
                iced::widget::stack![base, iced::widget::opaque(scrim), menu].into()
            }
            None => base,
        };
        let base = match (self.hovering, self.route()) {
            (true, Route::Main) => iced::widget::stack![base, play::drop_overlay(&self.ctx())].into(),
            _ => base,
        };
        if let Some(dialog) = self.dialog_view() {
            return modal(base, Some(dialog), Some(Message::CloseDialog));
        }
        if let Some(problem) = &self.problem {
            let problem = play::problem::view(problem, self.lang).map(Message::Problem);
            return modal(
                base,
                Some(problem),
                Some(Message::Problem(play::problem::Msg::Close)),
            );
        }
        let choose = self.choosing.as_ref().map(|choice| {
            play::choose::view(choice, self.play.art_of(&choice.title), self.lang).map(Message::Choose)
        });
        modal(base, choose, Some(Message::Choose(play::choose::Msg::Close)))
    }

    /// The screens that fill the whole window.
    fn standalone_screen(&self) -> Element<'_, Message> {
        let ctx = self.ctx();
        let screen = match (self.route(), &self.snapshot) {
            (Route::Unavailable(issue), _) => screen::unavailable::view(&ctx, issue),
            (Route::Onboarding, Some(snapshot)) => {
                let joining = snapshot.status == Status::Joining || self.pending.any(|p| *p == Purpose::Join);
                onboarding::view(&self.onboarding, &ctx, joining).map(Message::Onboarding)
            }
            (Route::Removed, _) => {
                let leaving = ctx.loading(|p| *p == Purpose::Leave);
                screen::removed::view(&ctx, leaving, Message::LeaveRemoved)
            }
            _ => screen::loading::view(&ctx),
        };
        container(screen)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(overlan_ui::style::container::window)
            .into()
    }

    fn main_view<'a>(&'a self, ctx: &Ctx<'_>, snapshot: &'a Snapshot) -> Element<'a, Message> {
        let tab = self.current_tab();
        let page = self.page_view(ctx, snapshot);
        let room = self.running_room();
        let sidebar = screen::shell::sidebar(
            ctx,
            snapshot,
            screen::shell::Sidebar {
                tab,
                is_owner: self.is_owner(),
                unread_chat: self.unread_chat,
                room,
                library: &self.play,
            },
        );
        // While this device hosts, the light takes the color of the game.
        let light = fx::light_of(room.filter(|room| room.hosting).and_then(|room| room.tint));
        let bar = room.map(|room| screen::shell::bar(ctx, room));
        screen::shell::window(sidebar, self.banners(ctx, snapshot), page, bar, light)
    }

    /// The inside of the sheet: the current section.
    fn page_view<'a>(&'a self, ctx: &Ctx<'_>, snapshot: &'a Snapshot) -> Element<'a, Message> {
        let ctx = &Ctx {
            window: Size::new(ctx.frame.sheet(), ctx.window.height),
            ..*ctx
        };
        match self.current_tab() {
            Tab::Library => play::view(
                &self.play,
                ctx,
                snapshot,
                self.play_setup(),
                self.play_data.as_deref(),
                ctx.frame
                    .tall()
                    .then(|| chat::dock(&self.chat, ctx, snapshot, color::PANEL_LOW).map(Message::Chat)),
            ),
            Tab::Members => members::view(&self.members, self.members_view(snapshot)),
            Tab::Chat => {
                let beside = members::beside(&self.members, self.members_view(snapshot));
                let (chosen, inspector) = beside.unzip();
                chat::view(
                    &self.chat,
                    ctx,
                    snapshot,
                    chat::Around {
                        library: &self.play,
                        chosen: chosen.flatten(),
                        inspector,
                    },
                )
            }
            Tab::Manage => admin::view(&self.admin, ctx, snapshot, &self.chat),
            Tab::Settings => settings::view(
                &self.settings,
                ctx,
                snapshot,
                &self.play,
                &self.play_settings,
                &self.prefs,
                &self.chat,
            ),
        }
    }

    /// What the page of members draws from.
    fn members_view<'a>(&'a self, snapshot: &'a Snapshot) -> members::View<'a> {
        members::View {
            ctx: self.ctx(),
            snapshot,
            library: &self.play,
            chat: &self.chat,
            room: self.running_room(),
        }
    }

    /// The game running from this app, as the shell and the pages show it.
    fn running_room(&self) -> Option<screen::shell::Room<'_>> {
        let running = self.running.as_ref()?;
        Some(screen::shell::Room {
            title: &running.title,
            art: self.play.art_of(&running.title),
            tint: screen::tint_of(&self.play, &running.title),
            hosting: running.hosting,
            players: &running.players,
            seats: self.play.game_titled(&running.title).map(Game::max_players),
        })
    }

    /// The strips along the top of the sheet.
    fn banners<'a>(&'a self, ctx: &Ctx<'_>, snapshot: &'a Snapshot) -> Vec<Element<'a, Message>> {
        let mut banners = Vec::new();
        if let Some(code) = snapshot
            .problem
            .filter(|code| self.dismissed_problem != Some(*code))
        {
            banners.push(screen::shell::problem(ctx, code));
        }
        if let Some(update) = snapshot
            .update
            .as_ref()
            .filter(|update| update.ready && self.dismissed_update.as_ref() != Some(&update.version))
            .filter(|_| {
                !self
                    .pending
                    .any(|p| matches!(p, Purpose::SetUpdateChannel | Purpose::CheckUpdate))
            })
        {
            let installing = self.pending.any(|p| *p == Purpose::ApplyUpdate);
            if let Some(request) = snapshot.install_request() {
                banners.push(
                    screen::shell::update_ready(ctx, update, installing).map(move |message| match message {
                        Message::InstallUpdate => {
                            Message::Settings(settings::Msg::InstallUpdate(request.clone()))
                        }
                        other => other,
                    }),
                );
            }
        }
        if !self.prefs.diagnostics_noticed {
            banners.push(screen::shell::diagnostics_notice(ctx));
        }
        banners
    }

    fn dialog_view(&self) -> Option<Element<'_, Message>> {
        let lang = self.lang;
        let dialog = self.dialog.as_ref()?;
        let (title, text, confirm_label) = match dialog {
            Dialog::LeaveNetwork => {
                let network = self
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.network_name.as_deref())
                    .unwrap_or("Overlan");
                (
                    lang.t(Key::LeaveConfirmTitle).to_owned(),
                    lang.tf(Key::LeaveConfirmText, &[("network", network)]),
                    Key::LeaveConfirm,
                )
            }
            Dialog::RemoveMember { name, .. } => (
                lang.tf(Key::RemoveTitle, &[("name", name)]),
                lang.t(Key::RemoveText).to_owned(),
                Key::RemoveConfirm,
            ),
            Dialog::MoveServer { endpoints } => {
                let list = endpoints
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                (
                    lang.t(Key::MoveConfirmTitle).to_owned(),
                    lang.tf(Key::MoveConfirmText, &[("address", &list)]),
                    Key::MoveConfirm,
                )
            }
        };
        Some(confirm(
            &title,
            &text,
            lang.t(Key::Cancel),
            lang.t(confirm_label),
            true,
            Message::CloseDialog,
            Message::ConfirmDialog,
        ))
    }
}

/// Keys the app reacts to wherever the focus is.
fn key_event(event: Event, status: event::Status, _window: window::Id) -> Option<Message> {
    if let Event::Mouse(iced::mouse::Event::ButtonPressed(iced::mouse::Button::Back)) = event {
        return Some(Message::GoBack);
    }
    let Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) = event else {
        return None;
    };
    let wanted = match &key {
        keyboard::Key::Character(c) => modifiers.command() && c.as_str().eq_ignore_ascii_case("k"),
        keyboard::Key::Named(Named::Escape | Named::ArrowDown | Named::ArrowUp) => true,
        // An Enter a field took (its own submit) is not for the dialogs:
        // a submit that opens one must not confirm it at once.
        keyboard::Key::Named(Named::Enter) => status == event::Status::Ignored,
        _ => false,
    };
    // Arrows that moved a cursor in a field were for the field, except in
    // the command menu, whose field takes no arrows of its own.
    wanted.then_some(Message::Key(key, modifiers))
}

/// The window got or lost the focus, or files are dragged onto it.
fn window_event(event: Event, _status: event::Status, _window: window::Id) -> Option<Message> {
    match event {
        Event::Window(window::Event::Focused) => Some(Message::Focused(true)),
        Event::Window(window::Event::Unfocused) => Some(Message::Focused(false)),
        Event::Window(window::Event::FileHovered(_)) => Some(Message::FilesHovered(true)),
        Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FilesHovered(false)),
        Event::Window(window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
        _ => None,
    }
}

fn admin_command(request: AdminCommand) -> RequestKind {
    RequestKind::Admin { request }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_follows_the_link_before_the_status() {
        let down = Link::Down(LinkIssue::NotRunning);
        assert_eq!(
            route(down, Some(Status::Connected)),
            Route::Unavailable(LinkIssue::NotRunning)
        );
        assert_eq!(route(down, None), Route::Unavailable(LinkIssue::NotRunning));
        assert_eq!(route(Link::Starting, None), Route::Loading);
        assert_eq!(route(Link::Up, None), Route::Loading);
    }

    #[test]
    fn route_follows_the_status_when_the_service_is_up() {
        let up = |status| route(Link::Up, Some(status));
        assert_eq!(up(Status::NotJoined), Route::Onboarding);
        assert_eq!(up(Status::Joining), Route::Onboarding);
        assert_eq!(up(Status::Removed), Route::Removed);
        for status in [Status::Connected, Status::Connecting, Status::Disconnected] {
            assert_eq!(up(status), Route::Main);
        }
    }

    fn draft(text: &str) -> chat::State {
        let mut state = chat::State::default();
        state.update(chat::Msg::Draft(text.into()));
        state
    }

    #[tokio::test]
    async fn a_chat_message_that_could_not_go_returns_to_the_empty_field() {
        let refused = |id| {
            Message::Ipc(ipc::Event::Message(ServiceMessage::Response {
                id,
                response: Response::Error(Failure {
                    code: FailureCode::Offline,
                    detail: String::new(),
                }),
            }))
        };
        let mut app = snapshots::app_with(Lang::En, Some(snapshots::snapshot(Status::Connected)));
        let (handle, mut service) = Handle::detached();
        app.handle = Some(handle);
        let mut say = |app: &mut App, text: &str| {
            drop(app.update(Message::Chat(chat::Msg::Draft(text.into()))));
            drop(app.update(Message::Chat(chat::Msg::Send)));
            service.try_recv().unwrap_or_else(|e| panic!("{e}")).id
        };

        // Accepted: gone for good, whatever fails afterwards.
        let id = say(&mut app, "first");
        drop(app.on_response(id, Response::Ok));
        assert_eq!(app.chat, draft(""));

        let id = say(&mut app, "second");
        drop(app.update(refused(id)));
        assert_eq!(app.chat, draft("second"));

        // What was typed meanwhile is never overwritten.
        let id = say(&mut app, "third");
        drop(app.update(Message::Chat(chat::Msg::Draft("typing".into()))));
        drop(app.update(refused(id)));
        assert_eq!(app.chat, draft("typing"));

        // The service stops before it answers, or is already gone.
        say(&mut app, "fourth");
        drop(app.update(Message::Ipc(ipc::Event::Disconnected(LinkIssue::NotRunning))));
        assert_eq!(app.chat, draft("fourth"));
        drop(app.update(Message::Chat(chat::Msg::Send)));
        assert_eq!(app.chat, draft("fourth"));
    }
}
