//! The layout model: monitors, their sources, and the geometry C# derives from
//! them through reactive chains, here as plain values and functions.

mod border_resistance;
mod edit;
mod hosts;
mod layout;
mod monitor;
mod options;
mod panels;
mod placement;
mod ratio;
mod size;
mod source;

pub use border_resistance::{
    BorderResistance, BorderSection, BorderSide, ResistanceDefaults, ResistanceMode,
    ResistanceValues,
};
pub use hosts::{HostOffset, HOST_GAP_PX};
pub use layout::{DpiAwareness, Layout, LayoutSource};
pub use monitor::{panel_identity, panel_key, same_size_either_way, Monitor, MonitorModel};
pub use options::{LayoutOptions, PER_MODEL, PER_MONITOR};
pub use panels::{
    keeps_inputs_separate, panel_memory_key, panel_model_code, set_keep_inputs_separate,
    split_model_code, with_inputs_separate, PanelMemory, PanelSettings,
};
pub use placement::SystemPlacement;
pub use ratio::{inverse_of, Ratio};
pub use size::{DisplaySize, MmSize};
pub use source::{DisplaySource, PhysicalSource, WallpaperStyle};
