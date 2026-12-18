//! Compact network remotes in the monitor properties, with pairing kept alongside.
use crate::theme;
use egui::{vec2, RichText};
use lbm_ipc::remote::{Action, Brand, Command, Config, Macro, State};

pub enum Did {
    Command(Command),
    Brand(Brand),
}
pub struct Panel {
    pub brand: Brand,
    ip: String,
    mac: String,
    certificate: String,
    controller: String,
    uuid: String,
    pin: String,
    /// The macro being written, until the agent has saved it.
    draft: Option<Draft>,
    /// While the remote keys pressed are written into the draft: when the last one was,
    /// in egui seconds.
    recording: Option<Option<f64>>,
    setup: bool,
    menu_id: i32,
    menu_value: i32,
    platform: String,
    level: i32,
    volume: Option<i32>,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            brand: Brand::Samsung,
            ip: String::new(),
            mac: String::new(),
            certificate: String::new(),
            controller: String::new(),
            uuid: String::new(),
            pin: String::new(),
            draft: None,
            recording: None,
            setup: true,
            menu_id: 1,
            menu_value: 0,
            platform: "changelaserluminance".into(),
            level: 5,
            volume: None,
        }
    }
}
/// The name a new macro is offered: `Macro n`, the first from the count up that none
/// has, as the agent refuses two macros of one name (#870 review).
fn unused_name(macros: &[Macro]) -> String {
    (macros.len() + 1..)
        .map(|n| format!("Macro {n}"))
        .find(|name| {
            !macros
                .iter()
                .any(|m| m.name.trim().eq_ignore_ascii_case(name))
        })
        .expect("fewer macros than names")
}
/// The macro being written and its recording, set aside while the panel is rebuilt for
/// the same monitor ([`Panel::writing`], [`Panel::resume`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Writing {
    brand: Brand,
    draft: Option<Draft>,
    recording: Option<Option<f64>>,
}
/// A macro being written: `id` empty for a new one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Draft {
    id: String,
    name: String,
    sequence: String,
    /// Save was clicked: the draft closes once the agent lists it.
    saving: bool,
}
impl Panel {
    pub fn observed(&mut self, state: &State) {
        self.volume = state.volume;
        let saved = self.draft.as_ref().is_some_and(|d| {
            d.saving
                && state.config(self.brand).macros.iter().any(|m| {
                    (d.id.is_empty() || m.id == d.id)
                        && m.name == d.name.trim()
                        && m.sequence == d.sequence.trim()
                })
        });
        if saved {
            self.draft = None;
            self.recording = None;
        }
    }
    /// The remote of another brand: the macro being written, and its recording, were
    /// the other remote's, and are dropped (#870 review: saved on the new brand, the
    /// draft replaced its macro of the same id).
    pub fn set_brand(&mut self, brand: Brand) {
        if brand != self.brand {
            self.draft = None;
            self.recording = None;
        }
        self.brand = brand;
    }
    /// The macro being written, or recorded, when one is.
    pub fn writing(&self) -> Option<Writing> {
        (self.draft.is_some() || self.recording.is_some()).then(|| Writing {
            brand: self.brand,
            draft: self.draft.clone(),
            recording: self.recording,
        })
    }
    /// Takes up `writing` again, on its remote: a panel opened anew for the monitor it
    /// was written for (#870 review: the key that switches the input rebuilds the
    /// layout, and the draft went with the panel).
    pub fn resume(&mut self, writing: Writing) {
        self.brand = writing.brand;
        self.draft = writing.draft;
        self.recording = writing.recording;
    }
    pub fn load(&mut self, state: &State) {
        let c = state.config(self.brand);
        self.ip = c.ip_address.clone();
        self.mac = c.mac_address.clone();
        self.certificate = c.certificate_path.clone();
        self.controller = c.controller_mac.clone();
        self.uuid = c.device_uuid.clone();
        self.setup = !c.paired;
        self.pin.clear();
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        state: Option<&State>,
        busy: bool,
        error: Option<&str>,
    ) -> Option<Did> {
        let mut action = None;
        let mut switch = None;
        ui.horizontal_wrapped(|ui| {
            for brand in [Brand::Samsung, Brand::Hisense] {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(brand.label()).selected(self.brand == brand),
                    )
                    .clicked()
                    && brand != self.brand
                {
                    switch = Some(brand);
                }
            }
        });
        if let Some(brand) = switch {
            return Some(Did::Brand(brand));
        }
        if busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Contacting remote…");
            });
        }
        if let Some(e) = error {
            ui.colored_label(theme::AMBER, e);
            if ui
                .add_enabled(!busy, egui::Button::new("Reload association"))
                .clicked()
            {
                action = Some(Action::Info);
            }
        }
        let empty = Config::default();
        let c = state.map(|s| s.config(self.brand)).unwrap_or(&empty);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if c.paired {
                    "Paired · local network"
                } else {
                    "Network remote · no DDC/CI required"
                })
                .small()
                .color(if c.paired {
                    theme::ACCENT
                } else {
                    theme::MUTED
                }),
            );
        });
        if c.paired {
            ui.horizontal_wrapped(|ui| {
                ui.small(&c.ip_address);
                if ui
                    .add_enabled(!busy, egui::Button::new("Connect").small())
                    .clicked()
                {
                    action = Some(Action::Connect);
                }
                if ui.small_button("Connection settings").clicked() {
                    self.setup = !self.setup;
                }
            });
        }
        ui.add_enabled_ui(!busy, |ui| {
            if self.setup {
                theme::card().show(ui, |ui| {
                    ui.strong("Associate with this screen");
                    field(ui, "Device IPv4 address", &mut self.ip, "192.168.1.20");
                    if ui.button("Discover devices").clicked() {
                        action = Some(Action::Discover);
                    }
                    if let Some(s) = state {
                        for d in &s.devices {
                            if ui
                                .selectable_label(
                                    self.ip == d.ip_address,
                                    format!("{} · {}", d.name, d.ip_address),
                                )
                                .clicked()
                            {
                                self.ip = d.ip_address.clone();
                                self.mac = d.mac_address.clone();
                            }
                        }
                    }
                    field(
                        ui,
                        "Device MAC · for Wake-on-LAN",
                        &mut self.mac,
                        "AA:BB:CC:DD:EE:FF",
                    );
                    if self.brand == Brand::Hisense {
                        field(
                            ui,
                            "VIDAA certificate (.p12)",
                            &mut self.certificate,
                            "Default certificate if left empty",
                        );
                        field(
                            ui,
                            "Controller MAC · this computer",
                            &mut self.controller,
                            "Detected automatically on Linux",
                        );
                    }
                    if ui.button("Save address").clicked() {
                        action = Some(Action::Save {
                            ip_address: self.ip.clone(),
                            mac_address: self.mac.clone(),
                            certificate_path: self.certificate.clone(),
                            device_uuid: self.uuid.clone(),
                            controller_mac: self.controller.clone(),
                        });
                    }
                    if self.brand == Brand::Samsung {
                        if ui.button("Pair Samsung").clicked() {
                            action = Some(Action::Pair {
                                ip_address: self.ip.clone(),
                                mac_address: self.mac.clone(),
                                pin: String::new(),
                            });
                        }
                        ui.weak("Accept LittleBigMouse on the Samsung screen.");
                    } else {
                        // The agent talks to the saved display: the form must be showing it.
                        let saved = !c.ip_address.is_empty() && self.ip.trim() == c.ip_address;
                        if !saved {
                            ui.weak("Save this address before pairing.");
                        }
                        if ui
                            .add_enabled(saved, egui::Button::new("Request VIDAA PIN"))
                            .clicked()
                        {
                            action = Some(Action::RequestPin {
                                ip_address: self.ip.trim().to_owned(),
                            });
                        }
                        field(ui, "PIN displayed on the screen", &mut self.pin, "4 digits");
                        if ui
                            .add_enabled(
                                saved && self.pin.len() == 4,
                                egui::Button::new("Pair VIDAA"),
                            )
                            .clicked()
                        {
                            action = Some(Action::Pair {
                                ip_address: self.ip.clone(),
                                mac_address: self.mac.clone(),
                                pin: self.pin.clone(),
                            });
                        }
                    }
                });
            }
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .corner_radius(24)
                .inner_margin(14)
                .stroke(egui::Stroke::new(1., theme::BORDER))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(self.brand.label()).strong().size(14.));
                        ui.add_space(4.);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(
                                    !c.mac_address.is_empty(),
                                    egui::Button::new("Wake").fill(theme::SELECTED),
                                )
                                .clicked()
                            {
                                action = Some(Action::Wake);
                            }
                            if ui
                                .add_enabled(
                                    c.paired,
                                    egui::Button::new("Power")
                                        .fill(egui::Color32::from_rgb(79, 37, 45)),
                                )
                                .clicked()
                            {
                                action = Some(Action::Key {
                                    key: if self.brand == Brand::Samsung {
                                        "KEY_POWEROFF"
                                    } else {
                                        "KEY_POWER"
                                    }
                                    .into(),
                                });
                            }
                        });
                        ui.add_enabled_ui(c.paired, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                key_button(ui, "Home", "KEY_HOME", &mut action);
                                key_button(ui, "Menu", "KEY_MENU", &mut action);
                                key_button(ui, "Source", "KEY_SOURCE", &mut action);
                            });
                            ui.add_space(6.);
                            ui.horizontal(|ui| {
                                ui.add_space(((ui.available_width() - 140.) * 0.5).max(0.));
                                egui::Grid::new("remote-pad").spacing(vec2(4., 4.)).show(
                                    ui,
                                    |ui| {
                                        ui.allocate_space(vec2(44., 44.));
                                        arrow(ui, 0, "Up", "KEY_UP", &mut action);
                                        ui.end_row();
                                        arrow(ui, 3, "Left", "KEY_LEFT", &mut action);
                                        if ui
                                            .add_sized(
                                                [44., 44.],
                                                egui::Button::new("OK")
                                                    .fill(theme::SELECTED)
                                                    .corner_radius(22),
                                            )
                                            .clicked()
                                        {
                                            action = Some(Action::Key {
                                                key: "KEY_ENTER".into(),
                                            });
                                        }
                                        arrow(ui, 1, "Right", "KEY_RIGHT", &mut action);
                                        ui.end_row();
                                        ui.allocate_space(vec2(44., 44.));
                                        arrow(ui, 2, "Down", "KEY_DOWN", &mut action);
                                        ui.end_row();
                                    },
                                );
                            });
                            ui.add_space(6.);
                            ui.horizontal_wrapped(|ui| {
                                key_button(ui, "Back", "KEY_RETURN", &mut action);
                                key_button(ui, "Exit", "KEY_EXIT", &mut action);
                            });
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                key_button(ui, "Vol −", "KEY_VOLDOWN", &mut action);
                                key_button(ui, "Mute", "KEY_MUTE", &mut action);
                                key_button(ui, "Vol +", "KEY_VOLUP", &mut action);
                            });
                            ui.horizontal_wrapped(|ui| {
                                media_button(ui, "Rewind", "KEY_REWIND", 0, &mut action);
                                media_button(ui, "Play / pause", "KEY_PLAYPAUSE", 1, &mut action);
                                media_button(ui, "Forward", "KEY_FF", 2, &mut action);
                                media_button(ui, "Stop", "KEY_STOP", 3, &mut action);
                            });
                            ui.horizontal_wrapped(|ui| {
                                key_button(ui, "Ch −", "KEY_CHDOWN", &mut action);
                                key_button(ui, "Ch +", "KEY_CHUP", &mut action);
                            });
                        });
                    });
                });
            if let Some(note) = state.and_then(|s| s.note.as_deref()) {
                ui.label(RichText::new(note).small().color(theme::MUTED));
            }
            ui.add_enabled_ui(c.paired, |ui| {
                if self.brand == Brand::Hisense {
                    if let Some(v) = self.volume.as_mut() {
                        let response = ui.add(egui::Slider::new(v, 0..=100).text("Volume"));
                        if response.drag_stopped() || (response.changed() && !response.dragged()) {
                            action = Some(Action::VolumeSet { value: *v });
                        }
                    }
                    if ui.button("Read volume").clicked() {
                        action = Some(Action::VolumeRead);
                    }
                }
                egui::CollapsingHeader::new("Macros and picture settings").show(ui, |ui| {
                    self.macros(ui, &c.macros, &mut action);
                    if self.brand == Brand::Hisense {
                        ui.separator();
                        if ui.button("Read VIDAA picture settings").clicked() {
                            action = Some(Action::PictureRead);
                        }
                        if let Some(s) = state {
                            for setting in &s.picture_settings {
                                if ui
                                    .selectable_label(
                                        self.menu_id == setting.menu_id,
                                        format!(
                                            "{} · {} = {}",
                                            setting.menu_id, setting.name, setting.value
                                        ),
                                    )
                                    .clicked()
                                {
                                    self.menu_id = setting.menu_id;
                                    if let Ok(v) = setting.value.parse() {
                                        self.menu_value = v;
                                    }
                                }
                            }
                        }
                        ui.horizontal(|ui| {
                            ui.label("Menu ID");
                            ui.add(egui::DragValue::new(&mut self.menu_id).range(1..=999));
                            ui.label("Value");
                            ui.add(egui::DragValue::new(&mut self.menu_value).range(-1000..=1000));
                        });
                        if ui.button("Apply picture value").clicked() {
                            action = Some(Action::PictureSet {
                                menu_id: self.menu_id,
                                value: self.menu_value,
                            });
                        }
                        egui::CollapsingHeader::new("Experimental laser control").show(ui, |ui| {
                            field(
                                ui,
                                "Platform action",
                                &mut self.platform,
                                "changelaserluminance",
                            );
                            ui.add(egui::Slider::new(&mut self.level, 0..=10).text("Level"));
                            if ui.button("Send laser level").clicked() {
                                action = Some(Action::Platform {
                                    name: self.platform.clone(),
                                    value: self.level,
                                });
                            }
                        });
                    }
                });
            });
        });
        if let (Some(Action::Key { key }), Some(last), Some(draft)) =
            (&action, self.recording.as_mut(), self.draft.as_mut())
        {
            let now = ui.input(|i| i.time);
            let pause = last.map(|t| ((now - t) * 1000.) as u64);
            draft.sequence = recorded(&draft.sequence, key, pause);
            *last = Some(now);
        }
        action.map(|action| {
            Did::Command(Command {
                brand: self.brand,
                action,
            })
        })
    }

    fn macros(&mut self, ui: &mut egui::Ui, macros: &[Macro], action: &mut Option<Action>) {
        ui.label(
            RichText::new(
                "A macro presses remote keys in turn. KEY_LEFT*8 presses Left 8 times; a \
                 number after a key is the wait after it, in ms. Pressing an arrow more \
                 times than a list is long ends on its edge, whatever was selected: a \
                 fixed place to count from.",
            )
            .small()
            .color(theme::MUTED),
        );
        for m in macros {
            ui.horizontal_wrapped(|ui| {
                ui.label(&m.name).on_hover_text(&m.sequence);
                let play = ui.small_button("Play");
                play.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled(),
                        format!("Play {}", m.name),
                    )
                });
                if play.clicked() {
                    *action = Some(Action::RunMacro { id: m.id.clone() });
                }
                let edit = ui.add_enabled(self.draft.is_none(), egui::Button::new("Edit").small());
                edit.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled() && self.draft.is_none(),
                        format!("Edit {}", m.name),
                    )
                });
                if edit.clicked() {
                    self.draft = Some(Draft {
                        id: m.id.clone(),
                        name: m.name.clone(),
                        sequence: m.sequence.clone(),
                        saving: false,
                    });
                }
                let delete = ui.small_button("Delete");
                delete.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled(),
                        format!("Delete {}", m.name),
                    )
                });
                if delete.clicked() {
                    *action = Some(Action::DeleteMacro { id: m.id.clone() });
                }
            });
        }
        let Some(draft) = self.draft.as_mut() else {
            if ui.button("New macro").clicked() {
                self.draft = Some(Draft {
                    name: unused_name(macros),
                    ..Default::default()
                });
            }
            return;
        };
        let recording = self.recording.is_some();
        let (mut toggle, mut cancel) = (false, false);
        theme::card().show(ui, |ui| {
            field(ui, "Macro name", &mut draft.name, "HDMI 1");
            ui.label(RichText::new("Remote key sequence").small().color(theme::MUTED));
            let response = ui.add(
                egui::TextEdit::multiline(&mut draft.sequence)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("KEY_SOURCE,1500,KEY_LEFT*8,KEY_RIGHT*2,KEY_ENTER"),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::TextEdit,
                    ui.is_enabled(),
                    "Remote key sequence",
                )
            });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(egui::Button::new(if recording { "Stop recording" } else { "Record keys" }).selected(recording))
                    .on_hover_text("The keys pressed on the remote above are added to the sequence, with the pauses between them")
                    .clicked()
                {
                    toggle = true;
                }
                if ui
                    .add_enabled(!draft.sequence.trim().is_empty(), egui::Button::new("Try"))
                    .clicked()
                {
                    *action = Some(Action::Macro {
                        sequence: draft.sequence.clone(),
                    });
                }
                if ui
                    .add_enabled(
                        !draft.sequence.trim().is_empty() && !draft.name.trim().is_empty(),
                        egui::Button::new("Save macro"),
                    )
                    .clicked()
                {
                    draft.saving = true;
                    *action = Some(Action::SaveMacro {
                        id: draft.id.clone(),
                        name: draft.name.clone(),
                        sequence: draft.sequence.clone(),
                    });
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        if toggle {
            self.recording = if recording { None } else { Some(None) };
        }
        if cancel {
            self.draft = None;
            self.recording = None;
        }
    }
}

