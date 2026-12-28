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

/// The window's option of a shared screen that has each machine's output to it detached
/// while the screen shows another.
pub const DETACH_WHEN_HIDDEN: &str = "Detach from the machine it does not show";

/// An output [`DETACH_WHEN_HIDDEN`] may have left detached: the option was turned off,
/// and attaching the output again failed, or was never answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct StillOff {
    /// The layout's id of the shared screen, and its name.
    pub monitor: String,
    pub screen: String,
    /// The source the output brings to it.
    pub source: String,
    /// The machine whose output it is; absent for the agent's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub error: String,
}

impl StillOff {
    /// What the user is told: what may be off, why, and what to do.
    pub fn text(&self) -> String {
        let (screen, why) = (&self.screen, self.error.trim_end_matches('.'));
        match &self.machine {
            Some(machine) => format!(
                "The output of {machine} to {screen} may still be off: {why}. With {machine} \
                 linked, turn \"{DETACH_WHEN_HIDDEN}\" on and off again, or turn the screen \
                 on in the display settings of {machine}."
            ),
            None => format!(
                "The output of this machine to {screen} may still be off: {why}. Turn \
                 \"{DETACH_WHEN_HIDDEN}\" on and off again, or turn the screen on in the \
                 display settings."
            ),
        }
    }
}
