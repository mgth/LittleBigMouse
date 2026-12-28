//! The tray — port of C#'s `TrayIconController`: `ksni` under Linux (no GTK), the
//! notification area (`Shell_NotifyIcon`) under Windows.
//!
//! The tray is a frontend like the others: it follows the agent's state through the
//! frontends' API and its menu sends the same requests (`Start`, `Stop`, `Refresh`,
//! `Quit`), in process instead of over the endpoint. The icon is the engine's state, as in
//! C#: on, off, dead, paused (the display asleep included). A click opens the frontend.
//!
//! The icon can also be asked not to be there at all: `HideTrayIcon` travels in the state
//! like everything else, and the platforms take the icon down and put it back rather than
//! grey it out — that is what the option meant in C#, where it set `Visible`.
//!
//! Multi-PC: the icon also says where the pointer is ([`Badge`]) — faded on a master
//! whose mouse and keyboard went to another machine, dotted on the machine they drive.
//! The tooltip says it too, but reading it takes the pointer onto the icon, which is
//! where it is not while the other machine has it. The badge changes with the state the
//! crossing publishes: nothing is polled.
//!
//! Under Windows the tray is also where the update check speaks (`crate::update`): its
//! menu has "Check for update", and what the check finds comes as a notice, a click on
//! which carries on (install, or open the release page).
//!
//! [`TrayModel`] is all of that; `linux` and `windows` only draw it.

use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::api::{self, Call, Request};
use crate::icons::{Badge, MenuIcon, TrayIcon};
use crate::update::{self, Notice};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::run;
#[cfg(windows)]
pub use windows::run;

/// What the menu does (C#'s `TrayMenu`; "Check for update" under Windows only, where
/// there is a check).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Start,
    Stop,
    Refresh,
    CheckForUpdate,
    Exit,
}

impl Action {
    /// The menu, in order; `None` is a separator.
    #[cfg(not(windows))]
    pub const MENU: &[Option<Action>] = &[
        Some(Action::Open),
        Some(Action::Start),
        Some(Action::Stop),
        Some(Action::Refresh),
        None,
        Some(Action::Exit),
    ];
    /// The menu, in order; `None` is a separator.
    #[cfg(windows)]
    pub const MENU: &[Option<Action>] = &[
        Some(Action::Open),
        Some(Action::Start),
        Some(Action::Stop),
        Some(Action::Refresh),
        None,
        Some(Action::CheckForUpdate),
        Some(Action::Exit),
    ];

    pub fn label(self) -> &'static str {
        match self {
            Action::Open => "Open",
            Action::Start => "Start",
            Action::Stop => "Stop",
            Action::Refresh => "Refresh",
            Action::CheckForUpdate => "Check for update",
            Action::Exit => "Exit",
        }
    }

    /// Its pictogram, the UI's for the same thing: Start and Stop are the toolbar's
    /// buttons, Refresh its reload, Open the application's logo.
    pub fn icon(self) -> MenuIcon {
        match self {
            Action::Open => MenuIcon::Logo,
            Action::Start => MenuIcon::Start,
            Action::Stop => MenuIcon::Stop,
            Action::Refresh => MenuIcon::Refresh,
            Action::CheckForUpdate => MenuIcon::Update,
            Action::Exit => MenuIcon::Exit,
        }
    }

    /// The request it sends; `None` for Open, which launches the frontend instead, and
    /// for Check for update, which goes to the update check.
    fn method(self) -> Option<&'static str> {
        match self {
            Action::Open | Action::CheckForUpdate => None,
            Action::Start => Some("Start"),
            Action::Stop => Some("Stop"),
            Action::Refresh => Some("Refresh"),
            Action::Exit => Some("Quit"),
        }
    }
}

/// An entry of the menu as shown now: the fixed actions, with the swaps of the shared
/// screens before the last group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Action(Action),
    /// Makes the shared screen `monitor` of the layout `layout` show `source`
    /// (`SetActiveSource`). `label` is plain text: machine and screen names are the
    /// user's, and each platform escapes what its menus read as an access key.
    Swap {
        layout: String,
        monitor: String,
        source: String,
        label: String,
    },
    Separator,
}

/// What the tray shows and where its clicks go.
pub struct TrayModel {
    icon: TrayIcon,
    /// Where the multi-PC pointer is, over the engine's state.
    badge: Badge,
    /// The engine's state in words, for the tooltip.
    state: String,
    /// The user asked for no icon at all.
    hidden: bool,
    calls: UnboundedSender<Call>,
    /// Where the answers to the tray's requests go (read by [`follow`], which ignores
    /// them).
    client: api::Client,
    next_id: u64,
    open: Arc<dyn Fn() + Send + Sync>,
    /// The update check, where there is one.
    updates: Option<UnboundedSender<update::Command>>,
    /// The check's notice waiting to be shown.
    notice: Option<Notice>,
    /// The last notice shown is on screen, until the shell says it is gone.
    on_screen: bool,
    /// What a click on the notice last shown does.
    clicked: Option<update::Command>,
    /// The swaps the shared screens offer, in menu order.
    swaps: Vec<Entry>,
    /// Why the agent refused what the menu last asked, until something else is asked.
    refusal: Option<String>,
    /// The outputs that may still be off (`OutputsStillOff`), said after [`Self::state`].
    still_off: Vec<lbm_ipc::displays::StillOff>,
    /// The refusal is still to be shown as a notice. Beside the check's, which it must
    /// not replace, and only as long as the refusal is said at all.
    refusal_due: bool,
    /// What the notices displayed in this run told ([`Notice::shown`]): an automatic
    /// notice telling it again is not shown.
    told: Vec<update::Command>,
    /// The notice the shell accepted, until it is displayed: Windows may queue a
    /// balloon (the user away, quiet hours) and drop it unseen. Its acknowledgement is
    /// sent once it is.
    unseen: Option<Notice>,
}

impl TrayModel {
    /// A tray sending its requests into `calls` as `client`, opening the frontend with
    /// `open`.
    pub fn new(
        calls: UnboundedSender<Call>,
        client: api::Client,
        open: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        TrayModel {
            icon: TrayIcon::Dead,
            badge: Badge::None,
            state: "Starting".to_owned(),
            hidden: false,
            calls,
            client,
            next_id: 0,
            open,
            updates: None,
            notice: None,
            on_screen: false,
            clicked: None,
            swaps: Vec::new(),
            refusal: None,
            still_off: Vec::new(),
            refusal_due: false,
            told: Vec::new(),
            unseen: None,
        }
    }

