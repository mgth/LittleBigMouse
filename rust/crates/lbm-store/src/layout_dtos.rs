//! Storage documents — port of `Persistence/LayoutDtos.cs`.
//!
//! Shared by every backend: the JSON files here, the registry on Windows. Every field
//! is optional: `None` means "absent from the store", and the engine then keeps the
//! live model value. The JSON names are load-bearing — they are the C# property names,
//! which `System.Text.Json` writes as declared (no naming policy) and matches
//! case-sensitively — so renaming one is a data migration, not a refactoring.
//!
//! Serde mirrors `JsonLayoutStore`'s `JsonSerializerOptions` field by field:
//!
//! - `DefaultIgnoreCondition = WhenWritingNull` → `skip_serializing_if = "Option::is_none"`
//!   on every optional member. A non-optional member is always written, like the C#
//!   `LayoutDto.Monitors`, which is written as `{}` when empty;
//! - declaration order is kept, so members come out in the C# order;
//! - numbers: `double?` → `Option<f64>`, `int?` → `Option<i32>` (a C# `int` refuses
//!   `1.0`, and so does an `i32`); a NaN or an infinity fails the write, as the C#
//!   serializer throws on them, instead of being written as `null`;
//! - unknown members, which `System.Text.Json` skips, land in `extra` and are written
//!   back after the known ones (see the crate documentation).
//!
//! Dictionaries are [`IndexMap`]s: a C# `Dictionary` enumerates in insertion order,
//! which is the file order after a read, and the C# writer emits them that way.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::json_format::finite;

/// The members of a stored JSON object that its DTO does not know, in file order.
///
/// Not in the C# DTOs, which drop them on read. Filled by the reader, written back
/// after the known members. The reader never routes a known member name here; a key
/// inserted by hand under a known name would be written twice.
pub type UnknownMembers = Map<String, Value>;

/// C# `GlobalOptionsDto`: app-level options, stored once (registry root key /
/// `options.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct GlobalOptionsDto {
    /// C# `GlobalOptionsDto.Priority`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    /// C# `GlobalOptionsDto.PriorityUnhooked`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority_unhooked: Option<String>,
    /// C# `GlobalOptionsDto.HomeCinema`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_cinema: Option<bool>,
    /// C# `GlobalOptionsDto.VcpControl`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcp_control: Option<bool>,
    /// C# `GlobalOptionsDto.Pinned`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// C# `GlobalOptionsDto.AutoUpdate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_update: Option<bool>,
    /// C# `GlobalOptionsDto.StartMinimized`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_minimized: Option<bool>,
    /// C# `GlobalOptionsDto.StartElevated`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_elevated: Option<bool>,
    /// C# `GlobalOptionsDto.DebugTools`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_tools: Option<bool>,
    /// C# `GlobalOptionsDto.ExperimentalFeatures`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub experimental_features: Option<bool>,
    /// C# `GlobalOptionsDto.ShowMonitorActionWarning`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_monitor_action_warning: Option<bool>,
    /// C# `GlobalOptionsDto.BorderValues`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_values: Option<String>,
    /// C# `GlobalOptionsDto.RescueShortcut`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rescue_shortcut: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touch_mouse_independent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stylus_mouse_independent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_keyboard_focus: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_restore_delay: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_restore_on_mouse_move: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touch_all_displays: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touch_display_ids: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub touch_override_modifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_keep_apps: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus_restore_apps: Option<String>,
    /// C# `GlobalOptionsDto.HideTrayIcon`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hide_tray_icon: Option<bool>,
    /// C# `GlobalOptionsDto.BoundToAgent`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_to_agent: Option<bool>,
    /// C# `GlobalOptionsDto.IncludeBetaUpdates`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_beta_updates: Option<bool>,
    /// C# `GlobalOptionsDto.ExcludedDefaultsVersion`: the version of the
    /// excluded-defaults top-up already applied (see
    /// [`ExcludedListPersistence`](crate::ExcludedListPersistence)). Not mapped to the
    /// options model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_defaults_version: Option<i32>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `LayoutDto`: one layout document (registry `Layouts\{id}` key /
