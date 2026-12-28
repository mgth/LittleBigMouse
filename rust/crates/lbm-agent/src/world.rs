//! What the agent acts on: the displays, the stored profiles and the current layout.
//!
//! [`AgentWorld`] is the [`World`] the reconciler reads, plus what the runtime needs to
//! carry out its effects: the zones to hand the hook, and the two kinds of save.
//! [`SystemWorld`] is the real one — the displays found by `lbm-display` ([`Discovery`]),
//! the layout built from them with the profile the persistence engine loads (C#:
//! `LinuxLayoutFactory.Create`, `WindowsLayoutBuilder`).

use std::io;

use lbm_layout::model::{Layout, LayoutOptions, PanelMemory};
use lbm_layout::zoning::compute_zones;
use lbm_store::layout_dto_mapper::apply_global_options;
use lbm_store::wallpaper_settings::{self, LayoutWallpaperSettings};
use lbm_store::{
    GlobalOptionsDto, LayoutDocument, LayoutPersistence, LayoutStore, PersistencePlatform,
};

use crate::autostart::XdgAutostart;
use crate::discovery::Discovery;
use crate::gap_guard::{run_kscreen_doctor, GapGuard};
use crate::peers::RemoteScreens;
use crate::reconcile::{LayoutState, World};

/// The world the runtime drives.
pub trait AgentWorld: World {
    fn vcp_target(&self, _monitor: &str) -> Result<crate::vcp::Target, String> {
        Err("VCP controls are not available on this display backend.".into())
    }
    /// Whether `monitor` may be driven by a network remote, and whether this machine is
    /// wired to it now ([`crate::vcp::remote_target`]).
    fn remote_target(&self, _monitor: &str) -> Result<bool, String> {
        Err("Network remotes are not available on this display backend.".into())
    }
    /// Windows placements must not run against a live hook or preview.
    fn topology_requires_stopped_engine(&self) -> bool {
        false
    }
    /// The outputs' list for the monitor actions: a [`Job`], the tools asked off the
    /// event loop (#849 review: a stalled xrandr held the agent 5.5 s).
    fn display_outputs(&mut self) -> Result<Job<lbm_ipc::displays::Outputs>, String> {
        Err("monitor actions are not available on this display backend".into())
    }
    /// A monitor action: a [`Job`] which checks the outputs against `signature`, acts,
    /// and reads them again, off the event loop.
    fn change_output(
        &mut self,
        _connector: &str,
        _change: lbm_ipc::displays::Change,
        _signature: &str,
    ) -> Result<Job<lbm_ipc::displays::Outputs>, String> {
        Err("monitor actions are not available on this display backend".into())
    }
    /// A monitor action on the outputs as they are when it runs, off the event loop: what
    /// [`Self::change_output`] does, checked against the signature it reads itself
    /// rather than a frontend's. For a shared panel's own output (`crate::output_swap`),
    /// which no frontend listed.
    fn change_output_now(
        &mut self,
        _connector: &str,
        _change: lbm_ipc::displays::Change,
    ) -> Result<Job<lbm_ipc::displays::Outputs>, String> {
        Err("monitor actions are not available on this display backend".into())
    }
    /// How to read the outputs as they are now, off the event loop, before a topology
    /// change is decided ([`crate::discovery::Discovery::fresh_probe`]); its report is
    /// handed back by [`Self::fresh_report`]. `None` when this world has nothing to
    /// wait for.
    fn fresh_probe(&self) -> Option<crate::discovery::FreshProbe> {
        None
    }
    /// What [`Self::fresh_probe`] read — `None` when the tools did not answer in time —
    /// for the topology change handled next.
    fn fresh_report(&mut self, _report: Option<lbm_display::linux::Report>) {}
    /// The zones to hand the hook — the previewed layout's while there is one, else the
    /// current layout's — serialized, and whether the layout is foreign (simulated:
    /// loaded, never run). `None` before the first layout.
    fn zones(&self) -> Option<(String, bool)>;

    /// The desktop those zones sit on, in pixels — the union of the attached screens,
    /// including any the layout excludes. `None` before the first layout.
    ///
    /// The hook cannot work this out: it is given the zones and nothing else, and the
    /// zones stop at the layout's edge. Only the agent enumerates the outputs.
    fn desktop(&self) -> Option<lbm_ipc::protocol::Desktop>;

    /// This machine's screens as the multi-PC mode reports them to a master. Asked
    /// only while the mode is on, after a rebuild: none by default.
    fn peer_displays(&mut self) -> Vec<lbm_ipc::peer::PeerDisplay> {
        Vec::new()
    }

    /// The screens of the machines this one is the master of, for the next rebuild to
    /// merge (multi-PC). Whether they differ from those held: a difference is a display
    /// change. A world that merges nothing ignores them.
    fn set_remote_screens(&mut self, _remotes: Vec<RemoteScreens>) -> bool {
        false
    }

    /// Shows `source` on the shared panel `monitor` of the current layout, and saves.
    /// Refused as [`edit`](Self::edit) is for another layout than the current one.
    /// What the choice asks of the monitor's input, when the source's input value is
    /// known (`crate::input_switch`): the caller carries it out, away from its loop.
    /// `brought` says the caller brings `source` to the monitor when its input value is
    /// not known — a network remote macro it plays, an output it attaches — so a source
    /// not on its machine's desktop can be chosen.
    fn set_active_source(
        &mut self,
        _layout_id: &str,
        _monitor: &str,
        _source: &str,
        _brought: bool,
    ) -> Result<Option<crate::input_switch::InputSwitch>, String> {
        Err("this agent shows no other machine's screens".to_owned())
    }

    /// What choosing `source` on `monitor` asks of the machines' outputs, when the panel
    /// detaches its hidden machines (`crate::output_swap`); none by default.
    fn output_swap(
        &self,
        _monitor: &str,
        _source: &str,
    ) -> Result<Option<crate::output_swap::OutputSwap>, String> {
        Ok(None)
    }

    /// The outputs to `monitor` of the machines it does not show
    /// ([`crate::output_swap::hidden`]).
    fn hidden_outputs(&self, _monitor: &str) -> Result<Vec<crate::output_swap::Hidden>, String> {
        Ok(Vec::new())
    }

    /// The choice of `source` on `monitor` is under way: kept through every rebuild,
    /// whatever its output is seen doing, and no input value is learnt there, until
    /// [`Self::choice_ended`].
    fn choice_begun(&mut self, _monitor: &str, _source: &str) {}

    /// The choice under way on `monitor`, if any, is over.
    fn choice_ended(&mut self, _monitor: &str) {}

    /// Whether a monitor found on the input of one source does not show the other
    /// ([`crate::output_swap::inputs_apart`]).
    fn inputs_apart(&self, _a: &str, _b: &str) -> Option<bool> {
        None
    }

    /// The choice of `source` on `monitor` could not be made good: the panel goes back to
    /// `previous`, which it showed before, if that one still is on its machine's desktop
    /// and nothing else was chosen. Whether it did.
    fn show_again(&mut self, _monitor: &str, _source: &str, _previous: &str) -> bool {
        false
    }

    /// Whether `source` is hidden on `monitor` and to be detached, as things are now
    /// ([`crate::output_swap::hides`]).
    fn hides(&self, _monitor: &str, _source: &str) -> bool {
        false
    }

    /// Whether the machines detach their output to the shared panel `monitor` while it
    /// shows another; saved.
    fn set_detach_when_hidden(
        &mut self,
        _layout_id: &str,
        _monitor: &str,
        _detach: bool,
    ) -> Result<(), String> {
        Err("this agent shows no other machine's screens".to_owned())
    }

    /// The connector of this machine's output to its monitor `display` (as reported to a
    /// master), for a master's `SetOutput`.
    fn display_connector(&self, _display: &str) -> Result<String, String> {
        Err("this agent changes no output".to_owned())
    }

    /// Whether the current layout has `source` on its machine's desktop; `None` when it
    /// does not have it.
    fn source_attached(&self, _source: &str) -> Option<bool> {
        None
    }

    /// The panels of the current layout more than one machine shows; none by default.
    fn shared_screens(&self) -> Vec<crate::api::SharedScreen> {
        Vec::new()
    }

    /// Keeps the inputs of the panel `monitor` of the current layout shows apart, or
    /// lets them merge again (multi-PC, picture-by-picture): remembered for the panel,
    /// not the layout, since it decides which monitors the layout has. Refused as
    /// [`edit`](Self::edit) is for another layout than the current one. Whether it
    /// changed, which changes the display signature: the settle loop then rebuilds.
    fn set_inputs_separate(
        &mut self,
        _layout_id: &str,
        _monitor: &str,
        _separate: bool,
    ) -> Result<bool, String> {
        Err("this agent shows no other machine's screens".to_owned())
    }

    /// The monitors of the current layout whose inputs can be kept apart, and whether
    /// they are: a panel two machines show, or one already kept apart.
    fn separable_panels(&self) -> Vec<crate::api::SeparablePanel> {
        Vec::new()
    }

    /// The panel memory the layout is built with (`Snapshot::panels`), once read;
    /// `None` for a world that keeps none.
    fn known_panels(&self) -> Option<PanelMemory> {
        None
    }

