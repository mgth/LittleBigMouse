//! The tray under Linux: a StatusNotifierItem over D-Bus (`ksni`, no GTK).

use std::sync::Arc;

use ksni::menu::StandardItem;
use ksni::{Category, MenuItem, ToolTip, TrayMethods};
use tokio::sync::mpsc::UnboundedSender;

use super::{escaped, follow, Action, Entry, Told, TrayModel};
use crate::api::{self, Call};
use crate::icons;

/// The model, as a StatusNotifierItem.
pub struct AgentTray(pub TrayModel);

impl ksni::Tray for AgentTray {
    fn id(&self) -> String {
        "LittleBigMouse".to_owned()
    }

    fn title(&self) -> String {
        "LittleBigMouse".to_owned()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        icons::badged(self.0.icon(), self.0.badge())
            .iter()
            .map(|p| ksni::Icon {
                width: p.width as i32,
                height: p.height as i32,
                data: p.argb.clone(),
            })
            .collect()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "LittleBigMouse".to_owned(),
            description: self.0.state().to_owned(),
            ..Default::default()
        }
    }

    /// C#: a click on the icon opens the window.
    fn activate(&mut self, _x: i32, _y: i32) {
        self.0.act(Action::Open);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        self.0
            .entries()
            .into_iter()
            .map(|entry| match entry {
                Entry::Action(action) => StandardItem {
                    label: action.label().to_owned(),
                    icon_name: action.icon().theme_name().unwrap_or_default().to_owned(),
                    icon_data: menu_png(action.icon()),
                    activate: Box::new(move |t: &mut AgentTray| t.0.act(action)),
                    ..Default::default()
                }
                .into(),
                Entry::Swap {
                    layout,
                    monitor,
                    source,
                    label,
                } => StandardItem {
                    label: escaped(&label, '_'),
                    icon_name: "video-display".to_owned(),
                    activate: Box::new(move |t: &mut AgentTray| {
                        t.0.swap(&layout, &monitor, &source)
                    }),
                    ..Default::default()
                }
                .into(),
                Entry::Separator => MenuItem::Separator,
            })
            .collect()
    }
}

/// The PNG a menu entry carries when the theme has no icon of that name (the logo): the
/// 32 px one, which the host shrinks for a menu at 100 % and keeps sharp at 200 %. An
/// entry with a name carries none, so that no host prefers our black over its theme.
fn menu_png(icon: crate::icons::MenuIcon) -> Vec<u8> {
    if icon.theme_name().is_some() {
        return Vec::new();
    }
    icon.pngs()
        .iter()
        .find(|&&(size, _)| size == 32)
        .map(|&(_, png)| png.to_vec())
        .unwrap_or_default()
}

