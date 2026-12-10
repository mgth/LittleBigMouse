//! How a remote machine's displays join this machine's layout in the multi-PC mode
//! (docs/multi-pc.md, "Model"). Pure, like [`crate::linux`] and [`crate::windows`]:
//! decoding what the remote sent (its EDIDs among it) is the caller's business, and
//! [`RemoteMonitor`] is the neutral description it hands over.
//!
//! A remote display whose panel this layout already knows ([`crate::model::panel_key`])
//! becomes a second source of that monitor; any other becomes a monitor of its own with
//! one source, named as this machine would name the panel ([`remote_monitor_id`]). Either
//! way the source carries the machine id as its host. Nothing is ever removed: a
//! machine that left is dropped by rebuilding the layout without it, as a display that
//! left is.

use crate::geo::{Point, Rect, Size};
use crate::model::{
    keeps_inputs_separate, DisplaySize, DisplaySource, Layout, Monitor, MonitorModel,
    PhysicalSource, Ratio,
};

/// One display of a remote machine, as the master's mapping reads it: the remote's
/// report (`lbm_ipc::peer::PeerDisplay`) with its EDID already decoded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteMonitor {
    /// The monitor id on the remote: stable there, opaque here.
    pub id: String,
    /// The connector or device name the remote addresses it by.
    pub connector: String,
    pub name: String,
    /// [`crate::model::panel_key`] of its EDID.
    pub panel_key: Option<String>,
    /// [`crate::model::panel_identity`] of its EDID.
    pub panel_identity: Option<String>,
    /// The id this machine would give the panel if it showed it itself, when that is
    /// not its panel key: on a Windows master, the Windows monitor id computed from
    /// the EDID the remote sent (`lbm_display::peer`). `None` elsewhere, and without
    /// an EDID.
    pub local_id: Option<String>,
    /// EDID manufacturer and product codes, when there is an EDID: the model the
    /// monitor shares with every panel of that make.
    pub pnp_code: Option<String>,
    /// The EDID's monitor name descriptor.
    pub model_name: Option<String>,
    pub video_interface: Option<String>,
    /// The EDID's image size, in mm, never rotated; `None` when it gives none.
    pub edid_size_mm: Option<(f64, f64)>,
    /// The EDID timing's size the detection rejected for it:
    /// [`MonitorModel::obsolete_size`].
    pub rejected_size_mm: Option<(f64, f64)>,
    /// The rectangle on the remote's desktop, in its pixels.
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
    /// 0 when the remote did not say: then 96 per scale unit, as on Linux.
    pub effective_dpi: f64,
    /// Quarter turns.
    pub orientation: i32,
    pub frequency: i32,
    pub attached: bool,
    /// The oriented physical size the remote reports, 0 when unknown.
    pub width_mm: f64,
    pub height_mm: f64,
    pub input_source: Option<u16>,
}

/// How many characters of the machine id the ids of a remote's monitors and sources
/// carry: enough to tell a handful of machines apart, short enough to keep a layout id
/// (every monitor id, joined) under the store's 255 characters as long as it can.
const HOST_ID_LENGTH: usize = 8;

/// The source id a remote display gets here: its id on the remote, then `@` and the
/// start of the machine id — the way an id already taken on Linux gets `@` and its
/// connector. Stable as long as the remote's id is, and never one of this machine's ids.
/// It is also the id of the monitor made for a display without a panel key
/// ([`remote_monitor_id`]).
pub fn remote_source_id(machine_id: &str, display_id: &str) -> String {
    let short: String = machine_id.chars().take(HOST_ID_LENGTH).collect();
    format!("{display_id}@{short}")
}

