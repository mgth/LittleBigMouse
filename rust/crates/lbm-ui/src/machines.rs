//! The multi-PC mode in the window (docs/multi-pc.md, lot 7): the Machines page of the
//! settings drawer, and the switch of a panel two machines know.
//!
//! The page is a view of the agent's `Peers` state and nothing else. It keeps no list of
//! its own: what it shows is what the agent last said, and what the user does comes back
//! as a [`Did`] for the caller to send. That is what keeps it honest about pairing — a
//! machine is accepted when the agent says it is, not when a button was pressed.
//!
//! Pairing is trust on first use, confirmed on both machines against the fingerprint
//! (docs/multi-pc.md, "Network"). So the fingerprint is printed the same way on every
//! machine, in groups a person can read out to someone across the room, and a pending
//! machine's own fingerprint is shown right beside its Accept.

use crate::settings_icons::Icon;

/// Which end of the input stream a machine is on its link with this one, as the agent
/// says it (`Role` in the state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// It drives this machine's screens with its own mouse and keyboard.
    Master,
    /// Its screens are on this machine's map.
    Remote,
}

/// One machine the agent knows of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// Its certificate's fingerprint, lowercase hex.
    pub machine_id: String,
    pub name: String,
    pub address: String,
    pub connected: bool,
    pub role: Role,
    /// Connected and unknown: waiting for this user to accept or refuse it.
    pub pending: bool,
    /// How many screens it reported.
    pub displays: usize,
    /// What went wrong with the link, in words, while it stands.
    pub problem: Option<String>,
    /// It receives this machine's mouse and keyboard now: the pointer crossed to it.
    pub driven: bool,
    /// Windows drops the input this machine sends it, and why. `None` when it is not
    /// blocked, or does not say.
    pub injection_blocked: Option<Blocked>,
    /// Its mouse and keyboard drive this machine now: its pointer crossed onto it (it
    /// is this machine's master).
    pub drives: bool,
}

/// Why Windows drops the input this machine sends a remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// A window of a higher integrity level has the focus there: the name of its process
    /// (empty when unknown).
    Elevated(String),
    /// Something the remote could not see: a secure desktop, most likely.
    Unknown,
}

/// What the page says of a remote where Windows drops the input this machine sends. Only
/// an integrity difference the remote saw advises running it elevated.
pub fn injection_blocked(name: &str, blocked: &Blocked) -> String {
    let process = match blocked {
        Blocked::Elevated(process) => process,
        Blocked::Unknown => {
            return format!(
                "Windows blocks the mouse and keyboard on {name} for now: a secure desktop, \
                 such as a UAC prompt or the lock screen, may be showing there."
            )
        }
    };
    let window = if process.is_empty() {
        "an elevated window".to_owned()
    } else {
        format!("an elevated window ({process})")
    };
    format!(
        "Windows blocks the mouse and keyboard on {name}: {window} has the focus. \
         Turn on \"Start with elevated privileges\" on {name}."
    )
}

/// The agent's multi-PC state (`Peers`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub enabled: bool,
    pub port: u16,
    /// What this machine is called on the others.
    pub name: String,
    /// This machine's fingerprint; `None` before the mode was first turned on, since no
    /// identity is made before that.
    pub machine_id: Option<String>,
    pub listen_address: Option<String>,
    /// Why the mode is not fully working, when it is not.
    pub error: Option<String>,
    /// The shortcut that locks the pointer on the machine it is on; empty for none.
    pub pointer_lock_shortcut: String,
    /// The pointer is locked on the machine it is on.
    pub pointer_locked: bool,
    /// The shared clipboard.
    pub clipboard: Clipboard,
    pub peers: Vec<Peer>,
    /// The machines of the local network that said who they are, paired or not;
    /// `None` while discovery does not run (or the agent has none).
    pub discovered: Option<Vec<Discovered>>,
    /// Why discovery does not run, when it was meant to.
    pub discovery_error: Option<String>,
}

/// A machine of the local network that said who it is (`Discovered` in the state).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub machine_id: String,
    pub name: String,
    /// Where its node listens: what pairing with it connects to.
    pub address: String,
    /// Its fingerprint is one of the paired machines'.
    pub paired: bool,
}

