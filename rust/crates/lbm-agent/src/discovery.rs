//! Where the displays come from, as C#'s layout factories found them: `lbm-display`'s
//! Linux backends (KScreen, xrandr, sysfs — `LinuxLayoutFactory`), or the Win32 device
//! tree (`WindowsLayoutBuilder`).

use std::io;

use lbm_display::linux::{backend_signature, Backend, Report};
use lbm_layout::linux::LinuxMonitor;
use lbm_layout::model::Layout;

/// [`Discovery::signature`] when no backend answers: no output's connector name.
pub const UNANSWERED: &str = lbm_display::linux::UNANSWERED_OUTPUTS;

/// How long a command waits for a fresh report of the outputs it acts on.
pub const COMMAND_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);

/// A read of the outputs as they are now, run off the event loop
/// ([`Discovery::fresh_probe`]).
pub type FreshProbe = Box<dyn FnOnce() -> Option<Report> + Send>;

/// A read of the outputs' positions under KScreen, as they are now
/// ([`Discovery::kscreen_reader`]).
pub type KScreenReader = Box<dyn Fn() -> Option<Vec<LinuxMonitor>> + Send>;

/// One read of this machine's displays: the Linux report, or on Windows the device tree
/// and its signature, read together. What a layout is made of, and kept with it: its
/// signature and what is published to a master come from the same read, never a second
/// one that could see a dock changed meanwhile (#849 review).
#[derive(Clone, Debug, Default)]
pub struct Reading {
    pub report: Report,
    #[cfg(windows)]
    pub tree: Option<lbm_display::windows::tree::DisplayTree>,
    #[cfg(windows)]
    pub signature: String,
    /// The desktop's displays the layout made of this read has no screen for
    /// (`lbm_display::windows::Discovered::missing`). None on Linux, where the layout
    /// is made of the report itself, with nothing to check it against.
    pub missing: Vec<String>,
}

impl From<Report> for Reading {
    fn from(report: Report) -> Self {
        Reading {
            report,
            ..Default::default()
        }
    }
}

/// How the agent finds the displays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Discovery {
    /// Nothing answers: one fallback output (C#'s factory does the same). What the tests
    /// use, on every platform.
    Fallback,
    /// Outputs described rather than detected, mapped as the Linux backends' are: a
    /// test's machine, when one fallback output without an EDID cannot say what is
    /// being tested (a panel two machines share is known by its EDID).
    Given(&'static [LinuxMonitor]),
    /// The Linux backend given, always the same one.
    Linux(Backend),
    /// The Linux backend that answers at each read (`lbm_display::linux::report_now`),
    /// as the window reads them: this machine's, outside tests.
    LinuxNow,
    /// The Win32 device tree (the process is per-monitor DPI aware: see `main`).
    #[cfg(windows)]
    Windows,
}

impl Discovery {
    /// This machine's: the Win32 tree on Windows, the first Linux backend that answers
    /// at each read elsewhere ([`Discovery::LinuxNow`]).
    pub fn detect() -> Self {
        #[cfg(windows)]
        return Discovery::Windows;
        #[cfg(not(windows))]
        Discovery::LinuxNow
    }

    /// The Linux backend to act through (the outputs' actions): the one given, or the
    /// one that answered last. `None` for described or fallback outputs — every test's —
    /// which have no compositor to move.
    pub fn backend(&self) -> Option<Backend> {
        self.report().0
    }

    /// The backend that answered last, with its report, at once: what a layout is made
    /// of ([`Self::populate_merged`]) and what the settle loop samples. Never waits for
    /// the tools (`lbm_display::linux::report_now`): what acts on the outputs asks for a
    /// fresh one instead ([`Self::fresh_probe`]).
    pub fn report(&self) -> Report {
        match self {
            Discovery::Linux(backend) => (Some(*backend), self.reported()),
            Discovery::LinuxNow => lbm_display::linux::report_now(),
            _ => (None, self.reported()),
        }
    }

    /// Whether the displays were read once: the Linux reader starts with no report
    /// until its first probe ends — not the same as a probe that found no backend.
    pub fn has_read(&self) -> bool {
        match self {
            Discovery::LinuxNow => lbm_display::linux::report_numbered().0 > 0,
            _ => true,
        }
    }

    /// Has the displays read from now on, where a read gives the last report there is
    /// ([`Self::report`]): what [`Self::has_probed`] tells the end of.
    pub fn start_probe(&self) -> u64 {
        match self {
            Discovery::LinuxNow => lbm_display::linux::start_probe(),
            _ => 0,
        }
    }