/// The id of the monitor made for a remote display that no monitor of the layout
/// already shows: the id this machine gives the panel when it shows it itself, when no
/// monitor holds that id yet, else its source id.
///
/// That id, because a hardware KVM moves a panel from one machine to the other: this
/// machine stops detecting it and the remote starts publishing it. Named as this
/// machine names it, the panel keeps one id whichever machine shows it, and with it the
/// layout id, the profile and everything stored for it (placement, borders,
/// resistance). Linux names a local monitor `{pnp}_{serial}`, which is exactly the
/// panel key. Windows names it `{pnp}{serial string}_{week}_{year}_{checksum}`: that
/// is `local_id`, computed from the EDID the remote sent, the same block this machine
/// reads when the KVM points here. A Windows master named it by its panel key before:
/// the profile saved for the panel on the remote under that name is left behind, and
/// the one of the panel shown here is used both ways from then on.
///
/// An id already taken falls back to the next, then to the source id, which no local
/// monitor can have: a twin of a panel already in the layout (two monitors reporting
/// the same serial, the case Linux tells apart with `@{connector}`, and on Windows two
/// panels of one model, week and checksum without a serial string), or a coincidence.
/// Which twin gets the id then follows the remote's order, as it follows the
/// connectors' on Linux.
///
/// Before all of these, the id remembered for the panel ([`PanelSettings::id`]): the
/// one it had while this machine showed it too, through another input whose product
/// code or checksum, hence id, differs. The input of this machine gone, the panel keeps
/// that id rather than take the one of the input still shown, and the layout keeps its
/// id and profile. Found under the display's panel key first, then under its identity,
/// each only when no other display of the batch claims it (`Claim`: two inputs of the
/// panel plugged into the remote, which of them would take it would follow the
/// remote's order), and never an id another display of the batch is named by itself.
///
/// A panel whose inputs are kept apart is named by its source id alone: each input is
/// a monitor of its own, and the remote's must keep its name when this machine's input,
/// which holds the panel's own id, goes and leaves that id free.
///
/// [`PanelSettings::id`]: crate::model::PanelSettings::id
pub fn remote_monitor_id(layout: &Layout, source_id: &str, display: &RemoteMonitor) -> String {
    let claim = Claim::alone(layout, display);
    remote_monitor_name(layout, source_id, display, &claim).0
}

/// What the rest of a remote's batch says of one of its displays, before it is named.
struct Claim {
    /// The user keeps this display's input apart from the panel's others, and nothing
    /// makes that choice ambiguous ([`display_kept_apart`]).
    apart: bool,
    /// No other display of the batch gives its panel key.
    key_unique: bool,
    /// No other display of the batch that could join a monitor by identity gives its
    /// identity.
    identity_unique: bool,
    /// The ids the other displays of the batch are named by themselves (their
    /// `local_id`, their panel key), and the remembered ids two displays of the batch
    /// would take: a remembered id is never taken from them, or which of two displays
    /// gets which id would follow the remote's order.
    reserved: Vec<String>,
}

impl Claim {
    /// A display alone in its batch.
    fn alone(layout: &Layout, display: &RemoteMonitor) -> Self {
        Claim {
            apart: display_kept_apart(layout, display, std::slice::from_ref(display), &[]),
            key_unique: true,
            identity_unique: true,
            reserved: Vec::new(),
        }
    }
}

/// The ids a display is named by itself, in order of preference.
fn own_ids(display: &RemoteMonitor) -> impl Iterator<Item = &str> {
    [display.local_id.as_deref(), display.panel_key.as_deref()]
        .into_iter()
        .flatten()
}

/// [`remote_monitor_id`], with the model remembered with the id when that id is the
/// one given ([`PanelSettings::model`](crate::model::PanelSettings::model)).
fn remote_monitor_name(
    layout: &Layout,
    source_id: &str,
    display: &RemoteMonitor,
    claim: &Claim,
) -> (String, Option<String>) {
    if claim.apart {
        return (source_id.to_owned(), None);
    }
    let free = |id: &str| layout.monitor(id).is_none() && !claim.reserved.iter().any(|r| r == id);
    let remembered = remembered(layout, display, claim.key_unique, claim.identity_unique)
        .find(|s| s.id.as_deref().is_some_and(free));
    if let Some(settings) = remembered {
        let id = settings.id.clone().unwrap_or_default();
        return (id, settings.model.clone());
    }
    let id = own_ids(display)
        .find(|id| layout.monitor(id).is_none())
        .unwrap_or(source_id)
        .to_owned();
    (id, None)
}