/// The machines the page proposes to pair with: heard on the network, neither paired
/// nor already waiting on this page.
pub fn proposals(state: &State) -> Vec<&Discovered> {
    state
        .discovered
        .iter()
        .flatten()
        .filter(|seen| !seen.paired)
        .filter(|seen| !state.peers.iter().any(|p| p.machine_id == seen.machine_id))
        .collect()
}

/// What the agent says of the shared clipboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clipboard {
    /// What is copied here is offered to the other machines.
    pub send: bool,
    /// What is copied on the other machines can be pasted here.
    pub receive: bool,
    /// The system's clipboard is open: the option is on and a machine that shares is
    /// linked.
    pub active: bool,
    /// Why it cannot be shared here, or why the last transfer failed.
    pub problem: Option<String>,
    /// Where the files of another machine are fetched to before they are pasted.
    pub reception: String,
    /// The size of the files being fetched now.
    pub fetching: Option<u64>,
}

/// What the user is typing on the page, kept between frames.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Panel {
    /// The address to connect to.
    pub address: String,
    /// This machine's name while it is being edited; `None` shows the agent's.
    pub name: Option<String>,
    /// The pointer lock's shortcut is being recorded.
    pub recording_lock: bool,
}

/// A request the agent refused, and where on the page it is said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The connection to a machine: said under the button that asks for it.
    Connect(String),
    /// Any other request: said at the bottom of the page.
    Other(String),
}

/// What the user asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Did {
    /// `SetMultiPc { Enabled }`.
    Enable(bool),
    /// `SetMultiPc { Enabled, Name }`, the mode left as it is.
    Rename(String),
    /// `SetMultiPc { Enabled, PointerLockShortcut }`, the mode left as it is; empty
    /// for none.
    LockShortcut(String),
    /// `SetMultiPc { Enabled, ClipboardSend, ClipboardReceive }`, the mode left as it is.
    Clipboard { send: bool, receive: bool },
    /// `PeerConnect { Address }`.
    Connect(String),
    /// `PeerAccept { MachineId }`.
    Accept(String),
    /// `PeerRefuse { MachineId }`.
    Refuse(String),
    /// `PeerForget { MachineId }`.
    Forget(String),
    /// `PeerDiscover`: ask the network again who is there.
    Discover,
}

/// A fingerprint as people compare it: upper case, in groups of four, eight groups to a
/// line. The two machines run this same function, so what one prints the other prints.
pub fn fingerprint(machine_id: &str) -> String {
    let digits: Vec<char> = machine_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let groups: Vec<String> = digits
        .chunks(4)
        .map(|group| group.iter().collect())
        .collect();
    groups
        .chunks(8)
        .map(|line| line.join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The fingerprint, printed so that it can be read and selected, under an accessible
/// name that says whose it is.
fn printed_fingerprint(ui: &mut egui::Ui, whose: &str, machine_id: &str) {
    let text = fingerprint(machine_id);
    let response = ui.add(
        egui::Label::new(egui::RichText::new(&text).monospace())
            .selectable(true)
            .wrap_mode(egui::TextWrapMode::Extend),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            ui.is_enabled(),
            format!("{whose} {text}"),
        )
    });
}

/// Which machine the mouse and keyboard go to, in words: said once a remote is linked,
/// the only time it can be anything but this machine — or, on a machine a master
/// drives, while that master's pointer is on it.
pub fn input_goes_to(state: &State) -> Option<String> {
    if !state.enabled {
        return None;
    }
    if let Some(master) = state.peers.iter().find(|peer| peer.drives) {
        return Some(format!(
            "Driven by {}: its mouse and keyboard are on this machine",
            named(master)
        ));
    }
    if let Some(peer) = state.peers.iter().find(|peer| peer.driven) {
        return Some(locked(
            state,
            format!("The mouse and keyboard are on {}", named(peer)),
        ));
    }
    state
        .peers
        .iter()
        .any(|peer| peer.role == Role::Remote && peer.connected && !peer.pending)
        .then(|| {
            locked(
                state,
                "The mouse and keyboard are on this machine".to_owned(),
            )
        })
}

/// What `peer` is called in a sentence.
fn named(peer: &Peer) -> &str {
    if peer.name.is_empty() {
        "an unnamed machine"
    } else {
        peer.name.as_str()
    }
}

