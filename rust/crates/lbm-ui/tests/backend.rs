//! The strip a window shows when the Linux hook came up on a fallback, through the
//! accessibility tree.
//!
//! The rule this pins: **the button that leads to the desktop's notification setting is
//! offered only where it leads somewhere** — for the portal, whose notification it is,
//! and on a desktop that has that setting.

use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use lbm_ipc::protocol::Backend;
use lbm_ui::backend::{self, Asked};

fn strip<'a>(
    backend: Backend,
    notification_settings: bool,
    asked: &'a std::cell::RefCell<Option<Asked>>,
) -> Harness<'a> {
    Harness::builder()
        .with_size(egui::vec2(900.0, 200.0))
        .build_ui(move |ui| {
            if let Some(what) = backend::degraded(ui, backend, notification_settings) {
                *asked.borrow_mut() = Some(what);
            }
        })
}

#[test]
fn the_portal_on_a_desktop_with_the_setting_offers_to_open_it() {
    let asked = std::cell::RefCell::new(None);
    let mut harness = strip(Backend::Portal, true, &asked);
    harness.run();

    assert!(harness.query_by_label("How to fix").is_some());
    harness.get_by_label("Notification settings…").click();
    harness.run();
    assert_eq!(*asked.borrow(), Some(Asked::NotificationSettings));
}

#[test]
fn the_setting_is_not_offered_where_it_would_lead_nowhere() {
    // The portal, on a desktop whose setting this program cannot open.
    let asked = std::cell::RefCell::new(None);
    let mut harness = strip(Backend::Portal, false, &asked);
    harness.run();
    assert!(harness.query_by_label("How to fix").is_some());
    assert!(harness.query_by_label("Notification settings…").is_none());

    // X11 raises no capture notification, whatever the desktop.
    let mut harness = strip(Backend::X11, true, &asked);
    harness.run();
    assert!(harness.query_by_label("How to fix").is_some());
    assert!(harness.query_by_label("Notification settings…").is_none());
}

#[test]
fn hiding_is_asked_of_the_window_and_the_direct_backend_shows_nothing() {
    let asked = std::cell::RefCell::new(None);
    let mut harness = strip(Backend::X11, false, &asked);
    harness.run();
    harness.get_by_label("Hide").click();
    harness.run();
    assert_eq!(*asked.borrow(), Some(Asked::Hide));

    let mut harness = strip(Backend::Evdev, true, &asked);
    harness.run();
    assert!(harness.query_by_label("How to fix").is_none());
    assert!(harness.query_by_label("Hide").is_none());
}