/// What is remembered of the display's panel, by its panel key first, then by its
/// identity, each only when `key_unique`, `identity_unique` (`Claim`).
fn remembered<'l>(
    layout: &'l Layout,
    display: &RemoteMonitor,
    key_unique: bool,
    identity_unique: bool,
) -> impl Iterator<Item = &'l crate::model::PanelSettings> {
    [
        display.panel_key.clone().filter(|_| key_unique),
        display.panel_identity.clone().filter(|_| identity_unique),
    ]
    .into_iter()
    .flatten()
    .filter_map(move |key| layout.panels.get(&key))
}

/// Whether the user keeps apart the remote display's input of its panel, and that
/// choice says which panel: its panel key is given by no other display of the `batch`
/// and no other monitor of this machine. Twins reporting one key on both machines
/// would otherwise both split, a choice made for one of them; they merge as they do
/// without it (#849 review).
fn display_kept_apart(
    layout: &Layout,
    display: &RemoteMonitor,
    batch: &[RemoteMonitor],
    twins: &[String],
) -> bool {
    let Some(key) = display.panel_key.as_deref() else {
        return false;
    };
    if twins.iter().any(|t| t == key) || !keeps_inputs_separate(&layout.panels, Some(key)) {
        return false;
    }
    let in_batch = batch
        .iter()
        .filter(|d| d.panel_key.as_deref() == Some(key))
        .count();
    let here = layout
        .monitors()
        .iter()
        .filter(|m| m.panel_key.as_deref() == Some(key))
        .filter(|m| {
            m.sources
                .iter()
                .any(|s| layout.source(s).is_some_and(|s| s.source.host.is_none()))
        })
        .count();
    in_batch <= 1 && here <= 1
}

/// Merges one remote machine's displays into `layout`: a shared panel gains a source,
/// any other display becomes a monitor of its own; then the active source of every
/// shared panel is resolved ([`Layout::resolve_active_sources`]).
///
/// Call it after this machine's displays are mapped and before the id is computed and
/// the store loaded (the order of `linux::populate`), so that the profile is the one of
/// this set of monitors and the stored remote monitors are restored like any other.
/// Merging a machine a second time updates its sources in place.
///
/// A remote's `primary` flag is not carried over: the primary is this machine's.
pub fn merge_remote(
    layout: &mut Layout,
    machine_id: &str,
    machine_name: &str,
    displays: &[RemoteMonitor],
) {
    merge_remote_among(layout, machine_id, machine_name, displays, &[]);
}

/// Several machines' displays merged into `layout`, as [`merge_remote`] merges each, in
/// the order given — with the twins of all of them weighed before any is attached: a
/// panel key two displays of one machine give (this one's or any other's) names no
/// one panel, and a choice stored under it splits none, whichever machine is merged
/// first. Weighed per machine, the machine merged before the twins' had its display
/// kept apart and the one after had not, and the order decided the monitors (#849
/// review).
pub fn merge_remotes(layout: &mut Layout, machines: &[(&str, &str, &[RemoteMonitor])]) {
    let mut twins: Vec<String> = Vec::new();
    let mut note = |keys: Vec<&String>| {
        for (i, key) in keys.iter().enumerate() {
            if keys[i + 1..].contains(key) && !twins.contains(*key) {
                twins.push((*key).clone());
            }
        }
    };
    for (_, _, displays) in machines {
        note(
            displays
                .iter()
                .filter_map(|d| d.panel_key.as_ref())
                .collect(),
        );
    }
    let here: Vec<String> = layout
        .monitors()
        .iter()
        .filter(|m| {
            m.sources
                .iter()
                .any(|s| layout.source(s).is_some_and(|s| s.source.host.is_none()))
        })
        .filter_map(|m| m.panel_key.clone())
        .collect();
    note(here.iter().collect());
    for (machine_id, machine_name, displays) in machines {
        merge_remote_among(layout, machine_id, machine_name, displays, &twins);
    }
}

