//! Where the displays come from, as C#'s layout factories found them: `lbm-display`'s
//! Linux backends (KScreen, xrandr, sysfs — `LinuxLayoutFactory`), or the Win32 device
//! tree (`WindowsLayoutBuilder`).

use std::io;

use lbm_display::linux::{display_signature, Backend};
use lbm_layout::linux::LinuxMonitor;
use lbm_layout::model::Layout;

/// [`Discovery::signature`] when no backend answers: no output's connector name.
pub const UNANSWERED: &str = "?unanswered";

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

    /// The Linux backend to act through (a topology change, the outputs' actions): the
    /// one given, or the one that answers now. `None` for described or fallback outputs
    /// — every test's — which have no compositor to move.
    pub fn backend(&self) -> Option<Backend> {
        self.report().0
    }

    /// The backend that answers now, with its report: the same read as the layout's
    /// ([`Self::populate_merged`]). What a topology change checks its targets against,
    /// since the outputs it names come from the layout, made through the backend that
    /// answered then (#849 review).
    pub fn report(&self) -> (Option<Backend>, Option<Vec<LinuxMonitor>>) {
        match self {
            Discovery::Linux(backend) => (Some(*backend), self.reported()),
            Discovery::LinuxNow => lbm_display::linux::report_now(),
            _ => (None, self.reported()),
        }
    }

    /// A cheap fingerprint of the display configuration (C# `DisplaySignature`). A
    /// backend that does not answer is [`UNANSWERED`], not the signature of no output:
    /// the layout it gives (the fallback output) is another than a report of none
    /// gives, and the change between the two has to be one the settle loop rebuilds on.
    pub fn signature(&self) -> String {
        self.signature_and_panels(false).0
    }

    /// [`Self::signature`], with the panel each of this machine's outputs shows when
    /// `with_panels` asks for them, from one query of the system: `output=key` lines,
    /// in output order, for the outputs whose panel has a key.
    ///
    /// The signature says where the outputs are, not which panel each is: a panel
    /// replaced by another on the same output at the same geometry leaves it as it
    /// was, and so do two panels swapped between two outputs; with a remote or a panel
    /// kept apart, the layout made of them is another (#849 review). Asked for then
    /// only: on Windows it is a walk of the device tree, which the signature, read at
    /// every settle sample, otherwise spares.
    pub fn signature_and_panels(&self, with_panels: bool) -> (String, Vec<String>) {
        match self {
            #[cfg(windows)]
            Discovery::Windows => {
                (
                    lbm_display::windows::current_display_signature(),
                    match with_panels {
                        false => Vec::new(),
                        true => match lbm_display::windows::discover() {
                            Ok(tree) => panels_by_output(tree.layout_input().iter().map(|m| {
                                (
                                    m.id.clone(),
                                    m.edid.as_ref().and_then(|e| {
                                        panel_line(
                                            e.panel_key(),
                                            e.manufacturer_code.as_deref(),
                                            e.product_code.as_deref(),
                                        )
                                    }),
                                )
                            })),
                            // Unknown, as the signature of a backend that does not answer.
                            Err(_) => vec![UNANSWERED.to_owned()],
                        },
                    },
                )
            }
            _ => match self.report() {
                (backend, Some(outputs)) => {
                    let panels = match with_panels {
                        false => Vec::new(),
                        true => panels_by_output(outputs.iter().map(|o| {
                            (
                                o.connector_name.clone(),
                                o.edid.as_ref().and_then(|e| {
                                    panel_line(
                                        e.panel_key(),
                                        e.manufacturer_code.as_deref(),
                                        e.product_code.as_deref(),
                                    )
                                }),
                            )
                        })),
                    };
                    (signature_through(backend, &outputs), panels)
                }
                (_, None) => (UNANSWERED.to_owned(), Vec::new()),
            },
        }
    }

    /// The layout of the displays now, its profile loaded by `load` (C#: the factory's
    /// `Create`: mapped, id computed, loaded, placed, anchored).
    pub fn populate(
        &self,
        layout: &mut Layout,
        load: impl FnOnce(&mut Layout) -> io::Result<()>,
    ) -> io::Result<()> {
        self.populate_merged(layout, |_| {}, load).map(|_| ())
    }

    /// [`Self::populate`] with the remotes merged by `merge` once this machine's
    /// displays are mapped, before the id and the load. On Linux before the fallback
    /// output too, which a panel only a remote shows now makes needless when the
    /// backend says there is no output (`lbm_layout::linux::populate_merged`); without
    /// a backend, or with one that stopped answering, the fallback output is this
    /// machine's screen, as without remotes (`linux::reported_or_fallback`, which the
    /// window uses too).
    ///
    /// Gives back the Linux backend the outputs came from, `None` without one: the one
    /// whose names the layout's connectors are.
    pub fn populate_merged(
        &self,
        layout: &mut Layout,
        merge: impl FnOnce(&mut Layout),
        load: impl FnOnce(&mut Layout) -> io::Result<()>,
    ) -> io::Result<Option<Backend>> {
        match self {
            #[cfg(windows)]
            Discovery::Windows => {
                let tree = lbm_display::windows::discover().map_err(io::Error::other)?;
                lbm_layout::windows::populate_merged(
                    layout,
                    lbm_display::windows::thread_dpi_awareness(),
                    &tree.layout_input(),
                    merge,
                    load,
                )
                .map(|()| None)
            }
            _ => {
                let (backend, report) = self.report();
                lbm_layout::linux::populate_merged(
                    layout,
                    &lbm_layout::linux::reported_or_fallback(report),
                    merge,
                    load,
                )
                .map(|()| backend)
            }
        }
    }

    /// This machine's screens as a remote reports them to its master (multi-PC), with
    /// their raw EDIDs. Asked of the system again rather than taken from the layout:
    /// the master maps what the detection read, not what this layout made of it.
    pub fn peer_displays(&self) -> Vec<lbm_ipc::peer::PeerDisplay> {
        match self {
            #[cfg(windows)]
            Discovery::Windows => match lbm_display::windows::discover() {
                Ok(tree) => crate::peers::local::windows_displays(&tree),
                Err(error) => {
                    eprintln!("[lbm-agent] display discovery failed: {error}");
                    Vec::new()
                }
            },
            Discovery::Linux(_) | Discovery::LinuxNow => crate::peers::local::linux_displays(
                &self.outputs(),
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

    /// The Linux outputs (the KWin gaps move them), or the given ones; none elsewhere.
    pub fn outputs(&self) -> Vec<LinuxMonitor> {
        match self {
            Discovery::Given(outputs) => outputs.to_vec(),
            Discovery::Linux(backend) => backend.query().unwrap_or_else(|error| {
                eprintln!("[lbm-agent] display discovery failed: {error}");
                Vec::new()
            }),
            Discovery::LinuxNow => lbm_display::linux::report_now().1.unwrap_or_default(),
            _ => Vec::new(),
        }
    }
}

/// The signature of `outputs` reported through `backend`: the backend whose names the
/// outputs are says itself. Another answering is a change of the displays, though it
/// reports the same connectors at the same geometry — the layout is the one's that
/// answered when it was made, and a topology change refuses until it is made again
/// (#849 review: the same signature skipped that rebuild).
fn signature_through(backend: Option<Backend>, outputs: &[LinuxMonitor]) -> String {
    let signature = display_signature(outputs);
    match backend {
        Some(backend) => format!("{}:{signature}", backend.name()),
        None => signature,
    }
}

/// What says which panel an output shows: its key, or, for a panel whose EDID has no
/// serial, its manufacturer and product code (`~` marks it) — two serial-less models
/// have no key, and one replaced by the other on an output is a change of the displays
/// all the same (#849 review). `None` for a panel that says neither.
fn panel_line(
    key: Option<String>,
    manufacturer: Option<&str>,
    product: Option<&str>,
) -> Option<String> {
    key.or_else(|| {
        let manufacturer = manufacturer.filter(|m| !m.is_empty())?;
        Some(format!("{manufacturer}{}~", product.unwrap_or("")))
    })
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
        let line = |product| panel_line(None, Some("DEL"), Some(product));
        assert_eq!(line("4099").as_deref(), Some("DEL4099~"));
        assert_ne!(line("4099"), line("40A0"));
        assert_eq!(
            panel_line(Some("DEL4099_X".into()), Some("DEL"), Some("4099")).as_deref(),
            Some("DEL4099_X")
        );
        assert_eq!(panel_line(None, None, Some("4099")), None);
    }

    /// The same connectors at the same geometry, through another backend: another
    /// signature (#849 review).
    #[test]
    fn the_backend_reporting_the_outputs_is_part_of_the_signature() {
        let outputs = [LinuxMonitor::fallback()];
        assert_ne!(
            signature_through(Some(Backend::KScreen), &outputs),
            signature_through(Some(Backend::XRandR), &outputs)
        );
        assert_eq!(
            signature_through(Some(Backend::KScreen), &outputs),
            signature_through(Some(Backend::KScreen), &outputs)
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
        assert!(Discovery::Fallback.outputs().is_empty());
    }

    /// No backend answering and a backend reporting no output build other layouts (the
    /// fallback output, or none): their signatures differ, or the settle loop would see
    /// nothing to rebuild between them (#849 review).
    #[test]
    fn an_unanswered_backend_is_told_from_a_report_of_no_output() {
        assert_eq!(Discovery::Fallback.signature(), UNANSWERED);
        assert_eq!(Discovery::Given(&[]).signature(), "");
    }
}
