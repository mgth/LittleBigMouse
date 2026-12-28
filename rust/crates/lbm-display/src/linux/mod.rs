//! Linux display discovery — port of the enumeration half of `LittleBigMouse.Platform.Linux`:
//! the best available output source (`KScreenMonitorSource` on KDE, `XRandRMonitorSource`
//! anywhere else, in that order), enriched with EDID identity and physical size from
//! sysfs (`DrmEdidReader`).
//!
//! What comes out is the neutral output list the layout model maps
//! (`lbm_layout::linux::populate`), the same records the domain oracle's scenarios hold.

pub mod desktop;
pub mod drm;
pub mod kscreen;
pub mod probe;
pub mod topology;
pub mod xrandr;

use lbm_layout::geo::dotnet::format_double;
use lbm_layout::linux::LinuxMonitor;

use desktop::DesktopEnvironment;
pub use kscreen::KScreenError;

/// An output source (C# `ILinuxMonitorSource`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    KScreen,
    XRandR,
}

impl Backend {
    /// A failed query is an error here: an empty/fallback desktop cannot authorize a change.
    /// The flags are the system's own: no primary is invented to anchor a layout.
    pub fn connected_outputs(self) -> Result<Vec<LinuxMonitor>, String> {
        match self {
            Backend::KScreen => {
                let json = kscreen::run_kscreen_doctor().ok_or("kscreen-doctor did not answer")?;
                kscreen::parse_reported(&json, &drm::read_all()).map_err(|e| e.to_string())
            }
            Backend::XRandR => {
                let text = xrandr::run_xrandr().ok_or("xrandr did not answer")?;
                Ok(xrandr::parse_connected(&text, &drm::read_all()))
            }
        }
    }
    /// C# `ILinuxMonitorSource.Name`.
    pub fn name(self) -> &'static str {
        match self {
            Backend::KScreen => "kscreen",
            Backend::XRandR => "xrandr",
        }
    }

    /// The first available source, KScreen first (C#: the `LinuxLayoutFactory`
    /// constructor); `None` when neither answers.
    pub fn detect() -> Option<Backend> {
        if kscreen::is_available(&DesktopEnvironment::current()) {
            Some(Backend::KScreen)
        } else if xrandr::is_available() {
            Some(Backend::XRandR)
        } else {
            None
        }
    }

    /// C# `ILinuxMonitorSource.Query`: the outputs now, EDIDs read from sysfs. A source
    /// that stopped answering is an error (C# gives none): this machine's outputs are
    /// then unknown, which the layout and the display signature tell from a report of
    /// none (`lbm_layout::linux::reported_or_fallback`).
    pub fn query(self) -> Result<Vec<LinuxMonitor>, KScreenError> {
        match self {
            Backend::KScreen => match kscreen::run_kscreen_doctor() {
                Some(json) => kscreen::parse(&json, &drm::read_all()),
                None => Err(KScreenError::NoAnswer("kscreen-doctor")),
            },
            Backend::XRandR => match xrandr::run_xrandr() {
                Some(stdout) => Ok(xrandr::parse(&stdout, &drm::read_all())),
                None => Err(KScreenError::NoAnswer("xrandr")),
            },
        }
    }
}

/// This machine's outputs as the first backend that answered reports them, KScreen first
/// ([`Backend::detect`]'s order): the backend, and its report — `None` when none answers
/// or the one that does fails, when the outputs are not known
/// (`lbm_layout::linux::reported_or_fallback`).
///
/// What the agent and the window both read the displays with: a backend chosen once at
/// start would be kept by a resident agent after it stopped answering, or when another
/// came up since, while a window opened later chose otherwise, and the two built
/// different layouts of one desktop (#849 review).
///
/// **The last report there is, at once** ([`Reader::latest`]): the tools run on a thread
/// of their own, never the caller's — the agent reads on its event loop, and a
/// `kscreen-doctor` or an xrandr that did not answer held the whole agent at every read
/// (#849 review). The read starts a probe if none is running; every report that differs
/// from the one before is said to [`on_report_changed`]'s callback, whoever reads it.
/// What must act on the outputs as they are now — a command, the gaps — asks for a
/// fresh report instead ([`report_fresh`]).
pub fn report_now() -> Report {
    reader().latest().1
}

/// [`report_now`], with the number of the probe that made it ([`Reader::latest`]).
pub fn report_numbered() -> (u64, Report) {
    reader().latest()
}

/// Has the outputs read by a probe started after this call, without waiting for it: its
/// number, which [`last_probe`] reaches once it is over.
pub fn start_probe() -> u64 {
    reader().ask()
}