    /// Whether the read numbered `probe` ([`Self::start_probe`]), or a later one, is over.
    pub fn has_probed(&self, probe: u64) -> bool {
        match self {
            Discovery::LinuxNow => lbm_display::linux::last_probe() >= probe,
            _ => true,
        }
    }

    /// One read of the displays ([`Reading`]): the last Linux report, or the Windows
    /// device tree now.
    pub fn read(&self) -> Reading {
        match self {
            #[cfg(windows)]
            // The tree and its signature from one read (#849 review: a second
            // enumeration could see a dock changed meanwhile).
            Discovery::Windows => {
                let read = lbm_display::windows::discover_with_signature();
                Reading {
                    report: (None, None),
                    signature: read.signature,
                    tree: read
                        .tree
                        .map_err(|error| eprintln!("[lbm-agent] display discovery failed: {error}"))
                        .ok(),
                    missing: read.missing,
                }
            }
            _ => self.report().into(),
        }
    }

    /// How to read the outputs as they are now, off the event loop: what a command that
    /// acts on them checks its targets against, and the gaps their positions, rather than
    /// the last report there is, which may be out of date (#849 review: Apply authorized
    /// from a report of an output gone since; the gap journal deleted, or restored over
    /// the user's move, from one). The probe gives `None` when the tools did not answer
    /// in time. `None` for described or fallback outputs, read at once anyway.
    pub fn fresh_probe(&self) -> Option<FreshProbe> {
        match *self {
            Discovery::LinuxNow => Some(Box::new(|| {
                lbm_display::linux::report_fresh(COMMAND_BUDGET)
            })),
            Discovery::Linux(backend) => Some(Box::new(move || {
                backend
                    .query()
                    .ok()
                    .map(|outputs| (Some(backend), Some(outputs)))
            })),
            _ => None,
        }
    }

    /// A cheap fingerprint of the display configuration (C# `DisplaySignature`). A
    /// backend that does not answer is [`UNANSWERED`], not the signature of no output:
    /// the layout it gives (the fallback output) is another than a report of none
    /// gives, and the change between the two has to be one the settle loop rebuilds on.
    pub fn signature(&self) -> String {
        self.signature_and_panels(None).0
    }

    /// How to read the outputs' positions under KScreen as they are now, off the event
    /// loop, as often as needed: what the gaps are opened and closed from. `None` from
    /// the reader when the report that came is not KScreen's, or none came in time —
    /// the positions are unknown then, never taken from a report that may be out of
    /// date (#849 review: the journal deleted on a read that gave none, an output put
    /// back over the user's move from one). `None` without a KScreen to read.
    pub fn kscreen_reader(&self) -> Option<KScreenReader> {
        match *self {
            Discovery::LinuxNow => Some(Box::new(|| {
                kscreen_positions(lbm_display::linux::report_fresh(COMMAND_BUDGET))
            })),
            Discovery::Linux(Backend::KScreen) => Some(Box::new(|| {
                kscreen_positions(Some((
                    Some(Backend::KScreen),
                    Backend::KScreen.query().ok(),
                )))
            })),
            Discovery::Given(outputs) => Some(Box::new(move || Some(outputs.to_vec()))),
            _ => None,
        }
    }

