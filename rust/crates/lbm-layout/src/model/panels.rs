//! What this machine remembers of the panels it shares with others, from one rebuild to
//! the next and across restarts (docs/multi-pc.md, "Panel memory"): the id a panel
//! seen by two machines was given, the model its size is calibrated under, and whether
//! the user wants its inputs kept apart.
//!
//! All of it is read before anything else of a layout, by the merge of the remotes
//! ([`crate::remote::merge_remote`]): it decides which monitors there are, hence the
//! layout id and the profile loaded for it, so it cannot live in that profile.

use std::collections::BTreeMap;

use super::{Layout, Monitor, MonitorModel};

/// What is remembered of one panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelSettings {
    /// The id of the monitor the panel was last seen as while two machines showed it
    /// (the id this machine gave it, through its own input). A rebuild that only sees
    /// the panel through another machine's input names its monitor so, rather than as
    /// that input would name it: the layout id, and with it the placement, stay.
    pub id: Option<String>,
    /// The model (its code, [`Monitor::model`]) of that monitor: the one its size and
    /// borders are calibrated under. The rebuild that names the panel by [`Self::id`]
    /// gives it this model too, rather than the one of the input's product code: the
    /// panel keeps its calibration, hence its zone, whichever input shows it.
    pub model: Option<String>,
    /// The user wants each machine's input of this panel to stay a monitor of its own:
    /// picture-by-picture, where the panel shows both machines side by side and each
    /// half needs its own place and zone. Neither identity nor panel key merges them.
    pub keep_inputs_separate: bool,
}

impl PanelSettings {
    /// Nothing worth storing.
    pub fn is_empty(&self) -> bool {
        self.id.is_none() && self.model.is_none() && !self.keep_inputs_separate
    }
}

/// The remembered panels, by [`panel_memory_key`] for the ids and models, by any of
/// a panel's keys for [`PanelSettings::keep_inputs_separate`] ([`with_inputs_separate`]).
pub type PanelMemory = BTreeMap<String, PanelSettings>;

/// The key a panel's id and model are remembered by: its [`super::panel_identity`],
/// the same through every input, else its [`super::panel_key`] (a monitor whose inputs
/// share one EDID has no other way to be recognised, and needs none). `None` for a
/// panel neither recognises: it is never merged with anything either.
pub fn panel_memory_key<'a>(identity: Option<&'a str>, key: Option<&'a str>) -> Option<&'a str> {
    identity.or(key)
}

/// Whether the panel of this identity and panel key has its inputs kept apart: the
/// choice may be stored under either ([`with_inputs_separate`]).
pub fn keeps_inputs_separate(
    memory: &PanelMemory,
    identity: Option<&str>,
    key: Option<&str>,
) -> bool {
    [identity, key]
        .into_iter()
        .flatten()
        .any(|k| memory.get(k).is_some_and(|s| s.keep_inputs_separate))
}

/// Sets [`PanelSettings::keep_inputs_separate`] under `key` alone; whether it changed.
/// An entry left with nothing to say is dropped. The choice of a monitor, which knows
/// which keys to set, is [`with_inputs_separate`].
pub fn set_keep_inputs_separate(memory: &mut PanelMemory, key: &str, separate: bool) -> bool {
    let entry = memory.entry(key.to_owned()).or_default();
    let changed = entry.keep_inputs_separate != separate;
    entry.keep_inputs_separate = separate;
    if entry.is_empty() {
        memory.remove(key);
    }
    changed
}

/// `memory` with the inputs of `monitor`'s panel kept apart, or merged again.
///
/// Kept apart under the monitor's panel key, which only its own inputs carry when they
/// share one EDID, and under its identity too when no other monitor of `layout` has
/// it: the identity is what recognises the input of another product code (the G80SD's
/// HDMI next to its DisplayPort), but two units of one model can share it through a
/// placeholder serial, and the choice made for one must not split the other.
///
/// Merged again under every key of the monitor, and of every other half of the same
/// panel: those of its panel key, those of its identity when the choice is stored
/// under it. Either half undoes the split, whichever key it was stored under.
pub fn with_inputs_separate(
    memory: &PanelMemory,
    layout: &Layout,
    monitor: &Monitor,
    separate: bool,
) -> PanelMemory {
    let mut memory = memory.clone();
    let identity = monitor.panel_identity.as_deref();
    let key = monitor.panel_key.as_deref();
    if separate {
        let identity_unique = identity.is_some_and(|identity| {
            !layout
                .monitors()
                .iter()
                .any(|m| m.id != monitor.id && m.panel_identity.as_deref() == Some(identity))
        });
        let keys = [key, identity.filter(|_| identity_unique)];
        for k in keys.into_iter().flatten() {
            memory.entry(k.to_owned()).or_default().keep_inputs_separate = true;
        }
        return memory;
    }
    let by_identity =
        identity.is_some_and(|i| memory.get(i).is_some_and(|s| s.keep_inputs_separate));
    let mut keys: Vec<&str> = Vec::new();
    for m in layout.monitors() {
        let half = m.id == monitor.id
            || (key.is_some() && m.panel_key.as_deref() == key)
            || (by_identity && m.panel_identity.as_deref() == identity);
        if half {
            keys.extend(m.panel_identity.as_deref());
            keys.extend(m.panel_key.as_deref());
        }
    }
    keys.extend(identity);
    keys.extend(key);
    for k in keys {
        if let Some(entry) = memory.get_mut(k) {
            entry.keep_inputs_separate = false;
            if entry.is_empty() {
                memory.remove(k);
            }
        }
    }
    memory
}

