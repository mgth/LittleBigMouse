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
        }
    }
}

#[derive(Default)]
pub struct Refresh {
    stamp: Option<Stamp>,
    generation: u64,
    pending: bool,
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
        if reconnected
            && dirty
            && self.stamp.as_ref().is_some_and(|old| {
                old.layout_id == stamp.layout_id
                    && old.signature.is_some()
                    && old.signature == stamp.signature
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
        self.pending
    }

    /// Dirty documents wait for an explicit reload. No background read earns the
    /// right to throw away an edit just because a dock or an agent came back.
    pub fn begin(&self, dirty: bool) -> Option<u64> {
        if self.awaiting_agent(Instant::now()) {
            return None;
        }
        (self.pending && !dirty).then_some(self.generation)
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
    }

    pub fn complete(&mut self, generation: u64, layout_id: &str) -> bool {
        if !self.accepts(generation)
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
}