/// `words`, and that the pointer stays there when it is locked.
fn locked(state: &State, words: String) -> String {
    if state.pointer_locked {
        format!("{words}, locked there until the shortcut is pressed again")
    } else {
        words
    }
}

/// The pointer lock's shortcut: shown, recorded, taken away. Returns what the user
/// chose, empty for none.
fn lock_shortcut(
    ui: &mut egui::Ui,
    shortcut: &str,
    rescue: &str,
    recording: &mut bool,
) -> Option<String> {
    use lbm_ipc::shortcut::Shortcut;
    let is_rescue =
        |text: &str| Shortcut::parse(text).is_some_and(|s| Some(s) == Shortcut::parse(rescue));
    let mut chosen = None;
    ui.horizontal_wrapped(|ui| {
        let label = if *recording {
            "Press a combination…"
        } else if shortcut.is_empty() {
            "None"
        } else {
            shortcut
        };
        let button = ui
            .add(egui::Button::selectable(*recording, label))
            .on_hover_text("Click, then press the combination; Escape leaves it as it is.");
        button.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("Pointer lock shortcut: {label}"),
            )
        });
        if button.clicked() {
            *recording = !*recording;
        }
        ui.label("Pointer lock shortcut");
        if !shortcut.is_empty() && ui.button("No shortcut").clicked() {
            *recording = false;
            chosen = Some(String::new());
        }
    });
    if *recording {
        let pressed = ui.input(|i| {
            i.events.iter().find_map(|event| match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => Some((*modifiers, *key)),
                _ => None,
            })
        });
        if let Some((modifiers, key)) = pressed {
            if key == egui::Key::Escape && modifiers.is_none() {
                *recording = false;
            } else {
                // A bare key on the way to the combination is not the answer.
                let spelled = crate::shortcut::spell(modifiers, key);
                if Shortcut::parse(&spelled).is_some() && !is_rescue(&spelled) {
                    *recording = false;
                    chosen = Some(spelled);
                }
            }
        }
    }
    if *recording {
        crate::options::note(ui, &format!("Any combination but {rescue}, the rescue's."));
    }
    if is_rescue(shortcut) {
        // A configuration saved before: the hook does not watch for it either.
        ui.colored_label(
            ui.visuals().warn_fg_color,
            "This is the rescue shortcut: it stays the rescue's, and locks nothing.",
        );
    }
    crate::options::note(
        ui,
        "Locks the pointer on the machine it is on, and unlocks it. The rescue \
         shortcut always brings it home.",
    );
    chosen
}

/// The other sharing tools running on this machine (`InputSharing` in the agent's
/// state), in words: they move the pointer to other machines whatever LittleBigMouse
/// does, which looks like LittleBigMouse misbehaving unless it is said.
pub fn other_sharing(ui: &mut egui::Ui, running: &[lbm_ipc::sharing::Running]) {
    for warning in lbm_ipc::sharing::warnings(running) {
        ui.colored_label(ui.visuals().warn_fg_color, warning);
    }
}

/// The bottom bar's word for the same: the tools' names, the sentences on hover. A
/// tool whose window alone is open moves nothing: it is said "open", in the muted
/// colour, not "running" in the warning one.
pub fn sharing_status(ui: &mut egui::Ui, running: &[lbm_ipc::sharing::Running]) {
    let (active, open) = lbm_ipc::sharing::active_and_open(running);
    let names = |tools: &[lbm_ipc::sharing::Tool]| {
        tools
            .iter()
            .map(|t| t.name())
            .collect::<Vec<_>>()
            .join(" and ")
    };
    let said = |tools: &[lbm_ipc::sharing::Tool]| {
        let of_them: Vec<_> = running
            .iter()
            .filter(|r| tools.contains(&r.tool))
            .cloned()
            .collect();
        lbm_ipc::sharing::warnings(&of_them).join("\n")
    };
    if !active.is_empty() {
        crate::theme::status(
            ui,
            &format!("{} also running", names(&active)),
            crate::theme::AMBER,
        )
        .on_hover_text(said(&active));
    }
    if !open.is_empty() {
        crate::theme::status(ui, &format!("{} open", names(&open)), crate::theme::MUTED)
            .on_hover_text(said(&open));
    }
}