    /// The tray of an agent that checks for updates: its menu's entry and its notices'
    /// clicks go to `updates`.
    pub fn with_updates(mut self, updates: UnboundedSender<update::Command>) -> Self {
        self.updates = Some(updates);
        self
    }

    /// The update check has something to say: kept until the platform shows it.
    pub fn tell(&mut self, notice: Notice) {
        if notice.automatic && notice.shown.as_ref().is_some_and(|s| self.told.contains(s)) {
            return;
        }
        self.notice = Some(notice);
    }

    /// The notice to show now, if any. One balloon at a time: the shell says a click
    /// on the icon's balloon, not on which, and Windows may keep one on screen for
    /// minutes or queue it. So the next waits until the one shown is clicked or gone
    /// ([`TrayModel::notice_gone`]), however long that takes: a click always does what
    /// the balloon it lands on says. Should the shell never say so, the notice waits
    /// for the agent's next start; it was never acknowledged, so the check tells it
    /// again then.
    ///
    /// A refusal goes before what the check found: it is about what was just asked.
    ///
    /// A notice taken changes nothing until the platform hands it to
    /// [`TrayModel::notice_shown`]: one it could not show leaves the click of the one
    /// before in place.
    pub fn next_notice(&mut self) -> Option<Notice> {
        if self.on_screen {
            return None;
        }
        let due = std::mem::take(&mut self.refusal_due);
        if let Some(why) = self.refusal.as_ref().filter(|_| due) {
            return Some(Notice {
                title: "LittleBigMouse".to_owned(),
                text: refused(why),
                click: None,
                shown: None,
                automatic: false,
                warning: true,
            });
        }
        self.notice.take()
    }

    /// The shell accepted `notice`: a click on the icon's balloon now does what it
    /// says, and the next notice waits for this one to end. The check hears it was told
    /// only once it is displayed ([`TrayModel::notice_displayed`]). Not called for a
    /// notice the shell refused, which the check then tells again at a later time.
    pub fn notice_shown(&mut self, notice: Notice) {
        self.clicked = notice.click.clone();
        self.unseen = Some(notice);
        self.on_screen = true;
    }

    /// The notice the shell accepted is on screen (`NIN_BALLOONSHOW`): the check
    /// hears it was told, once. An automatic notice telling the same (the same version
    /// offered, the same major announced), waiting behind it or arriving later, goes: a
    /// daily check tells again a notice the shell held queued (the session left running
    /// over a weekend), maybe with a newer 7.x or a re-uploaded installer, and the user
    /// would otherwise see it twice.
    pub fn notice_displayed(&mut self) {
        let Some(shown) = self.unseen.take().and_then(|displayed| displayed.shown) else {
            return;
        };
        if self
            .notice
            .as_ref()
            .is_some_and(|n| n.automatic && n.shown.as_ref() == Some(&shown))
        {
            self.notice = None;
        }
        if !self.told.contains(&shown) {
            self.told.push(shown.clone());
        }
        if let Some(updates) = &self.updates {
            let _ = updates.send(shown);
        }
    }

    /// The notice last shown was clicked: it was seen, it is gone, and its click is
    /// done, once.
    pub fn notice_clicked(&mut self) {
        self.notice_displayed();
        self.on_screen = false;
        if let (Some(command), Some(updates)) = (self.clicked.take(), &self.updates) {
            let _ = updates.send(command);
        }
    }

    /// The notice last shown left the screen unclicked (timed out, closed, or the shell
    /// restarted): the next may be shown.
    pub fn notice_gone(&mut self) {
        self.on_screen = false;
        // Ended without NIN_BALLOONSHOW: queued and dropped unseen, so not told.
        self.unseen = None;
    }

    /// A menu entry (or a click on the icon: Open).
    pub fn act(&mut self, action: Action) {
        if action == Action::CheckForUpdate {
            if let Some(updates) = &self.updates {
                let _ = updates.send(update::Command::Check);
            }
            return;
        }
        let Some(method) = action.method() else {
            (self.open)();
            return;
        };
        let request: Request =
            serde_json::from_value(json!({ "Method": method })).expect("a method of the API");
        self.refusal = None;
        // The subscription is id 0: the tray's requests count from 1.
        self.next_id += 1;
        let _ = self.calls.send(Call::Asked {
            id: self.next_id,
            request,
            client: self.client.clone(),
        });
    }

    /// The menu, in order.
    pub fn entries(&self) -> Vec<Entry> {
        let mut entries = Vec::new();
        let mut swaps = Some(&self.swaps).filter(|s| !s.is_empty());
        for entry in Action::MENU {
            match entry {
                Some(action) => entries.push(Entry::Action(*action)),
                None => {
                    // Between the engine's group and the last one.
                    if let Some(swaps) = swaps.take() {
                        entries.push(Entry::Separator);
                        entries.extend(swaps.iter().cloned());
                    }
                    entries.push(Entry::Separator);
                }
            }
        }
        entries
    }

    /// A swap was chosen: the shared screen `monitor` of the layout `layout` is to show
    /// `source`. The layout is the one the entry was made for: the agent refuses it when
    /// the displays have changed while the menu was open.
    pub fn swap(&mut self, layout: &str, monitor: &str, source: &str) {
        let request: Request = serde_json::from_value(json!({
            "Method": "SetActiveSource",
            "LayoutId": layout,
            "Monitor": monitor,
            "Source": source,
        }))
        .expect("a request of the API");
        self.refusal = None;
        self.next_id += 1;
        let _ = self.calls.send(Call::Asked {
            id: self.next_id,
            request,
            client: self.client.clone(),
        });
    }