/// The number of the probe that made the last report, 0 before the first. Starts none.
pub fn last_probe() -> u64 {
    reader().last_probe()
}

/// A report made by a probe started after this call, waiting `budget` at most: `None`
/// when none came in time. Off any event loop: the window's display read, a command's
/// check of the outputs it acts on.
pub fn report_fresh(budget: std::time::Duration) -> Option<Report> {
    reader().fresh(budget).map(|(_, report)| report)
}

/// [`report_fresh`], with the number of the probe that made it ([`Reader::latest`]).
pub fn report_fresh_numbered(budget: std::time::Duration) -> Option<(u64, Report)> {
    reader().fresh(budget)
}

/// What [`report_now`] says: the backend that answered, and its report.
pub type Report = (Option<Backend>, Option<Vec<LinuxMonitor>>);

/// `changed` is called, on a thread of its own, whenever a probe makes a report of this
/// machine's outputs that differs from the one before ([`report_now`]): what was read
/// before it is out of date, and the displays are to be read again. It is given the
/// report's number ([`report_numbered`]): a read that took that report or a later one
/// already has the change. One callback per process; a later one replaces it.
pub fn on_report_changed(changed: impl Fn(u64) + Send + Sync + 'static) {
    reader().on_change(changed);
}

fn reader() -> &'static Reader<System> {
    static READER: std::sync::OnceLock<Reader<System>> = std::sync::OnceLock::new();
    READER.get_or_init(|| Reader::new(System))
}

/// The tools a [`Reader`] asks: this machine's ([`System`]), or a test's.
pub trait Sources: Send + Sync + 'static {
    /// A KDE session, where `kscreen-doctor` is the first source.
    fn kde(&self) -> bool;
    /// `kscreen-doctor`'s report: `None` when it did not answer, `Some(None)` when what
    /// it said could not be read.
    fn kscreen(&self) -> Option<Option<Vec<LinuxMonitor>>>;
    /// xrandr's report, `None` when there is no X display or it did not answer.
    fn xrandr(&self) -> Option<Vec<LinuxMonitor>>;
}

/// This machine's tools, each run with its deadline (`probe`).
pub struct System;

impl Sources for System {
    fn kde(&self) -> bool {
        DesktopEnvironment::current().is_kde()
    }
    fn kscreen(&self) -> Option<Option<Vec<LinuxMonitor>>> {
        let json = kscreen::run_kscreen_doctor()?;
        Some(
            kscreen::parse(&json, &drm::read_all())
                .map_err(|error| eprintln!("[lbm-display] kscreen-doctor's report: {error}"))
                .ok(),
        )
    }
    fn xrandr(&self) -> Option<Vec<LinuxMonitor>> {
        if !std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
            return None;
        }
        let stdout = xrandr::run_xrandr()?;
        Some(xrandr::parse(&stdout, &drm::read_all()))
    }
}

/// Reads the outputs as [`report_now`] says. The tools run on a thread of their own, one
/// probe at a time; reads take the last report at once ([`Self::latest`]) or wait for a
/// probe started after them ([`Self::fresh`]).
///
/// A `kscreen-doctor` that did not answer is remembered: the probes go to xrandr only,
/// and it is asked again on a thread of its own, which holds back no probe (#849 review:
/// a stalled retry held back the xrandr samples of a hotplug). Once it answers, a probe
/// is started, whose report is KScreen's.
pub struct Reader<S: Sources> {
    sources: std::sync::Arc<S>,
    shared: std::sync::Arc<Shared>,
}

type Callback = Box<dyn Fn(u64) + Send + Sync>;

#[derive(Default)]
struct Shared {
    state: std::sync::Mutex<State>,
    reported: std::sync::Condvar,
    changed: std::sync::Mutex<Option<std::sync::Arc<Callback>>>,
}

#[derive(Default)]
struct State {
    /// A probe is running.
    probing: bool,
    /// Another probe is wanted once the running one ends: a fresh read began after it.
    again: bool,
    /// Probes started so far; each is numbered by this count when it starts.
    started: u64,
    /// The last report made, with the number of the probe that made it.
    last: Option<(u64, Report)>,
    /// `kscreen-doctor` did not answer the last time it was asked.
    kscreen_silent: bool,
    /// It is being asked again, on its own thread.
    kscreen_asking: bool,
}

impl<S: Sources> Reader<S> {
    pub fn new(sources: S) -> Self {
        Reader {
            sources: std::sync::Arc::new(sources),
            shared: std::sync::Arc::default(),
        }
    }

