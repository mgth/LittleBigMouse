//! Invalidating an asynchronous display read without discarding an unsaved document.

use std::time::{Duration, Instant};

use serde_json::Value;

/// How long a read waits for the agent to rebuild after the linked machines changed.
/// The agent's rebuild comes after its 300 ms debounce and a few 100 ms stability steps;
/// past this, the read goes ahead, so a change the agent does not rebuild for cannot
/// hold the window forever.
pub const AGENT_REBUILD_GRACE: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub layout_id: Option<String>,
    pub revision: Option<u64>,
    pub signature: Option<String>,
    /// Where the agent keeps the profiles and the excluded list ([`store_of`]): an agent
    /// on another configuration is another document, whatever its displays.
    pub store: Option<String>,
    /// The outputs the agent's layout was made of (`OutputsSignature`): `None` from an
    /// agent that does not say them.
    pub outputs: Option<String>,
}

impl Stamp {
    pub fn from_snapshot(snapshot: &Value) -> Self {
        Self {
            layout_id: snapshot["LayoutId"].as_str().map(str::to_owned),
            revision: snapshot["LayoutRevision"].as_u64(),
            signature: snapshot["DisplaySignature"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            store: store_of(snapshot),
            outputs: snapshot["OutputsSignature"].as_str().map(str::to_owned),
        }
    }
}

/// The agent's configuration as its state says it (`ConfigDir`, `ExcludedFile`): `None`
/// for an agent that says neither.
pub fn store_of(snapshot: &Value) -> Option<String> {
    let config = snapshot["ConfigDir"].as_str();
    let excluded = snapshot["ExcludedFile"].as_str();
    (config.is_some() || excluded.is_some())
        .then(|| format!("{}\n{}", config.unwrap_or(""), excluded.unwrap_or("")))
}

/// An agent configuration, as [`store_of`] says it: the profiles' folder and the
/// excluded-processes file, as one key.
pub fn store_key(config_dir: &std::path::Path, excluded_file: &std::path::Path) -> String {
    format!("{}\n{}", config_dir.display(), excluded_file.display())
}

#[derive(Default)]
pub struct Refresh {
    stamp: Option<Stamp>,
    generation: u64,
    pending: bool,
    /// A change of the displays asked of the agent and not yet in its state
    /// ([`Self::hold`]).
    held: bool,
    /// After the linked machines changed: the agent revision known then, and until when
    /// the read waits for a newer one.
    awaiting: Option<(Option<u64>, Instant)>,
}

impl Refresh {
    /// A reconnect also invalidates the old read: revision counters restart with the
    /// agent, and the display configuration may have changed while it was absent.
    pub fn observe(&mut self, stamp: Stamp, reconnected: bool, dirty: bool) -> bool {
        if reconnected
            || self
                .awaiting
                .is_some_and(|(seen, _)| stamp.revision.is_some() && stamp.revision != seen)
        {
            self.awaiting = None;
        }
        if !reconnected && self.stamp.as_ref() == Some(&stamp) {
            return false;
        }
        // An agent restart on the same physical desktop need not strand an edit.
        // Older agents do not publish a signature, so cannot establish this equality.
        // On the same configuration too: an edit made over one store's profile is not
        // one of another's, though the displays and the layout id are the same (#849
        // review).
        if reconnected
            && dirty
            && self.stamp.as_ref().is_some_and(|old| {
                old.layout_id == stamp.layout_id
                    && old.signature.is_some()
                    && old.signature == stamp.signature
                    && old.store == stamp.store
            })
        {
            self.stamp = Some(stamp);
            return false;
        }
        self.stamp = Some(stamp);
        self.invalidate();
        true
    }

    pub fn invalidate(&mut self) {
        self.generation += 1;
        self.pending = true;
    }

    /// The displays are about to change at the window's request (a panel's inputs kept
    /// apart or merged again): pending from now, so that nothing is edited on a layout
    /// the agent is replacing, and no read begins before the agent's state says what
    /// replaces it. [`Self::release`] ends it.
    pub fn hold(&mut self) {
        self.held = true;
    }

    /// The change asked for is in the agent's state, or was refused, or changed nothing:
    /// a read of the displays then says what the layout is, as after any change. Only
    /// when the change was made is a new read needed (`changed`).
    pub fn release(&mut self, changed: bool) {
        if std::mem::take(&mut self.held) && changed {
            self.invalidate();
        }
    }

    /// The agent's configuration as last said ([`Stamp::store`]), kept across a
    /// disconnection: what an edit made now was made over.
    pub fn store(&self) -> Option<&str> {
        self.stamp.as_ref()?.store.as_deref()
    }

    pub fn held(&self) -> bool {
        self.held
    }

    /// The linked machines changed. The agent learns it at the same time and rebuilds
    /// its layout, under the same id when the machine shares a panel: a read made before
    /// that rebuild is a document for the agent's old layout, and the agent refuses every
    /// edit, preview and save of it. So the read waits for the agent's next revision.
    pub fn invalidate_for_machines(&mut self, now: Instant) {
        let seen = self.stamp.as_ref().and_then(|s| s.revision);
        self.awaiting = Some((seen, now + AGENT_REBUILD_GRACE));
        self.invalidate();
    }

