//! The engine's topology prologue and epilogue under KWin Wayland — port of
//! `KScreenGapGuard.cs` (decision D7: it moves into the agent).
//!
//! Both KWin (xdg-desktop-portal-kde) and mutter reject an InputCapture barrier on an
//! edge shared by two contiguous outputs: the portal was designed for barriers on the
//! outside of the desktop. LittleBigMouse intercepts *interior* crossings, so while the
//! engine runs the outputs are shifted apart by one logical pixel: every shared edge
//! becomes an outer edge, the hook's barriers pass, and the hook alone routes monitor
//! crossings — the Windows semantic.
//!
//! The original positions are journaled BEFORE the compositor is touched, so a crash
//! anywhere is recovered at the next start ([`GapGuard::recover_stale`]). An output the
//! user moved while gapped is left where they put it. The journal file is the C# one
//! (`kscreen-restore.json`, same shape), so either program recovers the other's.
//!
//! Skipped where it is useless: outside a Wayland Plasma session (X11 has no barriers),
//! and when the hook will use its evdev/uinput router instead of the portal (it grabs the
//! devices and routes directly: gaps would only leave 1 px void columns).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use lbm_layout::geo::dotnet;
use lbm_layout::linux::LinuxMonitor;
use serde::{Deserialize, Serialize};

/// One output moved by the prologue (C#: `GapEntry`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GapEntry {
    pub name: String,
    pub original_x: i32,
    pub original_y: i32,
    pub applied_x: i32,
    pub applied_y: i32,
}

/// `(int)Math.Round(v)`: half to even, saturating.
fn r(v: f64) -> i32 {
    dotnet::round(v) as i32
}

fn overlaps(start1: i32, length1: i32, start2: i32, length2: i32) -> bool {
    (start1 + length1).min(start2 + length2) - start1.max(start2) > 0
}

/// C# `ComputeShifts`: one shift per output that must move. For every vertical boundary
/// where two outputs touch (A.right == B.left with a vertical overlap), every output at
/// or beyond it moves +1 in x — cumulative, so relative alignment elsewhere is kept and
/// each shared edge opens by exactly one pixel. The same on the y axis for stacks.
pub fn compute_shifts(monitors: &[LinuxMonitor]) -> IndexMap<String, (i32, i32)> {
    let mut x_cuts = BTreeSet::new();
    let mut y_cuts = BTreeSet::new();
    for (i, a) in monitors.iter().enumerate() {
        for (j, b) in monitors.iter().enumerate() {
            if i == j {
                continue;
            }
            let (ax, ay, aw, ah) = (
                r(a.logical_x),
                r(a.logical_y),
                r(a.logical_width),
                r(a.logical_height),
            );
            let (bx, by, bw, bh) = (
                r(b.logical_x),
                r(b.logical_y),
                r(b.logical_width),
                r(b.logical_height),
            );
            if ax + aw == bx && overlaps(ay, ah, by, bh) {
                x_cuts.insert(bx);
            }
            if ay + ah == by && overlaps(ax, aw, bx, bw) {
                y_cuts.insert(by);
            }
        }
    }

    let mut shifts = IndexMap::new();
    for m in monitors {
        let dx = x_cuts.iter().filter(|c| **c <= r(m.logical_x)).count() as i32;
        let dy = y_cuts.iter().filter(|c| **c <= r(m.logical_y)).count() as i32;
        if dx != 0 || dy != 0 {
            shifts.insert(m.connector_name.clone(), (dx, dy));
        }
    }
    shifts
}