/// The bottom bar's word for the outputs that may still be off, what to do on hover:
/// whatever is selected, and though the screen may have left the layout with its machines.
pub fn still_off_status(ui: &mut egui::Ui, off: &[lbm_ipc::displays::StillOff]) {
    let text = match off.len() {
        0 => return,
        1 => "An output may be off".to_owned(),
        several => format!("{several} outputs may be off"),
    };
    let said: Vec<String> = off.iter().map(lbm_ipc::displays::StillOff::text).collect();
    crate::theme::status(ui, &text, crate::theme::AMBER).on_hover_ui(|ui| {
        // Room for the tooltip's own margins on both sides, in a small window.
        let room = ui.ctx().content_rect().width() - 32.0;
        ui.set_max_width(room.min(ui.spacing().tooltip_width));
        ui.label(said.join("\n"));
    });
}

/// The Machines page. `rescue` is the rescue shortcut, which the pointer lock's may not
/// be; `busy` greys the controls while a request is out; `error` is the last request the
/// agent refused; `sharing` the other sharing tools the agent found running.
pub fn panel(
    ui: &mut egui::Ui,
    state: Option<&State>,
    rescue: &str,
    draft: &mut Panel,
    busy: bool,
    error: Option<&Refusal>,
    sharing: &[lbm_ipc::sharing::Running],
) -> Option<Did> {
    let mut did = None;
    crate::options::note(
        ui,
        "One mouse and keyboard for several computers · applied at once",
    );
    other_sharing(ui, sharing);
    let Some(state) = state else {
        ui.label("Asking the agent…");
        return None;
    };
    ui.add_enabled_ui(!busy, |ui| {
        crate::options::group(ui, "This machine", |ui| {
            let mut enabled = state.enabled;
            if crate::options::toggle(
                ui,
                Icon::Virtual,
                "Multi-PC mode",
                "Share this mouse and keyboard with other machines, or be driven by one",
                &mut enabled,
            ) {
                did = Some(Did::Enable(enabled));
            }
            ui.separator();
            let shown = draft.name.get_or_insert_with(|| state.name.clone());
            let label = ui.label("Name");
            let edit = ui.add(
                egui::TextEdit::singleline(shown)
                    .hint_text("What the other machines call this one")
                    .desired_width(f32::INFINITY),
            );
            let edit = edit.labelled_by(label.id);
            let renamed = shown.trim().to_owned();
            let changed = !renamed.is_empty() && renamed != state.name;
            let entered = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled(changed, egui::Button::new("Rename"))
                .clicked()
                || (entered && changed)
            {
                did = Some(Did::Rename(renamed));
                draft.name = None;
            } else if !edit.has_focus() && !changed {
                // Not being edited: follow what the agent says rather than a stale copy.
                draft.name = None;
            }
            ui.separator();
            ui.label(egui::RichText::new("Fingerprint").strong());
            match &state.machine_id {
                Some(id) => printed_fingerprint(ui, "This machine's fingerprint", id),
                None => crate::options::note(ui, "Made when the mode is first turned on."),
            }
            if let Some(address) = &state.listen_address {
                ui.label(format!("Listening on {address}"));
            } else if state.enabled {
                ui.label("Not listening");
            }
            if let Some(why) = &state.error {
                ui.colored_label(ui.visuals().error_fg_color, why);
            }
            if let Some(whereabouts) = input_goes_to(state) {
                ui.label(whereabouts);
            }
            ui.separator();
            if let Some(shortcut) = lock_shortcut(
                ui,
                &state.pointer_lock_shortcut,
                rescue,
                &mut draft.recording_lock,
            ) {
                did = Some(Did::LockShortcut(shortcut));
            }
        });

        if let Some(chosen) = clipboard(ui, &state.clipboard) {
            did = Some(chosen);
        }

        crate::options::group(ui, "Connect to a machine", |ui| {
            crate::options::note(
                ui,
                "The machine you connect to becomes a remote: its screens join this map.",
            );
            ui.horizontal(|ui| {
                let label = ui.label("Address");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut draft.address)
                        .hint_text("host, host:port or [v6]:port")
                        .desired_width(220.0),
                );
                let field = field.labelled_by(label.id);
                let address = draft.address.trim().to_owned();
                let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let can = state.enabled && !address.is_empty();
                if ui.add_enabled(can, egui::Button::new("Connect")).clicked() || (entered && can) {
                    did = Some(Did::Connect(address));
                }
            });
            if let Some(Refusal::Connect(why)) = error {
                ui.colored_label(ui.visuals().error_fg_color, why);
            }
            if !state.enabled {
                crate::options::note(ui, "Turn the mode on to connect.");
            }
        });

        if state.enabled && (state.discovered.is_some() || state.discovery_error.is_some()) {
            crate::options::group(ui, "On the network", |ui| {
                if let Some(chosen) = on_the_network(ui, state) {
                    did = Some(chosen);
                }
            });
        }

        crate::options::group(ui, "Machines", |ui| {
            if state.peers.is_empty() {
                crate::options::note(ui, "No machine yet.");
            }
            for (n, peer) in state.peers.iter().enumerate() {
                if n > 0 {
                    ui.separator();
                }
                if let Some(chosen) = peer_row(ui, peer) {
                    did = Some(chosen);
                }
            }
        });
    });
    if let Some(Refusal::Other(why)) = error {
        ui.colored_label(ui.visuals().error_fg_color, why);
    }
    did
}