    /// Shows a state of the agent (a `Snapshot`, as the API sends it).
    pub fn show(&mut self, state: &Value) {
        let shared: Vec<api::SharedScreen> =
            serde_json::from_value(state["SharedScreens"].clone()).unwrap_or_default();
        let swaps = state["LayoutId"]
            .as_str()
            .map(|layout| swaps(layout, &shared))
            .unwrap_or_default();
        if swaps != self.swaps {
            // What was refused may be done since, from the window, or be possible now.
            self.refusal = None;
        }
        self.swaps = swaps;
        // Absent means "not hidden": a state from an agent holding no layout yet has no
        // app options to report, and starting invisible would be the worse guess.
        self.hidden = state["HideTrayIcon"] == true;
        let engine = state["Engine"].as_str().unwrap_or("Dead");
        let suspended = state["Suspended"] == true;
        self.icon = TrayIcon::for_state(engine, suspended);
        self.state = match (engine, suspended) {
            (_, true) => "The display is off",
            ("Running", _) => "Running",
            ("Stopped", _) => "Stopped",
            ("Paused", _) => "Paused (an excluded application has the focus)",
            _ => "No hook",
        }
        .to_owned();
        // Multi-PC: the cursor alone says where the keyboard goes, and it may be on a
        // screen nobody is looking at.
        let away = state["DrivenMachine"].as_str();
        let driven_by = state["DrivenBy"].as_str();
        if let Some(machine) = away {
            self.state = format!("{} · mouse and keyboard on {machine}", self.state);
        }
        if let Some(master) = driven_by {
            self.state = format!("{} · driven by {master}", self.state);
        }
        // Gone from here wins: a machine both driven and driving another has handed
        // the pointer it was given on.
        self.badge = match (away, driven_by) {
            (Some(_), _) => Badge::Away,
            (None, Some(_)) => Badge::Driven,
            (None, None) => Badge::None,
        };
        if state["PointerLocked"] == true {
            self.state = format!("{} · pointer locked", self.state);
        }
        // Multi-PC: a remote where Windows drops what this machine sends. Its pointer
        // stood still and this one came back: the user deserves to know why.
        for remote in state["InjectionBlocked"].as_array().into_iter().flatten() {
            let name = remote["Name"].as_str().unwrap_or("a remote");
            // Elevation is advised only for an integrity difference the remote saw.
            let elevated = remote.get("Cause").is_none_or(|cause| cause == "Integrity");
            self.state = format!("{}\n{}", self.state, injection_blocked(name, elevated));
        }
        // Another sharing tool moves the pointer whatever this engine does: said here,
        // where a user looks when the mouse leaves the screen with LittleBigMouse stopped.
        let running: Vec<lbm_ipc::sharing::Running> =
            serde_json::from_value(state["InputSharing"].clone()).unwrap_or_default();
        for warning in lbm_ipc::sharing::warnings(&running) {
            self.state = format!("{}\n{warning}", self.state);
        }
        // A swap is answered before the monitor is switched: how that went is here.
        for failure in state["InputSwitchFailures"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let name = shared
                .iter()
                .find(|s| failure["Monitor"] == s.monitor.as_str())
                .map_or("a screen", |s| s.name.as_str());
            let why = failure["Error"].as_str().unwrap_or("no reason given");
            self.state = format!("{}\n{name} could not be switched: {why}", self.state);
        }
        // Nor did turning the option off wait for the outputs it has attached again.
        self.still_off =
            serde_json::from_value(state["OutputsStillOff"].clone()).unwrap_or_default();
    }

    /// The agent refused what the menu asked, for `why`: said under the state, and as a
    /// notice where the tray shows some.
    pub fn refuse(&mut self, why: &str) {
        eprintln!("[lbm-agent] tray: {}", refused(why));
        self.refusal = Some(why.to_owned());
        self.refusal_due = true;
    }

    pub fn icon(&self) -> TrayIcon {
        self.icon
    }

    /// Where the multi-PC pointer is, drawn over [`Self::icon`].
    pub fn badge(&self) -> Badge {
        self.badge
    }

    /// The engine's state in words, and all there is to say.
    pub fn state(&self) -> String {
        let mut state = self.state.clone();
        for output in &self.still_off {
            state = format!("{state}\n{}", output.text());
        }
        match &self.refusal {
            Some(why) => format!("{state}\n{}", refused(why)),
            None => state,
        }
    }

    /// [`Self::state`] for a tooltip cut after `room` UTF-16 units (Windows): an output that
    /// may be off comes first, in one line that sends to the window for the rest.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn tip(&self, room: usize) -> String {
        let first = match self.still_off.as_slice() {
            [] => return self.state(),
            [off] => {
                let machine = off.machine.as_deref().unwrap_or("this machine");
                let screen = &off.screen;
                let whole = format!(
                    "The output of {machine} to {screen} may be off: select {screen} in the \
                     window"
                );
                if whole.encode_utf16().count() <= room {
                    whole
                } else {
                    "An output may be off: select its screen in the window".to_owned()
                }
            }
            several => format!(
                "{} outputs may be off: select their screens in the window",
                several.len()
            ),
        };
        match &self.refusal {
            Some(why) => format!("{first}\n{}\n{}", self.state, refused(why)),
            None => format!("{first}\n{}", self.state),
        }
    }

    /// Whether the user asked for no icon (C#'s `HideTrayIcon`).
    pub fn hidden(&self) -> bool {
        self.hidden
    }
}

/// What the agent tells its tray.
#[derive(Clone, Debug, PartialEq)]
pub enum Told {
    /// Its state (a `Snapshot`).
    State(Value),
    /// Why it refused what the menu asked.
    Refused(String),
    /// It did what the menu asked: an earlier refusal is no longer said.
    Done,
}

impl TrayModel {
    /// Takes what the agent told.
    pub fn told(&mut self, told: &Told) {
        match told {
            Told::State(state) => self.show(state),
            Told::Refused(why) => self.refuse(why),
            // Cleared when it was asked: only the tooltip is to be drawn again.
            Told::Done => {}
        }
    }
}

