//! Overlan desktop application.
//!
//! An unprivileged client of the background service: everything it shows
//! comes from the service over [`overlan_ipc`], and every change it makes is
//! a request to the service. See `docs/ARCHITECTURE.md`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod action;
mod app;
mod debug;
mod format;
mod i18n;
mod ipc;
mod motion;
mod play;
mod prefs;
mod report;
mod roster;
mod screen;
mod validate;

use tracing_subscriber::EnvFilter;

/// Makes the app leave a crash report in the diagnostics queue when it dies,
/// if the member allows diagnostics (Windows).
#[cfg(windows)]
fn crash_reports() {
    let allowed = prefs::default_path()
        .map(|path| prefs::Prefs::load_from(&path))
        .is_none_or(|p| p.diagnostics);
    let Some(data) = play::data_dir().filter(|_| allowed) else {
        return;
    };
    overlan_diag::crash::install(overlan_diag::crash::Setup {
        outbox: overlan_diag::Outbox::in_data_dir(&data),
        log: None,
        context: || {
            let mut report = overlan_diag::Report::new(overlan_diag::Kind::Crash);
            report.versions.app = Some(env!("CARGO_PKG_VERSION").to_owned());
            std::env::consts::OS.clone_into(&mut report.machine.os);
            report
        },
        in_driver: || None,
    });
}

fn main() -> iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("overlan=info")))
        .init();
    #[cfg(windows)]
    crash_reports();
    app::run()
}