    /// See [`on_report_changed`].
    pub fn on_change(&self, changed: impl Fn(u64) + Send + Sync + 'static) {
        *lock(&self.shared.changed) = Some(std::sync::Arc::new(Box::new(changed)));
    }

    /// The last report made and the number of its probe — `(0, (None, None))`, the
    /// outputs unknown, before the first — at once, never waiting for the tools. A probe
    /// is started if none is running.
    pub fn latest(&self) -> (u64, Report) {
        let mut state = lock(&self.shared.state);
        if !state.probing {
            start(&self.sources, &self.shared, &mut state);
        }
        state.last.clone().unwrap_or((0, (None, None)))
    }

    /// A report made by a probe started after this call, with its number, waiting
    /// `budget` at most; `None` when none came in time.
    pub fn fresh(&self, budget: std::time::Duration) -> Option<(u64, Report)> {
        let mut state = lock(&self.shared.state);
        let wanted = self.probe_after(&mut state);
        let made = |s: &State| s.last.as_ref().is_some_and(|(n, _)| *n >= wanted);
        let (state, _) = self
            .shared
            .reported
            .wait_timeout_while(state, budget, |s| !made(s))
            .unwrap_or_else(|p| p.into_inner());
        made(&state).then(|| state.last.clone()).flatten()
    }

    /// See [`start_probe`].
    pub fn ask(&self) -> u64 {
        self.probe_after(&mut lock(&self.shared.state))
    }

    /// See [`last_probe`].
    pub fn last_probe(&self) -> u64 {
        let state = lock(&self.shared.state);
        state.last.as_ref().map_or(0, |(number, _)| *number)
    }

    /// The number of a probe started from now on, `state` held.
    fn probe_after(&self, state: &mut State) -> u64 {
        if state.probing {
            // The running probe may have read before this call: the next one is its.
            state.again = true;
            state.started + 1
        } else {
            start(&self.sources, &self.shared, state);
            state.started
        }
    }

    /// No probe and no question to `kscreen-doctor` is running (tests wait on it).
    pub fn settled(&self) -> bool {
        let state = lock(&self.shared.state);
        !state.probing && !state.kscreen_asking
    }
}

fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// Starts a probe, numbered, on its own thread. `state` is held.
fn start<S: Sources>(
    sources: &std::sync::Arc<S>,
    shared: &std::sync::Arc<Shared>,
    state: &mut State,
) {
    state.probing = true;
    state.started += 1;
    let (sources, shared) = (sources.clone(), shared.clone());
    std::thread::spawn(move || probe(&sources, &shared));
}

/// Probes until no further one is wanted: KScreen, else xrandr; with KScreen silent,
/// xrandr only, and KScreen asked again on a thread of its own.
fn probe<S: Sources>(sources: &std::sync::Arc<S>, shared: &std::sync::Arc<Shared>) {
    loop {
        let (number, silent) = {
            let state = lock(&shared.state);
            (state.started, state.kscreen_silent)
        };
        let kde = sources.kde();
        let report = if kde && !silent {
            match sources.kscreen() {
                Some(report) => (Some(Backend::KScreen), report),
                None => {
                    lock(&shared.state).kscreen_silent = true;
                    xrandr(&**sources)
                }
            }
        } else {
            xrandr(&**sources)
        };
        let changed = {
            let mut state = lock(&shared.state);
            let changed = state.last.as_ref().is_none_or(|(_, last)| *last != report);
            state.last = Some((number, report));
            if kde && state.kscreen_silent && !state.kscreen_asking {
                state.kscreen_asking = true;
                let (sources, shared) = (sources.clone(), shared.clone());
                std::thread::spawn(move || ask_kscreen_again(&sources, &shared));
            }
            changed
        };
        shared.reported.notify_all();
        if changed {
            let callback = lock(&shared.changed).clone();
            if let Some(callback) = callback {
                callback(number);
            }
        }
        let mut state = lock(&shared.state);
        if std::mem::take(&mut state.again) {
            state.started += 1;
            continue;
        }
        state.probing = false;
        drop(state);
        shared.reported.notify_all();
        return;
    }
}

/// `kscreen-doctor` asked again after it did not answer: once it does, a probe is
/// wanted, whose report is KScreen's.
fn ask_kscreen_again<S: Sources>(sources: &std::sync::Arc<S>, shared: &std::sync::Arc<Shared>) {
    let answered = sources.kscreen().is_some();
    let mut state = lock(&shared.state);
    state.kscreen_asking = false;
    if answered {
        state.kscreen_silent = false;
        if state.probing {
            state.again = true;
        } else {
            start(sources, shared, &mut state);
        }
    }
}