/// The machines heard on the network, each with a button that pairs with it: the
/// connection to its address, as if typed, then the usual confirmation on both sides.
fn on_the_network(ui: &mut egui::Ui, state: &State) -> Option<Did> {
    let mut did = None;
    if let Some(why) = &state.discovery_error {
        ui.colored_label(ui.visuals().error_fg_color, why);
    }
    state.discovered.as_ref()?;
    let proposals = proposals(state);
    if proposals.is_empty() {
        crate::options::note(
            ui,
            "No other machine found. LittleBigMouse must run there, with the multi-PC mode \
             on, on this same network.",
        );
    }
    for seen in proposals {
        let name = if seen.name.is_empty() {
            seen.address.as_str()
        } else {
            seen.name.as_str()
        };
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(name).strong());
            crate::options::note(ui, &seen.address);
            let pair = ui.add(egui::Button::new("Pair"));
            pair.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    format!("Pair with {name}"),
                )
            });
            if pair
                .on_hover_text("Connect to it: both machines then ask to compare fingerprints")
                .clicked()
            {
                did = Some(Did::Connect(seen.address.clone()));
            }
        });
    }
    if ui
        .button("Look again")
        .on_hover_text("Ask the network who is there")
        .clicked()
    {
        did = Some(Did::Discover);
    }
    did
}

/// The shared clipboard: each way on its own switch, both off unless the user says.
fn clipboard(ui: &mut egui::Ui, state: &Clipboard) -> Option<Did> {
    let mut did = None;
    crate::options::group(ui, "Clipboard", |ui| {
        let mut send = state.send;
        if crate::options::toggle(
            ui,
            Icon::Clipboard,
            "Send this clipboard",
            "What you copy here can be pasted on the other machines that receive",
            &mut send,
        ) {
            did = Some(Did::Clipboard {
                send,
                receive: state.receive,
            });
        }
        let mut receive = state.receive;
        if crate::options::toggle(
            ui,
            Icon::Clipboard,
            "Receive the others' clipboards",
            "What you copy on another machine that sends can be pasted here",
            &mut receive,
        ) {
            did = Some(Did::Clipboard {
                send: state.send,
                receive,
            });
        }
        crate::options::note(ui, &clipboard_note(state));
        if state.receive && !state.reception.is_empty() {
            crate::options::note(
                ui,
                &format!(
                    "Files from another machine are fetched to {} before they are pasted.",
                    state.reception
                ),
            );
        }
        if let Some(bytes) = state.fetching {
            ui.label(format!(
                "Receiving files ({}); paste again once they are here.",
                size(bytes)
            ));
        }
        if let Some(problem) = &state.problem {
            ui.colored_label(ui.visuals().warn_fg_color, problem);
        }
    });
    did
}

