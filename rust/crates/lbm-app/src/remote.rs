use crate::vcp::Key;
use lbm_ipc::remote::{Action, Brand, Command, State};
use serde_json::{json, Value};
#[derive(Default)]
pub struct Controller {
    key: Option<Key>,
    generation: u64,
    pending: Option<(u64, u64, bool)>,
    pub state: Option<State>,
    pub error: Option<String>,
    /// Whether the last request gave a source its macro: asked under "Shared screen",
    /// where the remote's own error is not shown (#870 review).
    source_macro: bool,
    pub panel: lbm_ui::remote::Panel,
    /// The macro being written for a monitor, by layout and monitor id, while another
    /// key is selected: a rebuild selects none, then the same monitor at another
    /// revision, and the key that switches the input is what rebuilds (#870 review).
    writing: Option<(String, String, lbm_ui::remote::Writing)>,
}
impl Controller {
    pub fn select(&mut self, key: Option<Key>) {
        if key != self.key {
            if let (Some(k), Some(writing)) = (&self.key, self.panel.writing()) {
                self.writing = Some((k.layout.clone(), k.monitor.clone(), writing));
            }
            self.generation += 1;
            self.key = key;
            self.state = None;
            self.error = None;
            self.panel = Default::default();
            if self
                .key
                .as_ref()
                .is_some_and(|k| k.monitor.starts_with("HEC"))
            {
                self.panel.brand = Brand::Hisense;
            }
            let back = |(layout, monitor, _): &(String, String, _)| {
                self.key
                    .as_ref()
                    .is_some_and(|k| &k.layout == layout && &k.monitor == monitor)
            };
            if self.writing.as_ref().is_some_and(back) {
                let (_, _, writing) = self.writing.take().expect("checked above");
                self.panel.resume(writing);
            }
        }
    }
    pub fn switch(&mut self, brand: Brand) {
        self.generation += 1;
        self.panel.set_brand(brand);
        self.state = None;
        self.error = None;
    }
    /// The monitor whose remote this is.
    pub fn monitor(&self) -> Option<&str> {
        self.key.as_ref().map(|k| k.monitor.as_str())
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub fn needs_read(&self) -> bool {
        self.key.is_some() && !self.busy() && self.state.is_none() && self.error.is_none()
    }
    pub fn request(&mut self, id: u64, command: Command) -> Option<Value> {
        if self.busy() {
            return None;
        }
        let key = self.key.as_ref()?;
        let load = matches!(
            command.action,
            Action::Info | Action::Save { .. } | Action::Pair { .. } | Action::RequestPin { .. }
        );
        self.source_macro = matches!(command.action, Action::SetSourceMacro { .. });
        self.pending = Some((id, self.generation, load));
        self.error = None;
        Some(
            json!({"LayoutId":key.layout,"LayoutRevision":key.revision,"Monitor":key.monitor,"Command":command}),
        )
    }
    pub fn answered(&mut self, id: u64, result: &Result<Value, String>) -> bool {
        let Some((expected, generation, load)) = self.pending else {
            return false;
        };
        if expected != id {
            return false;
        }
        self.pending = None;
        if generation == self.generation {
            match result
                .clone()
                .and_then(|v| serde_json::from_value::<State>(v).map_err(|e| e.to_string()))
            {
                Ok(state) => {
                    self.panel.observed(&state);
                    if load {
                        self.panel.load(&state);
                    }
                    self.state = Some(state);
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
        true
    }
    /// Why the last choice of a source's macro was refused, for `monitor`.
    pub fn source_macro_refused(&self, monitor: &str) -> Option<&str> {
        self.error
            .as_deref()
            .filter(|_| self.source_macro && self.monitor() == Some(monitor))
    }
    /// Whether the agent has a remote of either brand paired with the selected monitor.
    pub fn paired(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|s| s.samsung.paired || s.hisense.paired)
    }
    pub fn recognized(&self) -> bool {
        self.key
            .as_ref()
            .is_some_and(|k| k.monitor.starts_with("SAM") || k.monitor.starts_with("HEC"))
            || self.state.as_ref().is_some_and(|s| {
                !s.samsung.ip_address.is_empty() || !s.hisense.ip_address.is_empty()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(id: &str) -> Key {
        Key {
            layout: "layout".into(),
            revision: 1,
            monitor: id.into(),
        }
    }
    #[test]
    fn late_remote_responses_cannot_repopulate_another_monitor_or_brand() {
        let mut c = Controller::default();
        c.select(Some(key("SAM1")));
        c.request(
            1,
            Command {
                brand: Brand::Samsung,
                action: Action::Info,
            },
        );
        c.select(Some(key("HEC1")));
        assert!(!c.answered(2, &Err("other request".into())));
        c.answered(1, &Ok(serde_json::to_value(State::default()).unwrap()));
        assert!(c.state.is_none());
        assert!(c.needs_read());
        assert_eq!(c.panel.brand, Brand::Hisense);
        c.request(
            3,
            Command {
                brand: Brand::Hisense,
                action: Action::Info,
            },
        );
        c.switch(Brand::Samsung);
        c.answered(3, &Err("old Hisense error".into()));
        assert!(c.error.is_none());
        assert!(c.needs_read());
    }

    #[test]
    fn a_macro_being_written_outlives_a_rebuild_of_its_monitor() {
        use egui_kittest::{kittest::Queryable, Harness};
        let paired = || {
            Some(State {
                samsung: lbm_ipc::remote::Config {
                    ip_address: "192.168.1.20".into(),
                    paired: true,
                    ..Default::default()
                },
                ..Default::default()
            })
        };
        let at = |revision, monitor: &str| Key {
            layout: "layout".into(),
            revision,
            monitor: monitor.into(),
        };
        let mut c = Controller::default();
        c.select(Some(at(1, "SAM1")));
        c.state = paired();
        let mut h = Harness::builder()
            .with_size(egui::vec2(400., 1000.))
            .build_ui_state(
                |ui, c: &mut Controller| {
                    let state = c.state.clone();
                    c.panel.show(ui, state.as_ref(), false, None);
                },
                c,
            );
        h.run();
        h.get_by_label("Macros and picture settings").click();
        h.run();
        h.get_by_label("New macro").click();
        h.run();
        h.get_by_label("Record keys").click();
        h.run();
        assert!(h.query_by_label("Cancel").is_some());

        // (The section stays open: egui keeps it by its id.)
        // The key that switches the input rebuilds the layout: no key while the window
        // reloads, then the same monitor at the next revision.
        h.state_mut().select(None);
        h.state_mut().select(Some(at(2, "SAM1")));
        h.state_mut().state = paired();
        h.run();
        assert!(h.query_by_label("Cancel").is_some(), "still recording");
        assert!(h.query_by_label("Save macro").is_some());

        // Another monitor has nothing being written; the first gets its draft back.
        h.state_mut().select(Some(at(2, "SAM2")));
        h.state_mut().state = paired();
        h.run();
        assert!(h.query_by_label("Save macro").is_none());
        h.state_mut().select(Some(at(2, "SAM1")));
        h.state_mut().state = paired();
        h.run();
        assert!(h.query_by_label("Save macro").is_some());
    }
}
