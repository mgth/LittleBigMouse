//! Windows' per-monitor wallpaper slots, read in filing order.
//!
//! `IDesktopWallpaper` lists one slot per monitor device path (`GetMonitorDevicePathAt`) and
//! paints the image written through a path on the monitor that path names. The enumeration
//! order is only how the shell lists its slots: there is no second order to compensate for.
//!
//! Measured on Windows 11 26100 with two monitors, one colour written through each path
//! and the screen read back: with the primary listed first, then with the other monitor
//! made primary so that it is listed second, every colour showed on the monitor of its own
//! path. This module used to pair slot `k` with the k-th monitor of "the primary first,
//! then filing order" (mgth/LittleBigMouse#789); on the second layout that swaps the two
//! screens (mgth/LittleBigMouse#850).
//!
//! A slot whose lookup failed is kept as a hole rather than forgotten: it may be an active
//! monitor, and a snapshot with a hole is not [`Plan::complete`].
//!
//! Pure and platform-free, so it is tested on any host; the COM calls live with their
//! callers.

/// A monitor rectangle as `GetMonitorRECT` gives it, in desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl SlotRect {
    fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}

/// One readable slot: the path it is filed under, that monitor's rectangle, and what
/// `GetWallpaper` returned for it — `""` for a solid colour, `None` when the call failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub path: String,
    pub rect: SlotRect,
    pub image: Option<String>,
}

/// The raw read of one enumerated slot, failures included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotRead {
    /// `GetMonitorDevicePathAt` or `GetMonitorRECT` failed: maybe an active monitor we
    /// cannot place, maybe a stale entry.
    Unknown,
    /// Read fine, with an empty rectangle: listed but not on the desktop.
    Inactive,
    Active(Slot),
}

impl SlotRead {
    /// Classifies a read that got this far: a rectangle, or none when its lookup failed.
    pub fn from_parts(path: Option<String>, rect: Option<SlotRect>, image: Option<String>) -> Self {
        match (path, rect) {
            (Some(path), Some(rect)) if !rect.is_empty() => {
                SlotRead::Active(Slot { path, rect, image })
            }
            (Some(_), Some(_)) => SlotRead::Inactive,
            _ => SlotRead::Unknown,
        }
    }
}

/// The snapshot of one read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// Every slot that was read and is on the desktop, in filing order: the image of a
    /// slot is the one its own monitor shows.
    pub slots: Vec<Slot>,
    /// False when some active monitor could not be read.
    pub complete: bool,
}