    /// [`Self::signature`] of `report` — the last one there is when `None` — with the
    /// panel each of this machine's outputs shows: `output=panel` lines, in output
    /// order ([`panel_line`]).
    ///
    /// The signature says where the outputs are, not which panel each is: a panel
    /// replaced by another on the same output at the same geometry leaves it as it
    /// was, and so do two panels swapped between two outputs; the layout made of them
    /// is another, and so is what this machine publishes to a master (#849 review). On
    /// Windows a walk of the device tree, `report` unused.
    pub fn signature_and_panels(&self, reading: Option<&Reading>) -> (String, Vec<String>) {
        let latest;
        let reading = match reading {
            Some(reading) => reading,
            None => {
                latest = self.read();
                &latest
            }
        };
        match self {
            // The identity each monitor's profile is kept under (`source_id`, which a
            // serial-less EDID's week and checksum make), with its panel (#849 review).
            #[cfg(windows)]
            Discovery::Windows => (
                reading.signature.clone(),
                match &reading.tree {
                    Some(tree) => panels_by_output(tree.layout_input().iter().map(|m| {
                        let panel = m.edid.as_ref().and_then(|e| {
                            panel_line(
                                e.panel_key(),
                                e.manufacturer_code.as_deref(),
                                e.product_code.as_deref(),
                                None,
                            )
                        });
                        // With its rotation and refresh rate: both change the layout or
                        // what a master is told, and neither is in the C# signature.
                        let mode = m
                            .active_connection
                            .as_ref()
                            .and_then(|c| c.adapter.current_mode.as_ref())
                            .map(|mode| {
                                format!("r{}f{}", mode.display_orientation, mode.display_frequency)
                            })
                            .unwrap_or_default();
                        (
                            m.id.clone(),
                            Some(format!(
                                "{}~{}~{mode}",
                                m.source_id,
                                panel.unwrap_or_default()
                            )),
                        )
                    })),
                    // Unknown, as the signature of a backend that does not answer.
                    None => vec![UNANSWERED.to_owned()],
                },
            ),
            _ => match &reading.report {
                (backend, Some(outputs)) => {
                    let edids = self.edids();
                    let panels = panels_by_output(outputs.iter().map(|o| {
                        let raw = edids.get(&o.connector_name).map(|e| e.raw.as_slice());
                        (
                            o.connector_name.clone(),
                            panel_line(
                                o.edid.as_ref().and_then(|e| e.panel_key()),
                                o.edid.as_ref().and_then(|e| e.manufacturer_code.as_deref()),
                                o.edid.as_ref().and_then(|e| e.product_code.as_deref()),
                                raw,
                            ),
                        )
                    }));
                    (backend_signature(*backend, outputs), panels)
                }
                (_, None) => (UNANSWERED.to_owned(), Vec::new()),
            },
        }
    }

    /// The raw EDIDs of this machine's outputs, by connector: what it publishes to a
    /// master ([`Self::peer_displays`]). None for outputs given by hand, whose
    /// connectors are not the machine's.
    fn edids(&self) -> lbm_display::linux::drm::EdidMap {
        match self {
            Discovery::Linux(_) | Discovery::LinuxNow => lbm_display::linux::drm::read_all(),
            _ => lbm_display::linux::drm::EdidMap::default(),
        }
    }

    /// The layout of the displays now, its profile loaded by `load` (C#: the factory's
    /// `Create`: mapped, id computed, loaded, placed, anchored).
    pub fn populate(
        &self,
        layout: &mut Layout,
        load: impl FnOnce(&mut Layout) -> io::Result<()>,
    ) -> io::Result<()> {
        self.populate_merged(&self.read(), layout, |_| {}, load)
    }

    /// [`Self::populate`] with the remotes merged by `merge` once this machine's
    /// displays are mapped, before the id and the load. On Linux before the fallback
    /// output too, which a panel only a remote shows now makes needless when the
    /// backend says there is no output (`lbm_layout::linux::populate_merged`); without
    /// a backend, or with one that stopped answering, the fallback output is this
    /// machine's screen, as without remotes (`linux::reported_or_fallback`, which the
    /// window uses too).
    ///
    /// Made of `report` ([`Self::report`]) on Linux, read once by the caller, which keeps
    /// it as the report the layout adopted: what a later report is compared with, and
    /// what is published to a master — never a second read, which could see another
    /// (#849 review: the layout stayed the fallback while the peers got the real output).
    pub fn populate_merged(
        &self,
        reading: &Reading,
        layout: &mut Layout,
        merge: impl FnOnce(&mut Layout),
        load: impl FnOnce(&mut Layout) -> io::Result<()>,
    ) -> io::Result<()> {
        match self {
            #[cfg(windows)]
            Discovery::Windows => {
                let tree = reading
                    .tree
                    .as_ref()
                    .ok_or_else(|| io::Error::other("display discovery failed"))?;
                lbm_layout::windows::populate_merged(
                    layout,
                    lbm_display::windows::thread_dpi_awareness(),
                    &tree.layout_input(),
                    merge,
                    load,
                )
            }
            _ => lbm_layout::linux::populate_merged(
                layout,
                &lbm_layout::linux::reported_or_fallback(reading.report.1.clone()),
                merge,
                load,
            ),
        }
    }

    /// This machine's screens as a remote reports them to its master (multi-PC), with
    /// their raw EDIDs: the outputs of `adopted`, the report the layout was made of —
    /// what the detection read, not what this layout made of it, and the same read.
    pub fn peer_displays(&self, adopted: &Reading) -> Vec<lbm_ipc::peer::PeerDisplay> {
        match self {
            #[cfg(windows)]
            Discovery::Windows => match &adopted.tree {
                Some(tree) => crate::peers::local::windows_displays(tree),
                None => Vec::new(),
            },
            Discovery::Linux(_) | Discovery::LinuxNow => crate::peers::local::linux_displays(
                adopted.report.1.as_deref().unwrap_or_default(),
                &lbm_display::linux::drm::read_all(),
            ),
            // Outputs given by hand have no EDID in sysfs: whatever is there belongs to
            // the machine's real outputs, not to these.
            Discovery::Given(outputs) => crate::peers::local::linux_displays(
                outputs,
                &lbm_display::linux::drm::EdidMap::default(),
            ),
            _ => Vec::new(),
        }
    }