/// `sequence` with `key` pressed after it, `pause` ms after the previous key: a pause
/// long enough to be a wait for the screen is kept (to 100 ms, at most 3 s), and a key
/// pressed again without one adds to the count of the previous.
pub fn recorded(sequence: &str, key: &str, pause: Option<u64>) -> String {
    let mut parts: Vec<String> = sequence
        .split([',', ';', '+', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let ends_on_key = parts.last().is_some_and(|p| p.parse::<u64>().is_err());
    if let Some(pause) = pause.filter(|p| *p >= 600 && ends_on_key) {
        parts.push(((pause.min(3000) + 50) / 100 * 100).to_string());
    } else if let Some(last) = parts.last_mut().filter(|_| ends_on_key) {
        let (name, count) = match last.split_once('*') {
            Some((name, count)) => (name.trim().to_owned(), count.trim().parse::<u32>().ok()),
            None => (last.clone(), Some(1)),
        };
        if name.eq_ignore_ascii_case(key) {
            if let Some(count) = count {
                *last = format!("{key}*{}", count + 1);
                return parts.join(",");
            }
        }
    }
    parts.push(key.to_owned());
    parts.join(",")
}
fn field(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) {
    ui.label(RichText::new(label).small().color(theme::MUTED));
    let response = ui.add(
        egui::TextEdit::singleline(value)
            .desired_width(f32::INFINITY)
            .hint_text(hint),
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, ui.is_enabled(), label)
    });
}
fn key_button(ui: &mut egui::Ui, label: &str, key: &str, action: &mut Option<Action>) {
    if ui.button(label).clicked() {
        *action = Some(Action::Key { key: key.into() });
    }
}
fn arrow(ui: &mut egui::Ui, rotation: u8, label: &str, key: &str, action: &mut Option<Action>) {
    let response = ui.add_sized([44., 44.], egui::Button::new("").corner_radius(22));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    let c = response.rect.center();
    let transform = |x: f32, y: f32| {
        let (x, y) = match rotation {
            1 => (-y, x),
            2 => (-x, -y),
            3 => (y, -x),
            _ => (x, y),
        };
        c + vec2(x, y)
    };
    ui.painter().add(egui::Shape::line(
        vec![transform(-6., 3.), transform(0., -3.), transform(6., 3.)],
        egui::Stroke::new(
            1.8,
            if ui.is_enabled() {
                theme::TEXT
            } else {
                theme::MUTED.gamma_multiply(0.4)
            },
        ),
    ));
    if response.clicked() {
        *action = Some(Action::Key { key: key.into() });
    }
}