/// The code of the model a half of a panel kept apart is calibrated under: the model
/// of the whole panel, then `~` and the monitor's id. Each half has a size of its own,
/// and calibrating one must leave the whole panel's alone, which the layout of the
/// merged panel uses.
pub fn split_model_code(model: &str, monitor: &str) -> String {
    format!("{model}{SPLIT_MODEL}{monitor}")
}

/// What [`split_model_code`] puts between the panel's model and the monitor.
const SPLIT_MODEL: char = '~';

/// The panel's own model code of a [`Monitor::model`]: the code itself, or the code of
/// the whole panel for a half kept apart ([`split_model_code`]). What the hardware
/// reports (its PnP code), for whatever compares the two.
pub fn panel_model_code(model: &str) -> &str {
    model
        .split_once(SPLIT_MODEL)
        .map_or(model, |(panel, _)| panel)
}

impl Monitor {
    /// [`panel_memory_key`] of this monitor.
    pub fn panel_memory_key(&self) -> Option<&str> {
        panel_memory_key(self.panel_identity.as_deref(), self.panel_key.as_deref())
    }
}

impl Layout {
    /// What is remembered of the panel known by `key` ([`panel_memory_key`]).
    pub fn panel_settings(&self, key: Option<&str>) -> Option<&PanelSettings> {
        self.panels.get(key?)
    }

    /// Whether the user wants the inputs of `monitor`'s panel kept apart.
    pub fn keeps_inputs_separate(&self, monitor: &Monitor) -> bool {
        keeps_inputs_separate(
            &self.panels,
            monitor.panel_identity.as_deref(),
            monitor.panel_key.as_deref(),
        )
    }

    /// [`set_keep_inputs_separate`] of the layout's memory.
    pub fn set_keep_inputs_separate(&mut self, key: &str, separate: bool) -> bool {
        set_keep_inputs_separate(&mut self.panels, key, separate)
    }

    /// Remembers the id and model of every panel two machines show now: a monitor
    /// whose sources are on more than one machine, recognised by a [`panel_memory_key`]
    /// no other monitor of the layout has (two units of one model may share a
    /// placeholder serial, and an id remembered for both would be the wrong one for one
    /// of them). Whether anything changed, which is then worth storing.
    pub fn remember_panel_ids(&mut self) -> bool {
        let mut learnt: Vec<(String, String, String)> = Vec::new();
        for monitor in &self.monitors {
            let Some(key) = monitor.panel_memory_key() else {
                continue;
            };
            let twins = self
                .monitors
                .iter()
                .filter(|m| m.panel_memory_key() == Some(key))
                .count();
            if twins > 1 || !self.spans_machines(monitor) {
                continue;
            }
            learnt.push((key.to_owned(), monitor.id.clone(), monitor.model.clone()));
        }
        let mut changed = false;
        for (key, id, model) in learnt {
            let entry = self.panels.entry(key).or_default();
            if entry.id.as_deref() != Some(id.as_str()) || entry.model.as_deref() != Some(&model) {
                entry.id = Some(id);
                entry.model = Some(model);
                changed = true;
            }
        }
        changed
    }

    /// Gives each half of a panel kept apart a model of its own ([`split_model_code`]),
    /// a copy of the whole panel's to start from: a monitor kept apart that another
    /// monitor of the layout shares a panel key or identity with. A panel kept apart
    /// that only one machine shows now is whole again, and keeps the whole panel's.
    pub fn split_models_of_separate_inputs(&mut self) {
        let halves: Vec<usize> = (0..self.monitors.len())
            .filter(|&i| {
                let monitor = &self.monitors[i];
                self.keeps_inputs_separate(monitor)
                    && self.monitors.iter().enumerate().any(|(j, other)| {
                        j != i && same_panel(monitor, other) && self.keeps_inputs_separate(other)
                    })
            })
            .collect();
        for i in halves {
            let monitor = &self.monitors[i];
            if panel_model_code(&monitor.model) != monitor.model {
                continue;
            }
            let code = split_model_code(&monitor.model, &monitor.id);
            let whole = self.model(&monitor.model).cloned();
            self.get_or_add_model(&code, |code| MonitorModel {
                pnp_code: code.to_owned(),
                detected_size: None,
                unresolved_stored_size: None,
                ..whole.unwrap_or_else(|| MonitorModel::new(code))
            });
            self.monitors[i].model = code;
        }
    }

    /// Whether the monitor's sources are on more than one machine: a panel two
    /// machines show.
    pub fn spans_machines(&self, monitor: &Monitor) -> bool {
        let mut hosts: Vec<Option<&str>> = monitor
            .sources
            .iter()
            .filter_map(|id| self.source(id))
            .map(|s| s.source.host.as_deref())
            .collect();
        hosts.sort_unstable();
        hosts.dedup();
        hosts.len() > 1
    }
}

/// Whether two monitors carry one of the same panel's keys.
fn same_panel(a: &Monitor, b: &Monitor) -> bool {
    let same = |x: &Option<String>, y: &Option<String>| x.is_some() && x == y;
    same(&a.panel_key, &b.panel_key) || same(&a.panel_identity, &b.panel_identity)
}
