//! Input switching over VCP 0x60 (docs/multi-pc.md, "Input switching", lot 8): a panel
//! wired to two machines on two inputs, with no KVM, is switched by writing the input
//! value of the machine chosen to show it.
//!
//! Two halves, and only one of them ever writes:
//!
//! - **learning**, on display events only: a machine reads 0x60 of the panels it shows,
//!   and the reading is taken as the value of the source shown — never of another one,
//!   since a monitor that keeps both inputs alive is attached to both machines whatever
//!   it shows. A remote publishes what it read (`PeerDisplay.InputSource`); its master
//!   adopts it under the same rule.
//! - **switching**, on the user's explicit choice only (`SetActiveSource`): the chosen
//!   source's value is written if the monitor shows another input. The master tries its
//!   own DDC link first; when it has none, or the monitor does not answer on it (many
//!   stop answering on the cable they are not showing), it asks the remote that has
//!   the panel with `SelectInput`.
//!
//! A display event never writes, so a panel that detaches from one machine and attaches
//! to the other after a switch cannot set off another switch. And a source with no
//! known value switches nothing: with a hardware KVM on a single input, choosing a
//! machine changes only where the pointer goes.

use std::collections::{BTreeMap, HashMap};

use lbm_layout::model::Layout;
use lbm_layout::remote::remote_source_id;
use serde::{Deserialize, Serialize};

use crate::peers::RemoteScreens;
use crate::vcp::{self, Ddc, Target};

/// What choosing a source asks of the monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputSwitch {
    pub monitor: String,
    pub source: String,
    /// The VCP 0x60 value that shows `source`.
    pub value: u16,
    /// This machine's DDC link to the panel; else why it has none.
    pub local: Result<Target, String>,
    /// The remote to ask when this machine cannot switch the panel itself.
    pub remote: Option<RemoteAsk>,
}

/// A remote that has the panel, and its own id of it (the `Id` of its `PeerDisplay`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAsk {
    pub machine_id: String,
    pub display: String,
}

/// A panel whose input this machine is to read, and the source a reading is the value
/// of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputRead {
    pub monitor: String,
    pub source: String,
    pub target: Target,
}

/// How a switch went on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The monitor already showed that input: nothing written.
    AlreadyShown,
    Written,
    /// This machine could not; that remote is to be asked. Why this machine could not.
    Ask(RemoteAsk, String),
    /// Nobody can: why.
    Failed(String),
}

/// What choosing `source` on `monitor` asks of DDC, `previous` being the source shown
/// until now. `None` when the source has no known input value: only the active source
/// changes then, which is all a hardware KVM needs.
pub fn plan(
    layout: &Layout,
    remotes: &[RemoteScreens],
    monitor: &str,
    source: &str,
    previous: Option<&str>,
) -> Option<InputSwitch> {
    let value = layout.source(source)?.source.input_source?;
    let panel = layout.monitor(monitor)?;
    // The remote most likely to reach the panel over DDC is the one it shows now, then
    // the one it is to show, then any other machine wired to it.
    let host_of = |id: &str| layout.source(id).and_then(|s| s.source.host.clone());
    let mut hosts: Vec<String> = previous
        .and_then(host_of)
        .into_iter()
        .chain(host_of(source))
        .chain(panel.sources.iter().filter_map(|s| host_of(s)))
        .collect();
    let mut seen = Vec::new();
    hosts.retain(|h| {
        let new = !seen.contains(h);
        seen.push(h.clone());
        new
    });
    let remote = hosts.into_iter().find_map(|host| {
        let source_there = panel
            .sources
            .iter()
            .find(|s| host_of(s).as_deref() == Some(host.as_str()))?;
        let screens = remotes.iter().find(|r| r.machine_id == host)?;
        let display = screens
            .displays
            .iter()
            .find(|d| remote_source_id(&host, &d.id) == *source_there)?;
        Some(RemoteAsk {
            machine_id: host.clone(),
            display: display.id.clone(),
        })
    });
    Some(InputSwitch {
        monitor: monitor.to_owned(),
        source: source.to_owned(),
        value,
        local: vcp::target(layout, monitor),
        remote,
    })
}

/// Whether `source` is the one its panel shows, and is on its machine's desktop: only
/// then is a reading of the panel's input that source's value.
fn shown(layout: &Layout, monitor: &str, source: &str) -> bool {
    layout
        .monitor(monitor)
        .is_some_and(|m| m.active_source.as_deref() == Some(source))
        && layout
            .source(source)
            .is_some_and(|s| s.source.attached_to_desktop)
}

/// Whether a panel is known to more than one machine.
fn shared(layout: &Layout, monitor: &lbm_layout::model::Monitor) -> bool {
    let mut hosts: Vec<Option<&str>> = monitor
        .sources
        .iter()
        .filter_map(|id| layout.source(id))
        .map(|s| s.source.host.as_deref())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts.len() > 1
}

