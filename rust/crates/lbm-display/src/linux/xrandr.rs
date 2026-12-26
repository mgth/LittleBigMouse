//! The generic X11 fallback through `xrandr --query` — port of
//! `XRandRMonitorSource.cs`.
//!
//! For sessions without KScreen. On native X11 the output names are real connectors
//! (sysfs EDID matching works) and the geometry is in pixels: logical is pixels, and
//! the scale is 1. Under a Wayland compositor other than KWin this sees whatever
//! XWayland exposes, which is still enough to edit a layout.

use std::sync::OnceLock;

use lbm_layout::linux::LinuxMonitor;
use regex::Regex;

use super::drm::EdidMap;

/// C#'s pattern, as it is: `DP-4 connected primary 3840x2160+0+0 left (normal left
/// inverted right x axis y axis) 597mm x 336mm`. Anchored at the start of the line
/// only; a connected output without a geometry (disabled) does not match.
fn line() -> &'static Regex {
    static LINE: OnceLock<Regex> = OnceLock::new();
    LINE.get_or_init(|| {
        Regex::new(
            r"^(?<name>\S+) connected(?<primary> primary)? (?<w>\d+)x(?<h>\d+)(?<x>[+-]-?\d+)(?<y>[+-]-?\d+)(?<rot> normal| left| inverted| right)?(?: \([^)]*\))?(?: (?<wmm>\d+)mm x (?<hmm>\d+)mm)?",
        )
        .expect("a valid pattern")
    })
}

/// C# `XRandRMonitorSource.Query`, on `xrandr --query` output: the outputs with a
/// geometry, in xrandr's order, with their EDIDs from `edids`. A number too large for
/// an `int` skips its line (C#'s `int.Parse` would throw).
///
/// When xrandr reports no primary, one is chosen to anchor the layout (see
/// [`anchor_primary`]): this is the layout's view, not the system's state.
pub fn parse(stdout: &str, edids: &EdidMap) -> Vec<LinuxMonitor> {
    let mut monitors = parse_reported(stdout, edids);
    anchor_primary(&mut monitors);
    monitors
}

/// [`parse`] without the anchoring fallback: `primary` is exactly what xrandr printed.
fn parse_reported(stdout: &str, edids: &EdidMap) -> Vec<LinuxMonitor> {
    let mut monitors = Vec::new();
    for text in stdout.split('\n') {
        let Some(m) = line().captures(text) else {
            continue;
        };
        let int = |name: &str| {
            m.name(name)
                .map(|g| g.as_str().trim_start_matches('+').parse::<i32>())
        };
        let (Some(Ok(width)), Some(Ok(height)), Some(Ok(x)), Some(Ok(y))) =
            (int("w"), int("h"), int("x"), int("y"))
        else {
            continue;
        };
        let (width_mm, height_mm) = match (int("wmm"), int("hmm")) {
            (Some(Ok(w)), Some(Ok(h))) => (w, h),
            (None, None) => (0, 0),
            _ => continue,
        };

        let connector = &m["name"];
        let orientation = match m.name("rot").map(|r| r.as_str().trim()) {
            Some("left") => 1,
            Some("inverted") => 2,
            Some("right") => 3,
            _ => 0,
        };

        monitors.push(LinuxMonitor {
            connector_name: connector.to_owned(),
            logical_x: f64::from(x),
            logical_y: f64::from(y),
            logical_width: f64::from(width),
            logical_height: f64::from(height),
            pixel_width: width,
            pixel_height: height,
            scale: 1.0,
            width_mm: f64::from(width_mm),
            height_mm: f64::from(height_mm),
            primary: m.name("primary").is_some(),
            enabled: true,
            orientation,
            frequency: 0,
            edid: edids.get(connector).map(|e| e.to_linux()),
        });
    }

    monitors
}

/// xrandr marks no output as primary under some compositors: pick the one at (0,0),
/// the model needs a primary to anchor and place monitors.
fn anchor_primary(monitors: &mut [LinuxMonitor]) {
    if !monitors.is_empty() && !monitors.iter().any(|m| m.primary) {
        let primary = monitors
            .iter()
            .position(|m| m.logical_x == 0.0 && m.logical_y == 0.0)
            .unwrap_or(0);
        monitors[primary].primary = true;
    }
}

/// The monitor-actions list must also offer connected outputs without a mode.
/// Keep the layout factory's historical active-only parser unchanged.
///
/// This is the system's state, not the layout's: no primary is invented when xrandr
/// reports none, and a disabled output keeps the `primary` marker xrandr prints for it
/// (it does so whether or not the output has a mode).
pub fn parse_connected(stdout: &str, edids: &EdidMap) -> Vec<LinuxMonitor> {
    let mut outputs = parse_reported(stdout, edids);
    for line in stdout.lines() {
        let mut words = line.split_whitespace();
        let Some(connector) = words.next() else {
            continue;
        };
        if words.next() != Some("connected")
            || outputs.iter().any(|m| m.connector_name == connector)
        {
            continue;
        }
        let mut next = words.next().unwrap_or_default();
        let primary = next == "primary";
        if primary {
            next = words.next().unwrap_or_default();
        }
        // A geometry we failed to parse must not be advertised as disabled.
        if !next.is_empty() && !next.starts_with('(') {
            continue;
        }
        outputs.push(LinuxMonitor {
            connector_name: connector.into(),
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 0.0,
            logical_height: 0.0,
            pixel_width: 0,
            pixel_height: 0,
            scale: 1.0,
            width_mm: 0.0,
            height_mm: 0.0,
            primary,
            enabled: false,
            orientation: 0,
            frequency: 0,
            edid: edids.get(connector).map(|e| e.to_linux()),
        });
    }
    outputs
}

/// The mode `connector` is in and its rate, as `--mode` and `--rate` take them: the one
/// xrandr marks `*` under that output.
pub fn current_mode(stdout: &str, connector: &str) -> Option<(String, String)> {
    stdout
        .lines()
        .skip_while(|line| line.split_whitespace().next() != Some(connector))
        .skip(1)
        .take_while(|line| line.starts_with(char::is_whitespace))
        .find_map(|line| {
            let (mode, rates) = line.trim_start().split_once(char::is_whitespace)?;
            // `59.95*+`, or `60.00*` followed by the others.
            let end = rates.find('*')?;
            let rate = rates[..end].split_whitespace().last()?;
            Some((mode.to_owned(), rate.to_owned()))
        })
}

/// C# `RunXRandR`: `xrandr --query`'s output, when it exits successfully.
pub fn run_xrandr() -> Option<String> {
    // Bounded, like the KScreen probe: an X server that has stopped answering must cost
    // the agent a deadline, not its startup.
    super::probe::run("xrandr", &["--query"], super::probe::PATIENCE)
}

/// C# `XRandRMonitorSource.IsAvailable`: an X display where `xrandr` answers.
pub fn is_available() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty()) && run_xrandr().is_some()
}