/// A size in bytes as people read it.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// What the clipboard's group says under its switches.
pub fn clipboard_note(state: &Clipboard) -> String {
    if !state.send && !state.receive {
        "Text, pictures and files. The content crosses only when it is pasted.".to_owned()
    } else if state.active {
        "Shared with the machines linked now. The content crosses only when it is pasted."
            .to_owned()
    } else {
        "Shared once a machine that shares its clipboard is linked.".to_owned()
    }
}

/// One machine: who it is, what it is to this one, and what can be done about it. Every
/// button carries the machine's name, so a list of them can be told apart by ear.
fn peer_row(ui: &mut egui::Ui, peer: &Peer) -> Option<Did> {
    let mut did = None;
    let name = if peer.name.is_empty() {
        "Unnamed machine"
    } else {
        peer.name.as_str()
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(name).strong());
        let (status, colour) = if peer.connected {
            ("Connected", crate::theme::ACCENT)
        } else {
            ("Disconnected", crate::theme::MUTED)
        };
        crate::theme::status(ui, status, colour);
        if peer.driven {
            crate::theme::status(ui, "Has the mouse and keyboard", crate::theme::ACCENT);
        }
        if peer.drives {
            crate::theme::status(ui, "Drives this machine", crate::theme::ACCENT);
        }
    });
    let role = match (peer.role, peer.pending) {
        (_, true) => "Waiting for you to accept it",
        (Role::Remote, false) => "Remote: its screens are on this map",
        (Role::Master, false) => "Master: its mouse and keyboard drive this machine",
    };
    crate::options::note(ui, role);
    let mut whereabouts = Vec::new();
    if !peer.address.is_empty() {
        whereabouts.push(peer.address.clone());
    }
    if peer.role == Role::Remote && peer.connected {
        whereabouts.push(match peer.displays {
            1 => "1 screen".to_owned(),
            n => format!("{n} screens"),
        });
    }
    if !whereabouts.is_empty() {
        crate::options::note(ui, &whereabouts.join(" · "));
    }
    if let Some(problem) = &peer.problem {
        ui.colored_label(ui.visuals().error_fg_color, problem);
    }
    if let Some(blocked) = peer.injection_blocked.as_ref().filter(|_| peer.connected) {
        ui.colored_label(
            ui.visuals().error_fg_color,
            injection_blocked(name, blocked),
        );
    }
    if peer.pending {
        ui.label("Check that the other machine shows this fingerprint:");
        printed_fingerprint(ui, &format!("Fingerprint of {name}"), &peer.machine_id);
        ui.horizontal(|ui| {
            let accept = ui.add(egui::Button::new("Accept"));
            accept.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    format!("Accept {name}"),
                )
            });
            if accept.clicked() {
                did = Some(Did::Accept(peer.machine_id.clone()));
            }
            let refuse = ui.add(egui::Button::new("Refuse"));
            refuse.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    ui.is_enabled(),
                    format!("Refuse {name}"),
                )
            });
            if refuse.clicked() {
                did = Some(Did::Refuse(peer.machine_id.clone()));
            }
        });
    } else {
        let forget = ui.add(egui::Button::new("Forget"));
        forget.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("Forget {name}"),
            )
        });
        if forget
            .on_hover_text("Unpair: it will have to be accepted again")
            .clicked()
        {
            did = Some(Did::Forget(peer.machine_id.clone()));
        }
    }
    did
}

/// One of the machines a shared panel can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// The source id, what `SetActiveSource` names.
    pub id: String,
    /// The machine it is on, as the user knows it.
    pub machine: String,
    /// Whether that machine has the panel in its desktop right now.
    pub attached: bool,
}

/// What the user did in the shared screen switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchDid {
    /// Show that source.
    Show(String),
    /// Show `source` with that network remote macro from now on (`None`: with none).
    Macro {
        source: String,
        macro_id: Option<String>,
    },
    /// Detach the machines this panel does not show from it, or no longer.
    DetachWhenHidden(bool),
}

/// The network remote macros of a shared panel, and the one that shows each source.
#[derive(Clone, Copy, Debug)]
pub struct SourceMacros<'a> {
    pub macros: &'a [lbm_ipc::remote::Macro],
    /// Source id → macro id.
    pub chosen: &'a std::collections::BTreeMap<String, String>,
}

