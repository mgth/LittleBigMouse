use crate::geo::{Point, Thickness};

use super::{BorderResistance, MmSize, Ratio};

/// A monitor make and model, shared by every monitor reporting the same PnP
/// code: C#'s `PhysicalMonitorModel`.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorModel {
    pub pnp_code: String,
    pub pnp_device_name: Option<String>,
    /// Brand logo icon path.
    pub logo: Option<String>,
    /// The panel's intrinsic (unrotated) size and bezel borders.
    pub physical_size: MmSize,
    /// C# `PhysicalMonitorModel.DetectedSize`: the size the platform detected, captured
    /// by the first load that applies a store over it; `None` until then. The store
    /// migrations compare a stored size with this, never with the current size: a
    /// reload of the same model (Undo, an agent applying a document over the profile it
    /// loaded) would otherwise take the profile's own size for a detection. Not
    /// persisted.
    pub detected_size: Option<(f64, f64)>,
    /// C# `PhysicalMonitorModel.UnresolvedStoredSize`: the stored size as read, while
    /// its pre-5.4.1 orientation migration could not be decided because the detected
    /// size had no shape yet; `None` otherwise. Neither persisted nor tracked for
    /// `saved`: it only tells the next save not to mark this size intrinsic unless the
    /// user has changed it since.
    pub unresolved_stored_size: Option<(f64, f64)>,
    /// The size the EDID's first detailed timing gives and the detection rejected for
    /// the basic block's (`lbm_display::edid::Edid::image_size_mm`), never rotated;
    /// `None` when it was kept. Earlier versions took it, and saved it with the model:
    /// a stored size equal to it either way round is that detection, not the user's,
    /// and gives way to the current one ([`MonitorModel::is_obsolete_size`]). Not
    /// persisted.
    pub obsolete_size: Option<(f64, f64)>,
    /// The stored size as read, when it was saved by a version that did not check it
    /// against an EDID timing and this detection could not check it either (it rejects
    /// no timing); `None` otherwise. Neither persisted nor tracked for `saved`: it only
    /// tells the next save not to say this size checked unless the user has changed it
    /// since, so that an input of the same panel that does reject a timing still takes
    /// it for that timing (`ModelDto::edid_timing_checked`).
    pub unchecked_stored_size: Option<(f64, f64)>,
}

impl MonitorModel {
    /// Whether `width` x `height` is [`MonitorModel::obsolete_size`], either way round,
    /// within half a millimetre (the timing's sizes are whole millimetres).
    pub fn is_obsolete_size(&self, width: f64, height: f64) -> bool {
        self.obsolete_size
            .is_some_and(|obsolete| same_size_either_way(obsolete, (width, height)))
    }

    pub fn new(pnp_code: impl Into<String>) -> Self {
        Self {
            pnp_code: pnp_code.into(),
            pnp_device_name: None,
            logo: None,
            physical_size: MmSize::default(),
            detected_size: None,
            unresolved_stored_size: None,
            obsolete_size: None,
            unchecked_stored_size: None,
        }
    }
}

/// One physical monitor: C#'s `PhysicalMonitor`.
///
/// The geometry is not stored: the layout derives it from the model size, the
/// active source's orientation, the depth ratio and [`Monitor::location`]
/// (see `Layout::depth_projection`). The location is the one piece of state
/// the C# `DisplayLocate` node carries.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    pub id: String,
    /// PnP code of the shared [`MonitorModel`].
    pub model: String,
    /// Ids of this monitor's sources, in insertion order.
    pub sources: Vec<String>,
    /// Id of the source currently displayed.
    pub active_source: Option<String>,
    pub device_id: Option<String>,
    pub split_sources: bool,
    /// Kept out of the mouse layout: attached, but no zone (#504).
    pub excluded_from_layout: bool,
    /// A panel several machines show (multi-PC): each machine detaches its output to it
    /// while the panel shows another, so that no desktop goes on over a screen nobody
    /// sees — its primary role, its windows and panels move to the screens left.
    pub detach_when_hidden: bool,
    pub serial_number: Option<String>,
    /// Placement set by the user or by automatic placement.
    pub placed: bool,
    /// This monitor's own bezel borders (C#'s `DisplayBorders`). While
    /// `borders_customized` is false they mirror the model's; see
    /// `Layout::effective_physical_size`.
    pub(crate) borders: Thickness,
    pub(crate) borders_customized: bool,
    pub depth_ratio: Ratio,
    /// Top-left of the panel in the layout, in mm: `DepthProjection.X/Y`.
    pub(crate) location: Point,
    pub border_resistance: BorderResistance,
    /// What identifies the panel across machines ([`panel_key`]): set by detection
    /// from the EDID, `None` without a serial. Never persisted — the ids are, and this
    /// is only read to recognise a remote's display as one of ours (docs/multi-pc.md).
    ///
    /// [`panel_key`]: super::panel_key
    pub panel_key: Option<String>,
    /// What else recognises the panel through another of its inputs
    /// ([`panel_identity`]): set by detection from the EDID, `None` without both a
    /// monitor name and a serial string. Never persisted either.
    ///
    /// [`panel_identity`]: super::panel_identity
    pub panel_identity: Option<String>,
}