/// [`merge_remote`], `among` twins of other machines' too ([`merge_remotes`]).
fn merge_remote_among(
    layout: &mut Layout,
    machine_id: &str,
    machine_name: &str,
    displays: &[RemoteMonitor],
    among: &[String],
) {
    // Merged before: where its displays went then is decided again, as a first merge of
    // this batch would decide it. A display taken by identity in a batch without the
    // input of exact key must give the panel back when that input comes. The sources
    // themselves stay, settings and all, until they are attached again below.
    let detached = detach_shared(layout, machine_id);
    // The panel keys two displays of the batch give: twins, which no choice stored
    // under the key tells apart, here or there ([`Layout::keeps_inputs_separate_besides`]).
    let mut twins: Vec<String> = among.to_vec();
    for (i, display) in displays.iter().enumerate() {
        if let Some(key) = display.panel_key.as_ref() {
            if displays[i + 1..]
                .iter()
                .any(|d| d.panel_key.as_ref() == Some(key))
                && !twins.contains(key)
            {
                twins.push(key.clone());
            }
        }
    }
    // Decided before anything is attached, on the batch and this machine's monitors.
    let apart: Vec<bool> = displays
        .iter()
        .map(|display| display_kept_apart(layout, display, displays, &twins))
        .collect();
    // The exact panel keys of the whole batch first, then the rest in the remote's
    // order: two of the remote's displays may share a panel identity (two inputs of one
    // panel plugged into it), and the one whose key is a local monitor's must get that
    // monitor whichever the remote lists first.
    let exact: Vec<bool> = displays
        .iter()
        .zip(&apart)
        .map(|(display, &apart)| {
            !apart && attach_shared(layout, machine_id, machine_name, display, EXACT_KEY, &twins)
        })
        .collect();
    let rest: Vec<(&RemoteMonitor, bool)> = displays
        .iter()
        .zip(exact)
        .zip(&apart)
        .filter(|((_, done), _)| !done)
        .map(|((display, _), &apart)| (display, apart))
        .collect();
    // A display kept apart joins nothing and takes no remembered id: it claims nothing
    // either, and leaves another display the match it would otherwise make ambiguous.
    let open: Vec<bool> = apart.iter().map(|apart| !apart).collect();
    let rest_open: Vec<&RemoteMonitor> = rest
        .iter()
        .filter(|(_, apart)| !apart)
        .map(|(display, _)| *display)
        .collect();
    let mut claims: Vec<Claim> = rest
        .iter()
        .map(|&(display, apart)| {
            let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
            let others = || {
                rest_open
                    .iter()
                    .filter(move |other| !std::ptr::eq(**other, display))
            };
            // An identity two displays of the batch claim, neither by its exact key,
            // says nothing of which of them is the input of the panel known here, nor
            // which should take its remembered id: the remote's order would decide, and
            // a switch could reach the wrong screen. Each is then a monitor named by its
            // own input. A panel key two displays give (twins) remembers no id either.
            let identity_unique = display.panel_identity.is_some()
                && !others().any(|other| same(&other.panel_identity, &display.panel_identity));
            let key_unique = display.panel_key.is_some()
                && !displays.iter().zip(&open).any(|(other, &open)| {
                    open && !std::ptr::eq(other, display)
                        && same(&other.panel_key, &display.panel_key)
                });
            let reserved = others()
                .flat_map(|other| own_ids(other))
                .map(str::to_owned)
                .collect();
            Claim {
                apart,
                key_unique,
                identity_unique,
                reserved,
            }
        })
        .collect();
    // A remembered id two displays of the batch could take, each through a key of its
    // own (two exact keys that were both learnt for one panel, neither shown here now):
    // which of them gets it would follow the remote's order. Neither does. Every id a
    // display could take counts, not only its first choice: a first choice it cannot
    // have (another display's own id, a monitor's) sends it to its next, which may be
    // another display's (#849 review).
    //
    // **The exact keys first.** An id remembered under the panel key of one display of
    // the batch alone is that display's: it takes it before any fallback is weighed, and
    // a fallback of another display (an identity learnt with it) neither contests it
    // nor takes it. Only the displays left without one have their fallbacks weighed
    // (#849 review: a display's unused identity fallback took a second display's exact
    // id from it).
    let free_for = |claim: &Claim, id: &str| {
        layout.monitor(id).is_none() && !claim.reserved.iter().any(|r| r == id)
    };
    let exact: Vec<Option<String>> = rest
        .iter()
        .zip(&claims)
        .map(|(&(display, _), claim)| {
            if claim.apart {
                return None;
            }
            remembered(layout, display, claim.key_unique, false)
                .find_map(|s| s.id.clone())
                .filter(|id| free_for(claim, id))
        })
        .collect();
    let exact_alone = |i: usize| {
        exact[i].as_ref().filter(|id| {
            exact
                .iter()
                .enumerate()
                .all(|(j, other)| j == i || other.as_ref() != Some(*id))
        })
    };
    let granted: Vec<Option<String>> = (0..exact.len()).map(|i| exact_alone(i).cloned()).collect();
    let wanted: Vec<Vec<String>> = rest
        .iter()
        .zip(&claims)
        .enumerate()
        .map(|(i, (&(display, _), claim))| {
            if claim.apart || granted[i].is_some() {
                return Vec::new();
            }
            let mut ids: Vec<String> =
                remembered(layout, display, claim.key_unique, claim.identity_unique)
                    .filter_map(|s| s.id.clone())
                    .filter(|id| free_for(claim, id))
                    .filter(|id| !granted.iter().flatten().any(|g| g == id))
                    .collect();
            ids.dedup();
            ids
        })
        .collect();
    let mut contested: Vec<String> = Vec::new();
    for (i, ids) in wanted.iter().enumerate() {
        for id in ids {
            if wanted[i + 1..].iter().any(|other| other.contains(id)) && !contested.contains(id) {
                contested.push(id.clone());
            }
        }
    }
    // Two exact keys remembering one id: neither display gets it.
    for (i, id) in exact.iter().enumerate() {
        if let Some(id) = id.as_ref().filter(|_| granted[i].is_none()) {
            if !contested.contains(id) {
                contested.push(id.clone());
            }
        }
    }
    for (i, claim) in claims.iter_mut().enumerate() {
        claim.reserved.extend(contested.iter().cloned());
        // What another display was granted is its own.
        claim.reserved.extend(
            granted
                .iter()
                .enumerate()
                .filter(|&(j, _)| j != i)
                .filter_map(|(_, g)| g.clone()),
        );
    }
    for ((display, _), claim) in rest.iter().zip(&claims) {
        add_remote_monitor(layout, machine_id, machine_name, display, claim, &twins);
    }
    // A monitor whose active source went elsewhere shows one of its own again.
    for monitor_id in detached {
        let Some(i) = layout.monitor_index(&monitor_id) else {
            continue;
        };
        let monitor = &layout.monitors[i];
        if monitor
            .active_source
            .as_ref()
            .is_some_and(|active| !monitor.sources.contains(active))
        {
            let first = monitor.sources.first().cloned();
            layout.set_active_source(&monitor_id, first);
        }
    }
    layout.split_models_of_separate_inputs();
    layout.resolve_active_sources();
}