/// Subscribes `client` to the agent and hands what it tells to `show`, until the agent goes
/// or `show` says the tray is gone.
pub async fn follow(
    calls: &UnboundedSender<Call>,
    client: api::Client,
    mut frames: UnboundedReceiver<String>,
    mut show: impl FnMut(Told) -> bool,
) {
    let subscribed = calls.send(Call::Asked {
        id: 0,
        request: Request::Subscribe,
        client,
    });
    if subscribed.is_err() {
        return;
    }
    while let Some(frame) = frames.recv().await {
        let Ok(mut frame) = serde_json::from_str::<Value>(&frame) else {
            continue;
        };
        let told = if frame["Event"] == "State" {
            Told::State(frame["State"].take())
        } else if frame["Id"] == 0 {
            Told::State(frame["Result"].take())
        } else if let Some(why) = frame["Error"].as_str() {
            Told::Refused(why.to_owned())
        } else if frame["Id"].is_u64() {
            Told::Done
        } else {
            continue;
        };
        if !show(told) {
            return;
        }
    }
}

/// One swap per shared screen and source it can show and does not: "Show laptop on DELL
/// U2723QE". Two of the same name (twin panels, machines called the same) are told apart by
/// what identifies them.
fn swaps(layout: &str, shared: &[api::SharedScreen]) -> Vec<Entry> {
    let mut offered: Vec<(&api::SharedScreen, &api::ScreenSource, String)> = shared
        .iter()
        .flat_map(|screen| {
            screen
                .sources
                .iter()
                .filter(|s| s.selectable && Some(&s.id) != screen.active.as_ref())
                .map(move |s| {
                    let machine = s.machine.as_deref().unwrap_or("this machine");
                    (screen, s, format!("Show {machine} on {}", screen.name))
                })
        })
        .collect();
    let by_panel: fn(&api::SharedScreen, &api::ScreenSource) -> String = |p, _| p.monitor.clone();
    for detail in [by_panel, |_, s| s.id.clone()] {
        let labels: Vec<String> = offered.iter().map(|(_, _, l)| l.clone()).collect();
        for (screen, source, label) in &mut offered {
            if labels.iter().filter(|l| *l == label).count() > 1 {
                *label = format!("{label} ({})", detail(screen, source));
            }
        }
    }
    offered
        .into_iter()
        .map(|(screen, source, label)| Entry::Swap {
            layout: layout.to_owned(),
            monitor: screen.monitor.clone(),
            source: source.id.clone(),
            label,
        })
        .collect()
}

/// `label` for a menu that takes `key` before a character as its access key: doubled, it
/// is the character itself.
fn escaped(label: &str, key: char) -> String {
    label.replace(key, &format!("{key}{key}"))
}

fn refused(why: &str) -> String {
    format!("Refused: {why}")
}

