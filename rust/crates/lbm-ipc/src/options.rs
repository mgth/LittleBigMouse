//! What the agent says of the app-wide options a frontend asks it to keep.

/// How the agent's refusal of `SaveOptions` begins when only the session autostart
/// could not be changed: the other options and the excluded list were applied and
/// stored all the same. A frontend takes back the autostart choice only, not what the
/// agent holds (#849 review). The reason follows.
pub const AUTOSTART_NOT_SAVED: &str =
    "the other preferences were saved, but the autostart could not be changed: ";
