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
/// first ([`Backend::detect`]'s order), each tool run once: the backend, and its report —
/// `None` when none answers or the one that does fails, when the outputs are not known
/// (`lbm_layout::linux::reported_or_fallback`).
///
/// What the agent and the window both read the displays with, at every read: a backend
/// chosen once at start would be kept by a resident agent after it stopped answering, or
/// when another came up since, while a window opened later chose otherwise, and the two
/// built different layouts of one desktop (#849 review).
///
/// **A `kscreen-doctor` that did not answer is not waited for again** ([`Reader`]): the
/// process-wide reader remembers it, reads through xrandr meanwhile, and asks it again
/// on a thread of its own — the agent reads on its event loop, and five seconds at every
/// settle sample and every peer's request held the whole agent (#849 review).
pub fn report_now() -> (Option<Backend>, Option<Vec<LinuxMonitor>>) {
    static READER: std::sync::OnceLock<Reader<System>> = std::sync::OnceLock::new();
    READER.get_or_init(|| Reader::new(System)).report()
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

/// Reads the outputs as [`report_now`] says, remembering a `kscreen-doctor` that did not
/// answer: until a question asked on another thread gets an answer, the reads go straight
/// to xrandr. The one read that found it silent waited for it, once; no later one does,
/// and the first read after it answers again is KScreen's.
pub struct Reader<S: Sources> {
    sources: std::sync::Arc<S>,
    kscreen: std::sync::Arc<Silence>,
}

#[derive(Default)]
struct Silence {
    /// `kscreen-doctor` did not answer the last time it was asked.
    silent: std::sync::atomic::AtomicBool,
    /// It is being asked again, on its own thread.
    asking: std::sync::atomic::AtomicBool,
}

impl<S: Sources> Reader<S> {
    pub fn new(sources: S) -> Self {
        Reader {
            sources: std::sync::Arc::new(sources),
            kscreen: std::sync::Arc::default(),
        }
    }

    /// The backend that answers now and its report (see [`report_now`]).
    pub fn report(&self) -> (Option<Backend>, Option<Vec<LinuxMonitor>>) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.sources.kde() {
            if self.kscreen.silent.load(SeqCst) {
                self.ask_kscreen_again();
            } else if let Some(report) = self.sources.kscreen() {
                return (Some(Backend::KScreen), report);
            } else {
                self.kscreen.silent.store(true, SeqCst);
            }
        }
        match self.sources.xrandr() {
            Some(report) => (Some(Backend::XRandR), Some(report)),
            None => (None, None),
        }
    }

    /// `kscreen-doctor` is asked again, off the reader's thread; one question at a time.
    fn ask_kscreen_again(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.kscreen.asking.swap(true, SeqCst) {
            return;
        }
        let sources = self.sources.clone();
        let kscreen = self.kscreen.clone();
        std::thread::spawn(move || {
            if sources.kscreen().is_some() {
                kscreen.silent.store(false, SeqCst);
            }
            kscreen.asking.store(false, SeqCst);
        });
    }

    /// No question to `kscreen-doctor` is pending (tests wait on it).
    pub fn settled(&self) -> bool {
        !self
            .kscreen
            .asking
            .load(std::sync::atomic::Ordering::SeqCst)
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
