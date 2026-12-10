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

/// This machine's outputs as the first backend that answers **now** reports them, KScreen
/// first ([`Backend::detect`]'s order): the backend, and its report — `None` when none
/// answers or the one that does fails, when the outputs are not known
/// (`lbm_layout::linux::reported_or_fallback`).
///
/// What the agent and the window both read the displays with, at every read: a backend
/// chosen once at start would be kept by a resident agent after it stopped answering, or
/// when another came up since, while a window opened later chose otherwise, and the two
/// built different layouts of one desktop (#849 review).
///
/// **The tools are never run on the caller's thread** ([`Reader`]): the agent reads on
/// its event loop, and a `kscreen-doctor` or an xrandr that did not answer held the whole
/// agent for their five-second deadline at every read (#849 review). A read waits
/// [`READ_BUDGET`] at most for them; a report that comes later, and differs from what
/// the read was given, is said to [`on_report_changed`]'s callback.
pub fn report_now() -> Report {
    reader().report()
}

/// [`report_now`], waiting `budget` at most for the tools: for a reader off any event
/// loop (the window's display read), which can afford to wait for an answer where the
/// agent cannot.
pub fn report_within(budget: std::time::Duration) -> Report {
    reader().report_within(budget)
}

/// What [`report_now`] says: the backend that answered, and its report.
pub type Report = (Option<Backend>, Option<Vec<LinuxMonitor>>);

/// How long a read waits for the tools before it is given the last report instead.
pub const READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(500);

/// `changed` is called, on a thread of its own, when a report of this machine's outputs
/// comes after the read that asked for it gave up waiting ([`report_now`]), and differs
/// from what the last read was given: the displays are to be read again. One callback
/// per process; a later one replaces it.
pub fn on_report_changed(changed: impl Fn() + Send + Sync + 'static) {
    reader().on_change(changed);
}

fn reader() -> &'static Reader<System> {
    static READER: std::sync::OnceLock<Reader<System>> = std::sync::OnceLock::new();
    READER.get_or_init(|| Reader::new(System, READ_BUDGET))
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
/// probe at a time; a read starts one if none is running and waits for its report, for
/// the budget at most, then takes the last report there is.
///
/// A `kscreen-doctor` that did not answer is remembered: the next probes go to xrandr
/// first, and then ask it again — the first report after it answers is KScreen's.
pub struct Reader<S: Sources> {
    sources: std::sync::Arc<S>,
    shared: std::sync::Arc<Shared>,
    budget: std::time::Duration,
}

type Callback = Box<dyn Fn() + Send + Sync>;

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
    /// Reports made so far: a read waits for this to move.
    made: u64,
    /// The last report made.
    last: Option<Report>,
    /// What the last read was given.
    given: Option<Report>,
    /// Reads waiting for a report: one made while any waits is theirs.
    waiting: usize,
    /// `kscreen-doctor` did not answer the last time it was asked.
    kscreen_silent: bool,
}

impl<S: Sources> Reader<S> {
    /// A read waits `budget` at most for the tools.
    pub fn new(sources: S, budget: std::time::Duration) -> Self {
        Reader {
            sources: std::sync::Arc::new(sources),
            shared: std::sync::Arc::default(),
            budget,
        }
    }

    /// See [`on_report_changed`].
    pub fn on_change(&self, changed: impl Fn() + Send + Sync + 'static) {
        *self
            .shared
            .changed
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(std::sync::Arc::new(Box::new(changed)));
    }

    /// The backend that answers now and its report (see [`report_now`]): a report made
    /// since this read began, or, after the budget, the last one made — none at all
    /// (`(None, None)`, the outputs unknown) before the first.
    pub fn report(&self) -> Report {
        self.report_within(self.budget)
    }

    /// [`Self::report`], waiting `budget` at most.
    pub fn report_within(&self, budget: std::time::Duration) -> Report {
        let shared = &self.shared;
        let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
        let asked_at = state.made;
        if !state.probing {
            state.probing = true;
            let sources = self.sources.clone();
            let probe_shared = shared.clone();
            std::thread::spawn(move || probe(&*sources, &probe_shared));
        }
        state.waiting += 1;
        let (mut state, _) = shared
            .reported
            .wait_timeout_while(state, budget, |s| s.made == asked_at)
            .unwrap_or_else(|p| p.into_inner());
        state.waiting -= 1;
        let report = state.last.clone().unwrap_or((None, None));
        state.given = Some(report.clone());
        report
    }

    /// No probe is running (tests wait on it).
    pub fn settled(&self) -> bool {
        !self
            .shared
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .probing
    }
}

/// One probe, on its own thread: KScreen, else xrandr; with KScreen silent, xrandr first
/// and KScreen asked again after.
fn probe<S: Sources>(sources: &S, shared: &Shared) {
    let kde = sources.kde();
    let silent = shared
        .state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .kscreen_silent;
    let mut changed = false;
    if kde && !silent {
        match sources.kscreen() {
            Some(report) => changed |= made(shared, (Some(Backend::KScreen), report), Some(false)),
            None => changed |= made(shared, xrandr(sources), Some(true)),
        }
    } else {
        changed |= made(shared, xrandr(sources), None);
        if kde {
            if let Some(report) = sources.kscreen() {
                changed |= made(shared, (Some(Backend::KScreen), report), Some(false));
            }
        }
    }
    shared
        .state
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .probing = false;
    shared.reported.notify_all();
    if changed {
        let callback = shared
            .changed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

fn xrandr<S: Sources>(sources: &S) -> Report {
    match sources.xrandr() {
        Some(report) => (Some(Backend::XRandR), Some(report)),
        None => (None, None),
    }
}

/// A report made: the waiting reads' if any wait, and otherwise whether it differs from
/// what the last read was given — a read that gave up waiting had the last report
/// instead, and the displays are to be read again.
fn made(shared: &Shared, report: Report, kscreen_silent: Option<bool>) -> bool {
    let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(silent) = kscreen_silent {
        state.kscreen_silent = silent;
    }
    state.made += 1;
    let unseen = state.waiting == 0 && state.given.as_ref().is_some_and(|g| *g != report);
    state.last = Some(report);
    drop(state);
    shared.reported.notify_all();
    unseen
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