    /// The directory the profiles are read from and written to (`Snapshot::config_dir`);
    /// `None` for a world that keeps them in no directory.
    fn config_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// The excluded-processes file the agent reads and writes (`Snapshot::excluded_file`);
    /// `None` for a world that keeps it in no file.
    fn excluded_file(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// The panels whose input to read after a rebuild (`input_switch::reads`); none by
    /// default.
    fn input_reads(&self, _publishing: bool) -> Vec<crate::input_switch::InputRead> {
        Vec::new()
    }

    /// What those reads found; saved when it changed something.
    fn learn_inputs(&mut self, _readings: &[(crate::input_switch::InputRead, u16)]) {}

    /// This machine's way to its monitor `display` (the id it gives it to a master),
    /// for a master's `SelectInput`: refused for a display it does not have.
    fn select_input_target(&self, _display: &str) -> Result<crate::vcp::Target, String> {
        Err("this agent switches no monitor".to_owned())
    }

    /// The layout's monitor that this machine reports to a master as `display`.
    fn display_monitor(&self, _display: &str) -> Option<String> {
        None
    }

    /// Nobody could switch `monitor` to `source`: a source that is not on its machine's
    /// desktop, chosen for the switch to bring it there, is given up for one that is.
    /// When the panel now shows another source, that source (`Some(None)`: none).
    fn switch_failed(&mut self, _monitor: &str, _source: &str) -> Option<Option<String>> {
        None
    }

    /// Whether the current layout has the monitor `monitor`: what is said of a monitor
    /// that is gone is said no more. A world that keeps no layout says every one.
    fn has_monitor(&self, _monitor: &str) -> bool {
        true
    }

    /// Persists the current layout's Enabled alone.
    fn save_enabled(&mut self) -> io::Result<()>;

    /// Persists the whole current layout.
    fn save_layout(&mut self) -> io::Result<()>;

    /// The current layout's id, for the frontends.
    fn layout_id(&self) -> Option<String> {
        None
    }

    /// Applies a frontend's edit to the current layout (not saved). Refused for another
    /// layout than the current one — the displays changed under the editor — and for a
    /// foreign one.
    fn edit(&mut self, _layout_id: &str, _document: &LayoutDocument) -> Result<(), String> {
        Err("this agent takes no edits".to_owned())
    }

    /// Compile a copy of the displayed edit, without affecting the stored/previewed layout.
    fn probe_zones(
        &mut self,
        _layout_id: &str,
        _document: &LayoutDocument,
    ) -> Result<String, String> {
        Err("this agent cannot probe an edited layout".to_owned())
    }

    /// The layout to preview: the current one with the edit applied, the current one
    /// left as it is. Refused as [`edit`](Self::edit) is.
    /// Apply the layout to the system display configuration. The screens really move —
    /// unless `how` is a dry run, which writes **nothing at all**, the layout included.
    ///
    /// Decided and saved here, against the report [`Self::fresh_report`] handed over;
    /// carried out by the [`Job`], off the event loop, which gives back every command
    /// line, in order: what was run, or what would be.
    fn apply_topology(
        &mut self,
        _layout_id: &str,
        _document: &LayoutDocument,
        _adjust_scale: bool,
        _how: lbm_display::linux::topology::How,
    ) -> Result<Job<Applied>, String> {
        Err("this agent cannot change the display topology".to_owned())
    }

    /// Saves and adopts the edit a topology change's job checked ([`Applied::SaveThen`]),
    /// on the event loop, before the job that carries it out: made again on the layout
    /// as it is now, so that what was saved meanwhile stays. Gives back the layout as it
    /// was, for [`Self::roll_back_topology`].
    fn commit_topology(
        &mut self,
        _layout_id: &str,
        _document: &LayoutDocument,
    ) -> Result<Box<Layout>, String> {
        Err("this agent cannot change the display topology".to_owned())
    }

    /// The placements [`Self::commit_topology`] saved for were refused in the end: the
    /// layout and its profile go back to the positions they had, with whatever else
    /// changed since.
    fn roll_back_topology(&mut self, _previous: Box<Layout>) {}

    /// Whether this machine's displays were read at all: until the first report, the
    /// layout is not made, nothing is published to a master, and no profile is acted
    /// on (#849 review: a Stop was saved to the fallback output's profile).
    fn displays_read(&self) -> bool {
        true
    }

    /// The outputs the layout was made of, as the display report said them
    /// (`Snapshot::outputs_signature`). `None` off Linux, and before a layout.
    fn outputs_signature(&self) -> Option<String> {
        None
    }

    /// Whether a topology change refused found the outputs other than those the layout
    /// was made of — another backend answers, or a connector it names is gone — and the
    /// layout must be made again before one is retried; asked once.
    fn take_stale_displays(&mut self) -> bool {
        false
    }

    fn set_preview(&mut self, _layout_id: &str, _document: &LayoutDocument) -> Result<(), String> {
        Err("this agent takes no previews".to_owned())
    }

    /// What the desktop should show for the layout now held: one target per screen,
    /// with any span slices cut (v6: the agent applies the wallpaper, so that a display
    /// change puts it back whether or not a window is open).
    fn wallpaper(&self) -> Vec<crate::desktop::ScreenWallpaper> {
        Vec::new()
    }
    /// Capture work so routine rebuilds also render outside the resident event loop.
    fn saved_wallpaper_job(&self) -> Option<crate::wallpaper_job::Job> {
        None
    }
    fn wallpaper_settings(&mut self, _id: &str) -> Result<LayoutWallpaperSettings, String> {
        Err("this agent keeps no wallpaper".into())
    }
    fn wallpaper_job(
        &mut self,
        _id: &str,
        _settings: LayoutWallpaperSettings,
    ) -> Result<crate::wallpaper_job::Job, String> {
        Err("this agent keeps no wallpaper".into())
    }

    /// Records a frontend's wallpaper settings for `layout_id` and answers what the
    /// desktop should then show. Refused for another layout than the current one, as
    /// [`edit`](Self::edit) is: the settings are keyed by layout.
    fn save_wallpaper(
        &mut self,
        _layout_id: &str,
        _settings: LayoutWallpaperSettings,
    ) -> Result<Vec<crate::desktop::ScreenWallpaper>, String> {
        Err("this agent keeps no wallpaper".to_owned())
    }

    /// Records the app-level options and the excluded list (C#: `SaveLive`), and aligns
    /// the session autostart when `load_at_startup` says so (C#: `UpdateSchedule`).
    fn save_options(
        &mut self,
        _options: Option<&GlobalOptionsDto>,
        _excluded: Option<&[String]>,
        _load_at_startup: Option<bool>,
    ) -> Result<(), String> {
        Err("this agent keeps no options".to_owned())
    }

    /// The app-level options a frontend shows: whether the session starts the agent, and
    /// whether the user asked for no tray icon.
    fn app_options(&self) -> Option<(bool, bool)> {
        None
    }

    /// The update settings: whether to check at startup and once a day, and whether
    /// betas are offered. `None` before there are options.
    fn update_options(&self) -> Option<(bool, bool)> {
        None
    }

    /// The rescue shortcut the options name.
    fn rescue_shortcut(&self) -> Option<String> {
        None
    }

    /// Whether the user asked for the hook to belong to this agent — to let go of the
    /// mice and leave when the connection ends. `None` before there are options to ask.
    fn bound_to_agent(&self) -> Option<bool> {
        None
    }

    /// The processes the engine stands aside for, as the user's list spells them.
    /// `None` before there are options to ask — which is not the same as an empty list,
    /// and must not be sent as one.
    fn excluded(&self) -> Option<Vec<String>> {
        None
    }

    /// The engine's topology prologue (the KWin gaps, `gap_guard`): a [`GapJob`] run off
    /// the event loop, on the outputs' positions read then — never a report that may be
    /// out of date (#849 review) — which says whether it moved outputs: then the layout
    /// at hand describes a desktop that is going away, and the Start waits for the
    /// display change that follows. `None` when there is no gap to open.
    ///
    /// `still_wanted` says whether the Start it is for still stands: asked once the
    /// positions are read, before anything moves (#849 review: a Stop during the read
    /// still opened the gap).
    fn engine_prologue(&mut self, _still_wanted: StillWanted) -> Option<GapJob> {
        None
    }

    /// The epilogue, once the engine stopped: a [`GapJob`] that puts the outputs back,
    /// off the event loop, from their positions as they are then — never from a report
    /// that may be out of date (#849 review) — and says whether it moved them. `None`
    /// when there is nothing to put back.
    fn restore_after_engine(&mut self) -> Option<GapJob> {
        None
    }

    /// At startup: what a previous run left gapped, put back as
    /// [`Self::restore_after_engine`] does.
    fn recover_stale(&mut self) -> Option<GapJob> {
        None
    }
}

/// Whether what a job was started for still stands, asked from the job's thread.
pub type StillWanted = Box<dyn Fn() -> bool + Send>;

/// Work that asks the display tools, run off the event loop; its result is the answer.
pub type Job<T> = Box<dyn FnOnce() -> Result<T, String> + Send>;

/// What a topology change's [`Job`] comes back with.
pub enum Applied {
    /// Carried out — or, for a dry run, what would be: the command lines, in order.
    Done(Vec<String>),
    /// Checked against the displays, nothing written: `layout` is saved and adopted on
    /// the event loop ([`AgentWorld::commit_topology`]), then `apply` carries it out —
    /// saved first, as the C# does, and only once it was found to apply.
    SaveThen {
        layout_id: String,
        document: Box<LayoutDocument>,
        apply: Job<Vec<String>>,
    },
}

/// The gaps put back off the event loop: whether outputs moved.
pub type GapJob = Box<dyn FnOnce() -> bool + Send>;

/// A [`Job`] whose result is already known — a failure included: the work was done,
/// and failed, which is not a refusal to do it (a monitor action that failed may have
/// changed the desktop all the same).
pub fn done<T: Send + 'static>(result: Result<T, String>) -> Result<Job<T>, String> {
    Ok(Box::new(move || result))
}

/// The real world: discovery, profiles, the layout.
pub struct SystemWorld<S, P> {
    discovery: Discovery,
    persistence: LayoutPersistence<S, P>,
    /// Run once, before the first profile is loaded (Windows: the registry import).
    first_load: Option<fn(&str, &S)>,
    layout: Option<Layout>,
    /// A frontend's edit of `layout`, being previewed.
    preview: Option<Layout>,
    gaps: Option<GapGuard>,
    /// Where the wallpaper settings are read and written, and where the span slices go.
    /// `None` leaves the desktop alone — a scratch agent has no business repainting the
    /// user's background.
    wallpaper: Option<WallpaperPaths>,
    /// The machines this one is the master of, with their screens: merged into every
    /// rebuild (multi-PC). Empty unless the mode is on and a remote is linked.
    remotes: Vec<RemoteScreens>,
    /// Panels the user switched to a source that was not on its machine's desktop yet,
    /// by monitor: the input switch is what brings it there, and until it has, the
    /// choice must survive the rebuilds the switch itself sets off — the rule "attached
    /// to one machine only, that one is shown" would otherwise take it back before the
    /// other machine has reported the panel.
    switching: Vec<(String, String)>,
    /// The choices whose outputs and switch are under way, by monitor
    /// ([`AgentWorld::choice_begun`]).
    under_way: Vec<(String, String)>,
    /// What is remembered of the panels shared with other machines (the id each had
    /// while two machines showed it, whether its inputs are kept apart): read from the
    /// store at the first rebuild, before the remotes are merged, which reads it.
    panels: Option<PanelMemory>,
    /// What a rebuild learnt of the panels ([`Layout::remember_panel_ids`]) and could
    /// not store: written again at the next rebuild until it is, or a restart that
    /// only sees the panel through another input would rename it.
    panels_unsaved: bool,
    /// Whether [`Self::panels`] holds what the store holds: false until a read of it
    /// succeeds. Until then the memory is only what the rebuilds learnt, and the store
    /// is read again at every rebuild: once it can be, what it holds comes back, with
    /// what was learnt meanwhile laid over it, rather than written over by the little
    /// the agent knew.
    panels_read: bool,
    /// The report of this machine's outputs the layout was made of: what a topology
    /// change checks a fresh report against, what is published to a master, and —
    /// [`Self::adopted_signature`] — what the settle loop compares a later report with
    /// (#849 review: a second read could see another, newer report, and take it for
    /// the one built).
    adopted: crate::discovery::Reading,
    /// [`Discovery::signature_and_panels`] of [`Self::adopted`], taken when it was: the
    /// panels' EDIDs read then, not at the comparison.
    adopted_signature: Option<(String, Vec<String>)>,
    /// The desktop's displays the last rebuild had no screen for
    /// ([`World::missing_displays`]), whether it made a layout or failed.
    missing: Vec<String>,
    /// What the fresh probe read for the topology change handled next
    /// ([`AgentWorld::fresh_report`]); `Some(None)` when the tools did not answer.
    fresh: Option<Option<lbm_display::linux::Report>>,
    /// A topology change found the outputs other than those the layout was made of:
    /// the runtime rebuilds it ([`AgentWorld::take_stale_displays`]).
    stale_displays: bool,
    /// The read of the displays begun at their last change ([`World::displays_changing`]).
    probe: u64,
}