/// The panels to read after a rebuild: this machine's, on its desktop, and reachable
/// over DDC. A panel two machines know is read only while this machine's source is the
/// one shown; any other panel only when `publishing`, that is when a master is to be
/// told what selects this machine — the panels of a machine alone are not read at all.
pub fn reads(layout: &Layout, publishing: bool) -> Vec<InputRead> {
    if layout.is_virtual() {
        return Vec::new();
    }
    layout
        .monitors()
        .iter()
        .filter_map(|monitor| {
            let local = monitor
                .sources
                .iter()
                .filter_map(|id| layout.source(id))
                .find(|s| s.source.is_local() && s.source.attached_to_desktop)?;
            let wanted = if shared(layout, monitor) {
                monitor.active_source.as_deref() == Some(local.source.id.as_str())
            } else {
                publishing
            };
            if !wanted {
                return None;
            }
            let target = vcp::target(layout, &monitor.id).ok()?;
            Some(InputRead {
                monitor: monitor.id.clone(),
                source: local.source.id.clone(),
                target,
            })
        })
        .collect()
}

/// Whether `value`, read while `source` is taken for the one `monitor` shows, may become
/// that source's. A panel that detaches its hidden machines is switched, and another
/// machine detached, on that value's word: a reading from before the panel moved — a
/// remote reads on its display events, not after a switch — is the input of another
/// machine. There, a value once known stays, unless it is another machine's as well; and
/// one a remote `published` is taken only once the inputs of the other machines are
/// known, which it could be.
fn may_learn(layout: &Layout, monitor: &str, source: &str, value: u16, published: bool) -> bool {
    let (Some(panel), Some(this)) = (layout.monitor(monitor), layout.source(source)) else {
        return false;
    };
    if !panel.detach_when_hidden {
        return true;
    }
    let others: Vec<Option<u16>> = panel
        .sources
        .iter()
        .filter_map(|id| layout.source(id))
        .filter(|s| s.source.host != this.source.host)
        .map(|s| s.source.input_source)
        .collect();
    let taken = |value: u16| others.contains(&Some(value));
    !taken(value)
        && this.source.input_source.is_none_or(taken)
        && !(published && others.contains(&None))
}

/// Remembers what was read, for the sources still shown as they were when read.
/// Whether a value changed.
pub fn learn(layout: &mut Layout, readings: &[(InputRead, u16)]) -> bool {
    let mut changed = false;
    for (read, value) in readings {
        let still_shown = layout.monitor(&read.monitor).is_some_and(|m| {
            !shared(layout, m) || m.active_source.as_deref() == Some(read.source.as_str())
        }) && layout
            .source(&read.source)
            .is_some_and(|s| s.source.attached_to_desktop);
        let known = layout
            .source(&read.source)
            .and_then(|s| s.source.input_source);
        if still_shown
            && known != Some(*value)
            && may_learn(layout, &read.monitor, &read.source, *value, false)
        {
            layout.set_source_input(&read.source, Some(*value));
            changed = true;
        }
    }
    changed
}

/// The remotes' screens as the layout merges them: without the input values they read,
/// which [`adopt_published`] gives only to the sources shown.
pub fn without_inputs(remotes: &[RemoteScreens]) -> Vec<RemoteScreens> {
    remotes
        .iter()
        .map(|remote| RemoteScreens {
            displays: remote
                .displays
                .iter()
                .cloned()
                .map(|mut d| {
                    d.input_source = None;
                    d
                })
                .collect(),
            ..remote.clone()
        })
        .collect()
}

/// What a remote read of its panels, adopted for its sources that their panels show. A
/// remote cannot tell whether the panel it reads shows it or the other machine, when
/// the monitor keeps both inputs alive; the layout can. Not for the monitors `moving`,
/// which may not show yet what the layout says. Whether a value changed.
pub fn adopt_published(
    layout: &mut Layout,
    remotes: &[RemoteScreens],
    moving: impl Fn(&str) -> bool,
) -> bool {
    let mut adopted = Vec::new();
    for remote in remotes {
        for display in &remote.displays {
            let Some(value) = display.input_source else {
                continue;
            };
            let source = remote_source_id(&remote.machine_id, &display.id);
            let Some(monitor) = layout.source(&source).map(|s| s.monitor.clone()) else {
                continue;
            };
            let known = layout.source(&source).and_then(|s| s.source.input_source);
            if shown(layout, &monitor, &source)
                && known != Some(value)
                && !moving(&monitor)
                && may_learn(layout, &monitor, &source, value, true)
            {
                adopted.push((source, value));
            }
        }
    }
    for (source, value) in &adopted {
        layout.set_source_input(source, Some(*value));
    }
    !adopted.is_empty()
}

/// Switches the monitor `target` to `value` over this machine's link, unless it shows
/// that input already. Whether it wrote.
pub async fn switch_locally(ddc: &dyn Ddc, target: Target, value: u16) -> Result<bool, String> {
    // Read first: the monitor may show that input already (two sources on one input,
    // which is what a KVM is, or a switch made from the monitor's own menu), and a
    // write that changes nothing can still blank the panel while it resyncs.
    if ddc.read(target.clone(), vcp::INPUT).await? == value {
        return Ok(false);
    }
    ddc.write(target, vcp::INPUT, value).await.map(|()| true)
}

