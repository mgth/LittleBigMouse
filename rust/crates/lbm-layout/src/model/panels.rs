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

/// What is remembered of one panel, under one of its keys ([`PanelMemory`]).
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
    /// With [`Self::keep_inputs_separate`]: the panel keys of all the panel's inputs
    /// when the choice was made, this one among them. Merging them again clears every
    /// one of them, whichever inputs are seen then.
    pub inputs: Vec<String>,
}

impl PanelSettings {
    /// Nothing worth storing.
    pub fn is_empty(&self) -> bool {
        self.id.is_none()
            && self.model.is_none()
            && !self.keep_inputs_separate
            && self.inputs.is_empty()
    }
}

/// The remembered panels, by key.
///
/// The id and model under every [`super::panel_key`] and [`super::panel_identity`] of
/// the panel's inputs that no other monitor has ([`Layout::remember_panel_ids`]): a
/// remote's input is recognised by its own key, whichever of them it gives (a binary
/// serial only, a model name only on one input), and the key two monitors share
/// remembers nothing.
///
/// [`PanelSettings::keep_inputs_separate`] under the panel keys of the inputs alone
/// ([`with_inputs_separate`]): an identity can be shared by two units of one model
/// through a placeholder serial, and a choice stored under it would split a twin
/// connected later. The keys of the inputs are all known when the choice is made: the
/// panel is then one monitor with a source per machine.
pub type PanelMemory = BTreeMap<String, PanelSettings>;

/// Whether the input of this panel key is kept apart from the panel's other inputs.
pub fn keeps_inputs_separate(memory: &PanelMemory, key: Option<&str>) -> bool {
    key.and_then(|key| memory.get(key))
        .is_some_and(|s| s.keep_inputs_separate)
}

/// Sets [`PanelSettings::keep_inputs_separate`] under `key` alone, with `key` as its
/// only input; whether it changed. An entry left with nothing to say is dropped. The
/// choice of a monitor, which knows the keys of all its inputs, is
/// [`with_inputs_separate`].
pub fn set_keep_inputs_separate(memory: &mut PanelMemory, key: &str, separate: bool) -> bool {
    let entry = memory.entry(key.to_owned()).or_default();
    let changed = entry.keep_inputs_separate != separate;
    entry.keep_inputs_separate = separate;
    entry.inputs = if separate {
        vec![key.to_owned()]
    } else {
        Vec::new()
    };
    if entry.is_empty() {
        memory.remove(key);
    }
    changed
}

/// `memory` with the inputs of `monitor`'s panel kept apart, or merged again.
///
/// Kept apart under the panel key of each of its inputs ([`Layout::input_keys`]), each
/// recording all of them: a panel two machines show is one monitor with a source per
/// machine when the choice is made, and every input it has is there to be read.
///
/// Merged again under those keys, and under every key any of them recorded: either
/// half undoes the split, whichever halves are seen then. A choice stored under one of
/// the identities by an earlier build is cleared too.
pub fn with_inputs_separate(
    memory: &PanelMemory,
    layout: &Layout,
    monitor: &Monitor,
    separate: bool,
) -> PanelMemory {
    let mut memory = memory.clone();
    let keys = layout.input_keys(monitor);
    if separate {
        for key in &keys {
            let entry = memory.entry(key.clone()).or_default();
            entry.keep_inputs_separate = true;
            entry.inputs = keys.clone();
        }
        return memory;
    }
    let mut all = keys.clone();
    for key in &keys {
        if let Some(settings) = memory.get(key) {
            all.extend(settings.inputs.iter().cloned());
        }
    }
    all.extend(layout.input_identities(monitor));
    for key in all {
        if let Some(entry) = memory.get_mut(&key) {
            entry.keep_inputs_separate = false;
            entry.inputs.clear();
            if entry.is_empty() {
                memory.remove(&key);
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

impl Layout {
    /// What is remembered under `key`, a panel key or identity.
    pub fn panel_settings(&self, key: Option<&str>) -> Option<&PanelSettings> {
        self.panels.get(key?)
    }

    /// The panel keys of the monitor's inputs: its own and its sources' (a remote's
    /// input may give another), sorted, each once.
    pub fn input_keys(&self, monitor: &Monitor) -> Vec<String> {
        self.input_values(
            monitor,
            |m| m.panel_key.as_deref(),
            |s| s.panel_key.as_deref(),
        )
    }

    /// The panel identities of the monitor's inputs, as [`Self::input_keys`].
    pub fn input_identities(&self, monitor: &Monitor) -> Vec<String> {
        self.input_values(
            monitor,
            |m| m.panel_identity.as_deref(),
            |s| s.panel_identity.as_deref(),
        )
    }

    fn input_values(
        &self,
        monitor: &Monitor,
        own: impl Fn(&Monitor) -> Option<&str>,
        of_source: impl Fn(&super::DisplaySource) -> Option<&str>,
    ) -> Vec<String> {
        let mut values: Vec<String> = own(monitor)
            .into_iter()
            .chain(
                monitor
                    .sources
                    .iter()
                    .filter_map(|id| self.source(id))
                    .filter_map(|s| of_source(&s.source)),
            )
            .map(str::to_owned)
            .collect();
        values.sort();
        values.dedup();
        values
    }

    /// Whether the user wants the inputs of `monitor`'s panel kept apart: any of its
    /// inputs is.
    pub fn keeps_inputs_separate(&self, monitor: &Monitor) -> bool {
        self.input_keys(monitor)
            .iter()
            .any(|key| keeps_inputs_separate(&self.panels, Some(key)))
    }

    /// [`set_keep_inputs_separate`] of the layout's memory.
    pub fn set_keep_inputs_separate(&mut self, key: &str, separate: bool) -> bool {
        set_keep_inputs_separate(&mut self.panels, key, separate)
    }

    /// Remembers the id and model of every panel two machines show now (a monitor
    /// whose sources are on more than one machine), under each of its inputs' panel
    /// keys and identities that no other monitor of the layout has: two units of one
    /// model may share a placeholder serial, and an id remembered for both would be the
    /// wrong one for one of them. Whether anything changed, which is then worth storing.
    pub fn remember_panel_ids(&mut self) -> bool {
        let keys_of = |m: &Monitor| {
            let mut keys = self.input_keys(m);
            keys.extend(self.input_identities(m));
            keys
        };
        let all: Vec<Vec<String>> = self.monitors.iter().map(keys_of).collect();
        let mut learnt: Vec<(String, String, String)> = Vec::new();
        for (i, monitor) in self.monitors.iter().enumerate() {
            if !self.spans_machines(monitor) {
                continue;
            }
            for key in &all[i] {
                let shared = all
                    .iter()
                    .enumerate()
                    .any(|(j, keys)| j != i && keys.contains(key));
                if !shared {
                    learnt.push((key.clone(), monitor.id.clone(), monitor.model.clone()));
                }
            }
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

    /// Gives each monitor whose inputs are kept apart a model of its own
    /// ([`split_model_code`]), a copy of the whole panel's to start from: each half has
    /// a size of its own. Whether the other half is there or not: the panel may stay in
    /// picture-by-picture while the other machine is away, and an edit of this half
    /// must not reach the whole panel's model then either (#849 review).
    pub fn split_models_of_separate_inputs(&mut self) {
        let halves: Vec<usize> = (0..self.monitors.len())
            .filter(|&i| self.keeps_inputs_separate(&self.monitors[i]))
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