fn xrandr<S: Sources>(sources: &S) -> Report {
    match sources.xrandr() {
        Some(report) => (Some(Backend::XRandR), Some(report)),
        None => (None, None),
    }
}

/// [`display_signature`] of `outputs` reported through `backend`, the backend named: the
/// one whose names the outputs are. Another answering is a change of the displays,
/// though it reports the same connectors at the same geometry (#849 review). What the
/// agent publishes of the outputs its layout is made of (`OutputsSignature`), and what
/// the window compares its own read with.
///
/// What the agent and the window say of a completed read that no backend answered
/// (the fallback output stands for the screens): not a backend's outputs, but no
/// silence either — an agent that says nothing is one too old to say (#849 review).
pub const UNANSWERED_OUTPUTS: &str = "?unanswered";

/// What the agent publishes as `OutputsSignature` and the window compares its read with:
/// [`backend_signature`] of the outputs a backend reported, or [`UNANSWERED_OUTPUTS`]
/// when none answered — the same on both sides, so that they agree on the fallback and
/// disagree with a backend's outputs (#849 review).
pub fn outputs_signature(backend: Option<Backend>, outputs: Option<&[LinuxMonitor]>) -> String {
    outputs.map_or_else(
        || UNANSWERED_OUTPUTS.to_owned(),
        |outputs| backend_signature(backend, outputs),
    )
}

/// The C# signature, followed by each output's rotation and refresh rate (`#…`): both
/// change the layout made of the outputs (a rotated panel is another rectangle, its id
/// another) or what is published to a master, and neither is in the C# one (#849
/// review: a rotation and 60 Hz to 120 Hz were no change).
pub fn backend_signature(backend: Option<Backend>, outputs: &[LinuxMonitor]) -> String {
    let mut modes: Vec<String> = outputs
        .iter()
        .map(|m| format!("{}:r{}f{}", m.connector_name, m.orientation, m.frequency))
        .collect();
    modes.sort();
    let signature = format!("{}#{}", display_signature(outputs), modes.join(","));
    match backend {
        Some(backend) => format!("{}:{signature}", backend.name()),
        None => signature,
    }
}

/// C# `LinuxLayoutFactory.DisplaySignature`, over a query's outputs: what the
/// compositor shows, in connector order — position, mode, scale, primary, enabled and
/// reported size. Numbers are written in the invariant culture (C# uses the current
/// one; the signature is only ever compared with itself).
pub fn display_signature(monitors: &[LinuxMonitor]) -> String {
    let mut sorted: Vec<&LinuxMonitor> = monitors.iter().collect();
    sorted.sort_by(|a, b| a.connector_name.cmp(&b.connector_name));
    sorted
        .iter()
        .map(|m| {
            format!(
                "{}[{},{} {}x{}@{}]{}{}d{}x{}",
                m.connector_name,
                format_double(m.logical_x),
                format_double(m.logical_y),
                m.pixel_width,
                m.pixel_height,
                format_double(m.scale),
                if m.primary { "*" } else { "" },
                if m.enabled { "" } else { "-" },
                format_double(m.width_mm),
                format_double(m.height_mm),
            )
        })
        .collect::<Vec<_>>()
        .join("|")
}

/// What a monitor action is checked against: [`backend_signature`] of the backend that
/// answers, followed by the panel each output shows (its EDID's codes and serials, and a
/// fingerprint of the raw EDID `edids` holds for it). The list the user acted on is the
/// one of these panels through this backend: a panel replaced on the same output at the
/// same geometry — a unit of the same serial-less model included, which differs by its
/// manufacture week and checksum — or another backend answering, and the action is
/// refused (#849 review: the replacement was detached from the old list).
pub fn inventory_signature(
    backend: Backend,
    outputs: &[LinuxMonitor],
    edids: &drm::EdidMap,
) -> String {
    let mut panels: Vec<String> = outputs
        .iter()
        .map(|m| {
            let edid = m.edid.as_ref();
            let field = |f: fn(&lbm_layout::linux::LinuxEdid) -> Option<&String>| {
                edid.and_then(f).cloned().unwrap_or_default()
            };
            let raw = edids
                .get(&m.connector_name)
                .filter(|e| !e.raw.is_empty())
                .map(|e| drm::edid_fingerprint(&e.raw))
                .unwrap_or_default();
            format!(
                "{}={}:{}:{}:{}#{raw}",
                m.connector_name,
                field(|e| e.manufacturer_code.as_ref()),
                field(|e| e.product_code.as_ref()),
                field(|e| e.serial.as_ref()),
                field(|e| e.serial_number.as_ref()),
            )
        })
        .collect();
    panels.sort();
    format!(
        "{}@{}",
        backend_signature(Some(backend), outputs),
        panels.join(",")
    )
}