/// Which machine a panel both machines know is showing, and the buttons to show another.
/// Returns what the user did. `enabled` is false while the layout cannot be changed (a
/// reload pending, a foreign layout). With `macros`, each source can be given the remote
/// macro that makes the monitor show it, for a monitor whose input DDC/CI cannot switch.
/// `detach` is whether the machines the panel does not show have their output to it
/// detached; `None` hides the choice.
pub fn source_switch(
    ui: &mut egui::Ui,
    sources: &[Source],
    active: Option<&str>,
    enabled: bool,
    macros: Option<SourceMacros<'_>>,
    detach: Option<bool>,
) -> Option<SwitchDid> {
    let mut did = None;
    let showing = sources.iter().find(|s| Some(s.id.as_str()) == active);
    ui.label(egui::RichText::new("Shared screen").strong());
    ui.label(match showing {
        Some(source) => format!("Showing {}", source.machine),
        None => "Showing no machine".to_owned(),
    });
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal_wrapped(|ui| {
            for source in sources.iter().filter(|s| Some(s.id.as_str()) != active) {
                let button = ui
                    .add(egui::Button::new(format!("Show {}", source.machine)))
                    .on_hover_text(if source.attached {
                        "Make this screen show that machine"
                    } else {
                        "That machine does not have this screen in its desktop right now"
                    });
                if button.clicked() {
                    did = Some(SwitchDid::Show(source.id.clone()));
                }
            }
        });
    });
    if let Some(mut detach) = detach {
        let response = ui
            .add_enabled(
                enabled,
                egui::Checkbox::new(&mut detach, lbm_ipc::displays::DETACH_WHEN_HIDDEN),
            )
            .on_hover_text(
                "Each machine turns its output to this screen off while the screen shows \
                 another one, as if it were unplugged: its windows, panels and primary \
                 role move to the screens left. Turned back on when it is shown again.",
            );
        if response.changed() {
            did = Some(SwitchDid::DetachWhenHidden(detach));
        }
    }
    let Some(macros) = macros.filter(|m| !m.macros.is_empty()) else {
        return did;
    };
    egui::CollapsingHeader::new("Switch the input with a remote macro")
        .id_salt("source-macros")
        .show(ui, |ui| {
            ui.small(
                "Played when this screen is switched to that machine and DDC/CI \
                 does not know its input.",
            );
            egui::Grid::new("source-macros-grid").show(ui, |ui| {
                for source in sources {
                    ui.label(&source.machine);
                    let current = macros.chosen.get(&source.id);
                    let name = current
                        .and_then(|id| macros.macros.iter().find(|m| &m.id == id))
                        .map_or("No macro", |m| m.name.as_str());
                    let label = format!("Macro to show {}", source.machine);
                    let combo = egui::ComboBox::from_id_salt(("source-macro", &source.id))
                        .selected_text(name)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(current.is_none(), "No macro").clicked()
                                && current.is_some()
                            {
                                did = Some(SwitchDid::Macro {
                                    source: source.id.clone(),
                                    macro_id: None,
                                });
                            }
                            for m in macros.macros {
                                if ui
                                    .selectable_label(current == Some(&m.id), &m.name)
                                    .clicked()
                                    && current != Some(&m.id)
                                {
                                    did = Some(SwitchDid::Macro {
                                        source: source.id.clone(),
                                        macro_id: Some(m.id.clone()),
                                    });
                                }
                            }
                        });
                    combo.response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::ComboBox, true, &label)
                    });
                    ui.end_row();
                }
            });
        });
    did
}

/// Whether each machine's input of a panel two machines show stays a screen of its own:
/// picture-by-picture, the panel showing both machines side by side, each half placed
/// and crossed on its own. Returns the new choice when the user changed it. `enabled`
/// is false while the layout cannot be changed or a choice is in flight.
pub fn inputs_separate(ui: &mut egui::Ui, separate: bool, enabled: bool) -> Option<bool> {
    let mut checked = separate;
    let response = ui
        .add_enabled(
            enabled,
            egui::Checkbox::new(&mut checked, "Keep inputs separate"),
        )
        .on_hover_text(
            "Picture-by-picture: this screen shows each machine on its own part. Each \
             machine's input becomes a screen of its own, placed and crossed on its own.",
        );
    (response.changed() && checked != separate).then_some(checked)
}

