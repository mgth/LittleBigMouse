//! Network remotes, independent of DDC/CI availability.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Brand {
    #[default]
    Samsung,
    Hisense,
}
impl Brand {
    pub fn label(self) -> &'static str {
        match self {
            Self::Samsung => "Samsung Tizen",
            Self::Hisense => "Hisense VIDAA",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "Action", rename_all_fields = "PascalCase")]
pub enum Action {
    Info,
    Discover,
    Connect,
    Save {
        ip_address: String,
        mac_address: String,
        certificate_path: String,
        device_uuid: String,
        /// This computer's MAC, where the agent cannot detect it.
        #[serde(default)]
        controller_mac: String,
    },
    Pair {
        ip_address: String,
        mac_address: String,
        pin: String,
    },
    /// `ip_address` is the display the form shows, which must still be the saved one.
    RequestPin {
        ip_address: String,
    },
    Key {
        key: String,
    },
    Wake,
    /// Plays `sequence` once, without keeping it.
    Macro {
        sequence: String,
    },
    /// Adds a macro (`id` empty) or replaces the one named by `id`.
    SaveMacro {
        #[serde(default)]
        id: String,
        name: String,
        sequence: String,
    },
    DeleteMacro {
        id: String,
    },
    RunMacro {
        id: String,
    },
    /// The macro that makes the monitor show `source` (a layout source id) when the
    /// shared screen is switched to it; `None` unsets it.
    SetSourceMacro {
        source: String,
        #[serde(default)]
        macro_id: Option<String>,
    },
    PictureRead,
    PictureSet {
        menu_id: i32,
        value: i32,
    },
    VolumeRead,
    VolumeSet {
        value: i32,
    },
    Platform {
        name: String,
        value: i32,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Command {
    pub brand: Brand,
    #[serde(flatten)]
    pub action: Action,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Config {
    pub ip_address: String,
    pub mac_address: String,
    pub name: String,
    pub paired: bool,
    pub certificate_path: String,
    pub device_uuid: String,
    pub controller_mac: String,
    /// The first macro's sequence, for a frontend that predates `macros`.
    pub r#macro: String,
    #[serde(default)]
    pub macros: Vec<Macro>,
    /// Layout source id → id of the macro that makes the monitor show that source.
    #[serde(default)]
    pub source_macros: BTreeMap<String, String>,
}
/// A named remote key sequence (`KEY_SOURCE,1500,KEY_LEFT*8,KEY_ENTER`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Macro {
    pub id: String,
    pub name: String,
    pub sequence: String,
}
impl Config {
    pub fn macro_named(&self, id: &str) -> Option<&Macro> {
        self.macros.iter().find(|m| m.id == id)
    }
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Device {
    pub ip_address: String,
    pub mac_address: String,
    pub name: String,
    pub model_name: String,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct PictureSetting {
    pub menu_id: i32,
    pub name: String,
    pub value: String,
    pub value_type: String,
    pub flag: Option<i32>,
}
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct State {
    pub samsung: Config,
    pub hisense: Config,
    pub devices: Vec<Device>,
    pub picture_settings: Vec<PictureSetting>,
    pub volume: Option<i32>,
    pub note: Option<String>,
}
impl State {
    pub fn config(&self, brand: Brand) -> &Config {
        match brand {
            Brand::Samsung => &self.samsung,
            Brand::Hisense => &self.hisense,
        }
    }
}