/// Puts the tray up and keeps it on the agent's state until the agent goes. Without a
/// tray host (no StatusNotifierWatcher: a bare session, a test runner) it says so and
/// returns: the agent runs on without one.
///
/// The icon is registered when there is one to show and unregistered when the user hides
/// it, rather than being left in place as a passive item: hosts differ on what they do
/// with a passive item, and "hide the icon" has to mean the same thing everywhere.
pub async fn run(calls: UnboundedSender<Call>, open: Arc<dyn Fn() + Send + Sync>) {
    let (client, frames) = api::in_process();
    let (updates, mut pending) = tokio::sync::mpsc::unbounded_channel();
    let theirs = client.clone();
    let showing = async {
        let mut shown: Option<ksni::Handle<AgentTray>> = None;
        while let Some(told) = pending.recv().await {
            // Refused what a menu asked: the menu's tray says so, and stays.
            if matches!(told, Told::Refused(_)) {
                if let Some(handle) = &shown {
                    let _ = handle.update(|t: &mut AgentTray| t.0.told(&told)).await;
                }
                continue;
            }
            let mut model = TrayModel::new(calls.clone(), theirs.clone(), open.clone());
            model.told(&told);
            match (model.hidden(), shown.take()) {
                (true, Some(handle)) => handle.shutdown().await,
                (true, None) => {}
                (false, Some(handle)) => {
                    // The handle owns the model; hand it the new state rather than the
                    // one built here. A handle whose tray is gone answers None.
                    if handle
                        .update(|t: &mut AgentTray| t.0.told(&told))
                        .await
                        .is_none()
                    {
                        return;
                    }
                    shown = Some(handle);
                }
                (false, None) => match AgentTray(model).spawn().await {
                    Ok(handle) => shown = Some(handle),
                    Err(error) => {
                        eprintln!("[lbm-agent] no tray: {error}");
                        return;
                    }
                },
            }
        }
        if let Some(handle) = shown {
            handle.shutdown().await;
        }
    };
    let following = follow(&calls, client, frames, |told| updates.send(told).is_ok());
    tokio::select! {
        _ = showing => {}
        _ = following => {}
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use ksni::Tray;

    use super::*;

    #[test]
    fn the_menu_is_the_models() {
        let (model, mut calls, opened) = super::super::tests::model();
        let mut tray = AgentTray(model);
        let labels: Vec<String> = tray
            .menu()
            .iter()
            .map(|item| match item {
                MenuItem::Standard(s) => s.label.clone(),
                MenuItem::Separator => "-".to_owned(),
                _ => "?".to_owned(),
            })
            .collect();
        assert_eq!(labels, ["Open", "Start", "Stop", "Refresh", "-", "Exit"]);
        let icons: Vec<(String, bool)> = tray
            .menu()
            .iter()
            .filter_map(|item| match item {
                MenuItem::Standard(s) => Some((s.icon_name.clone(), !s.icon_data.is_empty())),
                _ => None,
            })
            .collect();
        assert_eq!(
            icons,
            [
                (String::new(), true),
                ("media-playback-start".to_owned(), false),
                ("media-playback-stop".to_owned(), false),
                ("view-refresh".to_owned(), false),
                ("application-exit".to_owned(), false),
            ],
            "a theme's icon where it has one, else ours"
        );
        let MenuItem::Standard(open) = &tray.menu()[0] else {
            panic!("an entry");
        };
        assert!(
            open.icon_data.starts_with(b"\x89PNG"),
            "a PNG, as DBusMenu wants"
        );

        let MenuItem::Standard(stop) = tray.menu().remove(2) else {
            panic!("an entry");
        };
        (stop.activate)(&mut tray);
        let (_, request) = calls.try_recv().unwrap().asked().expect("a request");
        assert_eq!(request, crate::api::Request::Stop);
        tray.activate(0, 0);
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert_eq!(tray.icon_pixmap().len(), 6);
    }

    #[test]
    fn a_swap_of_the_menu_asks_for_it() {
        let (mut model, mut calls, _) = super::super::tests::model();
        model.show(&serde_json::json!({ "LayoutId": "l", "SharedScreens": [{
            "Monitor": "DEL_1", "Name": "DELL", "Active": "here",
            "Sources": [{ "Id": "there", "Machine": "my_pc", "Selectable": true }]
        }]}));
        let mut tray = AgentTray(model);
        let swap = tray
            .menu()
            .into_iter()
            .find_map(|item| match item {
                MenuItem::Standard(s) if s.icon_name == "video-display" => Some(s),
                _ => None,
            })
            .expect("the swap");
        assert_eq!(swap.label, "Show my__pc on DELL");
        (swap.activate)(&mut tray);
        let (_, request) = calls.try_recv().unwrap().asked().expect("a request");
        assert_eq!(
            request,
            crate::api::Request::SetActiveSource {
                layout_id: "l".into(),
                monitor: "DEL_1".into(),
                source: "there".into(),
            }
        );
    }

    #[test]
    fn the_pixmaps_carry_the_badge() {
        let (mut model, _calls, _) = super::super::tests::model();
        model.show(&serde_json::json!({ "Engine": "Running" }));
        let plain = AgentTray(model).icon_pixmap();
        let (mut model, _calls, _) = super::super::tests::model();
        model.show(&serde_json::json!({ "Engine": "Running", "DrivenBy": "desk" }));
        let driven = AgentTray(model).icon_pixmap();
        assert_eq!(driven.len(), plain.len());
        assert_ne!(
            driven[0].data, plain[0].data,
            "the host is sent another icon"
        );
        assert_eq!(
            driven[5].data,
            icons::badged(icons::TrayIcon::On, icons::Badge::Driven)[5].argb
        );
    }
}