    /// Whether a read is held back for the agent's rebuild, at `now`.
    pub fn awaiting_agent(&self, now: Instant) -> bool {
        self.awaiting.is_some_and(|(_, until)| now < until)
    }

    pub fn pending(&self) -> bool {
        self.pending || self.held
    }

    /// Dirty documents wait for an explicit reload. No background read earns the
    /// right to throw away an edit just because a dock or an agent came back.
    pub fn begin(&self, dirty: bool) -> Option<u64> {
        if self.awaiting_agent(Instant::now()) {
            return None;
        }
        (self.pending && !self.held && !dirty).then_some(self.generation)
    }

    /// The read generation: another once anything invalidates the last read.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
    }

    /// Whether a read made of `outputs` is of other outputs than the agent says its
    /// layout was made of. Not when either side does not say them.
    pub fn outputs_disagree(&self, outputs: Option<&str>) -> bool {
        self.stamp.as_ref().is_some_and(|stamp| {
            matches!((stamp.outputs.as_deref(), outputs), (Some(agent), Some(read)) if agent != read)
        })
    }

    pub fn complete(&mut self, generation: u64, layout_id: &str) -> bool {
        self.complete_with(generation, layout_id, None)
    }

    /// [`Self::complete`], the read made of `outputs` ([`Stamp::outputs`]): refused
    /// while the agent says its layout was made of other outputs — the read is then
    /// made again. Not compared when either side does not say them.
    pub fn complete_with(
        &mut self,
        generation: u64,
        layout_id: &str,
        outputs: Option<&str>,
    ) -> bool {
        if self.outputs_disagree(outputs)
            || !self.accepts(generation)
            || self.stamp.as_ref().is_some_and(|stamp| {
                stamp
                    .layout_id
                    .as_deref()
                    .is_some_and(|expected| expected != layout_id)
            })
        {
            return false;
        }
        self.pending = false;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A read made of other outputs than the agent's layout is read again; one of the
    /// same outputs, or from an agent that does not say them, completes (#849 review:
    /// XRandR's report kept here while the agent had KScreen's).
    #[test]
    fn a_read_of_other_outputs_than_the_agents_is_made_again() {
        let mut refresh = Refresh::default();
        refresh.observe(
            Stamp::from_snapshot(&json!({"LayoutId":"A", "LayoutRevision":1,
                "OutputsSignature":"kscreen:DP-1"})),
            false,
            false,
        );
        let read = refresh.begin(false).unwrap();
        assert!(!refresh.complete_with(read, "A", Some("xrandr:DP-1")));
        assert!(refresh.pending());
        let read = refresh.begin(false).unwrap();
        assert!(refresh.complete_with(read, "A", Some("kscreen:DP-1")));

        let mut silent = Refresh::default();
        silent.observe(Stamp::from_snapshot(&json!({"LayoutId":"A"})), false, false);
        let read = silent.begin(false).unwrap();
        assert!(silent.complete_with(read, "A", Some("xrandr:DP-1")));

        // An agent whose read no backend answered says so: a window that reads a
        // backend's outputs disagrees with it, and asks it to read again (#849 review).
        let mut fallback = Refresh::default();
        fallback.observe(
            Stamp::from_snapshot(&json!({"LayoutId":"FALLBACK",
                "OutputsSignature": lbm_display::linux::UNANSWERED_OUTPUTS})),
            false,
            false,
        );
        assert!(fallback.outputs_disagree(Some("kscreen:DP-1")));
        assert!(!fallback.outputs_disagree(Some(lbm_display::linux::UNANSWERED_OUTPUTS)));
    }

    #[test]
    fn a_resolution_change_invalidates_a_read_even_with_the_same_monitors() {
        let mut refresh = Refresh::default();
        refresh.observe(
            Stamp::from_snapshot(&json!({"LayoutId":"A", "LayoutRevision":1})),
            false,
            false,
        );
        let old = refresh.begin(false).unwrap();
        refresh.observe(
            Stamp::from_snapshot(&json!({"LayoutId":"A", "LayoutRevision":2})),
            false,
            false,
        );
        assert!(!refresh.complete(old, "A"));
        assert!(refresh.complete(refresh.begin(false).unwrap(), "A"));
    }

    #[test]
    fn reconnect_and_hotplug_preserve_edits_until_reload_is_chosen() {
        let mut refresh = Refresh::default();
        let stamp = Stamp::from_snapshot(&json!({"LayoutId":"A", "LayoutRevision":1}));
        refresh.observe(stamp.clone(), false, false);
        assert!(refresh.complete(refresh.begin(false).unwrap(), "A"));
        assert!(!refresh.observe(stamp.clone(), false, false));
        assert!(refresh.observe(stamp, true, true));
        assert_eq!(refresh.begin(true), None);
        assert!(refresh.pending());
        assert!(refresh.complete(refresh.begin(false).unwrap(), "A"));
    }

    /// A change of the displays the window asked for: pending, and no read begun, from
    /// the request until the agent's state says it; then a read, adopted as any other.
    /// Refused or changing nothing, the layout stays as it was, edits and all.
    #[test]
    fn a_change_asked_for_holds_the_layout_until_the_agent_says_it() {
        let mut refresh = Refresh::default();
        refresh.observe(Stamp::from_snapshot(&json!({"LayoutId":"A"})), false, false);
        assert!(refresh.complete(refresh.begin(false).unwrap(), "A"));

        refresh.hold();
        assert!(refresh.pending());
        assert_eq!(refresh.begin(false), None, "nothing to read yet");
        // A display change the agent says meanwhile, before its state has the choice:
        // still nothing to read, it would be read without the choice.
        refresh.observe(
            Stamp::from_snapshot(&json!({"LayoutId":"A", "LayoutRevision": 2})),
            false,
            false,
        );
        assert_eq!(refresh.begin(false), None, "held over a display change");
        refresh.release(true);
        assert!(refresh.pending());
        let generation = refresh.begin(false).expect("read now");
        assert!(
            !refresh.complete(generation, "B"),
            "before the agent's state says B"
        );
        refresh.observe(Stamp::from_snapshot(&json!({"LayoutId":"B"})), false, false);
        assert!(refresh.complete(refresh.begin(false).unwrap(), "B"));
        assert!(!refresh.pending());

        refresh.hold();
        refresh.release(false);
        assert!(!refresh.pending(), "refused");
        refresh.release(true);
        assert!(!refresh.pending(), "released once");
    }

    #[test]
    fn after_the_machines_changed_the_read_waits_for_the_agent_rebuild() {
        let mut refresh = Refresh::default();
        let stamp =
            |revision| Stamp::from_snapshot(&json!({"LayoutId":"A", "LayoutRevision":revision}));
        refresh.observe(stamp(1), false, false);
        assert!(refresh.complete(refresh.begin(false).unwrap(), "A"));

        let now = Instant::now();
        refresh.invalidate_for_machines(now);
        assert!(refresh.pending());
        assert_eq!(refresh.begin(false), None, "the agent has not rebuilt yet");
        // The same revision again (another state message) is not the rebuild.
        refresh.observe(stamp(1), false, false);
        assert_eq!(refresh.begin(false), None);
        // The rebuild: the read goes ahead, and the layout id is the same.
        assert!(refresh.observe(stamp(2), false, false));
        assert!(refresh.complete(refresh.begin(false).unwrap(), "A"));

        // An agent that never rebuilds does not hold the window past the grace.
        refresh.invalidate_for_machines(now);
        assert!(refresh.awaiting_agent(now));
        assert!(!refresh.awaiting_agent(now + AGENT_REBUILD_GRACE));
    }

    #[test]
    fn a_detection_of_the_wrong_desktop_is_not_adopted() {
        let mut refresh = Refresh::default();
        refresh.observe(Stamp::from_snapshot(&json!({"LayoutId":"B"})), false, false);
        assert!(!refresh.complete(refresh.begin(false).unwrap(), "A"));
        assert!(refresh.pending());
    }

    #[test]
    fn restarting_on_the_same_desktop_does_not_strand_an_unsaved_edit() {
        let mut refresh = Refresh::default();
        let stamp = |revision, signature| {
            Stamp::from_snapshot(&json!({
                "LayoutId":"A", "LayoutRevision":revision, "DisplaySignature":signature
            }))
        };
        refresh.observe(stamp(8, "1920x1080"), false, false);
        refresh.complete(refresh.begin(false).unwrap(), "A");
        assert!(!refresh.observe(stamp(1, "1920x1080"), true, true));
        assert!(!refresh.pending());
        assert!(refresh.observe(stamp(1, "3840x2160"), true, true));
        assert!(refresh.pending());
        assert_eq!(refresh.begin(true), None);
    }

    /// Another agent on the same desktop, with another configuration: the edit was made
    /// over the first one's profile, and is not kept as one of the second's (#849
    /// review).
    #[test]
    fn reconnecting_to_another_configuration_does_not_keep_the_edit() {
        let mut refresh = Refresh::default();
        let stamp = |dir: &str| {
            Stamp::from_snapshot(&json!({
                "LayoutId":"A", "LayoutRevision":1, "DisplaySignature":"1920x1080",
                "ConfigDir": dir, "ExcludedFile": format!("{dir}/Excluded.txt"),
            }))
        };
        refresh.observe(stamp("/a"), false, false);
        refresh.complete(refresh.begin(false).unwrap(), "A");
        assert!(!refresh.observe(stamp("/a"), true, true), "the same one");
        assert_eq!(refresh.store(), Some("/a\n/a/Excluded.txt"));
        assert!(refresh.observe(stamp("/b"), true, true));
        assert!(refresh.pending());
    }
}
