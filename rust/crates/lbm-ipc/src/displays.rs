//! Connected outputs, including those currently disabled, and explicit system actions.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    Primary,
    Attach,
    Detach,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Output {
    pub connector: String,
    pub name: String,
    pub enabled: bool,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Outputs {
    pub signature: String,
    pub outputs: Vec<Output>,
}

/// The agent's refusal of a display change, or of a preview, asked while another display
/// change holds the displays: transient, the same request is taken once that change is
/// done. A frontend tells it from other refusals by this text.
pub const DISPLAYS_BUSY: &str = "another display change is under way; try again once it is done";