impl Monitor {
    /// A monitor whose own borders start as a copy of the model's, as
    /// `MonitorBorderPolicy` seeds them.
    pub fn new(id: impl Into<String>, model: &MonitorModel) -> Self {
        Self {
            id: id.into(),
            model: model.pnp_code.clone(),
            sources: Vec::new(),
            active_source: None,
            device_id: None,
            split_sources: false,
            excluded_from_layout: false,
            detach_when_hidden: false,
            serial_number: None,
            placed: false,
            borders: model.physical_size.borders(),
            borders_customized: false,
            depth_ratio: Ratio::uniform(1.0),
            location: Point::new(0.0, 0.0),
            border_resistance: BorderResistance::default(),
            panel_key: None,
            panel_identity: None,
        }
    }

    pub fn borders(&self) -> Thickness {
        self.borders
    }

    pub fn borders_customized(&self) -> bool {
        self.borders_customized
    }

    pub fn location(&self) -> Point {
        self.location
    }
}

/// The cross-machine identity of a panel (docs/multi-pc.md, "Model"): EDID
/// manufacturer and product codes, then the serial string, else the binary serial.
///
/// Never the checksum, the week or the interface: they differ between the inputs of one
/// monitor, which is exactly what two machines sharing it are plugged into. `None` when
/// the EDID carries no serial at all — an empty string or an all-zero binary serial is
/// what a manufacturer writes when it does not number its panels, and two such panels
/// of one model would otherwise be taken for one.
pub fn panel_key(
    manufacturer_code: Option<&str>,
    product_code: Option<&str>,
    serial_number: Option<&str>,
    binary_serial: Option<&str>,
) -> Option<String> {
    let manufacturer = manufacturer_code.filter(|s| !s.is_empty())?;
    let serial = serial_number
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| binary_serial.filter(|s| !s.is_empty() && s.chars().any(|c| c != '0')))?;
    Some(format!(
        "{manufacturer}{}_{serial}",
        product_code.unwrap_or("")
    ))
}

/// A second identity of a panel, for the monitors that give each of their inputs its
/// own EDID product code: the manufacturer, the monitor name descriptor and the serial
/// string. A Samsung Odyssey G80SD says `SAM E035` on DisplayPort and `SAM E031` on
/// HDMI, with the same name `Odyssey G80SD` and the same serial `H1AK500000`: two
/// machines plugged into those two inputs see one panel under two [`panel_key`]s.
///
/// The name stands in for the product code rather than nothing: nothing makes a serial
/// string unique across a manufacturer's models (`H1AK500000` looks like a placeholder),
/// so the manufacturer and the serial alone could take a Samsung on one machine and
/// another Samsung model on the other for one panel. `None` without a name or without
/// a serial string: the binary serial is no help here, it differs between the inputs (0 and `01000E00` on that G80SD).
///
/// The name's length goes before it: both descriptors may hold any printable
/// character, `_` among them, and `LCD_27` with `A1` must not read as `LCD` with
/// `27_A1`.
///
/// It never names a monitor: [`panel_key`] does, as Linux's own ids do. Two displays
/// are one panel when either key matches (`crate::remote`).
pub fn panel_identity(
    manufacturer_code: Option<&str>,
    model_name: Option<&str>,
    serial_number: Option<&str>,
) -> Option<String> {
    let manufacturer = manufacturer_code.filter(|s| !s.is_empty())?;
    let name = model_name.map(str::trim).filter(|s| !s.is_empty())?;
    let serial = serial_number.map(str::trim).filter(|s| !s.is_empty())?;
    Some(format!("{manufacturer}/{}:{name}_{serial}", name.len()))
}

/// Two sizes in mm are the same one, either way round, within half a millimetre.
pub fn same_size_either_way(a: (f64, f64), b: (f64, f64)) -> bool {
    let close = |x: f64, y: f64| (x - y).abs() < 0.5;
    (close(a.0, b.0) && close(a.1, b.1)) || (close(a.0, b.1) && close(a.1, b.0))
}
