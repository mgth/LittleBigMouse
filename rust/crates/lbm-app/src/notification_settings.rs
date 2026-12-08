//! The desktop's own setting for the notification it raises each time the portal
//! captures the input — which, with the portal backend, is at every screen crossing.
//!
//! Plasma raises it from `xdg-desktop-portal-kde` (`src/inputcapture.cpp`, the
//! `inputcapturestarted` event of the `xdg-desktop-portal-kde` component) and lets the
//! user turn its pop-up off like any other event's. This opens that page on that event
//! and stops there: the setting silences the warning for every application that
//! captures the input, so it is the user's to change, in the desktop's own window.
//!
//! The two options are the notifications module's own (plasma-workspace,
//! `kcms/notifications/kcm.cpp`: `notifyrc` and `event-id`). An option it does not know
//! is ignored and the module opens on its first page, which is how `--notifyrcname` —
//! the *value's* name in that file — fails.

use std::ffi::OsStr;
use std::process::{Command, Stdio};

/// Plasma 6's launcher for one settings module.
pub const PROGRAM: &str = "kcmshell6";

/// What [`PROGRAM`] is handed: the module, and what the module is to open on.
pub fn arguments() -> [&'static str; 3] {
    [
        "kcm_notifications",
        "--args",
        "--notifyrc xdg-desktop-portal-kde --event-id inputcapturestarted",
    ]
}

/// Whether this session is Plasma's, by what `XDG_CURRENT_DESKTOP` says (a
/// colon-separated list).
fn is_plasma(desktop: &str) -> bool {
    desktop.split(':').any(|name| name == "KDE")
}

/// Whether the page can be opened from a session whose `XDG_CURRENT_DESKTOP` is
/// `desktop` and whose `PATH` is `path`: Plasma, with its launcher installed. Anywhere
/// else the button would lead nowhere, so it is not shown.
pub fn available_in(desktop: Option<&str>, path: Option<&OsStr>) -> bool {
    desktop.is_some_and(is_plasma)
        && path
            .is_some_and(|path| std::env::split_paths(path).any(|dir| dir.join(PROGRAM).is_file()))
}

/// [`available_in`] this process's own session.
pub fn available() -> bool {
    available_in(
        std::env::var("XDG_CURRENT_DESKTOP").ok().as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

/// Opens the page. The window that opens is the desktop's and outlives this call; it is
/// waited for on a thread of its own so that it does not linger as a zombie.
pub fn open() -> Result<(), String> {
    let mut child = Command::new(PROGRAM)
        .args(arguments())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("{PROGRAM} could not be started: {error}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_module_is_asked_for_the_captures_event_by_the_options_it_reads() {
        let [module, flag, options] = arguments();
        assert_eq!((module, flag), ("kcm_notifications", "--args"));
        // One argument: kcmshell6 splits what follows `--args` itself.
        assert_eq!(
            options,
            "--notifyrc xdg-desktop-portal-kde --event-id inputcapturestarted"
        );
        // The option the module ignores, which opens it on the wrong page.
        assert!(!options.contains("--notifyrcname"));
    }

    #[test]
    fn it_is_offered_on_plasma_with_its_launcher_and_nowhere_else() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(PROGRAM), "").unwrap();
        let with =
            std::env::join_paths([std::path::Path::new("/nonexistent"), dir.path()]).unwrap();
        let without = std::env::join_paths([std::path::Path::new("/nonexistent")]).unwrap();

        assert!(available_in(Some("KDE"), Some(&with)));
        assert!(available_in(Some("ubuntu:KDE"), Some(&with)));
        // Plasma without its launcher, and the launcher on another desktop.
        assert!(!available_in(Some("KDE"), Some(&without)));
        assert!(!available_in(Some("GNOME"), Some(&with)));
        assert!(!available_in(Some("XFCE:NOTKDE"), Some(&with)));
        assert!(!available_in(None, Some(&with)));
        assert!(!available_in(Some("KDE"), None));
    }
}