/// Takes the machine's sources off every monitor that also has a source of another
/// machine (this one or a third), and gives those monitors' ids. The monitors made for
/// the machine's own displays keep theirs: [`add_remote_monitor`] finds them by it.
fn detach_shared(layout: &mut Layout, machine_id: &str) -> Vec<String> {
    let of_machine = |layout: &Layout, id: &String| {
        layout
            .source(id)
            .is_some_and(|s| s.source.host.as_deref() == Some(machine_id))
    };
    let mut detached = Vec::new();
    for i in 0..layout.monitors.len() {
        let sources = &layout.monitors[i].sources;
        let (mine, others): (Vec<&String>, Vec<&String>) =
            sources.iter().partition(|id| of_machine(layout, id));
        if mine.is_empty() || others.is_empty() {
            continue;
        }
        let keep: Vec<String> = others.into_iter().cloned().collect();
        layout.monitors[i].sources = keep;
        detached.push(layout.monitors[i].id.clone());
    }
    detached
}

/// [`panel_match`] of the same panel key.
const EXACT_KEY: u8 = 2;

/// How well the remote display matches this monitor's panel: 2 for the same
/// [`crate::model::panel_key`], 1 for only the same [`crate::model::panel_identity`]
/// (a monitor whose inputs carry different product codes), 0 for no match. Two missing
/// keys never match.
fn panel_match(monitor: &Monitor, display: &RemoteMonitor) -> u8 {
    let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
    if same(&monitor.panel_key, &display.panel_key) {
        EXACT_KEY
    } else if same(&monitor.panel_identity, &display.panel_identity) {
        1
    } else {
        0
    }
}

