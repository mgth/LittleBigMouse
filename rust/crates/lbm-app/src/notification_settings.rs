//! The desktop's own setting for the notification it raises each time the portal
//! captures the input, which with the portal backend can be at each screen crossing.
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
use std::path::Path;
use std::process::{Command, Stdio};

use lbm_display::linux::desktop::DesktopEnvironment;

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

/// Whether `path` is a file this process may run. A file that is there but not
/// executable would show the button and then refuse the click.
fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Whether the page can be opened from `desktop`, with `path` as `PATH`: Plasma, by
/// the rules the rest of the application recognises it by
/// ([`DesktopEnvironment::is_kde`]), with its launcher installed and runnable.
/// Anywhere else the button would lead nowhere, so it is not shown.
pub fn available_in(desktop: &DesktopEnvironment, path: Option<&OsStr>) -> bool {
    desktop.is_kde()
        && path
            .is_some_and(|path| std::env::split_paths(path).any(|dir| runnable(&dir.join(PROGRAM))))
}

/// [`available_in`] this process's own session.
pub fn available() -> bool {
    available_in(
        &DesktopEnvironment::current(),
        std::env::var_os("PATH").as_deref(),
    )
}

/// What a launcher that ran and failed is reported as: its status, and the last
/// line it wrote, if any.
fn failure(status: std::process::ExitStatus, stderr: &[u8]) -> String {
    let said = String::from_utf8_lossy(stderr);
    match said
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        Some(line) => format!("{PROGRAM} failed ({status}): {line}"),
        None => format!("{PROGRAM} failed ({status})"),
    }
}

/// Opens the page. The window that opens is the desktop's and outlives this call; it is
/// waited for on a thread of its own, so that it does not linger as a zombie, and a
/// launcher that ran but failed is handed to `failed` from that thread.
pub fn open(failed: impl FnOnce(String) + Send + 'static) -> Result<(), String> {
    let child = Command::new(PROGRAM)
        .args(arguments())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("{PROGRAM} could not be started: {error}"))?;
    std::thread::spawn(move || match child.wait_with_output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => failed(failure(output.status, &output.stderr)),
        Err(error) => failed(format!("{PROGRAM} could not be waited for: {error}")),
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
        let launcher = dir.path().join(PROGRAM);
        std::fs::write(&launcher, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let with =
            std::env::join_paths([std::path::Path::new("/nonexistent"), dir.path()]).unwrap();
        let without = std::env::join_paths([std::path::Path::new("/nonexistent")]).unwrap();
        let desktop =
            |xdg: Option<&str>, session: Option<&str>| DesktopEnvironment::new(xdg, session);

        // Every way a Plasma session names itself, as the rest of the application reads it.
        assert!(available_in(&desktop(Some("KDE"), None), Some(&with)));
        assert!(available_in(&desktop(Some("Plasma"), None), Some(&with)));
        assert!(available_in(
            &desktop(Some("ubuntu:kde"), None),
            Some(&with)
        ));
        assert!(available_in(
            &desktop(Some(""), Some("plasmawayland")),
            Some(&with)
        ));
        assert!(available_in(
            &desktop(None, Some("plasmawayland")),
            Some(&with)
        ));
        // Plasma without its launcher, and the launcher on another desktop.
        assert!(!available_in(&desktop(Some("KDE"), None), Some(&without)));
        assert!(!available_in(&desktop(Some("GNOME"), None), Some(&with)));
        assert!(!available_in(
            &desktop(Some("ubuntu:GNOME"), Some("plasma")),
            Some(&with)
        ));
        assert!(!available_in(&desktop(None, None), Some(&with)));
        assert!(!available_in(&desktop(Some("KDE"), None), None));
    }

    /// A file by the launcher's name that cannot be run would show a button that only
    /// fails: it is not offered.
    #[cfg(unix)]
    #[test]
    fn a_launcher_that_cannot_be_run_is_not_offered() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join(PROGRAM);
        std::fs::write(&launcher, "").unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o644)).unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap();

        assert!(!available_in(
            &DesktopEnvironment::new(Some("KDE"), None),
            Some(&path)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_launcher_that_failed_says_how_and_its_last_words() {
        use std::os::unix::process::ExitStatusExt;
        let status = std::process::ExitStatus::from_raw(1 << 8);
        let said = failure(
            status,
            b"qt.qpa: noise\nkcm_notifications: no such module\n\n",
        );
        assert!(said.starts_with("kcmshell6 failed ("), "{said}");
        assert!(
            said.ends_with(": kcm_notifications: no such module"),
            "{said}"
        );
        assert_eq!(failure(status, b""), format!("kcmshell6 failed ({status})"));
    }
}
