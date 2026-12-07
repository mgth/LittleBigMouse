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
pub fn report_now() -> (Option<Backend>, Option<Vec<LinuxMonitor>>) {
    if DesktopEnvironment::current().is_kde() {
        if let Some(json) = kscreen::run_kscreen_doctor() {
            let report = kscreen::parse(&json, &drm::read_all())
                .map_err(|error| eprintln!("[lbm-display] kscreen-doctor's report: {error}"))
                .ok();
            return (Some(Backend::KScreen), report);
        }
    }
    if std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) {
        if let Some(stdout) = xrandr::run_xrandr() {
            return (
                Some(Backend::XRandR),
                Some(xrandr::parse(&stdout, &drm::read_all())),
            );
        }
    }
    (None, None)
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
