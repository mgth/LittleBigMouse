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
    /// The Linux backend that answered at start.
    Linux(Backend),
    /// The Win32 device tree (the process is per-monitor DPI aware: see `main`).
    #[cfg(windows)]
    Windows,
}

impl Discovery {
    /// This machine's: the Win32 tree on Windows, the first Linux backend that answers
    /// elsewhere.
    pub fn detect() -> Self {
        #[cfg(windows)]
        return Discovery::Windows;
        #[cfg(not(windows))]
        Backend::detect().map_or(Discovery::Fallback, Discovery::Linux)
    }

    /// A cheap fingerprint of the display configuration (C# `DisplaySignature`). A
    /// backend that does not answer is [`UNANSWERED`], not the signature of no output:
    /// the layout it gives (the fallback output) is another than a report of none
    /// gives, and the change between the two has to be one the settle loop rebuilds on.
    pub fn signature(&self) -> String {
        match self {
            #[cfg(windows)]
            Discovery::Windows => lbm_display::windows::current_display_signature(),
            _ => self
                .reported()
                .map_or_else(|| UNANSWERED.to_owned(), |o| display_signature(&o)),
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
                lbm_layout::windows::populate(
                    layout,
                    lbm_display::windows::thread_dpi_awareness(),
                    &tree.layout_input(),
                    |layout| {
                        merge(layout);
                        load(layout)
                    },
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
            Discovery::Linux(_) => crate::peers::local::linux_displays(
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
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use lbm_layout::model::LayoutOptions;

    use super::*;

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