/// An output as the domain oracle's `input.json` holds it (C# `OracleInput`, and
/// `DisplayDump.Display` on the C# side of `--dump-displays`).
pub fn display_json(m: &LinuxMonitor) -> serde_json::Value {
    serde_json::json!({
        "ConnectorName": m.connector_name,
        "LogicalX": m.logical_x,
        "LogicalY": m.logical_y,
        "LogicalWidth": m.logical_width,
        "LogicalHeight": m.logical_height,
        "PixelWidth": m.pixel_width,
        "PixelHeight": m.pixel_height,
        "Scale": m.scale,
        "WidthMm": m.width_mm,
        "HeightMm": m.height_mm,
        "Primary": m.primary,
        "Enabled": m.enabled,
        "Orientation": m.orientation,
        "Frequency": m.frequency,
        "Edid": m.edid.as_ref().map(|e| serde_json::json!({
            "ManufacturerCode": e.manufacturer_code,
            "ProductCode": e.product_code,
            "Serial": e.serial,
            "SerialNumber": e.serial_number,
            "Model": e.model,
            "PhysicalWidth": e.physical_width,
            "PhysicalHeight": e.physical_height,
            "VideoInterface": e.video_interface,
        })),
    })
}

#[cfg(test)]
mod signature_tests {
    use super::*;

    /// A rotation and a refresh rate are changes of the outputs: the layout made of
    /// them is another, and so is what a master is told (#849 review).
    #[test]
    fn a_rotation_or_a_refresh_rate_changes_the_signature() {
        let output = LinuxMonitor::fallback();
        let signature =
            |o: &LinuxMonitor| backend_signature(Some(Backend::KScreen), std::slice::from_ref(o));
        let mut rotated = output.clone();
        rotated.orientation = (output.orientation + 2) % 4;
        let mut faster = output.clone();
        faster.frequency = output.frequency * 2 + 1;
        assert_ne!(signature(&output), signature(&rotated));
        assert_ne!(signature(&output), signature(&faster));
        assert_eq!(signature(&output), signature(&output.clone()));
    }

    /// No backend answered: said so, never a backend's outputs nor nothing.
    #[test]
    fn a_read_no_backend_answered_is_said_so() {
        let output = LinuxMonitor::fallback();
        assert_eq!(outputs_signature(None, None), UNANSWERED_OUTPUTS);
        assert_eq!(
            outputs_signature(Some(Backend::KScreen), Some(std::slice::from_ref(&output))),
            backend_signature(Some(Backend::KScreen), std::slice::from_ref(&output))
        );
    }

    /// What a monitor action is checked against tells another panel on the same output
    /// at the same geometry, and another backend, from the list the user acted on.
    #[test]
    fn another_panel_or_another_backend_is_another_inventory() {
        let output = LinuxMonitor {
            connector_name: "DP-1".into(),
            edid: Some(lbm_layout::linux::LinuxEdid {
                manufacturer_code: Some("SAM".into()),
                product_code: Some("1".into()),
                serial: Some("A".into()),
                ..Default::default()
            }),
            ..LinuxMonitor::fallback()
        };
        let mut replaced = output.clone();
        replaced.edid.as_mut().unwrap().serial = Some("B".into());
        let none = drm::EdidMap::default();
        let inventory =
            |b, o: &LinuxMonitor| inventory_signature(b, std::slice::from_ref(o), &none);
        assert_ne!(
            inventory(Backend::KScreen, &output),
            inventory(Backend::KScreen, &replaced)
        );
        assert_ne!(
            inventory(Backend::KScreen, &output),
            inventory(Backend::XRandR, &output)
        );
        assert_eq!(
            inventory(Backend::KScreen, &output),
            inventory(Backend::KScreen, &output.clone())
        );

        // Two units of one serial-less model: told apart by their raw EDID.
        let unit = |week: u8| {
            let mut raw = vec![0u8; 128];
            raw[16] = week;
            let mut edids = drm::EdidMap::default();
            edids.insert(
                "DP-1",
                crate::edid::Edid {
                    raw,
                    ..Default::default()
                },
            );
            inventory_signature(Backend::KScreen, std::slice::from_ref(&output), &edids)
        };
        assert_ne!(unit(1), unit(2));
        assert_eq!(unit(1), unit(1));
    }
}