/// Makes the display a second source of a panel already known, and not through this
/// machine, when one matches at `min_rank` or better ([`panel_match`]); whether it did.
/// The best match wins: two local monitors may share the panel identity (two inputs
/// of one panel plugged in here), and the one whose key is the remote's is its input.
///
/// Among equals: the first in the layout's order for the same panel key (twins, which
/// Linux tells apart by connector), none for the same identity only. Two units of a
/// model can carry one placeholder serial string, and the remote's input could be on
/// either: rather a monitor of its own, which the user sees and places, than a source
/// on the wrong screen.
///
/// Never for a panel whose inputs the user keeps apart: its callers do not ask for a
/// display kept apart ([`display_kept_apart`]), and no monitor kept apart
/// ([`Layout::keeps_inputs_separate`]) is a candidate. In picture-by-picture each
/// machine's input shows half of the panel, and as one monitor with one active source
/// the other half would have no zone.
fn attach_shared(
    layout: &mut Layout,
    machine_id: &str,
    machine_name: &str,
    display: &RemoteMonitor,
    min_rank: u8,
    twins: &[String],
) -> bool {
    let source_id = remote_source_id(machine_id, &display.id);
    let candidates: Vec<(u8, &Monitor)> = layout
        .monitors()
        .iter()
        .filter(|m| {
            !m.sources.iter().any(|s| {
                s != &source_id
                    && layout
                        .source(s)
                        .is_some_and(|s| s.source.host.as_deref() == Some(machine_id))
            })
        })
        .filter(|m| !layout.keeps_inputs_separate_besides(m, twins))
        .map(|m| (panel_match(m, display), m))
        .filter(|&(rank, _)| rank >= min_rank.max(1))
        .collect();
    let Some(best) = candidates.iter().map(|&(rank, _)| rank).max() else {
        return false;
    };
    let mut best_ones = candidates.iter().filter(|&&(rank, _)| rank == best);
    let Some(&(_, monitor)) = best_ones.next() else {
        return false;
    };
    if best < EXACT_KEY && best_ones.next().is_some() {
        return false;
    }
    let monitor_id = monitor.id.clone();
    let source = PhysicalSource::new(
        source_id.clone(),
        monitor_id.clone(),
        display_source(machine_id, machine_name, &source_id, display),
    );
    layout.attach_source(source.clone());
    if let Some(i) = layout.monitor_index(&monitor_id) {
        if !layout.monitors[i].sources.contains(&source_id) {
            layout.monitors[i].sources.push(source_id);
        }
    }
    layout.add_or_update_source(source);
    true
}

fn add_remote_monitor(
    layout: &mut Layout,
    machine_id: &str,
    machine_name: &str,
    display: &RemoteMonitor,
    claim: &Claim,
    twins: &[String],
) {
    let min_rank = if claim.identity_unique { 1 } else { EXACT_KEY };
    if !claim.apart && attach_shared(layout, machine_id, machine_name, display, min_rank, twins) {
        return;
    }
    let source_id = remote_source_id(machine_id, &display.id);
    let source = PhysicalSource::new(
        source_id.clone(),
        String::new(),
        display_source(machine_id, machine_name, &source_id, display),
    );

    // Merged before: the monitor this source already has, whatever it is named.
    let (monitor_id, remembered_model) = layout
        .monitors()
        .iter()
        .find(|m| m.sources.contains(&source_id))
        .map_or_else(
            || remote_monitor_name(layout, &source_id, display, claim),
            |m| (m.id.clone(), None),
        );
    // The panel named by the id it had while shown here keeps the model its size was
    // calibrated under then, whatever this input's product code.
    let pnp_code = remembered_model
        .or_else(|| display.pnp_code.clone())
        .unwrap_or_else(|| monitor_id.clone());
    let model = layout
        .get_or_add_model(&pnp_code, |code| remote_model(code, display))
        .clone();
    let mut monitor = Monitor::new(monitor_id.clone(), &model);
    monitor.device_id = Some(source_id.clone());
    monitor.panel_key = display.panel_key.clone();
    monitor.panel_identity = display.panel_identity.clone();
    // A monitor merged before keeps what was placed, chosen or edited on it.
    if let Some(previous) = layout.monitor(&monitor_id) {
        monitor = Monitor {
            sources: Vec::new(),
            active_source: None,
            ..previous.clone()
        };
    }
    monitor.active_source = Some(source_id.clone());
    monitor.sources.push(source_id);
    let source = PhysicalSource {
        monitor: monitor_id,
        ..source
    };
    layout.attach_source(source.clone());
    layout.add_or_update_monitor(monitor);
    layout.add_or_update_source(source);
}