/// Carries out a switch on this machine's side.
pub async fn execute(ddc: &dyn Ddc, switch: &InputSwitch) -> Outcome {
    let why = match &switch.local {
        Ok(target) => match switch_locally(ddc, target.clone(), switch.value).await {
            Ok(false) => return Outcome::AlreadyShown,
            Ok(true) => return Outcome::Written,
            Err(error) => error,
        },
        Err(error) => error.clone(),
    };
    match &switch.remote {
        Some(ask) => Outcome::Ask(ask.clone(), why),
        None => Outcome::Failed(why),
    }
}

/// A switch that failed, as the frontends are told (`InputSwitchFailures` in the state):
/// which panel, which machine it was to show, and why nobody could switch it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Failure {
    /// The layout's monitor id.
    pub monitor: String,
    /// The source the user chose.
    pub source: String,
    /// The VCP 0x60 value that was to be written.
    pub value: u16,
    /// Why this machine could not: what DDC/CI said, or why it has no DDC/CI link to
    /// the panel.
    pub error: String,
    /// The machine asked to switch it in this one's stead, when one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Why that machine could not either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_error: Option<String>,
    /// The network remote macro that was to show the source, when it was one (`value`
    /// is then 0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#macro: Option<String>,
    /// The source the panel was given back once the choice was given up, when it was
    /// (`Some(None)`, said `null`: no source): a frontend that took the choice shows
    /// this one again (#870 review).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub restored: Option<Option<String>>,
    /// The attempt that was given up, said with `restored`: a frontend gives a choice
    /// back once per attempt, not every time the panel shows that source again (#870
    /// review: the user may show it later by other means, the TV's own remote say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    /// The agent's run the attempt belongs to, said with `attempt`: the next agent
    /// numbers its attempts from 1 again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<u64>,
}

/// A field that is there, even `null`, is `Some`: what an absent one is not.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// The switches that failed, one per panel, until the panel is chosen again, switched or
/// leaves the layout; and the latest attempt at each panel, until it is settled.
///
/// Every choice the agent accepts for a panel is an attempt, numbered at once
/// ([`Failures::begin`]) — not once this machine's own DDC/CI has had its go, which takes
/// a while: what is said meanwhile of an earlier attempt, on this machine or by a remote,
/// is no news about the latest and must not give it up. The number is also the one a
/// remote is sent with `SelectInput` and gives back with its answer.
#[derive(Debug)]
pub struct Failures {
    failed: BTreeMap<String, Failure>,
    /// The latest attempt at each panel, by monitor id.
    latest: HashMap<String, u64>,
    /// The attempts asked of a remote, by number: the machine asked, the switch, and why
    /// this machine could not make it.
    asked: HashMap<u64, (String, InputSwitch, String)>,
    last_attempt: u64,
    /// This agent's run, drawn at its start: attempts are numbered from 1 again by the
    /// next one, so a give-back is told apart by both (#870 review).
    run: u64,
}

impl Default for Failures {
    fn default() -> Self {
        let mut b = [0; 8];
        let _ = getrandom::fill(&mut b);
        Self {
            failed: BTreeMap::new(),
            latest: HashMap::new(),
            asked: HashMap::new(),
            last_attempt: 0,
            // Under 2^53: read exactly as a number by any JSON reader.
            run: u64::from_le_bytes(b) >> 11,
        }
    }
}

impl Failures {
    /// The user chose another source for `monitor`, and the agent took the choice: a new
    /// attempt, whose number is returned. What was said of the panel and what was asked
    /// about it before are overtaken.
    pub fn begin(&mut self, monitor: &str) -> u64 {
        self.last_attempt += 1;
        self.latest.insert(monitor.to_owned(), self.last_attempt);
        self.failed.remove(monitor);
        self.asked
            .retain(|_, (_, asked, _)| asked.monitor != monitor);
        self.last_attempt
    }

    /// A number of its own for a request that is no choice: a remote gives it back with its
    /// answer, as it does an attempt's.
    pub fn number(&mut self) -> u64 {
        self.last_attempt += 1;
        self.last_attempt
    }

    /// How the attempt numbered `attempt` went on this machine's side. Whether it is the
    /// latest at its panel: when it is not, nothing is recorded and the caller acts on
    /// nothing. A switch asked of a remote is settled by its answer
    /// ([`Failures::answered`]).
    pub fn switched(&mut self, switch: &InputSwitch, attempt: u64, outcome: &Outcome) -> bool {
        if self.latest.get(&switch.monitor) != Some(&attempt) {
            return false;
        }
        match outcome {
            Outcome::AlreadyShown | Outcome::Written => {
                self.failed.remove(&switch.monitor);
            }
            Outcome::Ask(ask, why) => {
                self.asked.insert(
                    attempt,
                    (ask.machine_id.clone(), switch.clone(), why.clone()),
                );
            }
            Outcome::Failed(why) => self.failed(switch, why),
        }
        true
    }

    /// Whether `attempt` is still the latest choice at `monitor`.
    pub fn is_latest(&self, monitor: &str, attempt: u64) -> bool {
        self.latest.get(monitor) == Some(&attempt)
    }