/// `path` from the root, against this process's working directory when relative, as
/// it stands for this process: what another process (the window) can be told.
fn absolute(path: &std::path::Path) -> std::path::PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// What the rebuilds learnt of the panels while the store could not be read, laid over
/// what it holds once it can: the ids and models learnt replace the stored ones, and
/// whatever else is stored of a panel (its inputs kept apart, which cannot be chosen
/// while the store is unreadable) stays.
fn learnt_over(stored: &mut PanelMemory, learnt: PanelMemory) {
    for (key, settings) in learnt {
        let entry = stored.entry(key).or_default();
        if settings.id.is_some() {
            entry.id = settings.id;
        }
        if settings.model.is_some() {
            entry.model = settings.model;
        }
    }
}

/// Whether a topology change's targets — connectors of a layout made through `built_on`
/// — are not what `now` reports: another backend answers, or one of them is not among
/// its enabled outputs (a report that failed has none). An output turned off since is
/// no target: placing it would say success and move nothing (#849 review).
#[cfg(target_os = "linux")]
fn targets_moved(
    built_on: Option<lbm_display::linux::Backend>,
    now: lbm_display::linux::Backend,
    reported: Option<&[lbm_layout::linux::LinuxMonitor]>,
    wanted: &[lbm_display::linux::topology::Wanted],
) -> bool {
    let reported = reported.unwrap_or_default();
    built_on != Some(now)
        || wanted.iter().any(|w| {
            !reported
                .iter()
                .any(|o| o.connector_name == w.connector && o.enabled)
        })
}

/// The two places the wallpaper lives.
#[derive(Clone, Debug)]
struct WallpaperPaths {
    /// `wallpaper.json`, the C# plugin's own file.
    settings: std::path::PathBuf,
    /// Where the cut slices go (`<data>/wallpapers`).
    slices: std::path::PathBuf,
}

impl<S: LayoutStore, P: PersistencePlatform> SystemWorld<S, P> {
    /// The displays through `discovery`, the profiles through `persistence`.
    pub fn new(discovery: Discovery, persistence: LayoutPersistence<S, P>) -> Self {
        SystemWorld {
            discovery,
            persistence,
            first_load: None,
            layout: None,
            preview: None,
            gaps: None,
            wallpaper: None,
            remotes: Vec::new(),
            switching: Vec::new(),
            under_way: Vec::new(),
            panels: None,
            panels_unsaved: false,
            panels_read: false,
            adopted: Default::default(),
            adopted_signature: None,
            missing: Vec::new(),
            fresh: None,
            stale_displays: false,
            probe: 0,
        }
    }

    /// The panel memory, read from the store until a read succeeds. A store that
    /// cannot be read gives what the rebuilds learnt meanwhile, none at first: the
    /// merge then does what a first run does. Once it can be read, the ids and models
    /// learnt meanwhile are laid over what it holds ([`learnt_over`]).
    fn panel_memory(&mut self) -> &mut PanelMemory {
        if !self.panels_read {
            match lbm_store::panel_memory::read(self.persistence.store()) {
                Ok(mut stored) => {
                    if let Some(learnt) = self.panels.take() {
                        learnt_over(&mut stored, learnt);
                    }
                    self.panels = Some(stored);
                    self.panels_read = true;
                }
                Err(error) if self.panels.is_none() => {
                    eprintln!("[lbm-agent] could not read the panel memory: {error}");
                }
                Err(_) => {}
            }
        }
        self.panels.get_or_insert_with(PanelMemory::new)
    }

    /// Stores the panel memory; left to store again ([`Self::panels_unsaved`]) when it
    /// cannot be.
    fn store_panel_memory(&mut self) {
        let memory = self.panel_memory().clone();
        let stored = lbm_store::panel_memory::write(self.persistence.store(), &memory);
        if let Err(error) = &stored {
            eprintln!("[lbm-agent] could not save the panel memory: {error}");
        }
        self.panels_unsaved = stored.is_err();
    }

    /// Saves a change the agent made on its own (a learnt input, a switch given up). At
    /// once, as a chosen source is: every rebuild starts again from the store, and an
    /// input value is needed precisely when its source is no longer shown to be read.
    fn save_own_change(&mut self) {
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        if let Err(error) = self.persistence.save(layout) {
            eprintln!("[lbm-agent] could not save the layout: {error}");
        }
    }

    /// After a rebuild: the choices waiting for their switch are kept over the rule
    /// that would undo them, and given up once their source is on its machine's
    /// desktop (the rule keeps it then) or gone from the layout. On a panel that detaches
    /// its hidden machines, one whose source is now there is made and saved a last time —
    /// a source the store did not have when it was chosen loses the choice in this
    /// rebuild — and one still under way is kept whatever its output is seen doing.
    fn keep_switching(&mut self) {
        let Some(layout) = self.layout.as_mut() else {
            self.switching.clear();
            return;
        };
        let mut there = false;
        let has = |layout: &Layout, monitor: &str, source: &String| {
            layout
                .monitor(monitor)
                .is_some_and(|m| m.sources.contains(source))
        };
        self.switching.retain(|(monitor, source)| {
            if !has(layout, monitor, source) {
                return false;
            }
            let waiting = layout
                .source(source)
                .is_some_and(|s| !s.source.attached_to_desktop);
            let detaches = layout
                .monitor(monitor)
                .is_some_and(|m| m.detach_when_hidden);
            if waiting || detaches {
                layout.set_active_source(monitor, Some(source.clone()));
            }
            there |= !waiting && detaches;
            waiting
        });
        // The panel may be missing for a moment while an output changes: the choice is
        // the agent's to end.
        for (monitor, source) in &self.under_way {
            if has(layout, monitor, source) {
                layout.set_active_source(monitor, Some(source.clone()));
                there = true;
            }
        }
        if there {
            self.save_own_change();
        }
    }

    /// Take charge of the desktop background: the settings file, and where the slices go.
    /// Without this the agent reads and writes neither.
    pub fn with_wallpaper(
        mut self,
        settings: std::path::PathBuf,
        slices: std::path::PathBuf,
    ) -> Self {
        self.wallpaper = Some(WallpaperPaths { settings, slices });
        self
    }

    /// Runs `before` once, with the id of the layout about to be loaded and the store,
    /// before the first profile is loaded (D2: the one-time registry import).
    pub fn before_first_load(mut self, before: fn(&str, &S)) -> Self {
        self.first_load = Some(before);
        self
    }

    /// Opens the KWin gaps around the engine (a real session only: they move the
    /// user's outputs).
    pub fn with_gap_guard(mut self, gaps: GapGuard) -> Self {
        self.gaps = Some(gaps);
        self
    }

    pub fn layout(&self) -> Option<&Layout> {
        self.layout.as_ref()
    }

    /// The current layout, if `layout_id` names it and it takes edits.
    fn editable(&mut self, layout_id: &str) -> Result<&mut Layout, String> {
        let layout = self.layout.as_mut().ok_or("no layout yet")?;
        if layout.id != layout_id {
            return Err(format!(
                "the layout {layout_id} is not the current one ({}): the displays changed",
                layout.id
            ));
        }
        if layout.is_virtual() {
            return Err("a foreign layout is shown, never edited".to_owned());
        }
        Ok(layout)
    }

    /// The current layout, if `layout_id` names it, it takes edits, and `document` was
    /// made for the same machines.
    ///
    /// The id alone does not say so: a remote whose screens are all panels this
    /// machine has adds no monitor, so the id stays the same whether it is linked or
    /// not. A document made while it was (its sources say which machine they are on)
    /// applied to the layout made after it left, or the other way round, would be an
    /// edit of a desktop that is not there.
    ///
    /// Not an equality with every machine the layout holds: a document leaves out a
    /// detached source with no input value (`to_monitor_dto`), so a remote whose only
    /// source is one of those is in the layout and in no document, the window's
    /// included. Nor with what a document of the layout would name: an edit that learns
    /// such a source's input value writes it, and its machine with it. So the document
    /// names at least the machines a document of the layout would, and only machines
    /// the layout holds.
    fn editable_by(
        &mut self,
        layout_id: &str,
        document: &LayoutDocument,
    ) -> Result<&mut Layout, String> {
        let layout = self.editable(layout_id)?;
        if document.layout.is_some() {
            let theirs = document_hosts(document);
            let written = document_hosts(&LayoutDocument::of(layout));
            let held = layout.hosts();
            if !written.iter().all(|h| theirs.contains(h))
                || !theirs.iter().all(|h| held.contains(h))
            {
                return Err(format!(
                    "the layout {layout_id} was edited with other machines than are linked \
                     now: the displays changed"
                ));
            }
        }
        Ok(layout)
    }