/// What the user is told about a remote where Windows drops the input this machine sends:
/// `elevated` when the remote saw a window of a higher integrity level in front, the only
/// case where running it elevated is the way out.
pub fn injection_blocked(name: &str, elevated: bool) -> String {
    if elevated {
        format!(
            "Windows blocks the mouse and keyboard on {name}: an elevated window has the \
             focus (turn on \"Start with elevated privileges\" there)"
        )
    } else {
        format!(
            "Windows blocks the mouse and keyboard on {name} for now (a secure desktop, such \
             as a UAC prompt or the lock screen, may be showing there)"
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    pub(super) fn model() -> (TrayModel, UnboundedReceiver<Call>, Arc<AtomicU32>) {
        let (calls, calls_rx) = tokio::sync::mpsc::unbounded_channel();
        let (client, _frames) = api::in_process();
        let opened = Arc::new(AtomicU32::new(0));
        let counter = opened.clone();
        let open = Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        (TrayModel::new(calls, client, open), calls_rx, opened)
    }

    #[test]
    fn each_shared_screen_offers_to_show_the_machines_it_does_not() {
        let (mut tray, mut calls, _) = model();
        let fixed: Vec<Entry> = tray.entries();
        assert!(
            !fixed.iter().any(|e| matches!(e, Entry::Swap { .. })),
            "nothing to swap without a shared screen"
        );
        tray.show(&json!({
            "Engine": "Running",
            "LayoutId": "layout-1",
            "SharedScreens": [{
                "Monitor": "SAM_ODYSSEY",
                "Name": "Odyssey G9",
                "Active": "DP-1",
                "Sources": [
                    { "Id": "DP-1", "Selectable": true },
                    { "Id": "HDMI-1@b45a", "Machine": "workstation", "Selectable": true },
                    { "Id": "HDMI-2@c3d4", "Machine": "laptop", "Selectable": true },
                    { "Id": "DP-9@e5f6", "Machine": "asleep", "Selectable": false }
                ]
            }, {
                "Monitor": "PHL_272B",
                "Name": "Philips 272B",
                "Active": "HDMI-1@b45a",
                "Sources": [
                    { "Id": "DP-2", "Selectable": true },
                    { "Id": "HDMI-1@b45a", "Machine": "workstation", "Selectable": true }
                ]
            }]
        }));
        let labels: Vec<String> = tray
            .entries()
            .iter()
            .map(|e| match e {
                Entry::Action(a) => a.label().to_owned(),
                Entry::Swap { label, .. } => label.clone(),
                Entry::Separator => "-".to_owned(),
            })
            .collect();
        let mut want = vec![
            "Open",
            "Start",
            "Stop",
            "Refresh",
            "-",
            "Show workstation on Odyssey G9",
            "Show laptop on Odyssey G9",
            "Show this machine on Philips 272B",
            "-",
        ];
        if cfg!(windows) {
            want.push("Check for update");
        }
        want.push("Exit");
        assert_eq!(labels, want);
        tray.swap("layout-1", "PHL_272B", "DP-2");
        let (_, request) = calls.try_recv().unwrap().asked().expect("a request");
        assert_eq!(
            request,
            Request::SetActiveSource {
                layout_id: "layout-1".into(),
                monitor: "PHL_272B".into(),
                source: "DP-2".into(),
            }
        );
        // The screens no longer shared, the entries go.
        tray.show(&json!({ "Engine": "Running", "LayoutId": "layout-1" }));
        assert_eq!(tray.entries(), fixed);
    }

    fn swap_labels(tray: &TrayModel) -> Vec<String> {
        tray.entries()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Swap { label, .. } => Some(label),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn swaps_of_the_same_name_are_told_apart() {
        let screen = |monitor: &str, sources: Value| json!({ "Monitor": monitor, "Name": "DELL", "Active": "here", "Sources": sources });
        let from = |id: &str| json!({ "Id": id, "Machine": "laptop", "Selectable": true });
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "LayoutId": "l", "SharedScreens": [
            screen("DEL_1", json!([from("a")])),
            screen("DEL_2", json!([from("b"), from("c")])),
        ]}));
        assert_eq!(
            swap_labels(&tray),
            [
                "Show laptop on DELL (DEL_1)",
                "Show laptop on DELL (DEL_2) (b)",
                "Show laptop on DELL (DEL_2) (c)",
            ]
        );
    }

    #[test]
    fn a_refusal_is_said_until_something_else_is_asked() {
        let (mut tray, _calls, _) = model();
        let running = json!({ "Engine": "Running" });
        tray.show(&running);
        tray.told(&Told::Refused("A network remote is busy.".into()));
        let said = "Running\nRefused: A network remote is busy.";
        assert_eq!(tray.state(), said);
        tray.show(&running);
        assert_eq!(tray.state(), said, "a new state keeps it");
        let notice = tray.next_notice().expect("a notice");
        assert!(notice.warning);
        assert_eq!(notice.text, "Refused: A network remote is busy.");
        assert_eq!(tray.next_notice(), None, "shown once");
        // Behind a balloon still on screen: neither the refusal nor what the check found
        // takes the place of the other.
        let found = Notice {
            title: "found".into(),
            ..notice.clone()
        };
        tray.notice_shown(notice);
        tray.tell(found.clone());
        tray.refuse("behind");
        assert_eq!(tray.next_notice(), None);
        tray.notice_gone();
        let behind = tray.next_notice().expect("the refusal");
        assert_eq!(behind.text, "Refused: behind");
        assert_eq!(tray.next_notice(), Some(found));
        // No longer said, a refusal still waiting is not shown either.
        tray.refuse("past");
        tray.swap("l", "DEL_1", "a");
        assert_eq!(tray.next_notice(), None);
        // Asked again: only the last refusal is said, whatever came between.
        tray.swap("l", "DEL_1", "a");
        assert_eq!(tray.state(), "Running");
        tray.told(&Told::Refused("one".into()));
        tray.told(&Told::Refused("two".into()));
        assert_eq!(tray.state(), "Running\nRefused: two");
        // The screens change hands, from the window say: what was refused is past.
        tray.show(
            &json!({ "Engine": "Running", "LayoutId": "l", "SharedScreens": [{
                "Monitor": "DEL_1", "Name": "DELL", "Active": "here",
                "Sources": [{ "Id": "a", "Selectable": true }]
            }]}),
        );
        assert_eq!(tray.state(), "Running");
    }

    #[test]
    fn a_switch_that_failed_afterwards_is_said_too() {
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Stopped", "LayoutId": "l",
        "SharedScreens": [{ "Monitor": "DEL_1", "Name": "DELL", "Sources": [] }],
        "InputSwitchFailures": [
            { "Monitor": "DEL_1", "Source": "a", "Value": 17, "Error": "no DDC/CI" }
        ]}));
        assert_eq!(
            tray.state(),
            "Stopped\nDELL could not be switched: no DDC/CI"
        );
    }

    #[test]
    fn an_output_that_may_still_be_off_is_said_with_what_to_do() {
        let (mut tray, _calls, _) = model();
        tray.show(
            &json!({ "Engine": "Stopped", "LayoutId": "l", "OutputsStillOff": [
                { "Monitor": "DEL_1", "Screen": "DELL", "Source": "a", "Machine": "laptop",
                  "Error": "the link to it was lost before it answered" }
            ]}),
        );
        assert_eq!(
            tray.state(),
            "Stopped\nThe output of laptop to DELL may still be off: the link to it was lost \
             before it answered. With laptop linked, turn \"Detach from the machine it does \
             not show\" on and off again, or turn the screen on in the display settings of \
             laptop."
        );
    }

    #[test]
    fn a_short_tooltip_says_first_that_an_output_may_be_off() {
        const ROOM: usize = 110;
        let off = |screen: &str| {
            json!({ "Monitor": "DEL_1", "Screen": screen, "Source": "a", "Machine": "laptop",
                    "Error": "the link to it was lost before it answered" })
        };
        let tip = |off: Vec<Value>| {
            let (mut tray, _calls, _) = model();
            tray.show(
                &json!({ "Engine": "Running", "LayoutId": "l", "OutputsStillOff": off,
                "InjectionBlocked": [{ "Name": "tower" }] }),
            );
            let tip = tray.tip(ROOM);
            let (first, rest) = tip.split_once('\n').unwrap();
            assert!(first.encode_utf16().count() <= ROOM, "{first}");
            assert!(rest.starts_with("Running\nWindows blocks"), "{rest}");
            first.to_owned()
        };
        assert_eq!(
            tip(vec![off("DELL")]),
            "The output of laptop to DELL may be off: select DELL in the window"
        );
        assert_eq!(
            tip(vec![off(&"é".repeat(60))]),
            "An output may be off: select its screen in the window"
        );
        assert_eq!(
            tip(vec![off("DELL"), off("LG")]),
            "2 outputs may be off: select their screens in the window"
        );
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Running", "LayoutId": "l" }));
        assert_eq!(tray.tip(ROOM), tray.state());
    }

    #[test]
    fn an_access_key_in_a_name_is_shown_as_it_is() {
        assert_eq!(escaped("Show my_pc on R&D", '_'), "Show my__pc on R&D");
        assert_eq!(escaped("Show my_pc on R&D", '&'), "Show my_pc on R&&D");
    }

    #[tokio::test]
    async fn the_agents_refusals_reach_the_tray() {
        let (calls, _asked) = tokio::sync::mpsc::unbounded_channel();
        let (client, _) = api::in_process();
        let (frames, theirs) = tokio::sync::mpsc::unbounded_channel();
        for frame in [
            json!({ "Id": 0, "Result": { "Engine": "Running" } }),
            json!({ "Id": 1, "Result": null }),
            json!({ "Id": 2, "Error": "no" }),
        ] {
            frames.send(frame.to_string()).unwrap();
        }
        drop(frames);
        let mut told = Vec::new();
        follow(&calls, client, theirs, |t| {
            told.push(t);
            true
        })
        .await;
        assert_eq!(
            told,
            [
                Told::State(json!({ "Engine": "Running" })),
                Told::Done,
                Told::Refused("no".into())
            ]
        );
    }

    #[test]
    fn the_menu_drives_the_agent_as_a_frontend_would() {
        let (mut tray, mut calls, opened) = model();
        for action in [Action::Start, Action::Stop, Action::Refresh, Action::Exit] {
            tray.act(action);
        }
        let sent: Vec<(u64, Request)> =
            std::iter::from_fn(|| calls.try_recv().ok().and_then(Call::asked)).collect();
        assert_eq!(
            sent,
            [
                (
                    1,
                    Request::Start {
                        keep_layout: false,
                        layout_id: None,
                        document: None,
                    },
                ),
                (2, Request::Stop),
                (3, Request::Refresh),
                (4, Request::Quit)
            ]
        );
        tray.act(Action::Open);
        assert_eq!(opened.load(Ordering::Relaxed), 1);
        assert!(calls.try_recv().is_err(), "Open asks the agent nothing");
    }

    #[test]
    fn every_entry_has_an_icon_of_its_own() {
        let icons: Vec<MenuIcon> = Action::MENU.iter().flatten().map(|a| a.icon()).collect();
        let mut expected = vec![
            MenuIcon::Logo,
            MenuIcon::Start,
            MenuIcon::Stop,
            MenuIcon::Refresh,
        ];
        if cfg!(windows) {
            expected.push(MenuIcon::Update);
        }
        expected.push(MenuIcon::Exit);
        assert_eq!(icons, expected);
    }

    #[test]
    fn check_for_update_is_offered_only_where_there_is_a_check() {
        assert_eq!(
            Action::MENU.contains(&Some(Action::CheckForUpdate)),
            cfg!(windows),
            "the package manager owns updates off Windows"
        );
    }

    /// A release as the check would offer it.
    fn release(version: &str) -> update::Release {
        let download = "https://github.com/mgth/LittleBigMouse/releases/download";
        update::Release {
            version: version.parse().unwrap(),
            page: format!("https://github.com/mgth/LittleBigMouse/releases/tag/lbm-{version}"),
            installer: format!("{download}/lbm-{version}/LittleBigMouse_{version}.exe"),
            file_name: format!("LittleBigMouse_{version}.exe"),
            size: 1,
        }
    }

    #[test]
    fn the_update_entry_and_notices_drive_the_update_check() {
        let (tray, mut calls, opened) = model();
        let (updates, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let mut tray = tray.with_updates(updates);

        tray.act(Action::CheckForUpdate);
        assert_eq!(commands.try_recv().ok(), Some(update::Command::Check));
        assert!(calls.try_recv().is_err(), "the agent is not asked");
        assert_eq!(opened.load(Ordering::Relaxed), 0, "nor the frontend opened");

        // A notice shown, then clicked: what it says it does is done, once.
        let offered = release("6.0.1");
        tray.tell(Notice {
            title: "Little Big Mouse 6.0.1 is available".to_owned(),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(offered.clone())),
            shown: Some(update::Command::Offered(offered.version.clone())),
            automatic: false,
        });
        let shown = show(&mut tray);
        assert_eq!(shown.title, "Little Big Mouse 6.0.1 is available");
        assert_eq!(tray.next_notice(), None, "shown once");
        assert!(commands.try_recv().is_err(), "taken, not shown yet");
        tray.notice_clicked();
        assert!(
            commands.try_recv().is_err(),
            "no click before it is on screen"
        );
        tray.notice_shown(shown);
        assert!(
            commands.try_recv().is_err(),
            "accepted by the shell, maybe queued: not told yet"
        );
        tray.notice_displayed();
        tray.notice_displayed();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Offered(offered.version.clone())),
            "displayed: the check hears it was told"
        );
        assert!(commands.try_recv().is_err(), "once");
        tray.notice_clicked();
        tray.notice_clicked();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Install(offered.clone()))
        );
        assert!(commands.try_recv().is_err(), "one click, one install");

        // A notice that leads nowhere: its click does nothing.
        tray.tell(Notice {
            title: "Little Big Mouse is up to date".to_owned(),
            text: "Version 6.0.1".to_owned(),
            warning: false,
            click: None,
            shown: None,
            automatic: false,
        });
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.notice_clicked();
        assert!(commands.try_recv().is_err());

        // An announcement shown: acknowledged.
        let page = "https://github.com/mgth/LittleBigMouse/releases/tag/lbm-7.0.0";
        tray.tell(Notice {
            title: "Little Big Mouse 7.0.0 exists".to_owned(),
            text: "A new major version.".to_owned(),
            warning: false,
            click: Some(update::Command::Open(page.to_owned())),
            shown: Some(update::Command::Announced(7)),
            automatic: false,
        });
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.notice_displayed();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Announced(7))
        );

        // An offer comes while the announcement is on screen: it waits, so that a click
        // on the announcement, however late the shell says it, still opens its page.
        tray.tell(Notice {
            title: "Little Big Mouse 6.0.2 is available".to_owned(),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(release("6.0.2"))),
            shown: Some(update::Command::Offered(release("6.0.2").version)),
            automatic: false,
        });
        // However long it stays: minutes, if the user set notifications to last.
        for _ in 0..3 {
            assert_eq!(
                tray.next_notice(),
                None,
                "held while the announcement is up"
            );
        }
        tray.notice_clicked();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Open(page.to_owned())),
            "the click of the balloon that was on screen"
        );
        let notice = show(&mut tray);
        assert_eq!(notice.title, "Little Big Mouse 6.0.2 is available");
        tray.notice_shown(notice);
        tray.notice_displayed();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Offered(release("6.0.2").version))
        );

        // Queued by the shell and dropped before it was displayed (the user away, the
        // session ended): not told, so the check offers it again.
        tray.notice_gone();
        tray.tell(Notice {
            title: "Little Big Mouse 6.0.4 is available".to_owned(),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(release("6.0.4"))),
            shown: Some(update::Command::Offered(release("6.0.4").version)),
            automatic: false,
        });
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.notice_gone();
        tray.notice_displayed();
        assert!(commands.try_recv().is_err(), "never displayed, never told");

        // Queued over a weekend, told again by the next daily check: once displayed,
        // the copy waiting behind it goes. A different notice stays.
        let offer = |version: &str| Notice {
            title: format!("Little Big Mouse {version} is available"),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(release(version))),
            shown: Some(update::Command::Offered(release(version).version)),
            automatic: true,
        };
        tray.tell(offer("6.0.4"));
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.tell(offer("6.0.4"));
        tray.notice_displayed();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Offered(release("6.0.4").version))
        );
        tray.notice_gone();
        assert_eq!(tray.next_notice(), None, "the copy went");
        tray.tell(offer("6.0.5"));
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.tell(Notice {
            title: "Little Big Mouse is up to date".to_owned(),
            text: "Version 6.0.0".to_owned(),
            warning: false,
            click: None,
            shown: None,
            automatic: false,
        });
        tray.notice_displayed();
        let _ = commands.try_recv();
        tray.notice_gone();
        assert_eq!(
            show(&mut tray).title,
            "Little Big Mouse is up to date",
            "another notice is kept"
        );
        // A copy behind a balloon dropped unseen is kept: it was never displayed.
        tray.tell(offer("6.0.6"));
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.tell(offer("6.0.6"));
        tray.notice_gone();
        assert_eq!(show(&mut tray), offer("6.0.6"));

        // A click proves it was displayed, whatever the shell said before.
        tray.tell(Notice {
            title: "Little Big Mouse 6.0.4 is available".to_owned(),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(release("6.0.4"))),
            shown: Some(update::Command::Offered(release("6.0.4").version)),
            automatic: false,
        });
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.notice_clicked();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Offered(release("6.0.4").version))
        );
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Install(release("6.0.4")))
        );

        // Gone unclicked: the next is shown at once.
        tray.notice_gone();
        tray.tell(Notice {
            title: "Little Big Mouse is up to date".to_owned(),
            text: "Version 6.0.1".to_owned(),
            warning: false,
            click: None,
            shown: None,
            automatic: false,
        });
        let notice = show(&mut tray);
        tray.notice_shown(notice);

        // A notice the shell refuses leaves the click before it in place.
        tray.tell(Notice {
            title: "Little Big Mouse 6.0.3 is available".to_owned(),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(release("6.0.3"))),
            shown: Some(update::Command::Offered(release("6.0.3").version)),
            automatic: false,
        });
        assert_eq!(
            tray.next_notice(),
            None,
            "the up-to-date notice is on screen"
        );
        tray.notice_gone();
        let _refused = show(&mut tray);
        assert!(
            commands.try_recv().is_err(),
            "the refused notice says nothing"
        );
        tray.notice_clicked();
        assert!(
            commands.try_recv().is_err(),
            "the up-to-date notice led nowhere"
        );
    }

    #[test]
    fn an_automatic_notice_is_shown_once_per_version_or_major() {
        let (tray, _calls, _) = model();
        let (updates, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let mut tray = tray.with_updates(updates);
        let announce = |version: &str, automatic: bool| Notice {
            title: format!("Little Big Mouse {version} exists"),
            text: "A new major version.".to_owned(),
            warning: false,
            click: Some(update::Command::Open(format!(
                "https://github.com/mgth/LittleBigMouse/releases/tag/lbm-{version}"
            ))),
            shown: Some(update::Command::Announced(7)),
            automatic,
        };
        let offer = |size: u64, automatic: bool| Notice {
            title: "Little Big Mouse 6.0.1 is available".to_owned(),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            click: Some(update::Command::Install(update::Release {
                size,
                ..release("6.0.1")
            })),
            shown: Some(update::Command::Offered(release("6.0.1").version)),
            automatic,
        };

        // 7.0.0 queued; 7.0.1 ships and the next check announces it behind: once 7.0.0
        // is displayed, the 7.x announcement waiting goes, whatever its title.
        tray.tell(announce("7.0.0", true));
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.tell(announce("7.0.1", true));
        tray.notice_displayed();
        assert_eq!(
            commands.try_recv().ok(),
            Some(update::Command::Announced(7))
        );
        tray.notice_gone();
        assert_eq!(tray.next_notice(), None, "7.x was announced");

        // A check already under way when the display was confirmed: its copy arrives
        // after, and goes too.
        tray.tell(announce("7.0.1", true));
        assert_eq!(
            tray.next_notice(),
            None,
            "arriving late, still the same major"
        );

        // The same version offered with an installer re-uploaded (another size).
        tray.tell(offer(1, true));
        let notice = show(&mut tray);
        tray.notice_shown(notice);
        tray.tell(offer(2, true));
        tray.notice_displayed();
        let _ = commands.try_recv();
        tray.notice_gone();
        assert_eq!(tray.next_notice(), None);
        tray.tell(offer(2, true));
        assert_eq!(tray.next_notice(), None);

        // Asked for: always shown.
        tray.tell(offer(2, false));
        assert_eq!(show(&mut tray), offer(2, false));
        tray.tell(announce("7.0.1", false));
        assert_eq!(show(&mut tray), announce("7.0.1", false));
    }

    /// The notice the model says to show now.
    fn show(tray: &mut TrayModel) -> Notice {
        tray.next_notice().expect("a notice to show")
    }

    #[test]
    fn the_hide_option_is_followed_both_ways() {
        // It is a state like any other: the agent publishes it, so a change made from any
        // frontend reaches the tray without it having to read the store.
        let (mut tray, _calls, _) = model();
        assert!(!tray.hidden(), "no option said yet: the icon is there");

        tray.show(&json!({ "Engine": "Running", "HideTrayIcon": true }));
        assert!(tray.hidden());

        tray.show(&json!({ "Engine": "Running", "HideTrayIcon": false }));
        assert!(!tray.hidden(), "and it comes back");

        // An agent with no layout loaded reports nothing about the app options.
        tray.show(&json!({ "Engine": "Dead" }));
        assert!(!tray.hidden());
    }

    #[test]
    fn the_icon_and_the_words_follow_the_state() {
        let (mut tray, _calls, _) = model();
        assert_eq!(tray.icon(), TrayIcon::Dead);
        tray.show(&json!({ "Engine": "Running", "Suspended": false }));
        assert_eq!(
            (tray.icon(), tray.state().as_str()),
            (TrayIcon::On, "Running")
        );
        tray.show(&json!({ "Engine": "Running", "Suspended": true }));
        assert_eq!(tray.icon(), TrayIcon::Paused);
    }

    #[test]
    fn the_words_say_which_machine_has_the_mouse_and_keyboard() {
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Running", "DrivenMachine": "laptop" }));
        assert_eq!(tray.state(), "Running · mouse and keyboard on laptop");
        assert_eq!(tray.icon(), TrayIcon::On, "the icon is the engine's");
        // Back home, and an older agent's state, say nothing about it.
        tray.show(&json!({ "Engine": "Running", "DrivenMachine": null }));
        assert_eq!(tray.state(), "Running");
        tray.show(&json!({ "Engine": "Running" }));
        assert_eq!(tray.state(), "Running");
    }

    #[test]
    fn the_badge_follows_the_pointer_across_machines() {
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Running" }));
        assert_eq!((tray.icon(), tray.badge()), (TrayIcon::On, Badge::None));
        // The master, its pointer gone to the laptop, and back.
        tray.show(&json!({ "Engine": "Running", "DrivenMachine": "laptop" }));
        assert_eq!((tray.icon(), tray.badge()), (TrayIcon::On, Badge::Away));
        tray.show(&json!({ "Engine": "Running", "DrivenMachine": null }));
        assert_eq!(tray.badge(), Badge::None);
        // The laptop, driven by the desk, then left.
        tray.show(&json!({ "Engine": "Running", "DrivenBy": "desk" }));
        assert_eq!((tray.icon(), tray.badge()), (TrayIcon::On, Badge::Driven));
        assert_eq!(tray.state(), "Running · driven by desk");
        tray.show(&json!({ "Engine": "Running", "DrivenBy": null }));
        assert_eq!(
            (tray.badge(), tray.state().as_str()),
            (Badge::None, "Running")
        );
        // A badge over any state of the engine: the laptop's hook may be stopped.
        tray.show(&json!({ "Engine": "Stopped", "DrivenBy": "desk" }));
        assert_eq!((tray.icon(), tray.badge()), (TrayIcon::Off, Badge::Driven));
        // Driven and driving on: the pointer is not here.
        tray.show(&json!({ "Engine": "Running", "DrivenBy": "desk",
                           "DrivenMachine": "tablet" }));
        assert_eq!(tray.badge(), Badge::Away);
    }

    #[test]
    fn the_words_say_the_pointer_is_locked() {
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Running", "DrivenMachine": "laptop",
                           "PointerLocked": true }));
        assert_eq!(
            tray.state(),
            "Running · mouse and keyboard on laptop · pointer locked"
        );
        tray.show(&json!({ "Engine": "Running", "PointerLocked": true }));
        assert_eq!(tray.state(), "Running · pointer locked");
        tray.show(&json!({ "Engine": "Running", "PointerLocked": false }));
        assert_eq!(tray.state(), "Running");
    }

    #[test]
    fn the_words_say_where_windows_blocks_the_input() {
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Running",
            "InjectionBlocked": [{ "Name": "vm124", "Process": "osk.exe", "Cause": "Integrity" }] }));
        assert_eq!(
            tray.state(),
            "Running\nWindows blocks the mouse and keyboard on vm124: an elevated window \
             has the focus (turn on \"Start with elevated privileges\" there)"
        );
        // A cause the remote did not see (a secure desktop): no advice to elevate.
        tray.show(&json!({ "Engine": "Running",
            "InjectionBlocked": [{ "Name": "vm124", "Process": "", "Cause": "Unknown" }] }));
        assert_eq!(
            tray.state(),
            "Running\nWindows blocks the mouse and keyboard on vm124 for now (a secure \
             desktop, such as a UAC prompt or the lock screen, may be showing there)"
        );
        assert!(!tray.state().contains("elevated"));
        // No longer blocked, and an older agent's state, say nothing about it.
        tray.show(&json!({ "Engine": "Running", "InjectionBlocked": [] }));
        assert_eq!(tray.state(), "Running");
        tray.show(&json!({ "Engine": "Running" }));
        assert_eq!(tray.state(), "Running");
    }

    #[test]
    fn the_words_say_another_sharing_tool_runs() {
        let (mut tray, _calls, _) = model();
        tray.show(&json!({ "Engine": "Stopped", "InputSharing": [
            { "Tool": "Deskflow", "Process": "deskflow-core", "Pid": 40,
              "Role": "Server", "Connected": true },
        ]}));
        assert_eq!(
            tray.state(),
            "Stopped\nDeskflow is also running and can move the mouse to other machines, \
             and it is connected to one now"
        );
        // An older agent, or none found: nothing said.
        tray.show(&json!({ "Engine": "Stopped" }));
        assert_eq!(tray.state(), "Stopped");
        tray.show(&json!({ "Engine": "Stopped", "InputSharing": "garbled" }));
        assert_eq!(tray.state(), "Stopped");
    }

    #[tokio::test]
    async fn the_tray_follows_the_state_until_the_agent_goes() {
        let (calls, mut calls_rx) = tokio::sync::mpsc::unbounded_channel::<Call>();
        let (client, frames) = api::in_process();
        let agent = tokio::spawn(async move {
            // The subscription, answered, then two changes, then the agent leaves.
            let Some(Call::Asked {
                id,
                request,
                client,
            }) = calls_rx.recv().await
            else {
                panic!("a request");
            };
            assert_eq!((id, request), (0, Request::Subscribe));
            client.send(api::answer(0, Ok(json!({ "Engine": "Stopped" }))));
            client.send(json!({ "Id": 3, "Result": null }).to_string());
            client.send(json!({ "Event": "State", "State": { "Engine": "Running" } }).to_string());
        });
        let mut seen = Vec::new();
        follow(&calls, client, frames, |told| {
            match told {
                Told::State(state) => seen.push(state["Engine"].as_str().unwrap().to_owned()),
                Told::Done => {}
                Told::Refused(why) => panic!("nothing was refused: {why}"),
            }
            true
        })
        .await;
        agent.await.unwrap();
        assert_eq!(
            seen,
            ["Stopped", "Running"],
            "answers to other requests skipped"
        );
    }
}