fn display_source(
    machine_id: &str,
    machine_name: &str,
    source_id: &str,
    display: &RemoteMonitor,
) -> DisplaySource {
    let connector = display.connector.as_str();
    let mut source = DisplaySource::new(source_id);
    source.host = Some(machine_id.to_owned());
    source.input_source = display.input_source;
    source.panel_key = display.panel_key.clone();
    source.panel_identity = display.panel_identity.clone();
    source.device_name = Some(connector.to_owned());
    source.interface_path = Some(connector.to_owned());
    source.display_name = Some(if display.name.is_empty() {
        connector.to_owned()
    } else {
        display.name.clone()
    });
    source.source_name = Some(format!(
        "{}:{connector}",
        display.video_interface.as_deref().unwrap_or("Unknown")
    ));
    // Where the map says which machine a source is on.
    source.interface_name = Some(machine_name.to_owned());
    source.attached_to_desktop = display.attached;
    source.orientation = display.orientation;
    source.display_frequency = display.frequency;
    source.in_pixel = DisplaySize::from_rect(Rect::from_location_size(
        Point::new(f64::from(display.x), f64::from(display.y)),
        Size::new(f64::from(display.width), f64::from(display.height)),
    ));
    let effective_dpi = if display.effective_dpi > 0.0 {
        display.effective_dpi
    } else {
        96.0 * display.scale
    };
    source.effective_dpi = Ratio::uniform(effective_dpi);
    source.dpi_aware_angular_dpi = Ratio::uniform(effective_dpi);
    // The remote's pixels over the oriented millimetres, as the Linux mapping does.
    let raw = |pixels: i32, mm: f64| {
        if mm > 0.0 {
            f64::from(pixels) * 25.4 / mm
        } else {
            effective_dpi
        }
    };
    source.raw_dpi = Ratio::new(
        raw(display.width, display.width_mm),
        raw(display.height, display.height_mm),
    );
    source
}

/// The model of a remote panel no local monitor shares: its size is the EDID's, else
/// the remote's report turned back to the panel's own orientation.
fn remote_model(code: &str, display: &RemoteMonitor) -> MonitorModel {
    let mut model = MonitorModel::new(code);
    model.pnp_device_name = Some(
        display
            .model_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                if display.name.is_empty() {
                    display.connector.clone()
                } else {
                    display.name.clone()
                }
            }),
    );
    let (width_mm, height_mm) = match display.edid_size_mm {
        Some((w, h)) if w > 0.0 && h > 0.0 => (w, h),
        _ if display.orientation % 2 != 0 => (display.height_mm, display.width_mm),
        _ => (display.width_mm, display.height_mm),
    };
    if width_mm > 0.0 && height_mm > 0.0 {
        let size = &mut model.physical_size;
        let fixed = size.fixed_aspect_ratio();
        size.set_fixed_aspect_ratio(false);
        size.set_width(width_mm);
        size.set_height(height_mm);
        size.set_fixed_aspect_ratio(fixed);
    }
    if let Some(manufacturer) = display.pnp_code.as_deref().and_then(|c| c.get(..3)) {
        model.logo = Some(format!("icon/Pnp/{manufacturer}?icon/Pnp/LBM"));
    }
    model.obsolete_size = display.rejected_size_mm;
    model
}