fn media_button(ui: &mut egui::Ui, label: &str, key: &str, kind: u8, action: &mut Option<Action>) {
    let r = ui.add_sized([42., 30.], egui::Button::new(""));
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label));
    let c = r.rect.center();
    let color = if ui.is_enabled() {
        theme::TEXT
    } else {
        theme::MUTED.gamma_multiply(0.4)
    };
    let triangle = |x: f32, reverse: bool| {
        let sign = if reverse { -1. } else { 1. };
        ui.painter().add(egui::Shape::convex_polygon(
            vec![
                c + vec2(x - 3. * sign, -5.),
                c + vec2(x - 3. * sign, 5.),
                c + vec2(x + 4. * sign, 0.),
            ],
            color,
            egui::Stroke::NONE,
        ));
    };
    match kind {
        0 | 2 => {
            triangle(-4., kind == 0);
            triangle(4., kind == 0);
        }
        1 => {
            triangle(-4., false);
            ui.painter().line_segment(
                [c + vec2(5., -5.), c + vec2(5., 5.)],
                egui::Stroke::new(2., color),
            );
        }
        _ => {
            ui.painter()
                .rect_filled(egui::Rect::from_center_size(c, vec2(9., 9.)), 1., color);
        }
    }
    if r.clicked() {
        *action = Some(Action::Key { key: key.into() });
    }
}