    /// Nobody could switch the panel, for `why`.
    pub fn failed(&mut self, switch: &InputSwitch, why: &str) {
        self.failed.insert(
            switch.monitor.clone(),
            Failure {
                monitor: switch.monitor.clone(),
                source: switch.source.clone(),
                value: switch.value,
                error: why.to_owned(),
                remote: None,
                remote_error: None,
                r#macro: None,
                restored: None,
                attempt: None,
                run: None,
            },
        );
    }

    /// Whether the remote `from` was asked to switch a panel as the attempt numbered
    /// `request`, not answered yet and still the latest there.
    pub fn awaits(&self, from: &str, request: u64) -> bool {
        self.asked
            .get(&request)
            .is_some_and(|(machine, switch, _)| {
                machine == from && self.latest.get(&switch.monitor) == Some(&request)
            })
    }

    /// What the remote `from` answered to the attempt numbered `request`: `error` is why
    /// it could not. The switch it answered for, when it failed — `None` when it worked,
    /// or when the answer is not about the latest attempt at that panel, or carries no
    /// number.
    pub fn answered(
        &mut self,
        from: &str,
        request: Option<u64>,
        error: Option<String>,
    ) -> Option<InputSwitch> {
        let request = request?;
        if !self.awaits(from, request) {
            return None;
        }
        let (_, switch, why) = self.asked.remove(&request).expect("checked above");
        let Some(remote_error) = error else {
            self.failed.remove(&switch.monitor);
            return None;
        };
        self.failed.insert(
            switch.monitor.clone(),
            Failure {
                monitor: switch.monitor.clone(),
                source: switch.source.clone(),
                value: switch.value,
                error: why,
                remote: Some(from.to_owned()),
                remote_error: Some(remote_error),
                r#macro: None,
                restored: None,
                attempt: None,
                run: None,
            },
        );
        Some(switch)
    }

    /// How the remote macro `name`, played to show `source` on `monitor` as the attempt
    /// numbered `attempt`, went. Whether it is the latest at its panel: when it is not,
    /// nothing is recorded.
    pub fn played(
        &mut self,
        monitor: &str,
        source: &str,
        name: &str,
        attempt: u64,
        result: &Result<(), String>,
    ) -> bool {
        if self.latest.get(monitor) != Some(&attempt) {
            return false;
        }
        match result {
            Ok(()) => {
                self.failed.remove(monitor);
            }
            Err(why) => {
                self.failed.insert(
                    monitor.to_owned(),
                    Failure {
                        monitor: monitor.to_owned(),
                        source: source.to_owned(),
                        value: 0,
                        error: why.clone(),
                        remote: None,
                        remote_error: None,
                        r#macro: Some(name.to_owned()),
                        restored: None,
                        attempt: None,
                        run: None,
                    },
                );
            }
        }
        true
    }

    /// The output that was to bring `source` to `monitor` could not be attached, for
    /// `why`: nothing was switched. `value` is then 0, and there is no macro.
    pub fn output_failed(&mut self, monitor: &str, source: &str, why: &str) {
        self.failed.insert(
            monitor.to_owned(),
            Failure {
                monitor: monitor.to_owned(),
                source: source.to_owned(),
                value: 0,
                error: why.to_owned(),
                remote: None,
                remote_error: None,
                r#macro: None,
                restored: None,
                attempt: None,
                run: None,
            },
        );
    }

    /// The choice that failed at `monitor` was given up, and the panel shows `now`
    /// again: said with the failure, for the frontends that took the choice.
    pub fn restored(&mut self, monitor: &str, now: Option<String>) {
        if let Some(failure) = self.failed.get_mut(monitor) {
            failure.restored = Some(now);
            failure.attempt = self.latest.get(monitor).copied();
            failure.run = Some(self.run);
        }
    }

    /// Forgets every panel `exists` no longer knows: its failure, and its attempts. A
    /// panel unplugged and plugged back starts with nothing said of it.
    pub fn retain(&mut self, exists: impl Fn(&str) -> bool) {
        self.failed.retain(|monitor, _| exists(monitor));
        self.latest.retain(|monitor, _| exists(monitor));
        self.asked
            .retain(|_, (_, switch, _)| exists(&switch.monitor));
    }