/// `layouts/{key}.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LayoutDto {
    /// C# `LayoutDto.Options`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<LayoutOptionsDto>,
    /// C# `LayoutDto.Monitors`, keyed by monitor id. Never null in C# either (it is
    /// initialised empty), so it is always written, `{}` when empty.
    ///
    /// An explicit `"Monitors": null` fails the read of the whole document here. C#
    /// reads it as a null dictionary and then throws in the mapper, at load.
    #[serde(default)]
    pub monitors: IndexMap<String, MonitorDto>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `LayoutOptionsDto`: per-layout options.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct LayoutOptionsDto {
    /// Defaults used by section channels in Resist mode, in millimetres.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub default_move_resistance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub default_drag_resistance: Option<f64>,
    /// Independently apply each default to crossings outside explicit sections.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_move_without_section: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_drag_without_section: Option<bool>,
    /// C# `LayoutOptionsDto.AllowOverlaps`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_overlaps: Option<bool>,
    /// C# `LayoutOptionsDto.AllowDiscontinuity`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_discontinuity: Option<bool>,
    /// C# `LayoutOptionsDto.Algorithm`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub algorithm: Option<String>,
    /// C# `LayoutOptionsDto.MinimalEdgeOverlap`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub minimal_edge_overlap: Option<f64>,
    /// C# `LayoutOptionsDto.MaxTravelDistance`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub max_travel_distance: Option<f64>,
    /// C# `LayoutOptionsDto.FreelookCheckInterval`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub freelook_check_interval: Option<f64>,
    /// C# `LayoutOptionsDto.FreelookEnabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freelook_enabled: Option<bool>,
    /// C# `LayoutOptionsDto.LoopX`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_x: Option<bool>,
    /// C# `LayoutOptionsDto.LoopY`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_y: Option<bool>,
    /// C# `LayoutOptionsDto.Enabled`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// C# `LayoutOptionsDto.AdjustPointer`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adjust_pointer: Option<bool>,
    /// C# `LayoutOptionsDto.AdjustSpeed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adjust_speed: Option<bool>,
    /// C# `LayoutOptionsDto.Priority` — READ-ONLY legacy. An app-level option (see
    /// [`GlobalOptionsDto`]) that older versions also stored per layout; both
    /// locations load into the same options property and only the app-level one is
    /// written from now on. Kept so a layout that still carries it keeps its priority
    /// on upgrade.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    /// C# `LayoutOptionsDto.PriorityUnhooked` — READ-ONLY legacy, like
    /// [`priority`](Self::priority).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority_unhooked: Option<String>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `MonitorDto`: one monitor of a layout.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct MonitorDto {
    /// C# `MonitorDto.XLocationInMm`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub x_location_in_mm: Option<f64>,
    /// C# `MonitorDto.YLocationInMm`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub y_location_in_mm: Option<f64>,
    /// C# `MonitorDto.PhysicalRatioX`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub physical_ratio_x: Option<f64>,
    /// C# `MonitorDto.PhysicalRatioY`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub physical_ratio_y: Option<f64>,
    /// C# `MonitorDto.BorderResistance`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub border_resistance: Option<BorderResistanceDto>,
    /// C# `MonitorDto.Borders`: per-monitor bezel borders. PRESENCE is the flag:
    /// `Some` means the monitor owns its borders (BordersCustomized); an uncustomized
    /// monitor mirrors its model live and stores nothing here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borders: Option<BordersDto>,
    /// C# `MonitorDto.ActiveSource`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_source: Option<String>,
    /// C# `MonitorDto.SerialNumber` — WRITE-ONLY: saved from the live model, never
    /// applied back (the running value comes from the EDID). Stored because it says
    /// which physical panel was behind which id in a dumped configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_number: Option<String>,
    /// C# `MonitorDto.ExcludedFromLayout`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_from_layout: Option<bool>,
    /// Not in C#: a shared panel's output is detached from the machines it does not
    /// show (`Monitor::detach_when_hidden`). Written only when on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detach_when_hidden: Option<bool>,
    /// C# `MonitorDto.Sources`, keyed by source id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<IndexMap<String, SourceDto>>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `SourceDto`: a display source's pixel geometry, stored to be restored when the
/// monitor is re-attached to the desktop (only applied on load while the source is
/// detached).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct SourceDto {
    /// C# `SourceDto.PixelX`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub pixel_x: Option<f64>,
    /// C# `SourceDto.PixelY`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub pixel_y: Option<f64>,
    /// C# `SourceDto.PixelWidth`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub pixel_width: Option<f64>,
    /// C# `SourceDto.PixelHeight`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub pixel_height: Option<f64>,
    /// C# `SourceDto.Orientation`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<i32>,
    /// C# `SourceDto.DisplayName` — WRITE-ONLY, like
    /// [`MonitorDto::serial_number`]: it comes from the OS at every start and is saved
    /// for what it says about a stored configuration, not to be restored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// C# `SourceDto.Primary` — WRITE-ONLY, like [`display_name`](Self::display_name):
    /// which display is primary is the desktop's business.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary: Option<bool>,
    /// The machine id of a remote's source (docs/multi-pc.md) — WRITE-ONLY, like
    /// [`display_name`](Self::display_name): the machine is known again when its
    /// displays are merged, and the id of a remote's source names it already. Not in
    /// C#, absent for this machine's sources.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The VCP 0x60 value that selects this source on its monitor, once learnt
    /// (docs/multi-pc.md, "Input switching"). Not in C#.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_source: Option<u16>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `BordersDto`: bezel widths, in millimetres.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BordersDto {
    /// C# `BordersDto.Left`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub left: Option<f64>,
    /// C# `BordersDto.Top`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub top: Option<f64>,
    /// C# `BordersDto.Right`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub right: Option<f64>,
    /// C# `BordersDto.Bottom`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub bottom: Option<f64>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `BorderResistanceDto`: border resistance, one entry per edge.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BorderResistanceDto {
    /// C# `BorderResistanceDto.Left`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left: Option<BorderSideDto>,
    /// C# `BorderResistanceDto.Top`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top: Option<BorderSideDto>,
    /// C# `BorderResistanceDto.Right`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right: Option<BorderSideDto>,
    /// C# `BorderResistanceDto.Bottom`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bottom: Option<BorderSideDto>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `BorderSideDto`: one edge's resistances.
///
/// Layouts saved before the move/drag split stored a bare number here instead of an
/// object; its (de)serialization, in [`border_side_json`](crate::border_side_json),
/// reads both shapes and writes the current one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BorderSideDto {
    /// C# `BorderSideDto.Move` (JSON `Move`).
    pub r#move: Option<f64>,
    /// C# `BorderSideDto.MoveBlock`.
    pub move_block: Option<bool>,
    /// C# `BorderSideDto.Drag`.
    pub drag: Option<f64>,
    /// C# `BorderSideDto.DragBlock`.
    pub drag_block: Option<bool>,
    /// C# `BorderSideDto.Sections`. An empty list is not written (C# writes the
    /// member only when it holds a section), so it reads back as `None`.
    pub sections: Option<Vec<BorderSectionDto>>,
    /// Members this version does not know (not in C#: the converter skips them).
    pub extra: UnknownMembers,
}