    /// What a backend reported: the Linux outputs, or the given ones; `None` when
    /// nothing answers ([`Discovery::Fallback`]) or the backend failed, when this
    /// machine's screens are not known rather than absent.
    fn reported(&self) -> Option<Vec<LinuxMonitor>> {
        match self {
            Discovery::Given(outputs) => Some(outputs.to_vec()),
            Discovery::Linux(backend) => backend
                .query()
                .map_err(|error| eprintln!("[lbm-agent] display discovery failed: {error}"))
                .ok(),
            Discovery::LinuxNow => lbm_display::linux::report_now().1,
            _ => None,
        }
    }
}

/// The outputs' positions a KScreen reader gives from `report`: `None` unless KScreen
/// answered with at least one output. A document with no output at all is no read: no
/// live Plasma session has none, and the gaps' journal must not be judged on it — nor
/// the epilogue stop retrying, as it does on `None` (#867 review).
fn kscreen_positions(report: Option<lbm_display::linux::Report>) -> Option<Vec<LinuxMonitor>> {
    match report {
        Some((Some(Backend::KScreen), Some(outputs))) if !outputs.is_empty() => Some(outputs),
        _ => None,
    }
}

/// What says which panel an output shows: its key, or, for a panel whose EDID has no
/// serial, its manufacturer and product code (`~` marks it) — two serial-less models
/// have no key, and one replaced by the other on an output is a change of the displays
/// all the same (#849 review) — followed by a fingerprint of the raw EDID when there is
/// one (`#…`): two units of one model without a serial say the same of themselves, and
/// differ by their manufacture week and checksum, which a master on Windows tells apart
/// by (#849 review). `None` for a panel that says nothing.
fn panel_line(
    key: Option<String>,
    manufacturer: Option<&str>,
    product: Option<&str>,
    raw: Option<&[u8]>,
) -> Option<String> {
    let said = key.or_else(|| {
        let manufacturer = manufacturer.filter(|m| !m.is_empty())?;
        Some(format!("{manufacturer}{}~", product.unwrap_or("")))
    });
    let fingerprint = raw
        .filter(|raw| !raw.is_empty())
        .map(lbm_display::linux::drm::edid_fingerprint);
    match (said, fingerprint) {
        (None, None) => None,
        (said, fingerprint) => Some(format!(
            "{}{}",
            said.unwrap_or_default(),
            fingerprint.map(|f| format!("#{f}")).unwrap_or_default()
        )),
    }
}

/// `output=panel` for each output whose panel says what it is ([`panel_line`]), in
/// output order ([`Discovery::signature_and_panels`]).
fn panels_by_output(outputs: impl Iterator<Item = (String, Option<String>)>) -> Vec<String> {
    let mut lines: Vec<String> = outputs
        .filter_map(|(output, key)| Some(format!("{output}={}", key?)))
        .collect();
    lines.sort();
    lines
}

#[cfg(test)]
mod tests {
    use lbm_layout::model::LayoutOptions;

    use super::*;

    /// The production reader's choice (`LinuxNow` and `Linux(KScreen)` alike): an empty
    /// KScreen report is no read, so the gaps' epilogue retries until a real one comes.
    #[test]
    fn a_kscreen_reader_gives_no_read_for_an_empty_report() {
        let one = LinuxMonitor {
            connector_name: "DP-1".into(),
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 1920.0,
            logical_height: 1080.0,
            pixel_width: 1920,
            pixel_height: 1080,
            scale: 1.0,
            width_mm: 0.0,
            height_mm: 0.0,
            primary: false,
            enabled: true,
            orientation: 0,
            frequency: 0,
            edid: None,
        };
        assert_eq!(
            kscreen_positions(Some((Some(Backend::KScreen), Some(Vec::new())))),
            None
        );
        assert_eq!(
            kscreen_positions(Some((Some(Backend::KScreen), Some(vec![one.clone()])))),
            Some(vec![one.clone()])
        );
        assert_eq!(
            kscreen_positions(Some((Some(Backend::XRandR), Some(vec![one])))),
            None,
            "not KScreen's positions"
        );
        assert_eq!(
            kscreen_positions(Some((Some(Backend::KScreen), None))),
            None
        );
        assert_eq!(kscreen_positions(None), None);
    }