    /// The failures, by monitor id.
    pub fn current(&self) -> Vec<Failure> {
        self.failed.values().cloned().collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use lbm_ipc::peer::PeerDisplay;
    use lbm_layout::linux::{add_monitor, LinuxEdid, LinuxMonitor};
    use lbm_layout::model::LayoutOptions;
    use lbm_layout::remote::{merge_remote, RemoteMonitor};

    use super::*;
    use crate::vcp::{DdcCall, FakeDdc};

    pub(crate) const LAPTOP: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
    const DP: u16 = 0x0f;
    const HDMI: u16 = 0x11;

    /// This machine with the Dell on DP-1, and the laptop with it on HDMI-1, both
    /// attached as given: the layout and what the laptop reported.
    pub(crate) struct Desk {
        pub(crate) layout: Layout,
        pub(crate) remotes: Vec<RemoteScreens>,
        pub(crate) dell: String,
        pub(crate) here: String,
        pub(crate) there: String,
    }

    pub(crate) fn desk(vcp_control: bool, here_attached: bool, there_attached: bool) -> Desk {
        let mut layout = Layout::new(LayoutOptions {
            vcp_control,
            ..Default::default()
        });
        add_monitor(
            &mut layout,
            &LinuxMonitor {
                connector_name: "DP-1".into(),
                enabled: here_attached,
                edid: Some(LinuxEdid {
                    manufacturer_code: Some("DEL".into()),
                    product_code: Some("4065".into()),
                    serial_number: Some("ABC123".into()),
                    ..Default::default()
                }),
                ..LinuxMonitor::fallback()
            },
        );
        let dell = layout.monitors()[0].id.clone();
        let here = layout.monitors()[0].sources[0].clone();
        let panel_key = layout.monitors()[0].panel_key.clone();
        assert!(panel_key.is_some());
        merge_remote(
            &mut layout,
            LAPTOP,
            "laptop",
            &[RemoteMonitor {
                id: "HDMI-1".into(),
                connector: "HDMI-1".into(),
                panel_key,
                width: 1920,
                height: 1080,
                scale: 1.0,
                attached: there_attached,
                ..RemoteMonitor::default()
            }],
        );
        let there = remote_source_id(LAPTOP, "HDMI-1");
        assert!(layout.monitor(&dell).unwrap().sources.contains(&there));
        let remotes = vec![RemoteScreens {
            machine_id: LAPTOP.into(),
            name: "laptop".into(),
            displays: vec![peer_display("HDMI-1", there_attached, None)],
        }];
        Desk {
            layout,
            remotes,
            dell,
            here,
            there,
        }
    }

    fn peer_display(id: &str, attached: bool, input_source: Option<u16>) -> PeerDisplay {
        PeerDisplay {
            id: id.into(),
            connector: id.into(),
            name: id.into(),
            edid: None,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.0,
            effective_dpi: 96.0,
            orientation: 0,
            frequency: 60.0,
            primary: false,
            attached,
            width_mm: 527.0,
            height_mm: 296.0,
            input_source,
        }
    }

    fn dp1() -> Target {
        Target {
            connector: "DP-1".into(),
            serial: Some("ABC123".into()),
            model: Some("DEL4065".into()),
        }
    }

    fn write(value: u16) -> DdcCall {
        DdcCall::Write {
            connector: "DP-1".into(),
            code: vcp::INPUT,
            value,
        }
    }

    #[test]
    fn a_known_input_is_switched_from_here_first_and_else_by_the_machine_with_the_panel() {
        let mut d = desk(true, true, true);
        d.layout.set_source_input(&d.there, Some(HDMI));
        let switch = plan(&d.layout, &d.remotes, &d.dell, &d.there, Some(&d.here)).unwrap();
        assert_eq!(switch.value, HDMI);
        assert_eq!(
            switch.local.as_ref().map(|t| t.connector.as_str()),
            Ok("DP-1")
        );
        assert_eq!(
            switch.remote,
            Some(RemoteAsk {
                machine_id: LAPTOP.into(),
                display: "HDMI-1".into(),
            })
        );

        // Without VCP control enabled here, only the laptop can.
        let mut d = desk(false, true, true);
        d.layout.set_source_input(&d.there, Some(HDMI));
        let switch = plan(&d.layout, &d.remotes, &d.dell, &d.there, Some(&d.here)).unwrap();
        assert!(switch.local.is_err());
        assert!(switch.remote.is_some());
    }

    #[test]
    fn a_source_whose_input_is_not_known_switches_nothing() {
        // A hardware KVM on one input: nothing is ever learnt, nothing is written.
        let d = desk(true, true, true);
        assert_eq!(
            plan(&d.layout, &d.remotes, &d.dell, &d.there, Some(&d.here)),
            None
        );
    }

    #[tokio::test]
    async fn the_input_is_written_only_when_the_monitor_shows_another() {
        let mut d = desk(true, true, true);
        d.layout.set_source_input(&d.there, Some(HDMI));
        let switch = plan(&d.layout, &d.remotes, &d.dell, &d.there, Some(&d.here)).unwrap();

        let ddc = FakeDdc::default();
        ddc.set("DP-1", vcp::INPUT, DP);
        assert_eq!(execute(&ddc, &switch).await, Outcome::Written);
        assert_eq!(ddc.writes(), [write(HDMI)]);
        // Shown now: a second choice of the same machine writes nothing.
        assert_eq!(execute(&ddc, &switch).await, Outcome::AlreadyShown);
        assert_eq!(ddc.writes(), [write(HDMI)]);
    }

    #[tokio::test]
    async fn a_monitor_silent_on_this_cable_is_switched_by_the_remote_and_else_by_nobody() {
        let mut d = desk(true, true, true);
        d.layout.set_source_input(&d.here, Some(DP));
        let switch = plan(&d.layout, &d.remotes, &d.dell, &d.here, Some(&d.there)).unwrap();
        let ddc = FakeDdc::default();
        ddc.silence("DP-1");
        let Outcome::Ask(ask, _) = execute(&ddc, &switch).await else {
            panic!("the laptop is asked");
        };
        assert_eq!(
            (ask.machine_id.as_str(), ask.display.as_str()),
            (LAPTOP, "HDMI-1")
        );

        let alone = InputSwitch {
            remote: None,
            ..switch
        };
        assert!(matches!(execute(&ddc, &alone).await, Outcome::Failed(_)));
        // A monitor that does not answer the read is not written to blindly.
        assert!(ddc.writes().is_empty());
    }

    #[test]
    fn a_shared_panel_is_read_only_while_this_machines_source_is_shown() {
        let mut d = desk(true, true, true);
        // Both attached: this machine's source is shown first.
        let reads = reads(&d.layout, false);
        assert_eq!(reads.len(), 1);
        assert_eq!(
            (reads[0].source.as_str(), &reads[0].target),
            (d.here.as_str(), &dp1())
        );
        // The laptop shown: what DP-1 reads is the laptop's input, not this machine's.
        d.layout.set_active_source(&d.dell, Some(d.there.clone()));
        assert!(super::reads(&d.layout, true).is_empty());
        // Without VCP control enabled, nothing is ever read.
        let d = desk(false, true, true);
        assert!(super::reads(&d.layout, true).is_empty());
    }

    #[test]
    fn a_panel_of_this_machine_alone_is_read_only_for_a_master() {
        let mut layout = Layout::new(LayoutOptions {
            vcp_control: true,
            ..Default::default()
        });
        add_monitor(&mut layout, &LinuxMonitor::fallback());
        assert!(reads(&layout, false).is_empty());
        assert_eq!(reads(&layout, true).len(), 1);
    }

    #[test]
    fn a_reading_is_learnt_for_the_source_shown_and_for_no_other() {
        let mut d = desk(true, true, true);
        let read = reads(&d.layout, false).remove(0);
        // Read while this machine was shown, but the laptop was chosen since.
        d.layout.set_active_source(&d.dell, Some(d.there.clone()));
        assert!(!learn(&mut d.layout, &[(read.clone(), HDMI)]));
        assert_eq!(d.layout.source(&d.here).unwrap().source.input_source, None);
        d.layout.set_active_source(&d.dell, Some(d.here.clone()));
        assert!(learn(&mut d.layout, &[(read.clone(), DP)]));
        assert_eq!(
            d.layout.source(&d.here).unwrap().source.input_source,
            Some(DP)
        );
        assert!(!learn(&mut d.layout, &[(read, DP)]), "nothing new");
    }

    #[test]
    fn what_a_remote_read_is_adopted_only_while_its_source_is_shown() {
        // Both machines see the Dell attached; this one is shown. What the laptop reads
        // on HDMI-1 is then this machine's input, and must not become the laptop's.
        let mut d = desk(true, true, true);
        d.remotes[0].displays[0].input_source = Some(DP);
        assert!(!adopt_published(&mut d.layout, &d.remotes, |_| false));
        assert_eq!(d.layout.source(&d.there).unwrap().source.input_source, None);

        // The laptop alone has it: its reading is its input.
        let mut d = desk(true, false, true);
        d.layout.resolve_active_sources();
        d.remotes[0].displays[0].input_source = Some(HDMI);
        assert!(adopt_published(&mut d.layout, &d.remotes, |_| false));
        assert_eq!(
            d.layout.source(&d.there).unwrap().source.input_source,
            Some(HDMI)
        );
        let merged = without_inputs(&d.remotes);
        assert_eq!(merged[0].displays[0].input_source, None);
    }

    fn switch_of(monitor: &str, value: u16) -> InputSwitch {
        InputSwitch {
            monitor: monitor.into(),
            source: format!("{LAPTOP}/HDMI-1"),
            value,
            local: Ok(dp1()),
            remote: Some(RemoteAsk {
                machine_id: LAPTOP.into(),
                display: "HDMI-1".into(),
            }),
        }
    }

    fn ask() -> RemoteAsk {
        RemoteAsk {
            machine_id: LAPTOP.into(),
            display: "HDMI-1".into(),
        }
    }

    /// A new attempt at `switch`'s panel, asked of the laptop: its number.
    fn asked(failures: &mut Failures, switch: &InputSwitch) -> u64 {
        let attempt = failures.begin(&switch.monitor);
        assert!(failures.switched(
            switch,
            attempt,
            &Outcome::Ask(ask(), "no answer on DP-1".into())
        ));
        attempt
    }

    /// A new attempt at `switch`'s panel that went `outcome` here.
    fn tried(failures: &mut Failures, switch: &InputSwitch, outcome: Outcome) {
        let attempt = failures.begin(&switch.monitor);
        assert!(failures.switched(switch, attempt, &outcome));
    }

    #[test]
    fn a_failed_macro_is_said_with_its_name_until_one_plays() {
        let mut failures = Failures::default();
        let first = failures.begin("SAM_G80SD");
        let second = failures.begin("SAM_G80SD");
        let failed = Err("Samsung disconnected; try again.".to_string());
        assert!(!failures.played("SAM_G80SD", "laptop/HDMI", "HDMI 1", first, &failed));
        assert!(
            failures.current().is_empty(),
            "an overtaken macro says nothing"
        );
        assert!(failures.played("SAM_G80SD", "laptop/HDMI", "HDMI 1", second, &failed));
        let said = failures.current();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0].r#macro.as_deref(), Some("HDMI 1"));
        assert_eq!(said[0].source, "laptop/HDMI");
        let third = failures.begin("SAM_G80SD");
        assert!(failures.played("SAM_G80SD", "laptop/HDMI", "HDMI 1", third, &Ok(())));
        assert!(failures.current().is_empty());
    }

