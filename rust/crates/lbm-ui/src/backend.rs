//! What a window says when the Linux hook came up on one of its fallbacks
//! (`lbm_ipc::protocol::Backend`): a strip under the toolbar, and what the user can do
//! about it. Nothing here does it for them — the strip names the cause, leads to the
//! fix, and for the desktop's own notification leads to the desktop's own setting.

use lbm_ipc::protocol::Backend;

/// Where the fix is written down: the input permissions, in the README.
pub const HELP_URL: &str = "https://github.com/mgth/LittleBigMouse#linux-experimental";

/// What the user asked of the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Open the desktop's notification settings on the capture's event.
    NotificationSettings,
    /// Not to be told again in this window.
    Hide,
}

/// The sentence for `backend`; `None` for a backend there is nothing to say about.
pub fn sentence(backend: Backend) -> Option<&'static str> {
    match backend {
        Backend::Portal => Some(
            "Limited mode: LittleBigMouse is going through the desktop's input-capture \
             portal instead of reading the mice directly. Missing access to /dev/input \
             and /dev/uinput is one possible cause; having no mouse it can read directly \
             is another. Plasma can raise a notification each time a capture starts.",
        ),
        Backend::X11 => Some(
            "Limited mode: LittleBigMouse is running on its X11 fallback instead of \
             reading the mice directly. Missing access to /dev/input and /dev/uinput is \
             one possible cause; having no mouse it can read directly is another.",
        ),
        Backend::Evdev | Backend::Unknown => None,
    }
}

/// The strip for `backend`, when it is a fallback. `notification_settings`: this
/// desktop has a setting for the capture's notification that a button can open — and
/// the notification is the portal's alone, so the button is offered for it only.
pub fn degraded(ui: &mut egui::Ui, backend: Backend, notification_settings: bool) -> Option<Asked> {
    let text = sentence(backend)?;
    let mut asked = None;
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(ui.visuals().warn_fg_color, text);
        if ui
            .button("How to fix")
            .on_hover_text(format!(
                "When the cause is permissions, joining the `input` group gives \
                 LittleBigMouse the direct access it needs; mind that it lets every \
                 program you run read all keyboard and mouse events.\n{HELP_URL}"
            ))
            .clicked()
        {
            ui.ctx().open_url(egui::OpenUrl::new_tab(HELP_URL));
        }
        if backend == Backend::Portal
            && notification_settings
            && ui
                .button("Notification settings…")
                .on_hover_text(
                    "Opens the desktop's notification settings on \"Input Capture \
                     Started\", where you can turn its pop-up off. LittleBigMouse does \
                     not change it for you: it silences the warning for every \
                     application that captures input, not only this one.",
                )
                .clicked()
        {
            asked = Some(Asked::NotificationSettings);
        }
        if ui
            .button("Hide")
            .on_hover_text("Until this window is opened again.")
            .clicked()
        {
            asked = Some(Asked::Hide);
        }
    });
    asked
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fallbacks_have_something_to_say() {
        assert!(sentence(Backend::Portal).unwrap().contains("notification"));
        // The notification is the portal's: X11 raises none, and must not promise one.
        assert!(!sentence(Backend::X11).unwrap().contains("notification"));
        assert_eq!(sentence(Backend::Evdev), None);
        assert_eq!(sentence(Backend::Unknown), None);
        for backend in [
            Backend::Evdev,
            Backend::Portal,
            Backend::X11,
            Backend::Unknown,
        ] {
            assert_eq!(sentence(backend).is_some(), backend.degraded());
        }
    }
}