/// Keeps every readable slot of the desktop, in filing order.
///
/// `active_monitors` (the desktop monitor count, `SM_CMONITORS`) tells an unreadable slot
/// that is an active monitor from a stale entry: when every active monitor was read, the
/// unreadable ones are not on the desktop and drop out; when exactly the unreadable ones are
/// missing, they are holes and the plan is not complete. Any other count makes the snapshot
/// unusable: `None`.
pub fn plan(reads: &[SlotRead], active_monitors: usize) -> Option<Plan> {
    let known = reads
        .iter()
        .filter(|r| matches!(r, SlotRead::Active(_)))
        .count();
    let unknown = reads
        .iter()
        .filter(|r| matches!(r, SlotRead::Unknown))
        .count();

    // Active monitors in filing order; `None` marks a hole.
    let active: Vec<Option<&Slot>> = if unknown == 0 || known == active_monitors {
        reads
            .iter()
            .filter_map(|r| match r {
                SlotRead::Active(s) => Some(Some(s)),
                _ => None,
            })
            .collect()
    } else if active_monitors > 0 && known + unknown == active_monitors {
        reads
            .iter()
            .filter_map(|r| match r {
                SlotRead::Active(s) => Some(Some(s)),
                SlotRead::Unknown => Some(None),
                SlotRead::Inactive => None,
            })
            .collect()
    } else {
        return None;
    };

    if active.is_empty() {
        return None;
    }

    Some(Plan {
        slots: active.iter().flatten().map(|s| (*s).clone()).collect(),
        complete: active.iter().all(Option::is_some),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: SlotRect = SlotRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    const LEFT: SlotRect = SlotRect {
        left: -1080,
        top: -420,
        right: 0,
        bottom: 1500,
    };
    const RIGHT: SlotRect = SlotRect {
        left: 1920,
        top: 0,
        right: 3840,
        bottom: 1080,
    };

    fn active(path: &str, rect: SlotRect) -> SlotRead {
        SlotRead::from_parts(Some(path.into()), Some(rect), Some(format!("{path}.png")))
    }

    fn paths(plan: &Plan) -> Vec<&str> {
        plan.slots.iter().map(|s| s.path.as_str()).collect()
    }

    #[test]
    fn a_primary_listed_second_keeps_filing_order() {
        // The layout that was written swapped: nothing is reordered around the primary.
        let plan = plan(&[active("L", LEFT), active("P", PRIMARY)], 2).unwrap();
        assert_eq!(paths(&plan), ["L", "P"]);
        assert!(plan.complete);
    }

    #[test]
    fn a_primary_in_the_middle_keeps_filing_order() {
        let reads = [active("L", LEFT), active("P", PRIMARY), active("R", RIGHT)];
        let plan = plan(&reads, 3).unwrap();
        assert_eq!(paths(&plan), ["L", "P", "R"]);
        assert!(plan.complete);
    }

    #[test]
    fn a_slot_keeps_its_own_rectangle_and_image() {
        let plan = plan(&[active("L", LEFT), active("P", PRIMARY)], 2).unwrap();
        assert_eq!(plan.slots[0].rect, LEFT);
        assert_eq!(plan.slots[0].image.as_deref(), Some("L.png"));
        assert_eq!(plan.slots[1].rect, PRIMARY);
        assert_eq!(plan.slots[1].image.as_deref(), Some("P.png"));
    }

    #[test]
    fn a_failed_lookup_is_a_hole() {
        let reads = [active("L", LEFT), SlotRead::Unknown, active("P", PRIMARY)];
        let plan = plan(&reads, 3).unwrap();
        assert_eq!(paths(&plan), ["L", "P"]);
        assert!(!plan.complete);
    }

    #[test]
    fn several_holes_keep_the_slots_that_were_read() {
        // No readable slot at the origin and two holes: unusable while the primary had to
        // be placed among them, fine now that every slot stands for its own monitor.
        let reads = [SlotRead::Unknown, active("R", RIGHT), SlotRead::Unknown];
        let plan = plan(&reads, 3).unwrap();
        assert_eq!(paths(&plan), ["R"]);
        assert!(!plan.complete);
    }

    #[test]
    fn a_stale_entry_drops_out_when_every_active_monitor_was_read() {
        let reads = [active("L", LEFT), SlotRead::Unknown, active("P", PRIMARY)];
        let plan = plan(&reads, 2).unwrap();
        assert_eq!(paths(&plan), ["L", "P"]);
        assert!(plan.complete);
    }

    #[test]
    fn stale_entries_that_fail_their_lookup_leave_a_complete_plan() {
        // Seen on Windows 11 26100: two monitors on the desktop and four more the shell
        // remembers, each answering `GetMonitorRECT` with `E_FAIL`.
        let reads = [
            active("P", PRIMARY),
            active("R", RIGHT),
            SlotRead::Unknown,
            SlotRead::Unknown,
            SlotRead::Unknown,
            SlotRead::Unknown,
        ];
        let plan = plan(&reads, 2).unwrap();
        assert_eq!(paths(&plan), ["P", "R"]);
        assert!(plan.complete);
    }

    #[test]
    fn an_inactive_entry_is_not_a_monitor() {
        let reads = [
            active("L", LEFT),
            SlotRead::from_parts(
                Some("X".into()),
                Some(SlotRect {
                    left: 0,
                    top: 0,
                    right: 0,
                    bottom: 0,
                }),
                None,
            ),
            active("P", PRIMARY),
        ];
        let plan = plan(&reads, 2).unwrap();
        assert_eq!(paths(&plan), ["L", "P"]);
        assert!(plan.complete);
    }

    #[test]
    fn a_count_that_does_not_add_up_is_unusable() {
        let reads = [active("P", PRIMARY), SlotRead::Unknown, SlotRead::Unknown];
        assert_eq!(plan(&reads, 2), None);
    }

    #[test]
    fn nothing_on_the_desktop_is_unusable() {
        assert_eq!(plan(&[], 0), None);
        assert_eq!(plan(&[SlotRead::Unknown], 0), None);
    }
}