    #[test]
    fn a_failed_switch_is_kept_until_the_panel_is_switched() {
        let mut failures = Failures::default();
        let switch = switch_of("DEL4065_ABC123", HDMI);
        tried(
            &mut failures,
            &switch,
            Outcome::Failed("DDC/CI: no answer (code -3)".into()),
        );
        let shown = failures.current();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].monitor, "DEL4065_ABC123");
        assert_eq!(shown[0].value, HDMI);
        assert_eq!(shown[0].error, "DDC/CI: no answer (code -3)");
        assert_eq!(shown[0].remote, None);
        // Another panel failing is said beside it, not instead.
        tried(
            &mut failures,
            &switch_of("SAM0F00_XYZ", DP),
            Outcome::Failed("no DDC/CI link".into()),
        );
        assert_eq!(failures.current().len(), 2);

        // The panel switched at the next try: what was said of it goes.
        tried(&mut failures, &switch, Outcome::Written);
        let shown = failures.current();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].monitor, "SAM0F00_XYZ");
        tried(
            &mut failures,
            &switch_of("SAM0F00_XYZ", DP),
            Outcome::AlreadyShown,
        );
        assert!(failures.current().is_empty());
    }

    #[test]
    fn a_panel_that_leaves_the_layout_is_forgotten_and_comes_back_with_nothing_said() {
        let mut failures = Failures::default();
        tried(
            &mut failures,
            &switch_of("DEL4065_ABC123", HDMI),
            Outcome::Failed("no answer".into()),
        );
        let pending = asked(&mut failures, &switch_of("SAM0F00_XYZ", DP));
        // Both panels unplugged.
        failures.retain(|_| false);
        assert!(failures.current().is_empty());
        // Plugged back with the same ids: nothing is said of them, and an answer to
        // what was asked before they left is no news.
        failures.retain(|_| true);
        assert!(failures.current().is_empty());
        assert_eq!(
            failures.answered(LAPTOP, Some(pending), Some("late".into())),
            None
        );
        assert!(failures.current().is_empty());
    }

    #[test]
    fn a_switch_asked_of_a_remote_fails_or_clears_on_its_answer() {
        let mut failures = Failures::default();
        let switch = switch_of("DEL4065_ABC123", HDMI);
        let first = asked(&mut failures, &switch);
        assert!(failures.current().is_empty(), "nothing failed yet");

        // The remote could not either: both reasons are said, and the switch is given
        // back for the caller to give up.
        let given_up = failures.answered(LAPTOP, Some(first), Some("ddcutil: code -3021".into()));
        assert_eq!(given_up.as_ref(), Some(&switch));
        let shown = failures.current();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].error, "no answer on DP-1");
        assert_eq!(shown[0].remote.as_deref(), Some(LAPTOP));
        assert_eq!(
            shown[0].remote_error.as_deref(),
            Some("ddcutil: code -3021")
        );
        // The same answer twice is not news.
        assert_eq!(
            failures.answered(LAPTOP, Some(first), Some("again".into())),
            None
        );

        // Asked again, and this time the remote did it: the failure goes.
        let second = asked(&mut failures, &switch);
        assert_ne!(second, first);
        assert_eq!(failures.answered(LAPTOP, Some(second), None), None);
        assert!(failures.current().is_empty());
    }

    /// Two attempts at the same input out at once: the first one's failure, arriving
    /// first, is not the retry's, and the retry's success is not lost.
    #[test]
    fn a_retry_is_settled_by_its_own_answer_and_not_the_one_before() {
        let mut failures = Failures::default();
        let switch = switch_of("DEL4065_ABC123", HDMI);
        let first = asked(&mut failures, &switch);
        let retry = asked(&mut failures, &switch);
        assert_eq!(
            failures.answered(LAPTOP, Some(first), Some("busy".into())),
            None
        );
        assert!(
            failures.current().is_empty(),
            "the stale failure is not shown"
        );
        assert_eq!(failures.answered(LAPTOP, Some(retry), None), None);
        assert!(failures.current().is_empty());

        let first = asked(&mut failures, &switch);
        let retry = asked(&mut failures, &switch);
        assert_eq!(failures.answered(LAPTOP, Some(retry), None), None);
        assert_eq!(
            failures.answered(LAPTOP, Some(first), Some("busy".into())),
            None
        );
        assert!(failures.current().is_empty());
    }

    /// The retry is accepted, and this machine's DDC/CI has not had its go yet: the
    /// earlier attempt's answer, arriving meanwhile, is not the retry's.
    #[test]
    fn a_retry_accepted_and_not_yet_tried_here_is_not_settled_by_the_answer_before() {
        let mut failures = Failures::default();
        let switch = switch_of("DEL4065_ABC123", HDMI);
        let first = asked(&mut failures, &switch);
        let retry = failures.begin(&switch.monitor);
        assert_eq!(
            failures.answered(LAPTOP, Some(first), Some("busy".into())),
            None,
            "nothing to give up"
        );
        assert!(failures.current().is_empty());
        // Nor does the earlier attempt's own result here, coming late.
        assert!(!failures.switched(&switch, first, &Outcome::Failed("late".into())));
        assert!(failures.current().is_empty());
        // The retry's own result counts.
        assert!(failures.switched(&switch, retry, &Outcome::Failed("no answer".into())));
        assert_eq!(failures.current().len(), 1);
    }

    #[test]
    fn a_new_choice_clears_what_was_said_of_the_panel() {
        let mut failures = Failures::default();
        let switch = switch_of("DEL4065_ABC123", HDMI);
        tried(&mut failures, &switch, Outcome::Failed("no answer".into()));
        // Chosen again: whatever happens next is about this choice.
        failures.begin(&switch.monitor);
        assert!(failures.current().is_empty());
    }

    #[test]
    fn an_answer_from_another_machine_or_without_a_number_is_ignored() {
        let mut failures = Failures::default();
        let request = asked(&mut failures, &switch_of("DEL4065_ABC123", HDMI));
        assert_eq!(
            failures.answered("someone", Some(request), Some("x".into())),
            None
        );
        assert_eq!(failures.answered(LAPTOP, None, Some("x".into())), None);
        assert_eq!(
            failures.answered(LAPTOP, Some(request + 1), Some("x".into())),
            None
        );
        assert!(failures.current().is_empty());
        // The real answer still lands.
        assert!(failures
            .answered(LAPTOP, Some(request), Some("no".into()))
            .is_some());
    }

    #[test]
    fn a_failure_reads_as_the_api_documents_it() {
        let mut failures = Failures::default();
        let switch = switch_of("DEL4065_ABC123", HDMI);
        let request = failures.begin(&switch.monitor);
        failures.switched(&switch, request, &Outcome::Ask(ask(), "here".into()));
        failures.answered(LAPTOP, Some(request), Some("there".into()));
        let json = serde_json::to_value(failures.current()).unwrap();
        assert_eq!(
            json,
            serde_json::json!([{
                "Monitor": "DEL4065_ABC123",
                "Source": format!("{LAPTOP}/HDMI-1"),
                "Value": HDMI,
                "Error": "here",
                "Remote": LAPTOP,
                "RemoteError": "there",
            }])
        );
        tried(&mut failures, &switch, Outcome::Failed("here".into()));
        let json = serde_json::to_value(failures.current()).unwrap();
        assert!(json[0].get("Remote").is_none(), "{json}");
    }

    #[test]
    fn a_panel_that_detaches_learns_no_input_of_another_machine() {
        let publish = |d: &mut Desk, value| {
            for display in d.remotes.iter_mut().flat_map(|r| &mut r.displays) {
                display.input_source = Some(value);
            }
        };
        let mut d = desk(true, true, true);
        d.layout.set_detach_when_hidden(&d.dell, true);
        d.layout.set_active_source(&d.dell, Some(d.there.clone()));
        d.layout.set_source_input(&d.here, Some(0x0f));
        d.layout.set_source_input(&d.there, None);
        let value = |d: &Desk, id: &str| d.layout.source(id).unwrap().source.input_source;

        // Read by the laptop while the panel still showed this machine: known by its
        // value, or not to be told while this machine's is not known.
        publish(&mut d, 0x0f);
        assert!(!adopt_published(&mut d.layout, &d.remotes, |_| false));
        d.layout.set_source_input(&d.here, None);
        assert!(!adopt_published(&mut d.layout, &d.remotes, |_| false));
        d.layout.set_source_input(&d.here, Some(0x0f));
        // The panel is moving: whose input it is, nobody knows.
        publish(&mut d, 0x11);
        assert!(!adopt_published(&mut d.layout, &d.remotes, |_| true));
        assert_eq!(value(&d, &d.there), None);
        assert!(adopt_published(&mut d.layout, &d.remotes, |_| false));
        // Once known it stays, whatever is read next.
        for stale in [0x0f, 0x12] {
            publish(&mut d, stale);
            assert!(!adopt_published(&mut d.layout, &d.remotes, |_| false));
            assert_eq!(value(&d, &d.there), Some(0x11));
        }
        // Unless it was wrong: the input of this machine, learnt before.
        d.layout.set_source_input(&d.there, Some(0x0f));
        publish(&mut d, 0x12);
        assert!(adopt_published(&mut d.layout, &d.remotes, |_| false));
        assert_eq!(value(&d, &d.there), Some(0x12));

        // Without the option, a new reading is taken as before.
        d.layout.set_detach_when_hidden(&d.dell, false);
        publish(&mut d, 0x0f);
        assert!(adopt_published(&mut d.layout, &d.remotes, |_| false));
        assert_eq!(value(&d, &d.there), Some(0x0f));
    }
}
