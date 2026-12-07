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
        match self {
            Discovery::Linux(backend) => Some(*backend),
            Discovery::LinuxNow => Backend::detect(),
            _ => None,
        }
    }

    /// A cheap fingerprint of the display configuration (C# `DisplaySignature`). A
    /// backend that does not answer is [`UNANSWERED`], not the signature of no output:
    /// the layout it gives (the fallback output) is another than a report of none
    /// gives, and the change between the two has to be one the settle loop rebuilds on.
    pub fn signature(&self) -> String {
        self.signature_and_panels().0
    }

    /// [`Self::signature`], with the panel keys of this machine's outputs, from one
    /// query of the system. The signature says where the outputs are, not which panel
    /// each is: a panel replaced by another on the same connector at the same geometry
    /// leaves it as it was, though which panels are kept apart may make another layout
    /// of it (#849 review). The keys are those of the outputs that have one; none on
    /// Windows, whose signature is not a query of the EDIDs (a panel replaced there
    /// comes with a device arrival, which the topology reports).
    pub fn signature_and_panels(&self) -> (String, Vec<String>) {
        match self {
            #[cfg(windows)]
            Discovery::Windows => (
                lbm_display::windows::current_display_signature(),
                Vec::new(),
            ),
            _ => match self.reported() {
                Some(outputs) => {
                    let mut keys: Vec<String> = outputs
                        .iter()
                        .filter_map(|o| o.edid.as_ref().and_then(|e| e.panel_key()))
                        .collect();
                    keys.sort();
                    (display_signature(&outputs), keys)
                }
                None => (UNANSWERED.to_owned(), Vec::new()),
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
        self.populate_merged(layout, |_| {}, load)
    }

    /// [`Self::populate`] with the remotes merged by `merge` once this machine's
    /// displays are mapped, before the id and the load. On Linux before the fallback
    /// output too, which a panel only a remote shows now makes needless when the
    /// backend says there is no output (`lbm_layout::linux::populate_merged`); without
    /// a backend, or with one that stopped answering, the fallback output is this
    /// machine's screen, as without remotes (`linux::reported_or_fallback`, which the
    /// window uses too).
    pub fn populate_merged(
        &self,
        layout: &mut Layout,
        merge: impl FnOnce(&mut Layout),
        load: impl FnOnce(&mut Layout) -> io::Result<()>,
    ) -> io::Result<()> {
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
            }
            _ => lbm_layout::linux::populate_merged(
                layout,
                &lbm_layout::linux::reported_or_fallback(self.reported()),
                merge,
                load,
            ),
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