    /// This machine's displays are read through the backend that answers at each read,
    /// never one chosen once at start, which a resident agent would keep after it stopped
    /// answering while a window opened later chose another (#849 review). Constructed
    /// only: reading would ask the machine the test runs on.
    #[cfg(not(windows))]
    #[test]
    fn this_machines_backend_is_the_one_that_answers_at_each_read() {
        assert_eq!(Discovery::detect(), Discovery::LinuxNow);
    }

    /// Two panels swapped between two outputs keep the keys, not which output shows
    /// which (#849 review).
    #[test]
    fn panels_swapped_between_outputs_are_other_panels_by_output() {
        let before = panels_by_output(
            [("DP-1", Some("A")), ("HDMI-1", Some("B")), ("DP-2", None)]
                .into_iter()
                .map(|(o, k)| (o.to_owned(), k.map(str::to_owned))),
        );
        let after = panels_by_output(
            [("DP-1", Some("B")), ("HDMI-1", Some("A"))]
                .into_iter()
                .map(|(o, k)| (o.to_owned(), k.map(str::to_owned))),
        );
        assert_eq!(before, ["DP-1=A", "HDMI-1=B"]);
        assert_ne!(before, after);

        // Two models with no serial have no key: each is known by its model, and one
        // replaced by the other is a change (#849 review).
        let line = |product| panel_line(None, Some("DEL"), Some(product), None);
        assert_eq!(line("4099").as_deref(), Some("DEL4099~"));
        assert_ne!(line("4099"), line("40A0"));
        assert_eq!(
            panel_line(Some("DEL4099_X".into()), Some("DEL"), Some("4099"), None).as_deref(),
            Some("DEL4099_X")
        );
        assert_eq!(panel_line(None, None, Some("4099"), None), None);
        assert_eq!(
            panel_line(None, None, None, Some(&[])),
            None,
            "an empty EDID says nothing"
        );
    }

    /// Two units of one model without a serial say the same of themselves; their raw
    /// EDIDs differ (manufacture week, checksum), which a master on Windows tells apart:
    /// one replaced by the other is a change of what this machine publishes (#849
    /// review).
    #[test]
    fn two_units_of_one_serial_less_model_are_told_apart_by_their_edid() {
        let unit = |week: u8| {
            let mut raw = vec![0u8; 128];
            raw[16] = week;
            panel_line(None, Some("DEL"), Some("4099"), Some(&raw))
        };
        assert_ne!(unit(10), unit(11));
        assert_eq!(unit(10), unit(10));
        assert!(unit(10).unwrap().starts_with("DEL4099~#"));
        // An EDID that names nothing is still told by its bytes.
        assert!(panel_line(None, None, None, Some(&[1, 2]))
            .unwrap()
            .starts_with('#'));
    }

    /// The same connectors at the same geometry, through another backend: another
    /// signature (#849 review).
    #[test]
    fn the_backend_reporting_the_outputs_is_part_of_the_signature() {
        let outputs = [LinuxMonitor::fallback()];
        assert_ne!(
            backend_signature(Some(Backend::KScreen), &outputs),
            backend_signature(Some(Backend::XRandR), &outputs)
        );
        assert_eq!(
            backend_signature(Some(Backend::KScreen), &outputs),
            backend_signature(Some(Backend::KScreen), &outputs)
        );
    }

    #[test]
    fn with_nothing_to_ask_the_layout_has_one_fallback_output() {
        let mut layout = Layout::new(LayoutOptions::default());
        let mut loaded = None;
        Discovery::Fallback
            .populate(&mut layout, |l| {
                loaded = Some(l.id.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(layout.monitors().len(), 1);
        assert_eq!(
            loaded.as_deref(),
            Some(layout.id.as_str()),
            "loaded by its id"
        );
        assert_eq!(
            Discovery::Fallback.signature(),
            Discovery::Fallback.signature()
        );
        assert_eq!(Discovery::Fallback.report(), (None, None));
        assert!(
            Discovery::Fallback.fresh_probe().is_none(),
            "nothing to wait for"
        );
    }

    /// No backend answering and a backend reporting no output build other layouts (the
    /// fallback output, or none): their signatures differ, or the settle loop would see
    /// nothing to rebuild between them (#849 review).
    #[test]
    fn an_unanswered_backend_is_told_from_a_report_of_no_output() {
        assert_eq!(Discovery::Fallback.signature(), UNANSWERED);
        assert_ne!(Discovery::Given(&[]).signature(), UNANSWERED);
    }
}