/// The prologue's plan over the enabled outputs and the journal as it stands: the
/// journal to write, and the `kscreen-doctor` arguments; `None` when nothing moves.
/// Entries already journaled keep their original positions while their output is still
/// where the gap put it (the engine restarted while gapped, or an output was plugged
/// mid-run: the live geometry is the gapped one); one the output left is dropped.
pub fn plan_apply(
    enabled: &[LinuxMonitor],
    journal: &[GapEntry],
) -> Option<(Vec<GapEntry>, Vec<String>)> {
    let shifts = compute_shifts(enabled);
    if shifts.is_empty() {
        return None;
    }
    // An entry is the original of an output still where the gap put it. One the output
    // left — the user, or a topology Apply after a restore that was not confirmed, moved
    // it — no longer says where it belongs: kept, the next epilogue would undo the new
    // position (#867 review). Its live position is the original now, journaled below if
    // it moves again. An output not enabled now keeps its entry, for when it is back.
    let mut entries: IndexMap<String, GapEntry> = journal
        .iter()
        .filter(|e| {
            enabled
                .iter()
                .rev()
                .find(|m| m.connector_name == e.name)
                .is_none_or(|m| (r(m.logical_x), r(m.logical_y)) == (e.applied_x, e.applied_y))
        })
        .map(|e| (e.name.clone(), e.clone()))
        .collect();
    let mut args = Vec::new();
    for m in enabled {
        let Some(&(dx, dy)) = shifts.get(&m.connector_name) else {
            continue;
        };
        let (x, y) = (r(m.logical_x), r(m.logical_y));
        let entry = entries
            .entry(m.connector_name.clone())
            .or_insert_with(|| GapEntry {
                name: m.connector_name.clone(),
                original_x: x,
                original_y: y,
                applied_x: 0,
                applied_y: 0,
            });
        entry.applied_x = x + dx;
        entry.applied_y = y + dy;
        args.push(format!(
            "output.{}.position.{},{}",
            m.connector_name,
            x + dx,
            y + dy
        ));
    }
    Some((entries.into_values().collect(), args))
}

/// The epilogue's plan: the `kscreen-doctor` arguments putting journaled outputs back.
/// An unplugged output has nothing to restore, one already back needs nothing, and one
/// whose live position is not the one applied was moved by the user: left alone.
pub fn plan_restore(journal: &[GapEntry], monitors: &[LinuxMonitor]) -> Vec<String> {
    journal
        .iter()
        .filter_map(|entry| {
            // C#: a dictionary by connector name, the last output of a name wins.
            let m = monitors
                .iter()
                .rev()
                .find(|m| m.connector_name == entry.name)?;
            let (x, y) = (r(m.logical_x), r(m.logical_y));
            if (x, y) == (entry.original_x, entry.original_y)
                || (x, y) != (entry.applied_x, entry.applied_y)
            {
                return None;
            }
            Some(format!(
                "output.{}.position.{},{}",
                entry.name, entry.original_x, entry.original_y
            ))
        })
        .collect()
}

