//! What this machine remembers of the panels it shares with others, from one rebuild to
//! the next and across restarts (docs/multi-pc.md, "Panel memory"): the id a panel
//! seen by two machines was given, and whether the user wants its inputs kept apart.
//!
//! Both are read before anything else of a layout, by the merge of the remotes
//! ([`crate::remote::merge_remote`]): they decide which monitors there are, hence the
//! layout id and the profile loaded for it, so they cannot live in that profile.

use std::collections::BTreeMap;

use super::{Layout, Monitor};

/// What is remembered of one panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PanelSettings {
    /// The id of the monitor the panel was last seen as while two machines showed it
    /// (the id this machine gave it, through its own input). A rebuild that only sees
    /// the panel through another machine's input names its monitor so, rather than as
    /// that input would name it: the layout id, and with it the placement, stay.
    pub id: Option<String>,
    /// The user wants each machine's input of this panel to stay a monitor of its own:
    /// picture-by-picture, where the panel shows both machines side by side and each
    /// half needs its own place and zone. Neither identity nor panel key merges them.
    pub keep_inputs_separate: bool,
}

impl PanelSettings {
    /// Nothing worth storing.
    pub fn is_empty(&self) -> bool {
        self.id.is_none() && !self.keep_inputs_separate
    }
}

/// The remembered panels, by [`panel_memory_key`].
pub type PanelMemory = BTreeMap<String, PanelSettings>;

/// The key a panel is remembered by: its [`super::panel_identity`], the same through
/// every input, else its [`super::panel_key`] (a monitor whose inputs share one EDID
/// has no other way to be recognised, and needs none). `None` for a panel neither
/// recognises: it is never merged with anything either.
pub fn panel_memory_key<'a>(identity: Option<&'a str>, key: Option<&'a str>) -> Option<&'a str> {
    identity.or(key)
}

/// Sets [`PanelSettings::keep_inputs_separate`] for the panel known by `key`; whether
/// it changed. An entry left with nothing to say is dropped.
pub fn set_keep_inputs_separate(memory: &mut PanelMemory, key: &str, separate: bool) -> bool {
    let entry = memory.entry(key.to_owned()).or_default();
    let changed = entry.keep_inputs_separate != separate;
    entry.keep_inputs_separate = separate;
    if entry.is_empty() {
        memory.remove(key);
    }
    changed
}

impl Monitor {
    /// [`panel_memory_key`] of this monitor.
    pub fn panel_memory_key(&self) -> Option<&str> {
        panel_memory_key(self.panel_identity.as_deref(), self.panel_key.as_deref())
    }
}

impl Layout {
    /// What is remembered of the panel known by `key`.
    pub fn panel_settings(&self, key: Option<&str>) -> Option<&PanelSettings> {
        self.panels.get(key?)
    }

    /// Whether the user wants the inputs of the panel known by `key` kept apart.
    pub fn keeps_inputs_separate(&self, key: Option<&str>) -> bool {
        self.panel_settings(key)
            .is_some_and(|s| s.keep_inputs_separate)
    }

    /// [`set_keep_inputs_separate`] of the layout's memory.
    pub fn set_keep_inputs_separate(&mut self, key: &str, separate: bool) -> bool {
        set_keep_inputs_separate(&mut self.panels, key, separate)
    }

    /// Remembers the id of every panel two machines show now: a monitor whose sources
    /// are on more than one machine, recognised by a [`panel_memory_key`] no other
    /// monitor of the layout has (two units of one model may share a placeholder serial,
    /// and an id remembered for both would be the wrong one for one of them). Whether
    /// anything changed, which is then worth storing.
    pub fn remember_panel_ids(&mut self) -> bool {
        let mut learnt: Vec<(String, String)> = Vec::new();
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
            learnt.push((key.to_owned(), monitor.id.clone()));
        }
        let mut changed = false;
        for (key, id) in learnt {
            let entry = self.panels.entry(key).or_default();
            if entry.id.as_deref() != Some(id.as_str()) {
                entry.id = Some(id);
                changed = true;
            }
        }
        changed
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