/// The note a local-only control shows instead of itself on a monitor another machine
/// is showing.
pub fn on_another_machine(ui: &mut egui::Ui, machine: &str) {
    ui.label(format!(
        "This screen is showing {machine}: its system settings, monitor controls and \
         wallpaper are reached on that machine. Its place, size, borders and resistance \
         are edited here."
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_remote_is_named_with_the_window_and_the_way_out() {
        assert_eq!(
            injection_blocked("vm124", &Blocked::Elevated("osk.exe".into())),
            "Windows blocks the mouse and keyboard on vm124: an elevated window (osk.exe) \
             has the focus. Turn on \"Start with elevated privileges\" on vm124."
        );
        assert!(
            injection_blocked("vm124", &Blocked::Elevated(String::new()))
                .contains(": an elevated window has the focus.")
        );
        // A short send with no foreground (a secure desktop): neither an elevated window
        // nor the advice to elevate.
        let unknown = injection_blocked("vm124", &Blocked::Unknown);
        assert!(!unknown.contains("elevated"), "{unknown}");
        assert!(unknown.contains("secure desktop"));
    }

    #[test]
    fn the_page_says_where_the_mouse_and_keyboard_are() {
        let laptop = Peer {
            machine_id: "aa".into(),
            name: "laptop".into(),
            address: String::new(),
            connected: true,
            role: Role::Remote,
            pending: false,
            displays: 1,
            driven: false,
            drives: false,
            problem: None,
            injection_blocked: None,
        };
        let mut state = State {
            enabled: true,
            peers: vec![laptop.clone()],
            ..State::default()
        };
        assert_eq!(
            input_goes_to(&state).as_deref(),
            Some("The mouse and keyboard are on this machine")
        );
        state.peers[0].driven = true;
        assert_eq!(
            input_goes_to(&state).as_deref(),
            Some("The mouse and keyboard are on laptop")
        );
        state.pointer_locked = true;
        assert_eq!(
            input_goes_to(&state).as_deref(),
            Some("The mouse and keyboard are on laptop, locked there until the shortcut is pressed again")
        );
        state.peers[0].driven = false;
        assert_eq!(
            input_goes_to(&state).as_deref(),
            Some("The mouse and keyboard are on this machine, locked there until the shortcut is pressed again")
        );
        state.pointer_locked = false;
        // Nothing to say with no remote linked, or with the mode off.
        state.peers[0] = Peer {
            connected: false,
            ..laptop
        };
        assert_eq!(input_goes_to(&state), None);
        state.enabled = false;
        state.peers.clear();
        assert_eq!(input_goes_to(&state), None);
    }

    #[test]
    fn a_driven_machine_says_which_master_drives_it() {
        let desk = Peer {
            machine_id: "dd".into(),
            name: "desk".into(),
            address: String::new(),
            connected: true,
            role: Role::Master,
            pending: false,
            displays: 0,
            driven: false,
            drives: false,
            problem: None,
            injection_blocked: None,
        };
        let mut state = State {
            enabled: true,
            peers: vec![desk],
            ..State::default()
        };
        // A master linked, its pointer at home: nothing to say, as before.
        assert_eq!(input_goes_to(&state), None);
        state.peers[0].drives = true;
        assert_eq!(
            input_goes_to(&state).as_deref(),
            Some("Driven by desk: its mouse and keyboard are on this machine")
        );
        state.peers[0].name.clear();
        assert_eq!(
            input_goes_to(&state).as_deref(),
            Some("Driven by an unnamed machine: its mouse and keyboard are on this machine")
        );
        state.enabled = false;
        assert_eq!(input_goes_to(&state), None);
    }

    #[test]
    fn a_fingerprint_reads_in_groups_of_four_eight_to_a_line() {
        let id = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
        assert_eq!(
            fingerprint(id),
            "A1B2 C3D4 E5F6 0718 293A 4B5C 6D7E 8F90\nA1B2 C3D4 E5F6 0718 293A 4B5C 6D7E 8F90"
        );
        // A short or empty one is not an error: it is printed as it is.
        assert_eq!(fingerprint("abc"), "ABC");
        assert_eq!(fingerprint(""), "");
    }
}