    /// The report a topology change is decided on: the fresh one the probe read, or,
    /// for a world with nothing to wait for (described or fallback outputs), the one
    /// there is. `None` when the tools did not answer in time. Linux's topology change
    /// only: Windows places displays through its own path.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn take_fresh(&mut self) -> Option<lbm_display::linux::Report> {
        match self.fresh.take() {
            Some(fresh) => fresh,
            None if self.discovery.fresh_probe().is_some() => None,
            None => Some(self.discovery.report()),
        }
    }

    /// The gaps put back, off the event loop, from the outputs' positions as they are
    /// then ([`AgentWorld::restore_after_engine`]). They are read again until KScreen
    /// gives them, [`GAP_PATIENCE`] at most; past it the journal stays, for the next
    /// stop or the next start, rather than being judged on positions not known.
    fn gap_restore(&self) -> Option<GapJob> {
        let gaps = self.gaps.clone()?;
        if !gaps.journaled() {
            return None;
        }
        let read = self.discovery.kscreen_reader()?;
        let since = gaps.prologues();
        Some(Box::new(move || {
            let deadline = std::time::Instant::now() + GAP_PATIENCE;
            loop {
                if gaps.prologues() != since {
                    // The engine started again: the journal is its gaps' now.
                    return false;
                }
                if let Some(outputs) = read() {
                    // Read again once the move ran: the journal goes on what is seen.
                    return gaps.restore_since(since, &outputs, run_kscreen_doctor, &read);
                }
                if std::time::Instant::now() >= deadline {
                    eprintln!(
                        "[lbm-agent] the outputs' positions could not be read: the gaps \
                         journal is kept for the next stop or start"
                    );
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }))
    }
}

/// `layout` with what `document` edits: its monitors and its own options (looping, the
/// algorithm, resistances), which the user changed and applied together. What the agent
/// keeps for itself stays as it is now — the global preferences, the excluded list and
/// Enabled, saved or stopped after the frontend read its document — never the
/// document's older values, which saving the edit would write back (#849 review). What
/// a topology change saves, on Linux and on Windows.
pub(crate) fn positions_from(layout: &Layout, document: &LayoutDocument) -> Layout {
    let mut edited = layout.clone();
    let own = LayoutDocument {
        global_options: None,
        excluded: None,
        ..document.clone()
    };
    own.apply(&mut edited);
    let now = &layout.options;
    edited.edit_options(|o| {
        o.enabled = now.enabled;
        // Legacy per-layout copies of global preferences (read-only, see the mapper).
        o.priority = now.priority.clone();
        o.priority_unhooked = now.priority_unhooked.clone();
    });
    edited
}

/// The machines a document's sources name, sorted, each once.
fn document_hosts(document: &LayoutDocument) -> Vec<String> {
    let mut hosts: Vec<String> = document
        .layout
        .iter()
        .flat_map(|stored| stored.monitors.values())
        .filter_map(|m| m.sources.as_ref())
        .flat_map(|sources| sources.values())
        .filter_map(|s| s.host.clone())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
}

/// The signature of displays not read yet ([`World::display_signature`]).
const NOT_READ: &str = "not-read-yet";

/// How long the gaps' epilogue waits for KScreen to give the outputs' positions.
const GAP_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

impl<S: LayoutStore, P: PersistencePlatform> SystemWorld<S, P> {
    /// This machine's signature `local` ([`Discovery::signature_and_panels`]),
    /// followed, while remotes are merged, by a hash of their screens, and by a hash of
    /// which panels are kept apart and which panel each output of this machine shows: a
    /// remote linking, leaving or changing its screens, a panel split or merged again,
    /// or replaced on its output, has to be a change here, or the settle loop would take
    /// the rebuild for one with nothing to do.
    fn signature_over(&mut self, local: (String, Vec<String>)) -> String {
        // The panels kept apart decide which monitors the layout makes, with or
        // without a remote: a half kept apart has its own model even while the other
        // machine is away, so merging it again from the half still here is a change of
        // the displays as the layout sees them, though no output moved.
        let separate: Vec<String> = self
            .panel_memory()
            .iter()
            .filter(|(_, s)| s.keep_inputs_separate)
            .map(|(key, _)| key.clone())
            .collect();
        // Which panel each output shows, always: a panel replaced on the same output at
        // the same geometry, or two swapped between outputs, leave the outputs as they
        // were, and the layout made of them is another one — its id, with a remote or a
        // panel kept apart its monitors, and on a machine publishing to a master what
        // it publishes, which only a rebuild sends again (#849 review). A walk of the
        // device tree on Windows, at the settle samples of a change only.
        let (mut signature, local_panels) = local;
        if !self.remotes.is_empty() {
            let remotes = serde_json::to_string(&self.remotes).unwrap_or_default();
            signature.push_str(&format!(
                "|remotes:{}",
                lbm_ipc::protocol::fingerprint(&remotes)
            ));
        }
        {
            let panels = format!("{}\n|\n{}", separate.join("\n"), local_panels.join("\n"));
            signature.push_str(&format!(
                "|panels:{}",
                lbm_ipc::protocol::fingerprint(&panels)
            ));
        }
        // A panel memory that could not be read yet: the layout was made without what
        // it holds, and the read that succeeds at last brings ids and models back
        // which make another one (#849 review). The rebuild the change of signature
        // asks for is the one that uses them.
        if !self.panels_read {
            signature.push_str("|panels-unread");
        }
        signature
    }

    /// [`World::rebuild_layout`]: the layout made of the report read once, kept as
    /// the one adopted ([`Self::adopted`]).
    fn rebuild_from_displays(&mut self) {
        // Not on the cold cache before the tools first answered: the fallback output
        // would load its own profile, and what is done meanwhile would go to it. The
        // first report is a display change, which rebuilds (#849 review).
        if !self.discovery.has_read() {
            eprintln!("[lbm-agent] no display report yet: the layout waits for the first one");
            return;
        }
        self.preview = None;
        let mut layout = Layout::new(LayoutOptions::default());
        // Before the merge, which names the panels shared with remotes from it and keeps
        // apart those the user wants apart.
        layout.panels = self.panel_memory().clone();
        let first_load = self.first_load.take();
        let persistence = &mut self.persistence;
        // Merged without the input values the remotes read: those are adopted below,
        // for the sources shown only (`input_switch::adopt_published`).
        let remotes = crate::input_switch::without_inputs(&self.remotes);
        // The remotes go in between this machine's screens and the id: the id is then
        // the one of every monitor shown, so the profile loaded is the one of this set
        // of machines, and the store restores the remote monitors as it restores the
        // others.
        let report = self.discovery.read();
        self.missing = report.missing.clone();
        let loaded = self.discovery.populate_merged(
            &report,
            &mut layout,
            |l| merge_remotes(l, &remotes),
            |l| {
                if let Some(before) = first_load {
                    before(&l.id, persistence.store());
                }
                persistence.load(l)
            },
        );
        match loaded {
            Ok(()) => {
                self.adopted_signature = Some(self.discovery.signature_and_panels(Some(&report)));
                self.adopted = report;
                // The id of a panel both machines show now is the one to give it when
                // only the remote shows it: the input switch that takes this machine's
                // input away must not rename it, and lose its profile.
                if layout.remember_panel_ids() || self.panels_unsaved {
                    self.panels = Some(layout.panels.clone());
                    self.store_panel_memory();
                }
                self.layout = Some(layout);
                self.keep_switching();
                let adopted = self.layout.as_mut().is_some_and(|layout| {
                    let moving = |monitor: &str| self.under_way.iter().any(|(m, _)| m == monitor);
                    crate::input_switch::adopt_published(layout, &self.remotes, moving)
                });
                if adopted {
                    self.save_own_change();
                }
            }
            // C#: the factory throws, the handler logs, the previous layout stays.
            Err(error) => eprintln!("[lbm-agent] layout rebuild failed: {error}"),
        }
    }
}

impl<S: LayoutStore, P: PersistencePlatform> World for SystemWorld<S, P> {
    /// This machine's signature, followed, while remotes are merged, by a hash of
    /// their screens, and by a hash of which panels are kept apart and which panel each
    /// output of this machine shows: a remote linking, leaving or changing its screens,
    /// a panel split or merged again, or replaced on its output, has to be a change
    /// here, or the settle loop would take the rebuild for one with nothing to do.
    fn display_signature(&mut self) -> String {
        // Not read yet is a configuration of its own: the first report, whatever it says
        // — no backend included — differs from it, and is built (#849 review: an early
        // Refresh took "not read" for "no backend", and no layout was ever made).
        if !self.discovery.has_read() {
            return NOT_READ.to_owned();
        }
        let local = self.discovery.signature_and_panels(None);
        self.signature_over(local)
    }

    fn built_signature(&mut self) -> Option<String> {
        let local = self.adopted_signature.clone()?;
        Some(self.signature_over(local))
    }

    fn rebuild_layout(&mut self) {
        self.rebuild_from_displays();
    }

    fn displays_changing(&mut self) {
        self.probe = self.discovery.start_probe();
    }

    fn displays_read_since(&self) -> bool {
        self.discovery.has_probed(self.probe)
    }

    fn missing_displays(&self) -> Vec<String> {
        self.missing.clone()
    }

    fn layout(&self) -> Option<LayoutState> {
        self.layout.as_ref().map(|l| LayoutState {
            enabled: l.options.enabled,
            is_virtual: l.is_virtual(),
            saved: l.saved(),
        })
    }

    fn set_enabled(&mut self, enabled: bool) {
        if let Some(layout) = &mut self.layout {
            layout.edit_options(|o| o.enabled = enabled);
        }
    }

    fn end_preview(&mut self) {
        self.preview = None;
    }

    fn wanted_fingerprint(&mut self) -> Option<String> {
        // The same document `zones()` would send, hashed: comparing anything else
        // would be comparing a summary of the layout with the layout.
        self.zones()
            .map(|(zones, _)| lbm_ipc::protocol::fingerprint(&zones))
    }
}

impl<S: LayoutStore, P: PersistencePlatform> AgentWorld for SystemWorld<S, P> {
    fn peer_displays(&mut self) -> Vec<lbm_ipc::peer::PeerDisplay> {
        self.discovery.peer_displays(&self.adopted)
    }
    fn set_remote_screens(&mut self, remotes: Vec<RemoteScreens>) -> bool {
        if self.remotes == remotes {
            return false;
        }
        self.remotes = remotes;
        true
    }
    fn set_inputs_separate(
        &mut self,
        layout_id: &str,
        monitor: &str,
        separate: bool,
    ) -> Result<bool, String> {
        let layout = self.editable(layout_id)?;
        let shown = layout
            .monitor(monitor)
            .ok_or_else(|| format!("{monitor} is not a monitor of this layout"))?;
        if layout.input_keys(shown).is_empty() {
            return Err(format!(
                "{monitor} gives no EDID serial: its inputs cannot be told apart from another panel's"
            ));
        }
        if separate && !layout.spans_machines(shown) {
            return Err(format!("{monitor} is not shown by two machines"));
        }
        if separate && ambiguous_panel(layout, shown) {
            return Err(format!(
                "another screen reports the same panel as {monitor}: keeping its inputs apart would split both"
            ));
        }
        let (layout, shown) = (layout.clone(), shown.clone());
        let before = self.panel_memory().clone();
        // A choice stored under a key that twins share applies to neither of them (the
        // layout merges them as without it): clearing it through one of them would
        // clear the other's, made while it was alone (#849 review).
        if !separate {
            let chosen: Vec<String> = layout
                .input_keys(&shown)
                .into_iter()
                .filter(|key| lbm_layout::model::keeps_inputs_separate(&before, Some(key)))
                .collect();
            if !chosen.is_empty() && chosen.iter().all(|key| layout.key_is_ambiguous(key)) {
                return Err(format!(
                    "another screen reports the same panel as {monitor}: the choice made for it cannot be told from theirs"
                ));
            }
        }
        let after = lbm_layout::model::with_inputs_separate(&before, &layout, &shown, separate);
        if after == before {
            return Ok(false);
        }
        // Stored first: the window builds its layout from what the agent stores, and a
        // choice the agent holds but could not store would make every rebuild one the
        // window disagrees with. Nothing changes here when it cannot be stored.
        lbm_store::panel_memory::write(self.persistence.store(), &after)
            .map_err(|error| format!("the choice could not be saved: {error}"))?;
        self.panels = Some(after);
        // What a rebuild learnt and could not store went with it.
        self.panels_unsaved = false;
        eprintln!(
            "[lbm-agent] the inputs of {monitor} are {}",
            if separate {
                "kept apart"
            } else {
                "merged again"
            }
        );
        Ok(true)
    }

    fn separable_panels(&self) -> Vec<crate::api::SeparablePanel> {
        let Some(layout) = self.layout.as_ref() else {
            return Vec::new();
        };
        // The memory rather than the layout's copy: a choice is shown as soon as it is
        // made, before the rebuild it sets off.
        let empty = PanelMemory::new();
        let memory = self.panels.as_ref().unwrap_or(&empty);
        layout
            .monitors()
            .iter()
            .filter_map(|m| {
                let keys = layout.input_keys(m);
                if keys.is_empty() {
                    return None;
                }
                // The rule the layout is built by: a choice under a key twins share
                // splits neither (`Layout::keeps_inputs_separate`, #849 review).
                let separate = keys.iter().any(|key| {
                    lbm_layout::model::keeps_inputs_separate(memory, Some(key))
                        && !layout.key_is_ambiguous(key)
                });
                let offered = separate || (layout.spans_machines(m) && !ambiguous_panel(layout, m));
                offered.then(|| crate::api::SeparablePanel {
                    monitor: m.id.clone(),
                    separate,
                })
            })
            .collect()
    }

    fn known_panels(&self) -> Option<PanelMemory> {
        self.panels.clone()
    }

    /// Absolute: a window started from another working directory than this agent
    /// would read another configuration through a relative `--config-dir`.
    fn config_dir(&self) -> Option<std::path::PathBuf> {
        self.persistence.store().directory().map(absolute)
    }

    fn excluded_file(&self) -> Option<std::path::PathBuf> {
        Some(absolute(&self.persistence.excluded_list_file()))
    }

    fn set_active_source(
        &mut self,
        layout_id: &str,
        monitor: &str,
        source: &str,
        brought: bool,
    ) -> Result<Option<crate::input_switch::InputSwitch>, String> {
        self.editable(layout_id)?;
        let layout = self.layout.as_mut().ok_or("no layout yet")?;
        let shown = layout
            .monitor(monitor)
            .ok_or_else(|| format!("{monitor} is not a monitor of this layout"))?;
        if !shown.sources.iter().any(|s| s == source) {
            return Err(format!("{source} is not a source of {monitor}"));
        }
        let previous = shown.active_source.clone();
        let (attached, value) = layout
            .source(source)
            .map(|s| (s.source.attached_to_desktop, s.source.input_source))
            .unwrap_or_default();
        // A source its machine's desktop does not hold has no zone: choosing it takes
        // the panel out of the engine until it is there. Only switching the monitor to
        // it can bring it there, so it is refused unless its input value is known or the
        // caller brings it (a remote macro, an output attached).
        if !attached && value.is_none() && !brought {
            return Err(format!(
                "{source} is not on its machine's desktop, and its input is not known: that machine cannot show {monitor}"
            ));
        }
        let switch =
            crate::input_switch::plan(layout, &self.remotes, monitor, source, previous.as_deref());
        layout.set_active_source(monitor, Some(source.to_owned()));
        self.persistence.save(layout).map_err(|e| e.to_string())?;
        // The hook runs the preview while there is one. The choice is the user's, not
        // part of the experiment, so the preview shows it too.
        if let Some(preview) = self.preview.as_mut() {
            preview.set_active_source(monitor, Some(source.to_owned()));
        }
        self.switching.retain(|(m, _)| m != monitor);
        if !attached {
            self.switching.push((monitor.to_owned(), source.to_owned()));
        }
        Ok(switch)
    }
    fn output_swap(
        &self,
        monitor: &str,
        source: &str,
    ) -> Result<Option<crate::output_swap::OutputSwap>, String> {
        let Some(layout) = self.layout.as_ref() else {
            return Ok(None);
        };
        let previous = layout
            .monitor(monitor)
            .and_then(|m| m.active_source.as_deref());
        crate::output_swap::plan(layout, &self.remotes, monitor, source, previous)
    }
    fn hidden_outputs(&self, monitor: &str) -> Result<Vec<crate::output_swap::Hidden>, String> {
        self.layout.as_ref().map_or(Ok(Vec::new()), |layout| {
            crate::output_swap::hidden(layout, &self.remotes, monitor)
        })
    }
    fn choice_begun(&mut self, monitor: &str, source: &str) {
        self.under_way.retain(|(m, _)| m != monitor);
        self.under_way.push((monitor.to_owned(), source.to_owned()));
    }
    fn choice_ended(&mut self, monitor: &str) {
        let Some(at) = self.under_way.iter().position(|(m, _)| m == monitor) else {
            return;
        };
        let (monitor, source) = self.under_way.remove(at);
        // Attached, the outputs say, but the layout has not seen it yet: it waits as a
        // switch does.
        let layout = self.layout.as_ref();
        let unseen = layout
            .and_then(|layout| layout.source(&source))
            .is_some_and(|s| !s.source.attached_to_desktop)
            && layout
                .and_then(|layout| layout.monitor(&monitor))
                .is_some_and(|m| m.active_source.as_ref() == Some(&source));
        if unseen && !self.switching.iter().any(|(m, _)| *m == monitor) {
            self.switching.push((monitor, source));
        }
    }
    fn inputs_apart(&self, a: &str, b: &str) -> Option<bool> {
        self.layout
            .as_ref()
            .and_then(|layout| crate::output_swap::inputs_apart(layout, a, b))
    }
    fn show_again(&mut self, monitor: &str, source: &str, previous: &str) -> bool {
        let Some(layout) = self.layout.as_mut() else {
            return false;
        };
        let can = layout.monitor(monitor).is_some_and(|m| {
            m.active_source.as_deref() == Some(source) && m.sources.iter().any(|s| s == previous)
        }) && layout
            .source(previous)
            .is_some_and(|s| s.source.attached_to_desktop);
        if !can {
            return false;
        }
        layout.set_active_source(monitor, Some(previous.to_owned()));
        if let Some(preview) = self.preview.as_mut() {
            preview.set_active_source(monitor, Some(previous.to_owned()));
        }
        self.switching.retain(|(m, _)| m != monitor);
        self.save_own_change();
        true
    }
    fn hides(&self, monitor: &str, source: &str) -> bool {
        self.layout
            .as_ref()
            .is_some_and(|layout| crate::output_swap::hides(layout, monitor, source))
    }
    fn set_detach_when_hidden(
        &mut self,
        layout_id: &str,
        monitor: &str,
        detach: bool,
    ) -> Result<(), String> {
        let layout = self.editable(layout_id)?;
        if layout.monitor(monitor).is_none() {
            return Err(format!("{monitor} is not a monitor of this layout"));
        }
        layout.set_detach_when_hidden(monitor, detach);
        let layout = self.layout.as_mut().ok_or("no layout yet")?;
        self.persistence
            .save(layout)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    fn display_connector(&self, display: &str) -> Result<String, String> {
        let layout = self.layout.as_ref().ok_or("no layout yet")?;
        if layout.is_virtual() {
            return Err("a foreign layout cannot change system outputs".to_owned());
        }
        let monitor = display_monitor(layout, display)
            .ok_or_else(|| format!("{display} is not a monitor of this machine"))?;
        layout
            .monitor(&monitor)
            .into_iter()
            .flat_map(|m| m.sources.iter())
            .filter_map(|s| layout.source(s))
            .find(|s| s.source.is_local())
            .and_then(|s| s.source.interface_path.clone())
            .filter(|c| !c.is_empty())
            .ok_or_else(|| format!("{display} has no output of this machine"))
    }
    fn source_attached(&self, source: &str) -> Option<bool> {
        let layout = self.layout.as_ref()?;
        Some(layout.source(source)?.source.attached_to_desktop)
    }
    fn shared_screens(&self) -> Vec<crate::api::SharedScreen> {
        let Some(layout) = self.layout.as_ref() else {
            return Vec::new();
        };
        let mut screens = crate::api::shared_screens(layout);
        // A detached source is chosen by attaching it.
        for screen in &mut screens {
            for source in screen.sources.iter_mut().filter(|s| !s.selectable) {
                let plan = crate::output_swap::plan(
                    layout,
                    &self.remotes,
                    &screen.monitor,
                    &source.id,
                    None,
                );
                source.selectable = matches!(plan, Ok(Some(_)));
            }
        }
        screens
    }
    fn input_reads(&self, publishing: bool) -> Vec<crate::input_switch::InputRead> {
        self.layout
            .as_ref()
            .map(|layout| crate::input_switch::reads(layout, publishing))
            .unwrap_or_default()
    }
    fn learn_inputs(&mut self, readings: &[(crate::input_switch::InputRead, u16)]) {
        // A monitor being switched may show either machine.
        let still: Vec<_> = readings
            .iter()
            .filter(|(read, _)| !self.under_way.iter().any(|(m, _)| *m == read.monitor))
            .cloned()
            .collect();
        let learnt = self
            .layout
            .as_mut()
            .is_some_and(|layout| crate::input_switch::learn(layout, &still));
        if learnt {
            self.save_own_change();
        }
    }
    fn select_input_target(&self, display: &str) -> Result<crate::vcp::Target, String> {
        let layout = self.layout.as_ref().ok_or("no layout yet")?;
        let monitor = display_monitor(layout, display)
            .ok_or_else(|| format!("{display} is not a monitor of this machine"))?;
        // Only a monitor wired to this machine can be reached (`vcp::target`).
        crate::vcp::target(layout, &monitor)
    }
    fn display_monitor(&self, display: &str) -> Option<String> {
        display_monitor(self.layout.as_ref()?, display)
    }
    fn has_monitor(&self, monitor: &str) -> bool {
        self.layout
            .as_ref()
            .is_some_and(|layout| layout.monitor(monitor).is_some())
    }

    fn switch_failed(&mut self, monitor: &str, source: &str) -> Option<Option<String>> {
        let waiting = self
            .switching
            .iter()
            .any(|(m, s)| m == monitor && s == source);
        if !waiting {
            return None;
        }
        self.switching.retain(|(m, _)| m != monitor);
        let layout = self.layout.as_mut()?;
        // The rule picks a source that is on its machine's desktop, as it would have.
        layout.resolve_active_sources();
        let now = layout
            .monitor(monitor)
            .and_then(|m| m.active_source.clone());
        if now.as_deref() == Some(source) {
            return None;
        }
        if let Some(preview) = self.preview.as_mut() {
            preview.set_active_source(monitor, now.clone());
        }
        self.save_own_change();
        Some(now)
    }
    fn vcp_target(&self, monitor: &str) -> Result<crate::vcp::Target, String> {
        crate::vcp::target(self.layout.as_ref().ok_or("No current layout.")?, monitor)
    }
    fn remote_target(&self, monitor: &str) -> Result<bool, String> {
        crate::vcp::remote_target(self.layout.as_ref().ok_or("No current layout.")?, monitor)
    }
    fn wallpaper(&self) -> Vec<crate::desktop::ScreenWallpaper> {
        let (Some(paths), Some(layout)) = (self.wallpaper.as_ref(), self.layout.as_ref()) else {
            return Vec::new();
        };
        // A foreign layout describes someone else's desktop: nothing here is ours to paint.
        if layout.is_virtual() {
            return Vec::new();
        }
        let all = wallpaper_settings::load(&paths.settings);
        let Some(settings) = all.get(&layout.id).filter(|s| s.has_content()) else {
            return Vec::new();
        };
        crate::wallpaper_job::screens(layout, settings, &paths.slices).unwrap_or_else(|error| {
            eprintln!("[lbm-agent] wallpaper: {error}");
            Vec::new()
        })
    }
    fn saved_wallpaper_job(&self) -> Option<crate::wallpaper_job::Job> {
        let paths = self.wallpaper.as_ref()?;
        let layout = self.layout.as_ref()?;
        if layout.is_virtual() {
            return None;
        }
        let settings = wallpaper_settings::load(&paths.settings).remove(&layout.id)?;
        if !settings.has_content() {
            return None;
        }
        Some(crate::wallpaper_job::Job {
            layout: layout.clone(),
            settings,
            store: paths.settings.clone(),
            images: paths.slices.clone(),
        })
    }
    fn wallpaper_settings(&mut self, id: &str) -> Result<LayoutWallpaperSettings, String> {
        self.editable(id)?;
        let paths = self
            .wallpaper
            .as_ref()
            .ok_or("this agent keeps no wallpaper")?;
        Ok(wallpaper_settings::load_checked(&paths.settings)
            .map_err(|e| e.to_string())?
            .remove(id)
            .unwrap_or_default())
    }
    fn wallpaper_job(
        &mut self,
        id: &str,
        settings: LayoutWallpaperSettings,
    ) -> Result<crate::wallpaper_job::Job, String> {
        self.editable(id)?;
        let paths = self
            .wallpaper
            .as_ref()
            .ok_or("this agent keeps no wallpaper")?;
        Ok(crate::wallpaper_job::Job {
            layout: self.layout.as_ref().ok_or("No layout")?.clone(),
            settings,
            store: paths.settings.clone(),
            images: paths.slices.clone(),
        })
    }

    fn save_wallpaper(
        &mut self,
        layout_id: &str,
        settings: LayoutWallpaperSettings,
    ) -> Result<Vec<crate::desktop::ScreenWallpaper>, String> {
        let Some(paths) = self.wallpaper.clone() else {
            return Err("this agent keeps no wallpaper".to_owned());
        };
        // The same rule as an edit: the settings are keyed by layout, and a frontend
        // whose displays have changed under it must not write over the new one.
        self.editable(layout_id)?;
        crate::wallpaper_cache::save_settings(&paths.settings, layout_id, settings)
            .map_err(|error| format!("the wallpaper settings could not be written: {error}"))?;
        Ok(self.wallpaper())
    }

    fn zones(&self) -> Option<(String, bool)> {
        self.preview
            .as_ref()
            .or(self.layout.as_ref())
            .map(|l| (compute_zones(l).serialize(), l.is_virtual()))
    }

    fn desktop(&self) -> Option<lbm_ipc::protocol::Desktop> {
        let bounds = local_desktop(self.preview.as_ref().or(self.layout.as_ref())?)?;
        // Truncated the way the zones' own pixel rectangles are written to the wire,
        // so the two describe the same grid.
        Some(lbm_ipc::protocol::Desktop {
            left: bounds.left() as i32,
            top: bounds.top() as i32,
            width: bounds.width() as i32,
            height: bounds.height() as i32,
        })
    }

    fn save_enabled(&mut self) -> io::Result<()> {
        match &self.layout {
            Some(layout) => self.persistence.save_enabled(layout).map(|_| ()),
            None => Ok(()),
        }
    }

    fn save_layout(&mut self) -> io::Result<()> {
        match &mut self.layout {
            Some(layout) => self.persistence.save(layout).map(|_| ()),
            None => Ok(()),
        }
    }

    fn layout_id(&self) -> Option<String> {
        self.layout.as_ref().map(|l| l.id.clone())
    }

    fn edit(&mut self, layout_id: &str, document: &LayoutDocument) -> Result<(), String> {
        document.apply(self.editable_by(layout_id, document)?);
        Ok(())
    }

    fn probe_zones(
        &mut self,
        layout_id: &str,
        document: &LayoutDocument,
    ) -> Result<String, String> {
        let mut copy = self.editable_by(layout_id, document)?.clone();
        document.apply(&mut copy);
        Ok(compute_zones(&copy).serialize())
    }

    fn display_outputs(&mut self) -> Result<Job<lbm_ipc::displays::Outputs>, String> {
        match self.discovery {
            Discovery::Linux(_) | Discovery::LinuxNow => {
                let backend = self
                    .discovery
                    .backend()
                    .ok_or_else(|| "No display backend answers.".to_owned())?;
                Ok(Box::new(move || {
                    backend
                        .connected_outputs()
                        .map(|live| crate::displays::outputs(backend, live))
                }))
            }
            #[cfg(windows)]
            Discovery::Windows => Ok(Box::new(|| {
                lbm_display::windows::topology::connected_outputs()
                    .and_then(crate::displays::windows)
            })),
            _ => Err("Monitor actions are not available on this display backend.".into()),
        }
    }

    fn change_output(
        &mut self,
        connector: &str,
        change: lbm_ipc::displays::Change,
        signature: &str,
    ) -> Result<Job<lbm_ipc::displays::Outputs>, String> {
        let (connector, signature) = (connector.to_owned(), signature.to_owned());
        match self.discovery {
            Discovery::Linux(_) | Discovery::LinuxNow => {
                use lbm_display::linux::topology::{self, Change};
                // The backend that answers now, read off the event loop — never the last
                // one that did: KScreen back, the XRandR connector names are not its
                // (#849 review).
                let fresh = self.discovery.fresh_probe();
                let last = self.discovery.backend();
                let action = match change {
                    lbm_ipc::displays::Change::Primary => Change::Primary,
                    lbm_ipc::displays::Change::Attach => Change::Attach,
                    lbm_ipc::displays::Change::Detach => Change::Detach,
                };
                Ok(Box::new(move || {
                    let answering = match fresh {
                        Some(fresh) => fresh().and_then(|(backend, _)| backend),
                        None => last,
                    };
                    let backend =
                        topology::action_backend(answering, lbm_display::linux::Backend::detect())?;
                    topology::change_checked(backend, action, &connector, &signature)
                        .map(|live| crate::displays::outputs(backend, live))
                }))
            }
            #[cfg(windows)]
            Discovery::Windows => {
                use lbm_display::windows::topology::{self, Change};
                let action = match change {
                    lbm_ipc::displays::Change::Primary => Change::Primary,
                    lbm_ipc::displays::Change::Attach => Change::Attach,
                    lbm_ipc::displays::Change::Detach => Change::Detach,
                };
                Ok(Box::new(move || {
                    topology::change_checked(action, &connector, &signature)
                        .and_then(crate::displays::windows)
                }))
            }
            _ => Err("Monitor actions are not available on this display backend.".into()),
        }
    }

    fn change_output_now(
        &mut self,
        connector: &str,
        change: lbm_ipc::displays::Change,
    ) -> Result<Job<lbm_ipc::displays::Outputs>, String> {
        let connector = connector.to_owned();
        match self.discovery {
            Discovery::Linux(_) | Discovery::LinuxNow => {
                use lbm_display::linux::topology::{self, Change};
                let fresh = self.discovery.fresh_probe();
                let last = self.discovery.backend();
                let action = match change {
                    lbm_ipc::displays::Change::Primary => Change::Primary,
                    lbm_ipc::displays::Change::Attach => Change::Attach,
                    lbm_ipc::displays::Change::Detach => Change::Detach,
                };
                Ok(Box::new(move || {
                    let answering = match fresh {
                        Some(fresh) => fresh().and_then(|(backend, _)| backend),
                        None => last,
                    };
                    let backend =
                        topology::action_backend(answering, lbm_display::linux::Backend::detect())?;
                    // The signature the outputs' list would give now.
                    let signature =
                        crate::displays::outputs(backend, backend.connected_outputs()?).signature;
                    topology::change_checked(backend, action, &connector, &signature)
                        .map(|live| crate::displays::outputs(backend, live))
                }))
            }
            #[cfg(windows)]
            Discovery::Windows => {
                use lbm_display::windows::topology::{self, Change};
                let action = match change {
                    lbm_ipc::displays::Change::Primary => Change::Primary,
                    lbm_ipc::displays::Change::Attach => Change::Attach,
                    lbm_ipc::displays::Change::Detach => Change::Detach,
                };
                Ok(Box::new(move || {
                    let signature = topology::connected_outputs()?.signature();
                    topology::change_checked(action, &connector, &signature)
                        .and_then(crate::displays::windows)
                }))
            }
            _ => Err("Monitor actions are not available on this display backend.".into()),
        }
    }

    fn fresh_probe(&self) -> Option<crate::discovery::FreshProbe> {
        self.discovery.fresh_probe()
    }

    fn fresh_report(&mut self, report: Option<lbm_display::linux::Report>) {
        self.fresh = Some(report);
    }

    /// Save the edit, then move the screens to match it.
    ///
    /// **Saved first, and the C# says why**: the system change triggers a rebuild that
    /// re-imports the system layout and then loads the saved one, so the physical layout
    /// the user just applied survives only if it was written down first.
    ///
    /// `before_apply` is where the engine's 1px gaps are closed. `lbm-display` cannot do
    /// it — the gap guard is the agent's (D7) and a frontend must not link the agent —
    /// which is the whole reason this request exists rather than the frontend applying
    /// for itself. Restoring deletes the journal, so the old positions can never be
    /// "restored" over the ones applied here; an engine still running re-gaps the new
    /// topology on the rebuild that follows.
    #[cfg(target_os = "linux")]
    fn apply_topology(
        &mut self,
        layout_id: &str,
        document: &LayoutDocument,
        adjust_scale: bool,
        how: lbm_display::linux::topology::How,
    ) -> Result<Job<Applied>, String> {
        use lbm_display::linux::topology::How;
        let dry = how == How::DryRun;
        // On a copy: adopted only once the displays are found to be those it was made
        // for, and never for a dry run — a refused change must not leave its geometry in
        // the layout a later Start runs (#849 review).
        let mut edited = positions_from(self.editable_by(layout_id, document)?, document);
        let wanted: Vec<lbm_display::linux::topology::Wanted> = {
            let layout = &edited;
            layout
                .compute_pixel_locations_from_physical(adjust_scale)
                .into_iter()
                .filter_map(|(source_id, placement)| {
                    // The connector is what both tools name an output by, and what the
                    // Linux factory puts in `interface_path` (`linux.rs`, `AddMonitor`).
                    let connector = layout.source(&source_id)?.source.interface_path.clone()?;
                    Some(lbm_display::linux::topology::Wanted {
                        connector,
                        x: placement.pixel_bounds.left(),
                        y: placement.pixel_bounds.top(),
                        scale: placement.scale,
                    })
                })
                .collect()
        };
        if wanted.is_empty() {
            return Err("no attached screen to place".to_owned());
        }

        // The outputs as a fresh report gives them, read off the event loop before this
        // was handled ([`AgentWorld::fresh_probe`]) — never the last report there is,
        // which may be of outputs gone since (#849 review: a dry run "succeeded" placing
        // DP-42, replaced by HDMI-9 a moment before). None in time: nothing is decided.
        let Some((backend, outputs)) = self.take_fresh() else {
            return Err("the displays did not answer in time; apply again".to_owned());
        };
        // The backend that answers now, never one detected once: a world over described
        // or fallback outputs — every test's — has none, no compositor to move, and
        // detecting one here would hand it the developer's real outputs.
        let Some(backend) = backend else {
            return Err("no display backend to apply through".to_owned());
        };
        // **Checked before anything is written.** The connectors are the layout's, named
        // by the backend that answered when it was made; the commands are the one's that
        // answers now. Another backend, an output it no longer reports, or any other
        // change since the layout was made of its report, and the commands would move
        // what is not there, or place what the layout no longer describes — after the
        // profile was saved for it (#849 review). The layout is made again; the user
        // applies once it is.
        let current = self
            .discovery
            .signature_and_panels(Some(&crate::discovery::Reading::from((
                Some(backend),
                outputs.clone(),
            ))));
        if targets_moved(self.adopted.report.0, backend, outputs.as_deref(), &wanted)
            || self.adopted_signature.as_ref() != Some(&current)
        {
            self.stale_displays = true;
            return Err(
                "the displays changed since this layout was made; it is being made again, apply once it is"
                    .to_owned(),
            );
        }
        // **A dry run does not save either.** The save is not a detail of applying, it
        // is a write to the user's profile — and a preview that rewrote the thing it was
        // previewing would be the worst kind of surprise. The edit stays on this agent's
        // in-memory copy, exactly as `edit` leaves it.
        if !dry {
            self.persistence
                .save(&mut edited)
                .map_err(|e| e.to_string())?;
            self.layout = Some(edited);
        }

        // Carried out off the event loop, from the outputs checked above. The gaps'
        // journal is KScreen's: positions another backend gives — other connector names,
        // other coordinates — never consume or clear it (#849 review: a real Apply
        // through XRandR deleted it). It stays for the next stop.
        let gaps = self
            .gaps
            .clone()
            .filter(|_| backend == lbm_display::linux::Backend::KScreen);
        let now = outputs.unwrap_or_default();
        Ok(Box::new(move || {
            lbm_display::linux::topology::apply_from(backend, now, &wanted, how, |before| {
                let Some(gaps) = &gaps else {
                    return Vec::new();
                };
                // The gap guard's own writes go before everything else, so a dry run that
                // left them out would understate what pressing Apply does.
                //
                // **Two paths, and not out of laziness.** `restore` deletes the journal when
                // it succeeds; a dry run that called it with a runner that merely recorded
                // would report success and take the journal with it — leaving a gapped
                // topology nothing could put back. A "dry" that writes is not dry.
                if dry {
                    // One invocation, not one per argument: `restore` hands the whole list
                    // to a single `kscreen-doctor`, and nothing at all when it is empty.
                    let moves = gaps.would_restore(before);
                    return match moves.is_empty() {
                        true => Vec::new(),
                        false => vec![format!("kscreen-doctor {}", moves.join(" "))],
                    };
                }
                let mut said = Vec::new();
                gaps.restore(
                    before,
                    |args| {
                        said.push(format!("kscreen-doctor {}", args.join(" ")));
                        run_kscreen_doctor(args)
                    },
                    || backend.query().ok(),
                );
                said
            })
            .map(|applied| Applied::Done(applied.commands))
        }))
    }

    fn take_stale_displays(&mut self) -> bool {
        std::mem::take(&mut self.stale_displays)
    }

    fn topology_requires_stopped_engine(&self) -> bool {
        #[cfg(windows)]
        {
            matches!(self.discovery, Discovery::Windows)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    #[cfg(windows)]
    fn apply_topology(
        &mut self,
        layout_id: &str,
        document: &LayoutDocument,
        adjust_scale: bool,
        how: lbm_display::linux::topology::How,
    ) -> Result<Job<Applied>, String> {
        use lbm_display::windows::topology::placement;
        if !matches!(self.discovery, Discovery::Windows) {
            return Err("This discovery backend cannot change Windows display positions.".into());
        }
        let (_, wanted) = crate::windows_topology::prepare(
            self.editable_by(layout_id, document)?,
            document,
            adjust_scale,
        )?;
        let dry = how == lbm_display::linux::topology::How::DryRun;
        let (layout_id, document) = (layout_id.to_owned(), Box::new(document.clone()));
        // Off the event loop: the plan is validated by the driver (#849 review). Checked
        // first as a dry run, which writes nothing; the layout is then saved and adopted
        // on the loop ([`AgentWorld::commit_topology`]), and the placements carried out
        // — checked again, the displays may have changed meanwhile.
        Ok(Box::new(move || {
            let checked = placement::apply(&wanted, true, || Ok(()))?;
            if dry {
                return Ok(Applied::Done(checked));
            }
            Ok(Applied::SaveThen {
                layout_id,
                document,
                apply: Box::new(move || placement::apply(&wanted, false, || Ok(()))),
            })
        }))
    }

    #[cfg(windows)]
    fn commit_topology(
        &mut self,
        layout_id: &str,
        document: &LayoutDocument,
    ) -> Result<Box<Layout>, String> {
        let previous = self.editable_by(layout_id, document)?.clone();
        let (mut edited, _) = crate::windows_topology::prepare(&previous, document, false)?;
        self.persistence
            .save(&mut edited)
            .map_err(|e| e.to_string())?;
        // The display notification that follows reloads this saved physical layout.
        self.layout = Some(edited);
        Ok(Box::new(previous))
    }

    fn roll_back_topology(&mut self, previous: Box<Layout>) {
        let Some(current) = self.layout.as_ref().filter(|l| l.id == previous.id) else {
            return;
        };
        let mut back = *previous;
        back.options = current.options.clone();
        if let Err(error) = self.persistence.save(&mut back) {
            eprintln!("[lbm-agent] could not put the layout back: {error}");
        }
        self.layout = Some(back);
    }

    fn displays_read(&self) -> bool {
        self.layout.is_some()
    }

    fn outputs_signature(&self) -> Option<String> {
        match &self.adopted.report {
            // The fallback layout of a read no backend answered is said too: a window
            // that reads a backend's outputs asks this agent to read again rather than
            // take the silence for an older agent's (#849 review).
            (backend, outputs)
                if self.layout.is_some()
                    && (outputs.is_some()
                        || (cfg!(target_os = "linux") && self.discovery.has_read())) =>
            {
                Some(lbm_display::linux::outputs_signature(
                    *backend,
                    outputs.as_deref(),
                ))
            }
            _ => None,
        }
    }

    fn set_preview(&mut self, layout_id: &str, document: &LayoutDocument) -> Result<(), String> {
        let mut preview = self.editable_by(layout_id, document)?.clone();
        document.apply(&mut preview);
        self.preview = Some(preview);
        Ok(())
    }

    fn save_options(
        &mut self,
        options: Option<&GlobalOptionsDto>,
        excluded: Option<&[String]>,
        load_at_startup: Option<bool>,
    ) -> Result<(), String> {
        let apply = |o: &mut LayoutOptions| {
            apply_global_options(o, options);
            if let Some(excluded) = excluded {
                o.excluded_list = excluded.to_vec();
            }
        };
        // The hook runs the preview while there is one: it must see the options too.
        if let Some(preview) = self.preview.as_mut() {
            preview.edit_options(apply);
        }
        let layout = self.layout.as_mut().ok_or("no layout yet")?;
        layout.edit_options(apply);
        // C# `UpdateSchedule`, after the options: StartElevated may come in the same
        // request. The option ends up as what the session will do; the rest is stored
        // whatever became of the autostart.
        let autostart = load_at_startup
            .map(|requested| self.persistence.set_load_at_startup(layout, requested));
        self.persistence
            .save_live(&layout.options)
            .map_err(|e| e.to_string())?;
        // Said as such: the rest is stored, and a frontend takes back the autostart
        // choice only (#849 review).
        autostart
            .unwrap_or(Ok(()))
            .map_err(|why| format!("{}{why}", lbm_ipc::options::AUTOSTART_NOT_SAVED))
    }

    fn app_options(&self) -> Option<(bool, bool)> {
        self.layout
            .as_ref()
            .map(|l| (l.options.load_at_startup, l.options.hide_tray_icon))
    }

    fn update_options(&self) -> Option<(bool, bool)> {
        self.layout
            .as_ref()
            .map(|l| (l.options.auto_update, l.options.include_beta_updates))
    }

    fn rescue_shortcut(&self) -> Option<String> {
        self.layout
            .as_ref()
            .map(|l| l.options.rescue_shortcut.clone())
    }

    fn bound_to_agent(&self) -> Option<bool> {
        self.layout.as_ref().map(|l| l.options.bound_to_agent)
    }

    fn excluded(&self) -> Option<Vec<String>> {
        self.layout
            .as_ref()
            .map(|l| l.options.excluded_list.clone())
    }

    /// Only over KScreen, whose journal it is; off the event loop, on the positions
    /// KScreen gives then — never its last report, which may be of outputs moved since
    /// (#849 review: x=1921 asked of an output gone to x=2200). Positions not read: no
    /// gap opened, none journaled.
    fn engine_prologue(&mut self, still_wanted: StillWanted) -> Option<GapJob> {
        let gaps = self.gaps.clone().filter(|g| g.needed())?;
        if self.discovery.report().0 != Some(lbm_display::linux::Backend::KScreen) {
            return None;
        }
        let read = self.discovery.kscreen_reader()?;
        Some(Box::new(move || match read() {
            Some(_) if !still_wanted() => false,
            Some(outputs) => gaps.apply(&outputs, run_kscreen_doctor),
            None => {
                eprintln!("[lbm-agent] the outputs' positions could not be read: no gap opened");
                false
            }
        }))
    }

    fn restore_after_engine(&mut self) -> Option<GapJob> {
        self.gap_restore()
    }

    fn recover_stale(&mut self) -> Option<GapJob> {
        self.gap_restore()
    }
}

/// Whether another monitor of `layout` reports one of the inputs of `monitor`'s panel
/// (its panel keys, [`Layout::input_keys`]): the choice to keep the inputs apart,
/// stored under those keys, would split that one too.
fn ambiguous_panel(layout: &Layout, monitor: &lbm_layout::model::Monitor) -> bool {
    let keys = layout.input_keys(monitor);
    layout
        .monitors()
        .iter()
        .any(|m| m.id != monitor.id && layout.input_keys(m).iter().any(|key| keys.contains(key)))
}

/// Merges the remotes' screens into a layout holding this machine's, and gives it the
/// id of the whole set. Nothing at all without remotes: the id is then the one
/// `populate` computed, and a machine alone builds exactly what it always has.
fn merge_remotes(layout: &mut Layout, remotes: &[RemoteScreens]) {
    if remotes.is_empty() {
        return;
    }
    let machines: Vec<(&str, &str, &[lbm_ipc::peer::PeerDisplay])> = remotes
        .iter()
        .map(|r| (r.machine_id.as_str(), r.name.as_str(), &r.displays[..]))
        .collect();
    lbm_display::peer::merge_peers(layout, &machines);
    layout.id = layout.compute_id();
}

/// The monitor of `layout` that this machine reports to a master as `display`
/// (`peers::local`): its id on Linux, where the report uses the layout's ids, and its
/// device id on Windows, where it uses the device tree's. Only a monitor with a source
/// of this machine's is one.
fn display_monitor(layout: &Layout, display: &str) -> Option<String> {
    let local = |m: &&lbm_layout::model::Monitor| {
        m.sources
            .iter()
            .any(|s| layout.source(s).is_some_and(|s| s.source.is_local()))
    };
    let monitors = layout.monitors();
    monitors
        .iter()
        .filter(local)
        .find(|m| m.id == display)
        .or_else(|| {
            monitors
                .iter()
                .filter(local)
                .find(|m| m.device_id.as_deref() == Some(display))
        })
        .map(|m| m.id.clone())
}

/// This machine's desktop, in its pixels: what the hook's absolute pointing device
/// spans, so the remote screens never take part.
///
/// A shared panel showing another machine is still an output of this desktop (the
/// compositor does not know the panel looks elsewhere), so its local source counts
/// although it is not the one shown. Without remotes, exactly
/// [`Layout::desktop_pixel_bounds`].
///
/// With remotes and no output here (every panel of this machine switched to another),
/// an empty rectangle at the origin rather than nothing: the hook keeps the last
/// desktop it was told of when told of none, and the remote zones, which start right
/// of this desktop, would then lie inside that stale one and be taken for this
/// machine's (#849 review). An empty desktop holds no point: whatever the pointer is
/// over is another machine's.
fn local_desktop(layout: &Layout) -> Option<lbm_layout::geo::Rect> {
    if layout.hosts().is_empty() {
        return layout.desktop_pixel_bounds();
    }
    let local = layout
        .sources()
        .filter(|s| s.source.is_local() && s.source.attached_to_desktop)
        .filter(|s| {
            layout.monitor(&s.monitor).is_some_and(|m| {
                m.active_source.as_deref() == Some(s.source.id.as_str())
                    || !layout.shows_local_source(m)
            })
        })
        .map(|s| s.source.in_pixel.bounds())
        .reduce(|a, b| {
            // Min/max, not `Rect::union`: see `desktop_pixel_bounds`.
            let left = a.left().min(b.left());
            let top = a.top().min(b.top());
            lbm_layout::geo::Rect::new(
                left,
                top,
                a.right().max(b.right()) - left,
                a.bottom().max(b.bottom()) - top,
            )
        });
    Some(local.unwrap_or_default())
}

/// Starting with the session: the XDG autostart entry (Linux), the scheduled task
/// (Windows).
pub trait SessionStart: Send + Sync + std::fmt::Debug {
    /// Whether the session starts the agent (C#: `IsAutostartScheduled`). On Windows, a
    /// task whose program is gone is pointed back at this agent on the way, or answered
    /// `false` when it cannot be ([`crate::schtask`]).
    fn scheduled(&self) -> bool;
    /// Aligns it on the options (C#: `SetAutostart`).
    fn schedule(&self, enabled: bool, elevated: bool) -> io::Result<()>;
}

impl SessionStart for XdgAutostart {
    fn scheduled(&self) -> bool {
        self.is_scheduled()
    }

    /// Elevation is Windows' business.
    fn schedule(&self, enabled: bool, _elevated: bool) -> io::Result<()> {
        self.set(enabled)
    }
}

#[cfg(windows)]
impl SessionStart for crate::schtask::ScheduledTask {
    fn scheduled(&self) -> bool {
        self.is_scheduled()
    }

    fn schedule(&self, enabled: bool, elevated: bool) -> io::Result<()> {
        self.set(enabled, elevated)
    }
}

/// The persistence platform hooks on this machine: elevation (root / administrator), and
/// starting with the session ([`SessionStart`]); none without one.
#[derive(Debug, Default)]
pub struct Platform {
    autostart: Option<Box<dyn SessionStart>>,
}

impl Platform {
    /// Starting with the session through `autostart`.
    pub fn with_autostart(autostart: impl SessionStart + 'static) -> Self {
        Platform {
            autostart: Some(Box::new(autostart)),
        }
    }
}

impl PersistencePlatform for Platform {
    #[cfg(unix)]
    fn is_elevated(&self) -> bool {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    #[cfg(windows)]
    fn is_elevated(&self) -> bool {
        crate::winpipe::is_elevated()
    }

    fn is_autostart_scheduled(&self, _layout: &Layout) -> bool {
        self.autostart.as_ref().is_some_and(|a| a.scheduled())
    }

    /// Every save aligns it (C#: `SetAutostart`). Without a way to start with the
    /// session, asking for one is the error.
    fn set_autostart(&self, _layout: &Layout, enabled: bool, elevated: bool) -> io::Result<()> {
        match &self.autostart {
            Some(autostart) => autostart.schedule(enabled, elevated),
            None if enabled => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this agent has no session autostart",
            )),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use lbm_layout::linux::{add_monitor, LinuxMonitor};
    use lbm_layout::model::{Layout, LayoutOptions};
    use lbm_layout::remote::{merge_remote, RemoteMonitor};

    use super::{display_monitor, local_desktop};

    /// A layout made through KScreen, applied while only xrandr answers with outputs
    /// named otherwise: the targets are stale, and nothing is saved nor run (#849
    /// review). The same backend reporting every connector is not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_topology_change_through_another_backend_or_to_a_gone_output_is_stale() {
        use lbm_display::linux::topology::Wanted;
        use lbm_display::linux::Backend;
        let output = |name: &str| LinuxMonitor {
            connector_name: name.to_owned(),
            ..LinuxMonitor::fallback()
        };
        let wanted = [Wanted {
            connector: "KDE-panel".to_owned(),
            x: 0.0,
            y: 0.0,
            scale: None,
        }];
        let kde = [output("KDE-panel")];
        let x = [output("DP-1")];
        assert!(!super::targets_moved(
            Some(Backend::KScreen),
            Backend::KScreen,
            Some(&kde),
            &wanted
        ));
        assert!(super::targets_moved(
            Some(Backend::KScreen),
            Backend::XRandR,
            Some(&kde),
            &wanted
        ));
        assert!(super::targets_moved(
            Some(Backend::KScreen),
            Backend::KScreen,
            Some(&x),
            &wanted
        ));
        assert!(super::targets_moved(
            Some(Backend::KScreen),
            Backend::KScreen,
            None,
            &wanted
        ));
        assert!(super::targets_moved(
            None,
            Backend::KScreen,
            Some(&kde),
            &wanted
        ));
        // Reported, but turned off since: no target (#849 review).
        let off = [LinuxMonitor {
            enabled: false,
            ..output("KDE-panel")
        }];
        assert!(super::targets_moved(
            Some(Backend::KScreen),
            Backend::KScreen,
            Some(&off),
            &wanted
        ));
    }

    #[test]
    fn a_reported_display_is_found_by_its_id_or_its_device_id_and_only_among_this_machines() {
        let mut layout = Layout::new(LayoutOptions::default());
        add_monitor(&mut layout, &LinuxMonitor::fallback());
        // Windows reports a monitor by its device id, which the layout keeps apart from
        // its own id.
        let id = layout.monitors()[0].id.clone();
        let mut monitor = layout.monitors()[0].clone();
        monitor.device_id = Some(r"MONITOR\DEL4065\{4d36e96e}\0003".into());
        layout.add_or_update_monitor(monitor);
        assert_eq!(display_monitor(&layout, &id), Some(id.clone()));
        assert_eq!(
            display_monitor(&layout, r"MONITOR\DEL4065\{4d36e96e}\0003"),
            Some(id)
        );
        // A monitor of another machine is never one of this machine's displays.
        merge_remote(
            &mut layout,
            "a1b2c3d4e5f60718293a4b5c6d7e8f90",
            "laptop",
            &[RemoteMonitor {
                id: "HDMI-1".into(),
                connector: "HDMI-1".into(),
                width: 1920,
                height: 1080,
                scale: 1.0,
                attached: true,
                ..RemoteMonitor::default()
            }],
        );
        assert_eq!(display_monitor(&layout, "HDMI-1@a1b2c3d4"), None);
        assert_eq!(display_monitor(&layout, "HDMI-1"), None);
    }

    /// A master whose every output went to a remote: the hook is told this desktop is
    /// empty, not left with the last one it was told of, inside which the remote's
    /// zones would then lie (#849 review).
    #[test]
    fn without_an_output_here_the_desktop_is_empty_rather_than_unsaid() {
        let mut layout = Layout::new(LayoutOptions::default());
        merge_remote(
            &mut layout,
            "a1b2c3d4e5f60718293a4b5c6d7e8f90",
            "laptop",
            &[RemoteMonitor {
                id: "HDMI-1".into(),
                connector: "HDMI-1".into(),
                width: 2560,
                height: 1440,
                scale: 1.0,
                attached: true,
                ..RemoteMonitor::default()
            }],
        );
        let desktop = local_desktop(&layout).expect("said");
        assert_eq!((desktop.width(), desktop.height()), (0.0, 0.0));

        let mut alone = Layout::new(LayoutOptions::default());
        add_monitor(&mut alone, &LinuxMonitor::fallback());
        assert!(local_desktop(&alone).is_some_and(|d| d.width() > 0.0));
    }
}