/// C# `BorderSectionDto`: one stretch of an edge with its own resistances.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct BorderSectionDto {
    /// Absent in legacy documents: infer Block, Free or Custom from the old fields.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drag_mode: Option<String>,
    /// C# `BorderSectionDto.From`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub from: Option<f64>,
    /// C# `BorderSectionDto.To`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub to: Option<f64>,
    /// C# `BorderSectionDto.Move`.
    #[serde(
        rename = "Move",
        skip_serializing_if = "Option::is_none",
        serialize_with = "finite"
    )]
    pub r#move: Option<f64>,
    /// C# `BorderSectionDto.MoveBlock`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_block: Option<bool>,
    /// C# `BorderSectionDto.Drag`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub drag: Option<f64>,
    /// C# `BorderSectionDto.DragBlock`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drag_block: Option<bool>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// C# `ModelDto`: per-model (PnP code) physical size, shared across layouts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct ModelDto {
    /// C# `ModelDto.Width`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub width: Option<f64>,
    /// C# `ModelDto.Height`.
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "finite")]
    pub height: Option<f64>,
    /// C# `ModelDto.Borders`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub borders: Option<BordersDto>,
    /// C# `ModelDto.PnpName`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pnp_name: Option<String>,
    /// C# `ModelDto.IntrinsicSize`: the size was saved intrinsic by a version that marks
    /// it, and is applied as stored. Absent on older sizes, which still go through the
    /// pre-5.4.1 orientation migration ([`normalize_stored_size`]); run on every load, that
    /// migration undid any size whose shape contradicts the detected panel (#728, #730).
    ///
    /// [`normalize_stored_size`]: crate::layout_migrations::normalize_stored_size
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intrinsic_size: Option<bool>,
    /// The size was saved by a version that rejects an EDID timing's size where the
    /// EDID gives an image size ([`MonitorModel::obsolete_size`]): whatever it is, the
    /// user set it or that version detected it, and it is applied even when it equals
    /// the rejected timing (a picture-by-picture half can), whichever input of the panel
    /// loads it. Written on every model, the detection's of the input that saved it
    /// rejecting no timing or not, but one whose size is still an old stored one no
    /// detection has checked (`MonitorModel::unchecked_stored_size`). Absent on a size
    /// an earlier version may have taken from that timing, which then gives way to the
    /// detection. Not in C#.
    ///
    /// [`MonitorModel::obsolete_size`]: lbm_layout::model::MonitorModel::obsolete_size
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edid_timing_checked: Option<bool>,
    /// Members this version does not know (not in C#).
    #[serde(flatten)]
    pub extra: UnknownMembers,
}

/// What this machine remembers of a panel it shares with others, by panel identity
/// (`lbm_layout::model::PanelSettings`, docs/multi-pc.md, "Panel memory"): read before
/// the remotes are merged, hence before any layout id exists, so stored apart from every
/// layout. Not in C#, which merges no remote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct PanelDto {
    /// The id of the monitor the panel was while two machines showed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The model that monitor's size was calibrated under.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Each machine's input of the panel stays a monitor of its own
    /// (picture-by-picture).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_inputs_separate: Option<bool>,
    /// The panel keys of all the panel's inputs when they were kept apart: merged
    /// again together.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<String>>,
    /// The panel keys of the panel's other inputs this one was seen with, on one
    /// monitor two machines showed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen_with: Option<Vec<String>>,
    /// Members this version does not know.
    #[serde(flatten)]
    pub extra: UnknownMembers,
}