/// The prologue and epilogue, over a journal file and a way to run `kscreen-doctor`.
///
/// A clone is the same guard: the epilogue runs off the event loop, on positions read
/// as they are then ([`crate::world::AgentWorld::restore_after_engine`]), and the
/// prologue on it. One at a time, under one lock, which also holds the number of the
/// last prologue: an epilogue that waited for the outputs while the engine started again
/// would otherwise take the new gaps away ([`Self::restore_since`]).
#[derive(Clone)]
pub struct GapGuard {
    journal: PathBuf,
    /// Gaps are needed at all: a Wayland Plasma session where the hook uses the portal.
    needed: bool,
    /// Prologues run so far, under the lock every write to the outputs takes.
    prologues: std::sync::Arc<std::sync::Mutex<u64>>,
    /// The same number, read without the lock: the event loop asks it while a worker
    /// may hold the lock for a whole `kscreen-doctor` (#849 review: 650 ms).
    counted: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl GapGuard {
    /// The guard for this session, journaling to `journal` (C#:
    /// `<data dir>/kscreen-restore.json`).
    pub fn for_session(journal: PathBuf) -> Self {
        GapGuard {
            journal,
            needed: is_wayland_kde() && !evdev_likely_active(),
            prologues: std::sync::Arc::default(),
            counted: std::sync::Arc::default(),
        }
    }

    /// A guard over `journal`, needed or not as said: what a test drives.
    pub fn new(journal: PathBuf, needed: bool) -> Self {
        GapGuard {
            journal,
            needed,
            prologues: std::sync::Arc::default(),
            counted: std::sync::Arc::default(),
        }
    }

    /// Gaps are opened at all here.
    pub fn needed(&self) -> bool {
        self.needed
    }

    /// A journal is there: outputs may be gapped, and an epilogue has work.
    pub fn journaled(&self) -> bool {
        self.journal.exists()
    }

    /// The number of the last prologue, for [`Self::restore_since`].
    pub fn prologues(&self) -> u64 {
        self.counted.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, u64> {
        self.prologues.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// C# `Apply`: open a 1 px logical gap at every shared edge between enabled outputs.
    /// Idempotent: a gapped topology plans no move. Returns whether the topology changed.
    pub fn apply(&self, monitors: &[LinuxMonitor], run: impl FnOnce(&[String]) -> bool) -> bool {
        if !self.needed {
            return false;
        }
        let mut prologues = self.lock();
        *prologues += 1;
        self.counted
            .store(*prologues, std::sync::atomic::Ordering::SeqCst);
        let enabled: Vec<LinuxMonitor> = monitors.iter().filter(|m| m.enabled).cloned().collect();
        let Some((journal, args)) = plan_apply(&enabled, &load(&self.journal)) else {
            return false;
        };
        // Journal first: the crash-safety net must exist before the compositor moves.
        if save(&self.journal, &journal).is_err() {
            return false;
        }
        run(&args)
    }

    /// What [`restore`](Self::restore) would run, running nothing and **leaving the
    /// journal alone**.
    ///
    /// The second half is the whole reason this exists rather than a flag on `restore`.
    /// `restore` deletes the journal when it succeeds, which is right for a real restore
    /// and quietly destructive for a preview: the journal is the only record of the gaps
    /// this agent opened, so a dry run that threw it away would leave a gapped topology
    /// with nothing left able to put it back. A "dry" that writes is not dry.
    pub fn would_restore(&self, monitors: &[LinuxMonitor]) -> Vec<String> {
        plan_restore(&load(&self.journal), monitors)
    }

    /// C# `Restore`: put the journaled outputs back. Returns whether `kscreen-doctor`
    /// ran and accepted the move (the topology may have changed).
    ///
    /// The journal is the only record of the gaps, so it goes only on evidence: a read
    /// of the outputs showing nothing left to restore, before any move, or after it —
    /// `reread`, called once the move ran. A read with no output at all (what
    /// `Backend::query` answers when `kscreen-doctor` printed nothing: the session going
    /// away at logout), a move that fails, a move that exits 0 but is not seen to have
    /// taken effect, and a read after it that fails all keep it, for the next stop or
    /// the next start. Unlike C#, which trusted the exit code and an empty read alike.
    pub fn restore(
        &self,
        monitors: &[LinuxMonitor],
        run: impl FnOnce(&[String]) -> bool,
        reread: impl FnOnce() -> Option<Vec<LinuxMonitor>>,
    ) -> bool {
        let _held = self.lock();
        self.restore_held(monitors, run, reread)
    }

    /// [`Self::restore`], unless a prologue ran since the one numbered `since`
    /// ([`Self::prologues`]): the engine started again meanwhile, its gaps are the
    /// journal's now, and the journal stays for its own epilogue.
    pub fn restore_since(
        &self,
        since: u64,
        monitors: &[LinuxMonitor],
        run: impl FnOnce(&[String]) -> bool,
        reread: impl FnOnce() -> Option<Vec<LinuxMonitor>>,
    ) -> bool {
        let held = self.lock();
        if *held != since {
            return false;
        }
        self.restore_held(monitors, run, reread)
    }

    fn restore_held(
        &self,
        monitors: &[LinuxMonitor],
        run: impl FnOnce(&[String]) -> bool,
        reread: impl FnOnce() -> Option<Vec<LinuxMonitor>>,
    ) -> bool {
        let journal = load(&self.journal);
        if journal.is_empty() {
            return false;
        }
        if monitors.is_empty() {
            // Not "every journaled output unplugged": no live Plasma session has none.
            eprintln!("[lbm-agent] gap guard: no output reported; the journal is kept");
            return false;
        }
        let moves = plan_restore(&journal, monitors);
        if moves.is_empty() {
            let _ = std::fs::remove_file(&self.journal);
            return false;
        }
        if !run(&moves) {
            // Kept: a later restore, or the next start, retries.
            return false;
        }
        match reread() {
            Some(after) if !after.is_empty() && is_restored(&journal, &moves, &after) => {
                let _ = std::fs::remove_file(&self.journal);
            }
            Some(after) if !after.is_empty() => eprintln!(
                "[lbm-agent] gap guard: kscreen-doctor accepted the restore but the outputs \
                 did not move back; the journal is kept"
            ),
            _ => eprintln!(
                "[lbm-agent] gap guard: the outputs could not be read after the restore; \
                 the journal is kept"
            ),
        }
        true
    }

    /// C# `RecoverStale`, at startup: a leftover journal means a previous run died
    /// while the topology was gapped — restore it before anything is built on top.
    pub fn recover_stale(
        &self,
        monitors: &[LinuxMonitor],
        run: impl FnOnce(&[String]) -> bool,
        reread: impl FnOnce() -> Option<Vec<LinuxMonitor>>,
    ) -> bool {
        self.journal.exists() && self.restore(monitors, run, reread)
    }
}

/// Whether a read taken after running `moves` shows the restore done: every output
/// moved is back at its original position, and nothing journaled is left to restore.
/// Stricter than [`plan_restore`] alone, which would take an output the compositor put
/// somewhere else for one the user moved.
fn is_restored(journal: &[GapEntry], moves: &[String], after: &[LinuxMonitor]) -> bool {
    let back = journal
        .iter()
        .filter(|entry| {
            let prefix = format!("output.{}.position.", entry.name);
            moves.iter().any(|arg| arg.starts_with(&prefix))
        })
        .all(|entry| {
            after
                .iter()
                .rev()
                .find(|m| m.connector_name == entry.name)
                .is_some_and(|m| {
                    (r(m.logical_x), r(m.logical_y)) == (entry.original_x, entry.original_y)
                })
        });
    back && plan_restore(journal, after).is_empty()
}

fn load(path: &Path) -> Vec<GapEntry> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Atomic, as C#: a torn journal would leave the topology unrecoverable. Written as
/// `System.Text.Json` indents it, so the C# reads it back.
fn save(path: &Path, entries: &[GapEntry]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(entries).map_err(std::io::Error::other)?;
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)
}

/// C# `LinuxDisplayController.Run("kscreen-doctor", ...)`: whether it exited cleanly.
pub fn run_kscreen_doctor(args: &[String]) -> bool {
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    // With a deadline: a compositor that does not answer must not hold the gaps' lock
    // for ever (#849 review).
    // Succeeded by its exit code and by its words: either alone has said "done" while
    // the output stayed where it was, and the journal went with it (#849 review).
    match lbm_display::linux::probe::run_checked("kscreen-doctor", &borrowed, KSCREEN_DOCTOR) {
        Some((true, said)) if !said.to_lowercase().contains("failed") => true,
        Some((_, said)) => {
            eprintln!(
                "[lbm-agent] kscreen-doctor {} failed: {said}",
                args.join(" ")
            );
            false
        }
        None => {
            eprintln!(
                "[lbm-agent] kscreen-doctor {} failed or did not answer",
                args.join(" ")
            );
            false
        }
    }
}

/// How long `kscreen-doctor` is given to move the outputs.
const KSCREEN_DOCTOR: std::time::Duration = std::time::Duration::from_secs(10);

/// C# `IsWaylandKde`: gaps only matter for the portal backend, under Wayland Plasma.
fn is_wayland_kde() -> bool {
    lbm_display::linux::desktop::DesktopEnvironment::current().is_kde()
        && (std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
            || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty()))
}

/// C# `EvdevLikelyActive`: the hook routes through evdev/uinput when it can write
/// `/dev/uinput` and read a physical input node. Opening them has no side effect: no
/// device is created without an ioctl, no node is grabbed by an open.
fn evdev_likely_active() -> bool {
    if std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .is_err()
    {
        return false;
    }
    let Ok(nodes) = std::fs::read_dir("/dev/input") else {
        return false;
    };
    nodes.filter_map(Result::ok).any(|node| {
        node.file_name().to_string_lossy().starts_with("event")
            && std::fs::File::open(node.path()).is_ok()
    })
}
