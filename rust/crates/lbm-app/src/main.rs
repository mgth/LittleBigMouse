//! The frontend's window: what `lbm-ui` draws, on a screen someone can look at.
//!
//! Everything up to now has been a library with no window — driven and asserted on
//! through the accessibility tree, which is how it can be tested at all on a Wayland
//! machine. That is worth keeping, so `lbm-ui` stays window-free and everything that
//! needs winit and a GL context lives here.
//!
//! The window starts a sibling agent when the normal session endpoint is absent,
//! then reconnects in the background. An explicit LBM_AGENT_ENDPOINT is connect-only.
//! All writes and mouse-engine ownership stay with the resident agent.
//!
//! The map reads options and the saved profile, so editing begins with the physical
//! arrangement the user saved. SaveLayout and SaveOptions go through the agent, the
//! only writer. Exclusions use the read-only reader, never the loader that seeds a
//! missing Excluded.txt. Display enumeration uses lbm-display and lbm-layout directly;
//! the frontend does not link or supervise the hook.

// A release build on Windows is a window, not a console program: launched from its
// shortcut it would otherwise open a console beside it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::path::PathBuf;

use lbm_app::client::{self, Message};
use lbm_icons::{Catalogue, Rgba};
use lbm_layout::geo::{Rect, Vector};
use lbm_layout::model::{Layout, LayoutOptions};
use lbm_ui::map::MapMonitor;
use lbm_ui::{drag, frame, list, map};

type DisplayReports = HashMap<String, Vec<(String, String)>>;

/// One monitor, owned, because `MapMonitor` borrows.
struct Screen {
    id: String,
    /// The zone report names display sources, not physical monitor ids.
    source_id: String,
    name: String,
    logo: Option<PathBuf>,
    mm_outside: Rect,
    mm_content: Rect,
    /// The source's rectangle in cursor pixels — `ActiveSource.Source.InPixel.Bounds`,
    /// which is what the thumbnail is cut to.
    pixels: Rect,
    /// What the chosen view mode writes inside this screen. Built with the screens, so
    /// the rows and the rectangles are read off one layout and cannot drift apart.
    details: Vec<(&'static str, String)>,
}

/// Which report of this machine's outputs a read of the displays was made of: its number
/// (`lbm_display::linux::report_numbered`, 0 when there is none, and on Windows) and its
/// outputs' signature (`lbm_display::linux::backend_signature`, `None` on Windows and
/// when no backend answered).
#[derive(Clone, Debug, Default)]
struct Read {
    number: u64,
    outputs: Option<String>,
}

/// Why a layout or a setting is not sent to the agent running ([`App::refused_by_old_agent`],
/// [`App::send_pending_options`]).
const AGENT_STORE_UNSAID: &str = "The LittleBigMouse agent running does not say where it keeps \
     its settings, or keeps them elsewhere than this window read them: nothing was sent. Quit \
     it from its tray icon and start LittleBigMouse again.";

/// Background results. Screens arrive before the wallpaper decoding completes.
enum Found {
    /// A report of this machine's outputs differs from the one before it
    /// (`lbm_display::linux::on_report_changed`): what the layout was read from may be
    /// out of date, and the displays are read again — the window's read included, which
    /// a report coming later than it would otherwise leave as it was (#849 review: the
    /// window kept xrandr's 1920 logical pixels while KScreen reported 1280). Linux
    /// only: Windows reads its device tree at each read.
    ///
    /// With the report's number: a read that took it, or a later one, already has the
    /// change — the reload the user asked for included, which is not read twice for the
    /// report it asked for (#849 review).
    #[cfg_attr(windows, allow(dead_code))]
    ReportChanged(u64),
    /// The detected layout; the window derives its frames in the current view mode.
    Displays {
        generation: u64,
        layout: Box<Layout>,
        reports: DisplayReports,
        /// The model sizes before the stored profile was applied.
        detected: lbm_app::properties::Detected,
        /// `None` when `Excluded.txt` does not exist yet.
        excluded: Option<Vec<String>>,
        /// The agent configuration it was read from ([`lbm_app::refresh::store_key`]).
        store: String,
        /// Which report of this machine's outputs it was made of ([`Read`]).
        read: Read,
    },
    /// Something the agent said.
    Session(lbm_app::session::Event),
    DetectionFailed {
        generation: u64,
    },
    WallpaperFile {
        choice: Box<lbm_app::wallpaper_editor::FileChoice>,
        result: lbm_app::image_picker::Selection,
    },
    WallpaperPreview {
        generation: u64,
        document: Box<lbm_store::LayoutDocument>,
        result: Result<WallpaperPreview, String>,
    },
}

struct WallpaperPreview {
    screens: Vec<lbm_wallpaper::render::Painted>,
    panorama: Option<(String, lbm_layout::geo::Size, image::RgbaImage)>,
}

/// A screen in hand: which one, and how far the pointer has taken it.
///
/// `by` is in points and covers the whole gesture, press to now — the map turns it into
/// millimetres, because the conversion is the map's ratio and only the map knows it.
struct Drag {
    id: String,
    by: egui::Vec2,
}

/// What the pointer did to the map, in a form that no longer borrows the screens.
///
/// The views hand back a `&str` into `self.screens`, and every one of these answers ends
/// in changing `self` — so the borrow has to be given up in between.
enum Did {
    Clicked(String),
    Dragged { id: String, by: egui::Vec2 },
    Dropped { id: String },
}

/// Which view the window is showing — `MainViewModel.ViewList`, a toggle of its own and
/// not one of the plugin-contributed view modes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Map,
    List,
}

struct App {
    /// Not yet arrived. Finding the displays runs `kscreen-doctor` — a **subprocess** —
    /// and the architecture note this crate was written against says effects never run
    /// on the UI thread. It takes 77 ms here, which is not a stall, but the thread is
    /// what the agent connection will need and it is better exercised now than invented
    /// later.
    arriving: Option<std::sync::mpsc::Receiver<Found>>,
    found: std::sync::mpsc::Sender<Found>,
    _session: Option<lbm_app::session::Session>,
    instance: Option<lbm_app::instance::Inbox>,
    replacement_draft: Option<serde_json::Value>,
    /// Drafts kept on disk, read at start: a replacement that never opened left them
    /// there, or they were made over another configuration (#859 review).
    kept_drafts: Vec<serde_json::Value>,
    drafts: Option<lbm_app::instance::Drafts>,
    /// What became of the drafts kept on disk, when it is worth saying.
    draft_note: Option<String>,
    /// The drafts still pending were mentioned once: not again at every read.
    pending_drafts_told: bool,
    /// The agent configuration the layout and the options shown were read from
    /// ([`lbm_app::refresh::store_key`]): what an edit of them is made over, and what a
    /// queued write and a draft handed to a replacement window carry (#849 review).
    read_from: Option<String>,
    refresh: lbm_app::refresh::Refresh,
    detecting: Option<u64>,
    /// The number of the report the layout shown was read from, and of the latest
    /// report said to differ ([`Found::ReportChanged`]): a change newer than the read
    /// reads the displays again, once that read is in.
    report_read: u64,
    report_newer: u64,
    /// The user chose to discard the held edit and reload: carried until a read is
    /// taken — through the wait for the agent's rebuild after the machines changed, and
    /// through a read refused while the agent settles, made again without asking a
    /// second time (#849 review).
    discard_requested: bool,
    /// When the agent was last asked to read the displays again, its layout made of
    /// other outputs than this window's read.
    asked_agent_to_read: Option<std::time::Instant>,
    retry_display_at: std::time::Instant,
    display_error: Option<String>,
    /// Everything the agent has said, and the requests still out.
    agent: lbm_app::conversation::Conversation,
    probe: lbm_app::probe::Probe,
    show_probe: bool,
    outputs: lbm_app::displays::Displays,
    vcp: lbm_app::vcp::Controller,
    remote: lbm_app::remote::Controller,
    test_patterns: lbm_app::patterns::Controller,
    pattern_strip: lbm_ui::patterns::Strip,
    /// The layout the screens were read off, kept so that the window can edit it.
    ///
    /// **In memory only, and this window writes no file.** A drag changes this copy and
    /// nothing else; what makes an edit last is `SaveLayout`, which hands it to the agent
    /// — the only writer. Whether there is anything to hand over is [`App::saved`].
    layout: Option<Box<Layout>>,
    /// The document this window loaded, or last saved — what Save and Undo compare
    /// against. See [`lbm_app::saved`] for why it is not the store.
    saved: Option<lbm_app::saved::Reference>,
    screens: Vec<Screen>,
    reports: DisplayReports,
    /// The model sizes as detected, which the size editor must not contradict while the
    /// agent predates `IntrinsicSize`.
    detected: lbm_app::properties::Detected,
    /// The connected agent announced `IntrinsicSize`: a size may cross the detected shape.
    agent_keeps_intrinsic_size: bool,
    /// The agent can be asked to read the displays again without rebuilding
    /// (capability `ReadDisplays`).
    agent_reads_on_request: bool,
    /// Whether the agent detaches the machines a shared panel does not show
    /// (capability `DetachWhenHidden`): the choice is hidden otherwise.
    agent_detaches_hidden: bool,
    /// The connected agent announced `SeparateInputs`: it builds a layout with other
    /// machines by the rules this window builds it by (the panel memory, the fallback
    /// output). One that predates them builds another, which no read here can match.
    agent_merges_as_here: bool,
    /// The read generation ([`lbm_app::refresh::Refresh::generation`]) whose layout had
    /// a half of a panel kept apart (`~apart`): it follows rules an agent that predates
    /// them does not know, multi-PC mode or not. Only for the displays read then: once
    /// the agent's state says they changed, a read says again whether a half is made
    /// (#849 review: replacing the panel kept the window refusing to read).
    split_here: Option<u64>,
    /// The multi-PC mode: what the agent says about the other machines, and the remote
    /// screens the layout is built with.
    machines: lbm_app::machines::Controller,
    /// A shared panel's switch, while the agent has not answered it.
    switching: Option<lbm_app::machines::Switch>,
    /// `SetDetachWhenHidden` in flight: its id, the panel and the choice.
    detaching: Option<(u64, String, bool)>,
    /// What became of the last switch, or of the last change of its option, when it is worth
    /// saying: the panel and the words.
    switch_note: Option<(String, String)>,
    /// The attempts whose given-back source this window has seen, by monitor: each is
    /// given back once, not every time the panel shows that source again (#870 review).
    /// Kept across reconnections: an agent still running says its failures again, and
    /// a restarted one is told apart by its run.
    given_back_seen: HashMap<String, (Option<u64>, Option<u64>)>,
    /// A `SetInputsSeparate` the agent has not answered: its request id, and the
    /// monitor it was asked for.
    separating: Option<(u64, String)>,
    /// Why the agent refused the last `SetInputsSeparate`, and for which monitor: said
    /// beside that monitor's checkbox.
    separate_refused: Option<(String, String)>,
    /// The panel memory and the layout revision the agent's state said when a
    /// `SetInputsSeparate` was sent: until its state says another memory *and* another
    /// layout (the rebuild the change sets off), the change is not made yet, and the
    /// refresh is held ([`lbm_app::refresh::Refresh::hold`]) so that nothing is edited
    /// meanwhile.
    separate_from: Option<SeparateFrom>,
    /// The model sizes of each document in flight, by request id: what the agent holds
    /// once it answers it. An old agent compares the next document with those.
    held_pending: HashMap<u64, lbm_app::properties::Held>,
    property_error: Option<String>,
    resistance: lbm_ui::resistance::Editor,
    screen_overlay: lbm_overlay::Overlay,
    screen_input: lbm_app::screen_input::Controller,
    screen_overlay_mode: lbm_overlay::Mode,
    screen_overlay_error: Option<String>,
    next_screen_overlay: std::time::Instant,
    selected: Option<String>,
    /// The screen the pointer is holding, while it holds it.
    drag: Option<Drag>,
    /// The processes the engine stands aside for, once they have been read.
    ///
    /// `None` is **not** an empty list: it is "not read", and it is what keeps the window
    /// from offering exclusions it does not have to be removed, and from sending an empty
    /// list over the user's real one. See [`read_excluded`].
    excluded: Option<Vec<String>>,
    /// What the user is typing into the exclusion box.
    pattern: String,
    /// Whether the apply asks for the scales too. Remembered between openings of the
    /// menu, not across runs — it is a choice about this apply, not a setting.
    placement: lbm_ui::placement::Panel,
    topology_pending: Option<u64>,
    /// Whether the rescue recorder is waiting for a combination.
    recording: lbm_ui::shortcut::Recording,
    /// The document the agent was last given, as it went on the wire, and when.
    ///
    /// `None` means "unknown", which makes the next tick send whatever the layout is —
    /// `LiveLayoutUpdater.Forget`. The comparison is the gate that keeps a live preview
    /// from costing anything while nothing moves: an edit the agent cannot see (a value
    /// set back to itself) produces no request, and the agent is never made to swap a
    /// layout for an identical one.
    ///
    /// The C# has a cheaper gate in front of this one — a revision counter, so a still
    /// layout is one integer read. There is no such counter here and none is invented:
    /// building the document is a walk over owned data rather than a reactive graph, and
    /// at five times a second it does not show.
    previewed: Option<(String, std::time::Instant)>,
    /// The live preview sent last, until the agent answers it: refused because a display
    /// change held the displays, it is sent again once the interval is up (#849 review:
    /// Live stayed on with nothing sent).
    preview_pending: Option<u64>,
    view: View,
    settings_open: bool,
    pending_options: lbm_app::settings::PendingOptions,
    about_open: bool,
    settings_page: lbm_ui::options::Page,
    /// What every frame shows inside it — the mode bar's choice. See `lbm_ui::mode`.
    mode: lbm_ui::mode::Mode,
    icons: Catalogue,
    /// Uploaded logos, by icon path. Loaded once, on the frame that first needs one.
    textures: HashMap<String, egui::TextureHandle>,
    desktop_wallpaper: lbm_app::desktop_wallpaper::Watcher,
    desktop_textures: HashMap<String, egui::TextureHandle>,
    /// The remotes' wallpapers, as their agents drew them (multi-PC).
    remote_wallpapers: lbm_app::remote_wallpapers::RemoteWallpapers,
    /// The rulers sent to the remotes' screens while "Rulers on screens" is on.
    remote_rulers: lbm_app::remote_rulers::RemoteRulers,
    /// Gestures on the remotes' rulers, checked against what was sent there, waiting
    /// for the next frame to be acted on with this machine's own.
    remote_overlay_inputs: lbm_overlay::input::Gestures,
    /// Their textures, uploaded once per change, by `remote_wallpapers::key_of`.
    remote_textures: HashMap<String, egui::TextureHandle>,
    /// Uploaded editor previews, by screen id.
    wallpapers: HashMap<String, egui::TextureHandle>,
    wallpaper: lbm_app::wallpaper_editor::Editor,
    wallpaper_preview_requested: bool,
    panorama: Option<(String, lbm_layout::geo::Size, egui::TextureHandle)>,
    panorama_editor: lbm_ui::panorama::Editor,
    wallpaper_picking: bool,
    /// Where Browse was pressed (view, mode, screen), while its chooser is open. Checked
    /// on every pass: any departure retires the choice, even if the user comes back.
    wallpaper_choice_context: Option<(View, bool, lbm_ui::mode::Mode, Option<String>)>,
    picker_parent: lbm_app::image_picker::Parent,
    wallpaper_preview_busy: Option<u64>,
    /// What the bottom bar shows, from what the agent says.
    state: lbm_ui::State,
    /// What to ask the agent, when there is one to ask.
    requests: Option<lbm_app::session::Requests>,
    /// The id the next request will carry. The window's own counter — see [`Asks`].
    next_id: u64,
    /// Why there is nothing to ask, when there is not: a short reason for the bar and
    /// the endpoint it was looking for, which belongs in a tooltip and not across the
    /// top of the window.
    without_agent: Option<(String, String)>,
    /// The strip that says the hook came up on a fallback (`lbm_ui::backend`).
    degraded_input: DegradedInput,
}

/// What this window keeps of the fallback strip.
struct DegradedInput {
    /// Whether this desktop has a notification setting the strip can open
    /// (`lbm_app::notification_settings`). Asked once: it is a fact of the session.
    notification_settings: bool,
    /// The user asked not to be told again. Of this window, not a setting: the next
    /// one says it again, to whoever opens it.
    hidden: bool,
    /// Why the desktop's settings did not open, when they did not. Written from the
    /// thread that waits for the launcher, too: it may fail after it started.
    error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

/// Where the icons are.
///
/// `$LBM_ICONS` first, then a directory beside the executable, then — for a build run
/// out of the source tree — the Avalonia project's assets. **Where these files should
/// live once the frontend is packaged is not settled**: they are inside the C# UI
/// project, which phase 7 deletes.
fn icons_root() -> Option<PathBuf> {
    if let Some(from_env) = std::env::var_os("LBM_ICONS") {
        let path = PathBuf::from(from_env);
        if path.is_dir() {
            return Some(path);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(beside) = exe.parent().map(|d| d.join("icons")) {
            if beside.is_dir() {
                return Some(beside);
            }
        }
    }
    let in_tree = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("LittleBigMouse.Ui/LittleBigMouse.Ui.Avalonia/Assets");
    in_tree.is_dir().then_some(in_tree)
}

/// The displays now, as the agent's `Discovery` finds them — the same two calls, without
/// the agent — and the remote machines' screens the agent reported (`remotes`, empty
/// outside the multi-PC mode).
///
/// The layout comes back whole rather than reduced to its screens, because the window
/// keeps it: a drag writes a position into it and [`screens_of`] reads the result.
///
/// **The agent's order, always**: this machine's monitors, the remotes merged (with
/// remotes, [`lbm_app::machines::build`] on Windows), the id, the store, then the
/// placement. The layout id must be the one the agent computes over the same monitors;
/// a remote monitor never placed is put to the right of the others only once the store
/// has said where the rest are; and a monitor whose stored calibration changes its
/// width (a half of a panel kept apart) has its neighbours placed from that width, as
/// the agent places them. The store used to be read after the placement without
/// remotes, which put a neighbour of such a half 300 mm further than the agent did.
fn detect(
    remotes: &[lbm_app::machines::Remote],
    panels: Option<lbm_layout::model::PanelMemory>,
    config_dir: &std::path::Path,
) -> Option<(
    Box<Layout>,
    DisplayReports,
    lbm_app::properties::Detected,
    Read,
)> {
    let mut layout = Layout::new(LayoutOptions::default());
    #[cfg(windows)]
    let read = Read::default();
    // What the agent's merge reads too: the ids its shared panels had, the panels whose
    // inputs are kept apart. As the agent says it; read only, like the profile, from an
    // agent that does not say.
    layout.panels = panels.unwrap_or_else(|| read_panel_memory(config_dir));
    let mut reports = HashMap::new();
    // The model sizes before the store is applied, taken by the loader, which applies
    // it before the placement.
    #[cfg(windows)]
    let mut detected = None;

    #[cfg(windows)]
    let built = {
        match lbm_display::windows::discover() {
            Ok(tree) => {
                for monitor in tree.monitors() {
                    reports.insert(
                        monitor.id.clone(),
                        lbm_app::properties::report(&lbm_display::windows::display_json(
                            &tree, monitor,
                        )),
                    );
                }
                let monitors = tree.layout_input();
                if remotes.is_empty() {
                    // The store before the placement, as the agent loads it: a half of a
                    // panel kept apart has its own calibrated width, and placing its
                    // neighbours from the detected one left a gap the agent does not have.
                    lbm_layout::windows::populate(
                        &mut layout,
                        lbm_display::windows::thread_dpi_awareness(),
                        &monitors,
                        |layout| {
                            detected = Some(lbm_app::properties::Detected::of(layout));
                            read_stored(layout, config_dir);
                            Ok::<(), std::convert::Infallible>(())
                        },
                    )
                    .is_ok()
                } else {
                    // `windows::populate`'s first half, as it does it.
                    lbm_app::machines::build(
                        &mut layout,
                        |layout| {
                            layout.dpi_awareness = lbm_display::windows::thread_dpi_awareness();
                            for monitor in monitors.iter().filter(|m| !m.is_specialized) {
                                lbm_layout::windows::add_or_update_monitor_device(layout, monitor);
                            }
                        },
                        remotes,
                        |layout| {
                            detected = Some(lbm_app::properties::Detected::of(layout));
                            read_stored(layout, config_dir);
                        },
                    );
                    true
                }
            }
            Err(error) => {
                eprintln!("[lbm-app] display discovery failed: {error}");
                false
            }
        }
    };

    #[cfg(not(windows))]
    let (built, read) = {
        // The backend that answers now and its report, as the agent reads them
        // (`lbm_display::linux::report_fresh`): `None` when no backend answers or the
        // one that does fails, when this machine's screens are unknown and the fallback
        // output stands for them (`linux::reported_or_fallback`). This read is off the
        // window's thread, and waits for a fresh report as long as the tools' deadlines;
        // the last one there is past that. A later report that differs reads them again
        // (`Found::ReportChanged`).
        let (number, (backend, reported)) =
            lbm_display::linux::report_fresh_numbered(std::time::Duration::from_secs(12))
                .unwrap_or_else(lbm_display::linux::report_numbered);
        let read = Read {
            number,
            // No backend answered: said as the agent says it, so that the two agree on
            // the fallback, and disagree with a backend's outputs (#849 review).
            outputs: Some(lbm_display::linux::outputs_signature(
                backend,
                reported.as_deref(),
            )),
        };
        let outputs = reported.clone().unwrap_or_default();
        for output in &outputs {
            let mut report = lbm_display::linux::display_json(output);
            report["Discovery"] = serde_json::json!(backend.map(|b| b.name()));
            reports.insert(
                output.connector_name.clone(),
                lbm_app::properties::report(&report),
            );
        }
        (
            Some(build_linux(&mut layout, reported, remotes, config_dir)),
            read,
        )
    };
    #[cfg(not(windows))]
    let (built, detected) = (built.is_some(), built);

    if !built {
        return None;
    }
    let detected = match detected {
        Some(detected) => detected,
        None => {
            let detected = lbm_app::properties::Detected::of(&layout);
            read_stored(&mut layout, config_dir);
            detected
        }
    };
    let detected = detected.with_loaded(&layout);
    Some((Box::new(layout), reports, detected, read))
}

/// This machine's outputs as a backend reported them (`None` when none answered or the
/// one that did failed) and the remotes' screens, built into `layout` as the agent's
/// `populate_merged` builds them, with the store at `config_dir`: the model sizes as
/// detected, before the store applies.
///
/// The store before the placement, whether or not remotes are merged: a half of a panel
/// kept apart has its own calibrated width, and placing its neighbours from the
/// detected one left a gap the agent does not have. The fallback output when no source
/// is on a desktop once the remotes are merged, or when no backend answers
/// (`reported_or_fallback`, as the agent's `Discovery` does).
#[cfg(not(windows))]
fn build_linux(
    layout: &mut Layout,
    reported: Option<Vec<lbm_layout::linux::LinuxMonitor>>,
    remotes: &[lbm_app::machines::Remote],
    config_dir: &std::path::Path,
) -> lbm_app::properties::Detected {
    let outputs = lbm_layout::linux::reported_or_fallback(reported);
    let mut detected = None;
    let Ok(()) = lbm_layout::linux::populate_merged(
        layout,
        &outputs,
        |layout| lbm_app::machines::merge(layout, remotes),
        |layout| {
            detected = Some(lbm_app::properties::Detected::of(layout));
            read_stored(layout, config_dir);
            Ok::<(), std::convert::Infallible>(())
        },
    );
    detected.expect("populate_merged loads once")
}

/// The panel memory the agent keeps (`panels.json`), read: nothing when it cannot be.
fn read_panel_memory(config_dir: &std::path::Path) -> lbm_layout::model::PanelMemory {
    let store = lbm_store::JsonLayoutStore::new(config_dir);
    lbm_store::panel_memory::read(&store).unwrap_or_default()
}

/// The stored profile onto the layout in memory: the app-wide options, the layout's own
/// options, and every monitor's saved place and model.
///
/// **Read, never written.** The frontend reads the profile files the agent owns;
/// writing goes back through the agent, which stays the only writer.
///
/// **Not `LayoutPersistence::load`, deliberately.** That is the same read plus the
/// excluded list — and `ExcludedListPersistence::load` **writes `Excluded.txt`** when it
/// does not exist yet, seeding the defaults. Correct for the agent, and a promise broken
/// for a window that creates nothing. The list is not read here at all, which is why
/// [`lbm_app::settings::save_layout`] has to strip it back out of the document.
///
/// **This changes what the map shows**: the screens as the stored profile arranges them,
/// not as the system reports them. That is the arrangement the engine runs, so it is the
/// one an edit should start from — saving a detected arrangement over a user's saved one
/// would lose it.
///
/// A missing or unreadable store leaves the detected arrangement and the defaults, which
/// is what the agent falls back to as well (`read_store`: a store that cannot be read
/// must not keep the app from starting, #589).
fn read_stored(layout: &mut Layout, config_dir: &std::path::Path) {
    use lbm_store::layout_dto_mapper as mapper;
    use lbm_store::LayoutStore;

    let store = lbm_store::JsonLayoutStore::new(config_dir);
    let Ok(data) = store.read(&layout.id, &[]) else {
        eprintln!("[lbm-app] the store could not be read: the detected screens are shown");
        return;
    };
    layout.edit_options(|o| mapper::apply_global_options(o, data.global_options.as_ref()));
    mapper::apply_layout(layout, data.layout.as_ref(), &data.models);
    // The store's own load semantics, kept so this window's layout says what the agent's
    // says about itself. The bar no longer reads this flag — it compares documents
    // (`lbm_app::saved`) — but a layout that lied about having been loaded would be a
    // trap for whatever reads it next.
    layout.mark_saved();
    layout.parse_physical_monitors();
}

/// What the chosen mode writes inside one screen's frame.
///
/// Empty for every mode this window cannot draw — `lbm_ui::mode::why_not` is what says
/// which those are, and the bar will not let one be chosen, so reaching a missing arm
/// here means the two have drifted apart. They are kept in one place by the compiler
/// instead: both match on the same closed enum.
fn details_of(
    layout: &Layout,
    monitor: &lbm_layout::model::Monitor,
    mode: lbm_ui::mode::Mode,
) -> Vec<(&'static str, String)> {
    use lbm_ui::mode::Mode;
    let Some(projection) = layout.depth_projection(monitor) else {
        return Vec::new();
    };
    let model = layout.model(&monitor.model);
    match mode {
        // The frame is the picture; nothing is written over it.
        Mode::Default => Vec::new(),
        // C# `MonitorLocationView`: where it is, how big, and at what pitch.
        Mode::Location => {
            let mm = projection.bounds();
            let source = monitor
                .active_source
                .as_deref()
                .and_then(|id| layout.source(id));
            let pixels = source.map(|s| s.source.in_pixel.bounds());
            let mut rows = vec![
                ("at", format!("{:.0}, {:.0} mm", mm.x(), mm.y())),
                ("size", format!("{:.0} × {:.0} mm", mm.width(), mm.height())),
            ];
            if let Some(p) = pixels {
                rows.push(("pixels", format!("{:.0} × {:.0}", p.width(), p.height())));
                // The pitch the layout actually works in, rather than the one the
                // system advertises: pixels over the millimetres of the lit part.
                if mm.width() > 0.0 && mm.height() > 0.0 {
                    rows.push((
                        "dpi",
                        format!(
                            "{:.0} × {:.0}",
                            p.width() / mm.width() * 25.4,
                            p.height() / mm.height() * 25.4
                        ),
                    ));
                }
            }
            if model.is_some() {
                // The hardware's code, of the input shown: a half kept apart is
                // calibrated under a key of its own, and an input may be under another
                // input's model; both are the store's business (#849 review).
                rows.push(("pnp", layout.shown_pnp_code(monitor)));
            }
            rows
        }
        // These modes use the selected-monitor properties panel instead of map rows.
        Mode::Info | Mode::Size | Mode::Resistance => Vec::new(),
        // Wallpaper has its own image editor, with no text inside monitor frames.
        Mode::Vcp | Mode::Wallpaper => Vec::new(),
    }
}

/// The screens as the views want them, read off the layout.
///
/// Called again after every edit, so what is drawn is what the layout says and never a
/// separate copy of it kept in step by hand.
fn screens_of(layout: &Layout, mode: lbm_ui::mode::Mode) -> Vec<Screen> {
    layout
        .monitors()
        .iter()
        .filter_map(|m| {
            // No active source, no place on the map — the rule the C# presenter applies.
            let projection = layout.depth_projection(m)?;
            let model = layout.model(&m.model);
            Some(Screen {
                id: m.id.clone(),
                source_id: m.active_source.clone().unwrap_or_default(),
                name: model
                    .and_then(|model| model.pnp_device_name.clone())
                    .unwrap_or_else(|| m.id.clone()),
                logo: model
                    .and_then(|model| model.logo.clone())
                    .map(PathBuf::from),
                mm_outside: projection.outside_bounds(),
                mm_content: projection.bounds(),
                pixels: m
                    .active_source
                    .as_deref()
                    .and_then(|id| layout.source(id))
                    .map(|source| source.source.in_pixel.bounds())
                    .unwrap_or_default(),
                details: details_of(layout, m, mode),
            })
        })
        .collect()
}

impl App {
    fn new(ctx: egui::Context) -> Self {
        let app = Self::with_config(ctx.clone(), lbm_app::session::Config::for_session());
        #[cfg(not(windows))]
        {
            let changed = std::sync::Mutex::new(app.found.clone());
            lbm_display::linux::on_report_changed(move |number| {
                let sent = changed
                    .lock()
                    .map(|found| found.send(Found::ReportChanged(number)).is_ok())
                    .unwrap_or(false);
                if sent {
                    ctx.request_repaint();
                }
            });
        }
        app
    }

    fn with_config(ctx: egui::Context, config: Option<lbm_app::session::Config>) -> Self {
        lbm_ui::theme::install(&ctx);
        let icons = icons_root()
            .map(|root| lbm_icons::catalogue(&root).0)
            .unwrap_or_default();
        if icons.is_empty() {
            eprintln!("[lbm-app] no icons found: logos will not be drawn (set LBM_ICONS)");
        }
        let (send, arriving) = std::sync::mpsc::channel();
        let waker = ctx.clone();
        let events = send.clone();
        let without_agent = Some((
            if config.is_some() {
                "connecting to agent"
            } else {
                "this session has no agent endpoint"
            }
            .into(),
            config
                .as_ref()
                .map(|c| c.endpoint.display().to_string())
                .unwrap_or_default(),
        ));
        let session = config.map(|config| {
            lbm_app::session::spawn(config, move |event| {
                let sent = events.send(Found::Session(event)).is_ok();
                waker.request_repaint();
                sent
            })
        });
        let mut refresh = lbm_app::refresh::Refresh::default();
        refresh.invalidate();

        App {
            arriving: Some(arriving),
            found: send,
            _session: session,
            refresh,
            detecting: None,
            report_read: 0,
            report_newer: 0,
            discard_requested: false,
            asked_agent_to_read: None,
            retry_display_at: std::time::Instant::now(),
            display_error: None,
            layout: None,
            saved: None,
            screens: Vec::new(),
            reports: HashMap::new(),
            detected: Default::default(),
            agent_keeps_intrinsic_size: false,
            agent_reads_on_request: false,
            agent_detaches_hidden: false,
            agent_merges_as_here: false,
            split_here: None,
            machines: Default::default(),
            switching: None,
            detaching: None,
            separating: None,
            separate_refused: None,
            separate_from: None,
            switch_note: None,
            given_back_seen: HashMap::new(),
            held_pending: HashMap::new(),
            property_error: None,
            resistance: lbm_ui::resistance::Editor::default(),
            screen_overlay: Default::default(),
            screen_input: Default::default(),
            screen_overlay_mode: Default::default(),
            screen_overlay_error: None,
            next_screen_overlay: std::time::Instant::now(),
            selected: None,
            drag: None,
            instance: None,
            replacement_draft: None,
            kept_drafts: Vec::new(),
            drafts: None,
            draft_note: None,
            pending_drafts_told: false,
            read_from: None,
            agent: lbm_app::conversation::Conversation::default(),
            probe: lbm_app::probe::Probe::default(),
            show_probe: true,
            outputs: Default::default(),
            vcp: Default::default(),
            remote: Default::default(),
            test_patterns: Default::default(),
            pattern_strip: Default::default(),
            excluded: None,
            pattern: String::new(),
            placement: Default::default(),
            topology_pending: None,
            recording: lbm_ui::shortcut::Recording::default(),
            previewed: None,
            preview_pending: None,
            view: View::Map,
            settings_open: false,
            pending_options: Default::default(),
            about_open: false,
            settings_page: lbm_ui::options::Page::default(),
            mode: lbm_ui::mode::Mode::default(),
            icons,
            textures: HashMap::new(),
            desktop_wallpaper: Default::default(),
            desktop_textures: HashMap::new(),
            remote_wallpapers: Default::default(),
            remote_rulers: Default::default(),
            remote_overlay_inputs: Default::default(),
            remote_textures: HashMap::new(),
            wallpapers: HashMap::new(),
            wallpaper: Default::default(),
            wallpaper_preview_requested: false,
            panorama: None,
            panorama_editor: Default::default(),
            wallpaper_picking: false,
            wallpaper_choice_context: None,
            picker_parent: Default::default(),
            wallpaper_preview_busy: None,
            state: lbm_ui::State::default(),
            requests: None,
            next_id: 3,
            without_agent,
            degraded_input: DegradedInput {
                notification_settings: lbm_app::notification_settings::available(),
                hidden: false,
                error: Default::default(),
            },
        }
    }

    /// Whether anything is edited and not saved: the layout, or the wallpaper.
    fn unsaved(&self) -> bool {
        self.dirty() || self.wallpaper.dirty()
    }

    fn dirty(&self) -> bool {
        match (&self.layout, &self.saved) {
            (Some(layout), Some(reference)) => !reference.holds(layout),
            _ => false,
        }
    }

    fn session_event(&mut self, event: lbm_app::session::Event) {
        use lbm_app::session::Event;
        match event {
            Event::Connected {
                requests,
                snapshot,
                capabilities,
            } => {
                self.agent_keeps_intrinsic_size = capabilities.iter().any(|c| c == "IntrinsicSize");
                self.agent_reads_on_request = capabilities.iter().any(|c| c == "ReadDisplays");
                self.agent_detaches_hidden = capabilities.iter().any(|c| c == "DetachWhenHidden");
                // Read again with this agent before saying it builds otherwise.
                self.split_here = None;
                self.agent_merges_as_here = capabilities
                    .iter()
                    .any(|c| c == lbm_app::machines::SEPARATE_INPUTS);
                self.held_pending.clear();
                self.pending_options.disconnected();
                self.placement = Default::default();
                self.topology_pending = None;
                self.outputs = Default::default();
                self.vcp = Default::default();
                self.remote = Default::default();
                self.test_patterns.stop();
                self.probe = lbm_app::probe::Probe::default();
                self.requests = Some(requests);
                self.next_id = 3;
                self.state = lbm_ui::State::default();
                self.previewed = None;
                self.agent = lbm_app::conversation::Conversation::after([(2, "Subscribe")]);
                self.refresh.observe(
                    lbm_app::refresh::Stamp::from_snapshot(&snapshot),
                    true,
                    self.dirty(),
                );
                self.agent_said(Message::Answer {
                    id: 2,
                    result: Ok(snapshot),
                });
                self.send("SeenProcesses", serde_json::json!({}));
                // Against the configuration this agent says it reads — known only once
                // its state is — whether the changes queued were made over it or not,
                // before any connection among them (#849 review).
                if let Some(dropped) = self
                    .pending_options
                    .connected_to(self.agent_store().as_deref())
                {
                    eprintln!(
                        "[lbm-app] settings changed for another agent configuration were not sent"
                    );
                    self.options_not_saved(&dropped);
                    self.agent.refused = Some(AGENT_STORE_UNSAID.to_owned());
                    self.refresh.invalidate();
                }
                self.send_pending_options();
                // The `Peers` event is a change; what there is now has to be asked.
                self.machines.connected(&capabilities);
                self.remote_wallpapers.connected(&capabilities);
                self.remote_rulers.connected(&capabilities);
                self.switching = None;
                self.detaching = None;
                self.separating = None;
                self.separate_from = None;
                // Whatever became of a change asked before: read again what the layout is.
                self.refresh.release(true);
                if self.machines.offered {
                    self.machines_request("Peers", serde_json::json!({}));
                }
            }
            Event::Message(message) => self.agent_said(message),
            Event::Disconnected(why) => {
                self.pending_options.disconnected();
                self.wallpaper.disconnect();
                self.wallpaper_preview_busy = None;
                self.screen_overlay_mode = lbm_overlay::Mode::Off;
                self.screen_overlay.clear();
                self.placement = Default::default();
                self.topology_pending = None;
                self.outputs = Default::default();
                self.vcp = Default::default();
                self.remote = Default::default();
                self.test_patterns.stop();
                self.probe = lbm_app::probe::Probe::default();
                self.requests = None;
                self.agent_keeps_intrinsic_size = false;
                self.agent_reads_on_request = false;
                self.agent_detaches_hidden = false;
                self.agent_merges_as_here = false;
                self.machines.disconnected();
                self.remote_wallpapers.disconnected();
                self.remote_rulers.disconnected();
                self.switching = None;
                self.detaching = None;
                self.separating = None;
                self.separate_from = None;
                // The change may have been made, or half made: the layout shown is not
                // known to be the one the system has, and is read again rather than
                // edited (#849 review).
                self.refresh.release(true);
                self.held_pending.clear();
                self.state = lbm_ui::State::default();
                self.previewed = None;
                // Forget pending acknowledgements, never the user's document.
                self.agent = lbm_app::conversation::Conversation::default();
                self.without_agent = Some((
                    why,
                    client::default_endpoint()
                        .map(|p| p.display().to_string())
                        .unwrap_or_default(),
                ));
            }
        }
    }

    /// Where the profiles this window shows are read from: the agent's configuration,
    /// as it says, else the default one.
    fn config_dir(&self) -> std::path::PathBuf {
        self.agent
            .config_dir
            .clone()
            .unwrap_or_else(lbm_store::lbm_paths::config_dir)
    }

    /// The agent configuration this window reads now: [`Self::config_dir`] and
    /// [`Self::excluded_file`], as [`lbm_app::refresh::store_key`] says them.
    fn store(&self) -> String {
        lbm_app::refresh::store_key(&self.config_dir(), &self.excluded_file())
    }

    /// The configuration of the agent this window is connected to, when it says where it
    /// reads both ([`Self::store`]): its profiles' folder and its excluded-processes
    /// file. `None` without an agent, and with an agent that does not say both (protocol
    /// 3 before `ConfigDir`, or one that says the folder only): it may read another
    /// directory or another file than the default ones, and nothing made over one is
    /// written into it (#849 review: a queued exclusion list replayed on the folder's
    /// word alone).
    fn agent_store(&self) -> Option<String> {
        (self.requests.is_some()
            && self.agent.config_dir.is_some()
            && self.agent.excluded_file.is_some())
        .then(|| self.store())
    }

    /// The excluded-processes file this window reads: the agent's, as it says, else the
    /// default one.
    fn excluded_file(&self) -> std::path::PathBuf {
        self.agent
            .excluded_file
            .clone()
            .unwrap_or_else(lbm_store::layout_persistence::default_excluded_list_file)
    }

    /// Why the layout with other machines cannot be read here: the agent running
    /// predates this window's rules for building it (an update installed, the resident
    /// agent not restarted), and every read would build another layout than the agent's,
    /// to be waited on forever (#849 review). Said rather than retried.
    fn merge_rules_mismatch(&self) -> Option<&'static str> {
        // With other machines, or with a panel kept apart, which needs none: a layout
        // read here with a half the agent does not make is never the agent's (#849
        // review).
        (self.requests.is_some()
            && !self.agent_merges_as_here
            && ((self.machines.offered && !self.machines.remotes.is_empty())
                || self.split_here == Some(self.refresh.generation())))
        .then_some(
            "The LittleBigMouse agent running is older than this window and builds the \
             layout with the other machines differently: quit it from its tray icon and \
             start LittleBigMouse again.",
        )
    }

    fn read_displays(&mut self, ctx: &egui::Context, discard_edits: bool) {
        self.discard_requested |= discard_edits;
        let discard_edits = self.discard_requested;
        if self.detecting.is_some() || std::time::Instant::now() < self.retry_display_at {
            return;
        }
        if let Some(why) = self.merge_rules_mismatch() {
            self.display_error = Some(why.to_owned());
            return;
        }
        let Some(generation) = self.refresh.begin(self.dirty() && !discard_edits) else {
            return;
        };
        self.detecting = Some(generation);
        let found = self.found.clone();
        let waker = ctx.clone();
        // The remotes as they are now: a change after this read invalidates it again.
        let remotes = self.machines.remotes.clone();
        let panels = self.agent.panels.clone();
        let config_dir = self.config_dir();
        let excluded_file = self.excluded_file();
        let store = self.store();
        std::thread::spawn(move || {
            let Some((layout, reports, detected, read)) = detect(&remotes, panels, &config_dir)
            else {
                let _ = found.send(Found::DetectionFailed { generation });
                waker.request_repaint();
                return;
            };
            if found
                .send(Found::Displays {
                    generation,
                    layout,
                    reports,
                    detected,
                    excluded: lbm_app::settings::read_excluded(excluded_file),
                    store,
                    read,
                })
                .is_err()
            {
                return;
            }
            waker.request_repaint();
        });
    }

    /// Asks the agent for what the user pressed.
    ///
    /// **Undo never leaves this process.** Throwing an edit away is re-reading the store,
    /// which this window does for itself; asking the agent to do it would be asking it to
    /// reload a layout it never edited. Save is the only one that travels, because the
    /// agent is the only writer.
    fn ask(&mut self, press: lbm_ui::Press) {
        let request = match press {
            lbm_ui::Press::Start => Some(("Start", serde_json::json!({}))),
            lbm_ui::Press::Stop => Some(("Stop", serde_json::json!({}))),
            // The one press that earns a new reference, and only if the agent takes it.
            lbm_ui::Press::Save => {
                if self.refused_by_old_agent() {
                    return;
                }
                let Some(layout) = self.layout.as_deref() else {
                    return;
                };
                let (method, extra) = lbm_app::settings::save_layout(layout);
                let earned = lbm_app::saved::Reference::of(layout);
                let held = lbm_app::properties::Held::of(layout);
                let id = self.send(method, extra);
                self.held_pending.insert(id, held);
                // What this save earns if the agent takes it — the document **as sent**.
                self.agent.earning(id, earned);
                return;
            }
            lbm_ui::Press::Undo => {
                self.undo();
                None
            }
            // Turning the switch on sends the layout at once rather than waiting up to
            // `PREVIEW_INTERVAL`: the user pressed something and expects the cursor to
            // follow. `previewed` is cleared so the gate cannot suppress it — the agent
            // is holding the last applied layout, not ours
            // (`LiveLayoutUpdater.Forget`).
            lbm_ui::Press::Live => {
                self.previewed = None;
                None
            }
        };
        let Some((method, extra)) = request else {
            return;
        };
        self.send(method, extra);
    }

    /// Asks the agent to move the real screens to match this layout.
    ///
    /// **Through the agent, though the plan lets the frontend touch topology directly.**
    /// Applying means closing the engine's 1px gaps first, and the gap guard is the
    /// agent's (D7) — which a frontend must not link, because linking the agent is
    /// linking the code that can start a hook. Two processes writing the topology would
    /// fight over it; one of them already knows whether the engine is running.
    fn apply_topology(&mut self) {
        if self.refused_by_old_agent() {
            return;
        }
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let (method, mut extra) =
            lbm_app::settings::apply_topology(layout, self.placement.adjust_scale);
        extra["LayoutRevision"] =
            serde_json::json!(self.agent.layout.as_ref().and_then(|s| s.revision));
        let earned = lbm_app::saved::Reference::of(layout);
        let held = lbm_app::properties::Held::of(layout);
        let id = self.send(method, extra);
        self.held_pending.insert(id, held);
        self.agent.earning(id, earned);
        self.topology_pending = Some(id);
    }

    /// The command lines an apply ran, or would run.
    ///
    /// A window of its own rather than a line in the bar: this is a list to read, it can
    /// be a dozen lines long, and the thing it is about — the user's screens moving — is
    /// the one action here that cannot be undone.
    fn topology_report(&mut self, ctx: &egui::Context) {
        let Some(ran) = self.agent.topology.clone() else {
            return;
        };
        let title = if ran.dry {
            "What applying would run"
        } else {
            "What applying ran"
        };
        let mut open = true;
        egui::Window::new(title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                if ran.commands.is_empty() {
                    ui.label("Nothing: the screens are already where this layout puts them.");
                    return;
                }
                if ran.dry {
                    ui.label(
                        egui::RichText::new(
                            if cfg!(windows) {
                                "No screens have moved and nothing has been saved. The proposed \
                                 positions have been checked. Applying checks the displays again, saves \
                                 this layout, then moves the screens without changing their scales."
                            } else {
                                "Nothing has been run and nothing has been saved. The positions \
                                 below are a prediction: the real pass re-reads the compositor \
                                 after the scales are applied, and re-asserts whatever drifts — \
                                 neither can be known without changing something."
                            },
                        )
                        .small()
                        .color(ui.visuals().weak_text_color()),
                    );
                    ui.separator();
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (n, line) in ran.commands.iter().enumerate() {
                        ui.label(egui::RichText::new(format!("{}. {line}", n + 1)).monospace());
                    }
                });
            });
        if !open {
            self.agent.topology = None;
        }
    }

    /// Asks what an apply *would* run, and changes nothing.
    ///
    /// Worth its own entry rather than a flag, because this is the one action in the
    /// window that cannot be undone: a user is entitled to read the commands before the
    /// screens move, and the first person ever to press Apply for real deserves it most.
    fn dry_run_topology(&mut self) {
        // A dry run still has the agent read the document, and on Linux apply it to the
        // model it holds: an old agent would simulate (and keep) a swapped size.
        if self.refused_by_old_agent() {
            return;
        }
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        self.agent.topology = None;
        let (method, mut extra) =
            lbm_app::settings::dry_run_topology(layout, self.placement.adjust_scale);
        extra["LayoutRevision"] =
            serde_json::json!(self.agent.layout.as_ref().and_then(|s| s.revision));
        let held = lbm_app::properties::Held::of(layout);
        let id = self.send(method, extra);
        self.held_pending.insert(id, held);
        self.topology_pending = Some(id);
    }

    /// Stops previewing: the agent goes back to the layout it had.
    fn end_preview(&mut self) {
        self.previewed = None;
        let (method, extra) = lbm_app::settings::end_preview();
        self.send(method, extra);
    }

    /// One tick of the live preview, if it is on and anything the agent can see has moved.
    ///
    /// Called every frame; the interval is a **rate limit**, not a clock — egui redraws
    /// for its own reasons and this must not turn a repaint into a layout swap.
    fn preview_tick(&mut self, ctx: &egui::Context) {
        if !self.state.live || self.topology_pending.is_some() {
            return;
        }
        // Without this the window only redraws when something happens, so an edit made
        // by a key repeat or by the agent would wait for the next stray repaint.
        ctx.request_repaint_after(lbm_app::settings::PREVIEW_INTERVAL);

        if self.refused_by_old_agent() {
            return;
        }
        // The displays or the linked machines changed since this document was read: the
        // agent has rebuilt its layout and refuses a document made for the old one
        // (`editable_by`), so sending it would only bring back the same refusal every
        // tick. A remote relinking keeps the layout id, so nothing else stops it. The
        // preview resumes on the document the reload brings, or after the user discards
        // the edit the banner holds.
        if self.refresh.pending() {
            return;
        }
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        if let Some((_, when)) = &self.previewed {
            if when.elapsed() < lbm_app::settings::PREVIEW_INTERVAL {
                return;
            }
        }
        let (method, extra) = lbm_app::settings::preview(layout);
        let document = extra.to_string();
        if self
            .previewed
            .as_ref()
            .is_some_and(|(sent, _)| *sent == document)
        {
            // Something moved, but nothing the agent can see. Take the time so the
            // document is not rebuilt until the interval is up again.
            self.previewed = Some((document, std::time::Instant::now()));
            return;
        }
        let held = lbm_app::properties::Held::of(layout);
        let id = self.send(method, extra);
        self.held_pending.insert(id, held);
        self.previewed = Some((document, std::time::Instant::now()));
        self.preview_pending = Some(id);
    }

    /// The answer to a live preview: refused for a display change under way, it is not
    /// the one the agent runs, and is sent again at the next tick past the interval.
    fn preview_answered(&mut self, result: &Result<serde_json::Value, String>) {
        self.preview_pending = None;
        if matches!(result, Err(why) if why == lbm_ipc::displays::DISPLAYS_BUSY) {
            if let Some((sent, _)) = self.previewed.as_mut() {
                sent.clear();
            }
        }
    }

    /// This window's read and the agent's layout are of other outputs: the agent is
    /// asked to read them again too — it may hold a report from before a backend came
    /// back, with no display event to make it read again (#849 review). Once every few
    /// seconds at most, while they disagree. A read, never a `Refresh`: the agent
    /// rebuilds only if its displays differ, so a preview or a running engine is left
    /// alone; an agent that cannot be asked that is not asked anything.
    fn ask_agent_to_read(&mut self) {
        let now = std::time::Instant::now();
        if self.requests.is_none()
            || !self.agent_reads_on_request
            || self
                .asked_agent_to_read
                .is_some_and(|asked| now < asked + std::time::Duration::from_secs(5))
        {
            return;
        }
        self.asked_agent_to_read = Some(now);
        self.send("ReadDisplays", serde_json::json!({}));
    }

    /// A report of this machine's outputs differs from the one before it: the displays
    /// are read again, unless the layout shown was read from it or a later one. A read
    /// under way is judged once it is in ([`Self::took_report`]): it may have it — the
    /// reload the user just asked for included (#849 review).
    fn report_changed(&mut self, number: u64) {
        self.report_newer = self.report_newer.max(number);
        if self.detecting.is_none() && number > self.report_read {
            self.refresh.invalidate();
        }
    }

    /// The layout shown is now read from report `number`: a change said since that is
    /// newer than it reads the displays again.
    fn took_report(&mut self, number: u64) {
        self.report_read = number;
        if self.report_newer > number {
            self.refresh.invalidate();
        }
    }

    /// Whether the layout's document must not go to the connected agent. Not to one
    /// that does not say where it keeps its profiles, or keeps them elsewhere than where
    /// this window read the layout: the document is made of that profile, and saved or
    /// applied over another it would overwrite its calibration (#849 review: an agent of
    /// protocol 3 on another folder was sent the default profile's). Nor to one that
    /// predates `IntrinsicSize`, which would transpose a size crossing the detected
    /// shape, and save or run that, whatever edit sent it. Says why, and keeps the
    /// reason up.
    fn refused_by_old_agent(&mut self) -> bool {
        if self.requests.is_none() {
            return false;
        }
        let read_from = self.read_from.clone();
        if self.layout.is_some()
            && (self.agent_store().is_none() || self.agent_store() != read_from)
        {
            self.property_error = Some(AGENT_STORE_UNSAID.into());
            return true;
        }
        if self.agent_keeps_intrinsic_size {
            return false;
        }
        let Some(layout) = self.layout.as_deref() else {
            return false;
        };
        if lbm_app::properties::swapped_by_old_agent(layout, &self.detected).is_none() {
            return false;
        }
        self.property_error = Some(lbm_app::properties::OLD_AGENT_WOULD_SWAP.into());
        true
    }

    /// Puts a request on the writer thread, and says so if there is nobody to take it.
    fn send(&mut self, method: &'static str, extra: serde_json::Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        // Recorded **before** the request leaves, on this thread: an answer that arrives
        // the instant after cannot find the pairing missing.
        self.agent.asking(id, method);
        if let Some(requests) = &self.requests {
            if requests.send((id, method, extra)).is_err() {
                self.requests = None;
                self.without_agent =
                    Some(("the agent stopped listening".to_owned(), String::new()));
            }
        }
        id
    }

    /// A multi-PC request. Straight onto the writer, like the VCP and remote ones: its
    /// answer belongs to the Machines page, never to a Save or a Start the bar waits on.
    fn machines_request(&mut self, method: &'static str, extra: serde_json::Value) {
        let Some(requests) = &self.requests else {
            return;
        };
        let id = self.next_id;
        self.next_id += 1;
        self.machines.sent(id, method);
        if requests.send((id, method, extra)).is_err() {
            self.machines
                .answered(id, &Err("the agent stopped listening".into()));
        }
    }

    /// What the user did on the Machines page.
    fn machines_did(&mut self, did: lbm_ui::machines::Did) {
        let (method, extra) = self.machines.request(&did);
        self.machines_request(method, extra);
    }

    /// The remotes on the map are not the ones the window knew. The first multi-PC state
    /// of a connection only catches the window up with an agent whose snapshot already
    /// counts them: nothing for the agent to rebuild, so the read goes ahead. After that,
    /// a change is one the agent rebuilds for, and the read waits for that rebuild.
    fn machines_changed(&mut self, first_since_connected: bool) {
        if first_since_connected {
            self.refresh.invalidate();
        } else {
            self.refresh
                .invalidate_for_machines(std::time::Instant::now());
        }
    }

    /// The agent's multi-PC state changed. When the remotes on the map are not the same
    /// any more, the displays are read again — the same path a hotplug takes, so an
    /// unsaved edit is kept until the user chooses to reload.
    fn peers_changed(&mut self, state: &serde_json::Value) {
        let first = self.machines.state.is_none();
        if self.machines.heard(state) {
            self.machines_changed(first);
        }
        let on_the_map: Vec<String> = self
            .machines
            .remotes
            .iter()
            .map(|r| r.machine_id.clone())
            .collect();
        self.remote_wallpapers.heard(state, &on_the_map);
        self.remote_rulers.heard(state);
    }

    /// The machine the selected monitor is showing, when it is not this one.
    fn selected_remote(&self) -> Option<String> {
        lbm_app::machines::remote_machine(self.layout.as_deref()?, self.selected.as_deref()?)
    }

    /// Makes a shared panel show `source`.
    ///
    /// Asked of the agent when there is one, since the panel is the agent's to switch
    /// (and, later, to switch the monitor's input with). With none, or with one that
    /// does not know the request, the switch is an edit of this window's: the document's
    /// `ActiveSource` carries it on Save.
    fn switch_source(&mut self, monitor: &str, source: &str) {
        if self.switching.is_some() {
            return;
        }
        let Some(layout) = self.layout.as_deref() else {
            return;
        };
        let switch = lbm_app::machines::Switch {
            id: self.next_id,
            layout: layout.id.clone(),
            monitor: monitor.to_owned(),
            source: source.to_owned(),
        };
        self.switch_note = None;
        let Some(requests) = &self.requests else {
            self.switch_locally(&switch, false);
            return;
        };
        self.next_id += 1;
        if requests
            .send((switch.id, "SetActiveSource", switch.request()))
            .is_err()
        {
            self.switch_locally(&switch, false);
            return;
        }
        self.switching = Some(switch);
    }

    /// The agent's answer to a switch.
    fn switched(&mut self, result: &Result<serde_json::Value, String>) {
        let Some(switch) = self.switching.take() else {
            return;
        };
        match lbm_app::machines::switched(result) {
            lbm_app::machines::Switched::Taken => self.switch_locally(&switch, true),
            lbm_app::machines::Switched::Unknown => {
                self.switch_locally(&switch, false);
                self.switch_note = Some((
                    switch.monitor,
                    "This agent cannot switch screens yet: Save to keep the choice.".into(),
                ));
            }
            lbm_app::machines::Switched::Refused(why) => {
                self.switch_note = Some((switch.monitor, format!("Switch refused: {why}")));
            }
        }
    }

    /// The choices the agent gave up after taking them, in this window's layout and its
    /// reference: the source it gave the panel back. Taken, the choice changed neither
    /// the layout's revision nor its signature, so no reload brings this (#870 review).
    /// Not while a switch is in flight: the agent's state may predate its answer.
    fn take_given_back(&mut self) {
        if self.switching.is_some() {
            return;
        }
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        if self
            .agent
            .layout
            .as_ref()
            .and_then(|s| s.layout_id.as_deref())
            != Some(&layout.id)
        {
            return;
        }
        let mut changed = false;
        for failure in &self.agent.switch_failures {
            if failure.restored.is_none()
                || self.given_back_seen.get(&failure.monitor)
                    == Some(&(failure.run, failure.attempt))
            {
                continue;
            }
            self.given_back_seen
                .insert(failure.monitor.clone(), (failure.run, failure.attempt));
            let Some(back) = lbm_app::machines::given_back(layout, failure) else {
                continue;
            };
            layout.set_active_source(&failure.monitor, back.clone());
            if let Some(reference) = self.saved.as_mut() {
                reference.also(|l| l.set_active_source(&failure.monitor, back.clone()));
            }
            changed = true;
        }
        if changed {
            self.screens = screens_of(layout, self.mode);
            self.probe.want(None, std::time::Instant::now());
        }
    }

    /// The source each shared panel shows, in this window's layout and its reference: one
    /// chosen from the tray or another window changes nothing that has the layout read
    /// again, and the next Save would put the old one back. Each state is taken once, and
    /// not while a switch is in flight: it may predate the answer.
    fn take_shown_sources(&mut self) {
        if self.switching.is_some() || self.detaching.is_some() {
            self.agent.shown_sources = None;
            return;
        }
        let Some(layout) = self.layout.as_mut().filter(|layout| {
            let current = self.agent.layout.as_ref();
            current.and_then(|s| s.layout_id.as_deref()) == Some(&layout.id)
        }) else {
            return;
        };
        let mut changed = false;
        for said in self.agent.shown_sources.take().into_iter().flatten() {
            let (monitor, shown) = (said.monitor, said.active);
            // Set from another window, it is not in this one's document either.
            let detach = said.detach_when_hidden;
            if self.agent_detaches_hidden
                && layout
                    .monitor(&monitor)
                    .is_some_and(|m| m.detach_when_hidden != detach)
            {
                layout.set_detach_when_hidden(&monitor, detach);
                if let Some(reference) = self.saved.as_mut() {
                    reference.also(|l| l.set_detach_when_hidden(&monitor, detach));
                }
            }
            let known = layout.monitor(&monitor).is_some_and(|m| {
                m.active_source != shown && shown.iter().all(|s| m.sources.contains(s))
            });
            if !known {
                continue;
            }
            layout.set_active_source(&monitor, shown.clone());
            if let Some(reference) = self.saved.as_mut() {
                reference.also(|l| l.set_active_source(&monitor, shown.clone()));
            }
            changed = true;
        }
        if changed {
            self.screens = screens_of(layout, self.mode);
            self.probe.want(None, std::time::Instant::now());
        }
    }

    /// The switch in this window's layout, so the map shows the source now shown. `taken`
    /// says the agent holds it already: the reference follows, so Save stays as it was.
    fn switch_locally(&mut self, switch: &lbm_app::machines::Switch, taken: bool) {
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        // A layout rebuilt in between is not the one the switch was about.
        if layout.id != switch.layout {
            return;
        }
        layout.set_active_source(&switch.monitor, Some(switch.source.clone()));
        if taken {
            if let Some(reference) = self.saved.as_mut() {
                reference
                    .also(|l| l.set_active_source(&switch.monitor, Some(switch.source.clone())));
            }
        }
        self.screens = screens_of(layout, self.mode);
        self.probe.want(None, std::time::Instant::now());
        self.outputs.panel.confirm = None;
    }

    /// The switch of the selected monitor, when two machines know its panel.
    fn source_switch(&mut self, ui: &mut egui::Ui) {
        let Some(layout) = self.layout.as_deref() else {
            return;
        };
        let Some(id) = self.selected.clone() else {
            return;
        };
        if !lbm_app::machines::is_shared(layout, &id) {
            return;
        }
        let sources = lbm_app::machines::sources(layout, &id, self.machines.here());
        let active = layout.monitor(&id).and_then(|m| m.active_source.clone());
        let enabled = !layout.is_virtual()
            && !self.refresh.pending()
            && !(self.outputs.changing() || self.topology_pending.is_some())
            && self.drag.is_none()
            && self.switching.is_none();
        // The macros of this panel's network remote, once the agent has said them.
        let config = self
            .remote
            .state
            .as_ref()
            .filter(|_| self.remote.monitor() == Some(id.as_str()) && !self.remote.busy())
            .map(|state| state.config(self.remote.panel.brand))
            .filter(|config| config.paired);
        let macros = config.map(|c| lbm_ui::machines::SourceMacros {
            macros: &c.macros,
            chosen: &c.source_macros,
        });
        // Asleep, the agent plays no macro (#870 review): the choices it would play one
        // for wait for the desktop to come back.
        let asleep = self.agent.suspended && macros.is_some_and(|m| !m.chosen.is_empty());
        let detach = layout.monitor(&id).map(|m| m.detach_when_hidden);
        let did = lbm_ui::machines::source_switch(
            ui,
            &sources,
            active.as_deref(),
            enabled && !asleep && self.detaching.is_none(),
            macros,
            detach.filter(|_| self.agent_detaches_hidden),
        );
        if asleep {
            ui.small("The desktop is suspended: switching by the network remote waits for it.");
        }
        if let Some((_, note)) = self.switch_note.as_ref().filter(|(of, _)| *of == id) {
            ui.small(note);
        }
        if let Some(why) = self.remote.source_macro_refused(&id) {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Macro choice refused: {why}"),
            );
        }
        if let Some(failed) = self.switch_failure(layout, &id) {
            ui.colored_label(ui.visuals().error_fg_color, failed);
        }
        ui.separator();
        match did {
            Some(lbm_ui::machines::SwitchDid::Show(source)) => self.switch_source(&id, &source),
            Some(lbm_ui::machines::SwitchDid::DetachWhenHidden(detach)) => {
                self.set_detach_when_hidden(&id, detach);
            }
            Some(lbm_ui::machines::SwitchDid::Macro { source, macro_id }) => {
                self.remote_request(lbm_ipc::remote::Command {
                    brand: self.remote.panel.brand,
                    action: lbm_ipc::remote::Action::SetSourceMacro { source, macro_id },
                })
            }
            None => {}
        }
    }

    /// Asks the agent for the option of `monitor` that detaches the machines it does not
    /// show. What was said of an earlier try goes.
    fn set_detach_when_hidden(&mut self, monitor: &str, detach: bool) {
        let (Some(requests), Some(layout)) = (&self.requests, self.layout.as_deref()) else {
            return;
        };
        let id = self.next_id;
        self.next_id += 1;
        let extra =
            serde_json::json!({"LayoutId": layout.id, "Monitor": monitor, "Detach": detach});
        if requests.send((id, "SetDetachWhenHidden", extra)).is_ok() {
            self.switch_note = None;
            self.detaching = Some((id, monitor.to_owned(), detach));
        }
    }

    /// Whether the inputs of the selected panel stay apart (picture-by-picture), when
    /// the agent says they can: a panel two machines show, or one already kept apart.
    fn inputs_separate(&mut self, ui: &mut egui::Ui) {
        let Some(layout) = self.layout.as_deref() else {
            return;
        };
        let Some(id) = self.selected.clone() else {
            return;
        };
        let Some(panel) = self.agent.separable_panels.iter().find(|p| p.monitor == id) else {
            return;
        };
        let separate = panel.separate;
        // Splitting or merging changes the monitors, hence the layout: an edit not saved
        // would be one of a layout the agent no longer has, kept only to be discarded.
        let dirty = self.unsaved();
        let enabled = !layout.is_virtual()
            && !dirty
            && !self.refresh.pending()
            && !(self.outputs.changing() || self.topology_pending.is_some())
            && self.drag.is_none()
            && self.switching.is_none()
            && self.separating.is_none();
        let chosen = lbm_ui::machines::inputs_separate(ui, separate, enabled);
        if dirty {
            ui.small("Save or undo your edits before keeping the inputs apart or merging them.");
        }
        if let Some((_, why)) = self.separate_refused.as_ref().filter(|(m, _)| *m == id) {
            ui.colored_label(ui.visuals().error_fg_color, why);
        }
        if let Some(separate) = chosen {
            self.separate_inputs(&id, separate);
        }
    }

    /// Asks the agent to keep the inputs of `monitor`'s panel apart, or to merge them
    /// again. Nothing without an agent: the choice decides how the agent merges, which
    /// no document can say. Nothing either while an edit is unsaved
    /// ([`Self::inputs_separate`]).
    fn separate_inputs(&mut self, monitor: &str, separate: bool) {
        if self.separating.is_some() || self.unsaved() {
            return;
        }
        let (Some(layout), Some(requests)) = (self.layout.as_deref(), &self.requests) else {
            return;
        };
        let request = lbm_app::machines::separate_request(&layout.id, monitor, separate);
        if requests
            .send((self.next_id, "SetInputsSeparate", request))
            .is_ok()
        {
            self.separate_refused = None;
            self.separating = Some((self.next_id, monitor.to_owned()));
            self.separate_from = Some(SeparateFrom {
                panels: self.agent.panels.clone(),
                layout: self.agent.layout.clone(),
            });
            // From the request to the rebuilt layout: an edit made meanwhile would be one
            // of the layout the agent is replacing (#849 review).
            self.refresh.hold();
            self.next_id += 1;
        }
    }

    /// Why the last switch of `monitor` failed, in words, while the agent says it stands.
    fn switch_failure(&self, layout: &Layout, monitor: &str) -> Option<String> {
        let failure = self
            .agent
            .switch_failures
            .iter()
            .find(|f| f.monitor == monitor)?;
        Some(lbm_app::machines::switch_failure_text(
            layout,
            failure,
            self.machines.here(),
            self.machines.state.as_ref(),
        ))
    }

    /// What the bottom bar says beside the agent, whatever is selected.
    fn agent_statuses(&self, ui: &mut egui::Ui) {
        if self.without_agent.is_some() {
            return;
        }
        // The one thing that moves the mouse to other machines with the engine stopped.
        lbm_ui::machines::sharing_status(ui, &self.agent.sharing);
        lbm_ui::machines::still_off_status(ui, &self.agent.still_off);
    }

    /// What the agent says of the outputs to `monitor` that may still be off, in words.
    fn still_off(&self, monitor: &str) -> Option<String> {
        let said: Vec<String> = self
            .agent
            .still_off
            .iter()
            .filter(|off| off.monitor == monitor)
            .map(lbm_ipc::displays::StillOff::text)
            .collect();
        (!said.is_empty()).then(|| said.join("\n"))
    }

    /// The badge of every monitor in `shown`, in its order: `None` for a local one.
    fn tags(&self, shown: &[MapMonitor<'_>]) -> Vec<Option<lbm_app::machines::Tag>> {
        let Some(layout) = self.layout.as_deref() else {
            return Vec::new();
        };
        shown
            .iter()
            .map(|m| {
                lbm_app::machines::tag(layout, m.id, self.machines.here()).map(|tag| {
                    lbm_app::machines::Tag {
                        problem: self.switch_failure(layout, m.id),
                        still_off: self.still_off(m.id),
                        ..tag
                    }
                })
            })
            .collect()
    }

    /// The draft the window this one replaces handed over, applied to `layout`, read
    /// from `store`: only when both are the ones it was made over. The same layout id
    /// in another agent configuration is another profile (#849 review). A draft
    /// without `Store` is not restored: windows that read other configurations already
    /// sent none, so its absence does not say the default one (#849 review).
    ///
    /// `established`: `store` is the configuration of the agent this window is
    /// connected to, as it says. Until then the draft is kept, not judged: a read made
    /// before any agent answered, or with an agent that does not say where it reads,
    /// is the default configuration's, and may not be the one the draft was made over
    /// (#849 review: the draft was dropped at the first, provisional read).
    ///
    /// Drafts kept on disk count too, after the handed one: a replacement that never
    /// opened left them, or they wait for another configuration (#859 review). The one
    /// restored is forgotten there; the others stay, and the window says so.
    fn restore_replacement_draft(&mut self, layout: &mut Layout, store: &str, established: bool) {
        if !established {
            return;
        }
        let handed = self.replacement_draft.take();
        let from_handover = handed
            .as_ref()
            .is_some_and(|d| draft_made_over(d, store, &layout.id));
        // Pending: the handed one first, then those kept on disk, one per profile.
        let mut pending: Vec<serde_json::Value> = Vec::new();
        for draft in handed
            .into_iter()
            .chain(std::mem::take(&mut self.kept_drafts))
        {
            let Some(key) = draft_key(&draft) else {
                continue; // Does not say what it was made over: never restored.
            };
            if !pending.iter().any(|d| draft_key(d) == Some(key)) {
                pending.push(draft);
            }
        }
        let chosen = pending
            .iter()
            .position(|d| draft_made_over(d, store, &layout.id))
            .map(|at| pending.remove(at));
        let mut notes = Vec::new();
        if let Some(draft) = chosen {
            if let Ok(document) =
                serde_json::from_value::<lbm_store::LayoutDocument>(draft["Document"].clone())
            {
                document.apply(layout);
                self.selected = draft["Selected"].as_str().map(str::to_owned);
                self.mode = lbm_ui::mode::Mode::ALL
                    .into_iter()
                    .find(|m| Some(m.id()) == draft["Mode"].as_str())
                    .unwrap_or_default();
                if !from_handover {
                    notes.push("Restored unsaved layout edits from a window replaced by one that never opened.".to_owned());
                }
            }
            if let Some(drafts) = &self.drafts {
                drafts.forget(store, &layout.id);
            }
        }
        // The others wait, here as on disk: this window may read their configuration
        // or see their displays again, and restores them then (#859 review: they were
        // dropped at the first read, and the next handover wrote over them).
        if !pending.is_empty() && !self.pending_drafts_told {
            self.pending_drafts_told = true;
            notes.push(match pending.len() {
                1 => "Unsaved layout edits made over another agent configuration or other displays are kept: they come back when LittleBigMouse reads those.".to_owned(),
                n => format!("{n} unsaved layout drafts made over other agent configurations or other displays are kept: each comes back when LittleBigMouse reads its own."),
            });
        }
        self.kept_drafts = pending;
        if !notes.is_empty() {
            self.draft_note = Some(notes.join(" "));
        }
    }

    /// What this window hands to a replacement (#859 review):
    /// - the layout it shows, when edited: those edits are the newest, and a draft
    ///   pending for other displays or another configuration stays on disk;
    /// - nothing, when edited while a draft made over the same profile is still
    ///   pending: one of the two would be lost, so the replacement is refused and this
    ///   window stays open with both;
    /// - unedited, the pending draft made over what it shows (the freshly read layout
    ///   would be written over that draft's only copy), or the handed one while no
    ///   agent has said where it reads; else the layout it shows.
    fn handover_draft(&self) -> Result<serde_json::Value, String> {
        let own = self.layout.as_ref().map(|layout| {
            serde_json::json!({
                "LayoutId": layout.id,
                "Store": self.read_from,
                "Document": lbm_app::settings::document(layout),
                "Selected": self.selected,
                "Mode": self.mode.id(),
            })
        });
        let shown = own.as_ref().and_then(draft_key);
        let same_profile = self
            .replacement_draft
            .iter()
            .chain(&self.kept_drafts)
            .find(|d| shown.is_some() && draft_key(d) == shown);
        if self.dirty() {
            if same_profile.is_some() {
                return Err("the open window holds unsaved edits and an earlier draft of the same layout that it has not restored yet: save or discard its edits first".into());
            }
            return Ok(own.unwrap_or(serde_json::Value::Null));
        }
        let pending = same_profile.or(self.replacement_draft.as_ref());
        Ok(pending.cloned().or(own).unwrap_or(serde_json::Value::Null))
    }

    /// Requests from other launches. Run from `logic`, which eframe also calls while the
    /// window is minimized: activating it must not wait for it to be visible again.
    fn instance_requests(&mut self, ctx: &egui::Context) {
        if let Some(instance) = &self.instance {
            for event in instance.pending() {
                use lbm_app::instance::Event;
                match event {
                    Event::Activate(reply) => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        #[cfg(target_os = "linux")]
                        std::thread::spawn(|| {
                            if let Err(error) = lbm_app::patterns::editor::activate() {
                                eprintln!("[lbm-app] KDE activation: {error}");
                            }
                        });
                        let _ = reply.send(serde_json::Value::Null);
                    }
                    Event::Replace(reply) => {
                        // Carry the local layout draft without saving it over the user's
                        // profile. The replacement takes its saved reference from disk.
                        let handed = self.handover_draft();
                        if let Err(why) = &handed {
                            self.draft_note = Some(format!(
                                "A new window asked to replace this one and was refused: {why}."
                            ));
                        }
                        let _ = reply.send(handed);
                    }
                    Event::Close => {
                        self.test_patterns.stop();
                        self.screen_overlay.clear();
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        return;
                    }
                }
            }
        }
    }

    /// Throws the edits away: the stored profile again, over the layout as detected.
    ///
    /// Start with the last loaded/accepted state, including first-run defaults, then
    /// overlay the current store. Reading an absent file alone would keep the edit.
    fn undo(&mut self) {
        let config_dir = self.config_dir();
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        if let Some(reference) = &self.saved {
            reference.restore(layout);
        }
        read_stored(layout, &config_dir);
        self.pending_options.apply(&mut layout.options);
        self.saved = Some(lbm_app::saved::Reference::of(layout));
        self.screens = screens_of(layout, self.mode);
        self.drag = None;
        self.property_error = None;
        self.resistance.clear();
    }

    /// Applies what the user did to the excluded list. `true` when it changed, which is
    /// the cue to save.
    ///
    /// The duplicate rules are the store's, not this window's: a typed pattern is
    /// compared exactly (a user is entitled to two spellings of a path), while the
    /// defaults top-up is **separator-insensitive** — `ExcludedProcessDefaults.ContainsEntry`,
    /// the daemon's own matching — so a list seeded with the Windows-style entries is not
    /// doubled with their Linux twins.
    fn excluded_edit(&mut self, did: lbm_ui::excluded::Did) -> bool {
        use lbm_store::excluded_process_defaults as defaults;
        let Some(list) = self.excluded.as_mut() else {
            return false;
        };
        match did {
            lbm_ui::excluded::Did::Add(pattern) => {
                if !lbm_ui::excluded::can_add(list, &pattern) {
                    return false;
                }
                list.push(pattern);
                self.pattern.clear();
                true
            }
            lbm_ui::excluded::Did::Remove(pattern) => {
                let before = list.len();
                list.retain(|e| *e != pattern);
                before != list.len()
            }
            lbm_ui::excluded::Did::AddDefaults => {
                let mut added = false;
                for entry in defaults::ALL {
                    if !defaults::contains_entry(list.iter(), entry) {
                        list.push((*entry).to_owned());
                        added = true;
                    }
                }
                added
            }
        }
    }

    /// Sends the app-wide options to the agent, which is the only thing that writes them.
    ///
    /// The request itself is [`lbm_app::settings::save_options`], where a test can check
    /// the very frame this sends.
    fn save_options(&mut self, before: &LayoutOptions, excluded_changed: bool) {
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        // A new shortcut makes the hook's old verdict meaningless: it was about the one
        // before. Cleared here rather than in the panel, because this is the moment the
        // change actually leaves — the hook will say again if the new one is no better.
        self.agent.shortcut_changed();
        let (method, extra) = lbm_app::settings::save_options(
            before,
            &layout.options,
            if excluded_changed {
                self.excluded.as_deref()
            } else {
                None
            },
        );
        debug_assert_eq!(method, "SaveOptions");
        // Made over what was read, and before anything was, over what would be.
        let store = self.read_from.clone().unwrap_or_else(|| self.store());
        // An agent connected that will not be written to: the change is taken back here
        // and now, the layout's other edits kept, and why is said — not left showing as
        // if saved until a read nothing may come to (#849 review).
        if self.requests.is_some() && self.agent_store().as_deref() != Some(store.as_str()) {
            if let Some(layout) = self.layout.as_mut() {
                let before = before.clone();
                layout.edit_options(|o| *o = before);
            }
            if excluded_changed {
                self.excluded = lbm_app::settings::read_excluded(self.excluded_file());
            }
            self.agent.refused = Some(AGENT_STORE_UNSAID.to_owned());
            return;
        }
        self.pending_options.add(extra, Some(&store), before);
        self.send_pending_options();
    }

    /// Preference changes that will not be saved: the controls go back to what they
    /// showed, the layout's other edits kept (#849 review: a checkbox kept a value
    /// refused at connection, or by the agent).
    fn options_not_saved(&mut self, dropped: &lbm_app::settings::Dropped) {
        if let Some(layout) = self.layout.as_mut() {
            layout.edit_options(|o| dropped.revert(o));
        }
        if dropped.excluded_changed() {
            self.excluded = lbm_app::settings::read_excluded(self.excluded_file());
        }
    }

    fn send_pending_options(&mut self) {
        if self.requests.is_none() {
            return;
        }
        // Where the changes were made against where they would be written, before each
        // write: an agent that does not say where it reads is written nothing — not the
        // excluded list this window read from the default file over an agent's other
        // one (#849 review).
        if let Some(dropped) = self
            .pending_options
            .connected_to(self.agent_store().as_deref())
        {
            eprintln!(
                "[lbm-app] settings changed over another agent configuration than the \
                 agent's, or one it does not say, were not sent"
            );
            self.options_not_saved(&dropped);
            // Not left showing as if saved: the settings are read again from where they
            // are, and why they were not saved is said (#849 review).
            self.agent.refused = Some(AGENT_STORE_UNSAID.to_owned());
            self.refresh.invalidate();
        }
        if let Some((method, extra)) = self.pending_options.request() {
            let id = self.send(method, extra);
            self.pending_options.sent(id);
        }
    }

    /// What the agent said, in the bar's terms.
    ///
    /// **`saved` is still not taken from the agent, and that is still deliberate** —
    /// for a different reason now. The agent's `Snapshot.saved` is about *its* layout;
    /// this window edits its own copy, and what Save and Undo are for is the difference
    /// between that copy and the store. So the flag comes from the layout here, in
    /// [`App::ui`], and the agent's is ignored rather than fought with.
    /// What the agent said, and what the window must do about it.
    ///
    /// The deciding is [`lbm_app::conversation`]'s, which has no window and no socket and
    /// can therefore be tested; what is left here is the two things that need both.
    fn agent_said(&mut self, message: Message) {
        if let Message::Peers(state) = &message {
            self.peers_changed(state);
            return;
        }
        if let Message::PeerOverlayInput { machine_id, input } = &message {
            // Until the next frame acts on them, in order: moves merged, nothing that
            // ends a drag dropped (lbm_overlay::input::Gestures). Rulers off, there is
            // no drag to feed.
            if self.screen_overlay_mode != lbm_overlay::Mode::Rulers {
                self.remote_overlay_inputs.clear();
            } else if let Some(input) = self.remote_rulers.gesture(machine_id, input) {
                self.remote_overlay_inputs.push((), input);
            }
            return;
        }
        if let Message::Answer { id, result } = &message {
            if self.remote_wallpapers.answered(*id, result) {
                return;
            }
            if self.remote_rulers.answered(*id, result) {
                return;
            }
            let first = self.machines.state.is_none();
            if let Some(changed) = self.machines.answered(*id, result) {
                if changed {
                    self.machines_changed(first);
                }
                return;
            }
            if self.switching.as_ref().is_some_and(|s| s.id == *id) {
                self.switched(result);
                return;
            }
            if self.detaching.as_ref().is_some_and(|d| d.0 == *id) {
                let (_, monitor, detach) = self.detaching.take().expect("checked");
                match result {
                    // The agent holds it, and saved it: the reference follows.
                    Ok(_) => {
                        if let Some(layout) = self.layout.as_mut() {
                            layout.set_detach_when_hidden(&monitor, detach);
                        }
                        if let Some(reference) = self.saved.as_mut() {
                            reference.also(|l| l.set_detach_when_hidden(&monitor, detach));
                        }
                    }
                    Err(error) => {
                        self.switch_note = Some((monitor, format!("Not changed: {error}")));
                    }
                }
                return;
            }
            if self
                .separating
                .as_ref()
                .is_some_and(|(asked, _)| asked == id)
            {
                let monitor = self.separating.take().map(|(_, m)| m).unwrap_or_default();
                // Taken: the agent rebuilds, and the new layout comes as any rebuild's,
                // the refresh held until its state says so. Refused, or nothing to
                // change: the layout stays, and so do the edits it takes.
                match result {
                    Err(why) => {
                        self.separate_refused = Some((monitor, format!("Refused: {why}")));
                        self.separate_from = None;
                        self.refresh.release(false);
                    }
                    Ok(serde_json::Value::Bool(false)) => {
                        self.separate_from = None;
                        self.refresh.release(false);
                    }
                    Ok(_) => {}
                }
                return;
            }
            if self.preview_pending == Some(*id) {
                self.preview_answered(result);
            }
            // A document the agent took is what it now compares the next one with.
            if let Some(held) = self.held_pending.remove(id) {
                if result.is_ok() {
                    self.detected.agent_holds(held);
                }
            }
            if let Some(refused) = self.pending_options.answered(*id, result.is_err()) {
                let why = result.as_ref().err().map_or("", String::as_str);
                self.options_not_saved(&refused.refused_by(why));
            }
            if self.topology_pending == Some(*id) {
                self.topology_pending = None;
            }
            if self.remote.answered(*id, result) {
                return;
            }
            if self.vcp.answered(*id, result) {
                return;
            }
            if self.wallpaper.answered(*id, result) {
                self.wallpaper_preview_requested = self.wallpaper.error.is_none();
                return;
            }
            if let Some(changed) = self.outputs.answered(*id, result) {
                if changed {
                    self.refresh.invalidate();
                }
                return;
            }
            if self.probe.answered(*id, result) {
                return;
            }
        }
        for effect in self.agent.said(message, &mut self.state) {
            match effect {
                lbm_ui::Effect::Ask(press) => self.ask(press),
                lbm_ui::Effect::EndPreview => self.end_preview(),
            }
        }
        self.take_given_back();
        self.take_shown_sources();
        // The change of a panel's inputs is in the agent's state, and so is the layout
        // it rebuilt with it: the read that follows builds that layout, and adopting it
        // ends the wait for edits. The memory alone is said before the rebuild, and a
        // read then would be of the layout the agent is replacing (#849 review).
        if self.separating.is_none()
            && self.separate_from.as_ref().is_some_and(|before| {
                before.panels != self.agent.panels && before.layout != self.agent.layout
            })
        {
            self.separate_from = None;
            self.refresh.release(true);
        }
        if let Some(stamp) = self.agent.layout.clone() {
            if let (Some(layout), Some(revision)) = (&stamp.layout_id, stamp.revision) {
                self.wallpaper.observes(&lbm_app::wallpaper_editor::Key {
                    layout: layout.clone(),
                    revision,
                });
            }
            if self.refresh.observe(stamp, false, self.dirty()) {
                self.outputs.invalidate();
                self.vcp.select(None);
                self.remote.select(None);
                // Live ends with the layout it was previewing: the agent's rebuild ended
                // that preview too (`stop_previewing`). It is not turned back on by
                // itself once the reload lands; the user turns it on again, on the
                // document made for the desktop as it is now.
                self.state.live = false;
                self.previewed = None;
                self.drag = None;
            }
        }
        // A save that landed: what it sent is now what is on disk.
        if let Some(earned) = self.agent.earned() {
            self.saved = Some(earned);
        }
        if self.agent.heard {
            self.without_agent = None;
        }
    }

    /// The logo for one screen, uploaded once and kept.
    ///
    /// Rendered at a fixed size rather than at the band's: a texture re-uploaded every
    /// time the window is resized would be a decode and an upload per frame during a
    /// drag. The frame scales it down, which is what `Stretch="Uniform"` does anyway.
    fn logo(&mut self, ctx: &egui::Context, path: &str) -> Option<egui::TextureHandle> {
        if let Some(ready) = self.textures.get(path) {
            return Some(ready.clone());
        }
        let file = lbm_icons::resolve(&self.icons, path)?;
        let source = std::fs::read(file).ok()?;
        let colour = frame::logo_colour(&ctx.style_of(ctx.theme()).visuals);
        let tree = lbm_icons::load(
            &source,
            Rgba(colour.r(), colour.g(), colour.b(), colour.a()),
        )
        .ok()?;
        let logo = lbm_icons::render_logo(&tree, 512)?;
        let image = egui::ColorImage::from_rgba_premultiplied(logo.size, &logo.pixels);
        let handle = ctx.load_texture(path, image, egui::TextureOptions::LINEAR);
        self.textures.insert(path.to_owned(), handle.clone());
        Some(handle)
    }

    /// The screen in hand, if there is one: which of `monitors` it is, how far it has
    /// really gone in millimetres, and what it lines up with on the way.
    ///
    /// One function for both because the two must not disagree: the lines say why the
    /// screen is where it is, so they have to come from the same call that put it there.
    ///
    /// `anchors` is the Ctrl key, inverted — see [`drag::snap`]. It is read on every
    /// frame of the gesture rather than at the press, because that is when the user
    /// reaches for it: they drag, watch it jump flush, and then hold Ctrl to say no.
    fn held(
        &self,
        monitors: &[MapMonitor<'_>],
        fit: &map::Fit,
        anchors: bool,
    ) -> Option<(usize, (f64, f64), drag::Snap)> {
        if self.mode != lbm_ui::mode::Mode::Location {
            return None;
        }
        let drag = self.drag.as_ref()?;
        let i = monitors.iter().position(|m| m.id == drag.id)?;
        // Points back to millimetres, `FrameMover.cs:172`. The ratio should not be zero
        // here — a screen was drawn, so it was drawn at some scale — but dividing by it
        // is not a thing to do on a should.
        if fit.ratio <= 0.0 || !fit.ratio.is_finite() {
            return None;
        }
        let free = (drag.by.x as f64 / fit.ratio, drag.by.y as f64 / fit.ratio);
        let others: Vec<drag::Screen> = monitors
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, m)| drag::Screen::from(m))
            .collect();
        let snap = drag::snap(drag::Screen::from(&monitors[i]), free, &others, anchors);
        Some((i, (free.0 + snap.offset.0, free.1 + snap.offset.1), snap))
    }

    /// What a click, a move or a drop means.
    ///
    /// A **drop is the only thing here that touches the layout**, which is the C#'s shape
    /// too: the mover carries its own position while the gesture lasts and writes it into
    /// the model in `EndMove`. Nothing leaves this process either way — the edit lives in
    /// the window's copy of the layout until there is a Save to send it anywhere.
    fn acted_on_the_map(
        &mut self,
        did: Option<Did>,
        total: Option<(f64, f64)>,
        ctx: &egui::Context,
    ) {
        // A mode change cancels a move, including a late release or lost-pointer drop.
        if self.mode != lbm_ui::mode::Mode::Location {
            self.drag = None;
            if !matches!(did, Some(Did::Clicked(_))) {
                return;
            }
        }
        match did {
            Some(Did::Clicked(id)) => {
                if self.selected.as_ref() != Some(&id) {
                    self.property_error = None;
                }
                self.resistance.select_monitor(&id);
                self.selected = Some(id);
                self.drag = None;
            }
            Some(Did::Dragged { id, by }) => self.drag = Some(Drag { id, by }),
            Some(Did::Dropped { id }) => self.drop_it(&id, total),
            // A drag that stops being reported without a drop — the window losing the
            // pointer mid-gesture — is a drop, not a screen left hanging.
            // `MonitorLocationView.axaml.cs:177-182` ends the move the same way, on the
            // button no longer being down rather than on a release it may never see.
            None => {
                if self.drag.is_some() && !ctx.input(|i| i.pointer.any_down()) {
                    let id = self.drag.as_ref().map(|d| d.id.clone()).unwrap_or_default();
                    self.drop_it(&id, total);
                }
            }
        }
    }

    /// Writes the drop into the layout and reads the screens back out of it.
    fn drop_it(&mut self, id: &str, total: Option<(f64, f64)>) {
        self.drag = None;
        let (Some(layout), Some(by)) = (self.layout.as_mut(), total) else {
            return;
        };
        drag::drop_screen(layout, id, by);
        // Not "move that one screen": compaction can shift any of them, so what is drawn
        // next is read off the layout whole.
        self.screens = screens_of(layout, self.mode);
    }

    /// Which modes this window can offer right now.
    ///
    /// `vcp_enabled` is the user's setting, read off the layout the window holds — the
    /// same `VcpControl` the C# button follows. The wallpaper editor also offers local
    /// previews on unsupported desktops; only Apply needs the agent’s native service.
    fn offered(&self) -> lbm_ui::mode::Offered {
        lbm_ui::mode::Offered {
            vcp_enabled: self
                .layout
                .as_deref()
                .is_some_and(|l| l.options.vcp_control),
            wallpaper_supported: self.wallpaper.key.is_some(),
        }
    }

    /// The screens as the views want them, logos resolved.
    fn monitors<'a>(
        &'a self,
        logos: &'a HashMap<String, egui::TextureHandle>,
    ) -> Vec<MapMonitor<'a>> {
        self.screens
            .iter()
            .map(|s| MapMonitor {
                id: &s.id,
                name: &s.name,
                mm_outside: s.mm_outside,
                mm_content: s.mm_content,
                // The editor's preview is of this desktop; a screen showing a remote
                // shows that remote's wallpaper, every other one this desktop's.
                wallpaper: (self.mode == lbm_ui::mode::Mode::Wallpaper)
                    .then(|| self.wallpapers.get(&s.id))
                    .flatten()
                    .or_else(|| self.remote_texture(&s.id))
                    .or_else(|| self.desktop_textures.get(&s.id)),
                logo: s
                    .logo
                    .as_ref()
                    .and_then(|p| p.to_str())
                    .and_then(|p| logos.get(p)),
                details: if self.mode == lbm_ui::mode::Mode::Location {
                    &[]
                } else {
                    &s.details
                },
                probe: if matches!(
                    self.mode,
                    lbm_ui::mode::Mode::Resistance
                        | lbm_ui::mode::Mode::Info
                        | lbm_ui::mode::Mode::Location
                ) {
                    None
                } else {
                    self.probe.overlay(&s.source_id, s.pixels)
                },
            })
            .collect()
    }

    fn probe_tick(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        let key = if self.show_probe
            && self.mode != lbm_ui::mode::Mode::Resistance
            && matches!(self.view, View::Map | View::List)
            && self.requests.is_some()
            && !self.refresh.pending()
            && self.drag.is_none()
        {
            self.layout
                .as_ref()
                .zip(self.agent.layout.as_ref().and_then(|s| s.revision))
                .map(|(layout, revision)| lbm_app::probe::Key::of(layout, revision))
        } else {
            None
        };
        self.probe.want(key, now);
        if let Some(extra) = self.probe.ready(now) {
            if let Some(requests) = &self.requests {
                let id = self.next_id;
                self.next_id += 1;
                // This answer belongs to the report, never to a pending Save/Start.
                self.probe.sent(id);
                if requests.send((id, "ProbeLayout", extra)).is_err() {
                    self.probe
                        .answered(id, &Err("the agent stopped listening".into()));
                }
            }
        }
        if self.probe.waiting() {
            ctx.request_repaint_after(lbm_app::probe::DEBOUNCE);
        }
    }

    fn output_blocked(&self) -> Option<&'static str> {
        if self.requests.is_none() {
            Some("Connect to the agent to change displays.")
        } else if self.refresh.pending() {
            Some("Wait for the screen configuration to reload.")
        } else if self.dirty() {
            Some("Save or undo your edits before changing system displays.")
        } else if self.state.is_virtual || self.layout.as_ref().is_some_and(|l| l.is_virtual()) {
            Some("A foreign layout cannot change system displays.")
        } else if self.agent.enabled != Some(false)
            || self.agent.previewing
            || self.state.live
            || self.agent.suspended
            || matches!(
                self.state.engine,
                lbm_ui::Engine::Running | lbm_ui::Engine::Paused
            )
        {
            Some("Stop the engine and end the preview before changing displays.")
        } else if self.layout.is_none()
            || self
                .agent
                .layout
                .as_ref()
                .and_then(|s| s.revision)
                .is_none()
        {
            Some("A current layout and an up-to-date agent are required.")
        } else if self.state.waiting {
            Some("Wait for the current operation to finish.")
        } else {
            None
        }
    }

    fn wallpaper_key(&self) -> Option<lbm_app::wallpaper_editor::Key> {
        let layout = self.layout.as_ref()?;
        let stamp = self.agent.layout.as_ref()?;
        if stamp.layout_id.as_deref() != Some(&layout.id) || self.refresh.pending() {
            return None;
        }
        Some(lbm_app::wallpaper_editor::Key {
            layout: layout.id.clone(),
            revision: stamp.revision?,
        })
    }
    fn wallpaper_request(&mut self, read: bool) {
        let Some(requests) = &self.requests else {
            return;
        };
        if self.wallpaper.busy() {
            return;
        }
        let id = self.next_id;
        let (method, extra) = if read {
            let Some(key) = self.wallpaper_key() else {
                return;
            };
            ("WallpaperSettings", self.wallpaper.read(id, key))
        } else {
            let Some(extra) = self.wallpaper.apply(id) else {
                return;
            };
            ("ApplyWallpaper", extra)
        };
        self.next_id += 1;
        if requests.send((id, method, extra)).is_err() {
            self.wallpaper
                .answered(id, &Err("The agent stopped listening.".into()));
        }
    }
    /// The remote wallpaper of the screen `monitor` shows, when it shows a remote.
    fn remote_texture(&self, monitor: &str) -> Option<&egui::TextureHandle> {
        let key = lbm_app::remote_wallpapers::key_of(self.layout.as_deref()?, monitor)?;
        self.remote_textures.get(&key)
    }

    /// Asks for the remotes' wallpapers the agent holds and this window does not, and
    /// uploads them once they are in. Nothing on a timer: the agent's `Peers` event says
    /// when there is something new.
    fn sync_remote_wallpapers(&mut self, ctx: &egui::Context) {
        if let Some(requests) = &self.requests {
            for (machine, extra) in self.remote_wallpapers.wanted() {
                let id = self.next_id;
                self.next_id += 1;
                self.remote_wallpapers.sent(id, machine);
                if requests.send((id, "PeerWallpapers", extra)).is_err() {
                    self.remote_wallpapers
                        .answered(id, &Err("the agent stopped listening".into()));
                }
            }
        }
        if !self.remote_wallpapers.take_changed() {
            return;
        }
        self.remote_textures = self
            .remote_wallpapers
            .pictures()
            .map(|(key, pixels)| {
                let size = [pixels.width() as usize, pixels.height() as usize];
                let texture = ctx.load_texture(
                    format!("remote-wallpaper:{key}"),
                    egui::ColorImage::from_rgba_unmultiplied(size, pixels),
                    egui::TextureOptions::LINEAR,
                );
                (key, texture)
            })
            .collect();
        ctx.request_repaint();
    }

    fn sync_wallpaper(&mut self, ctx: &egui::Context) {
        if let Some(layout) = &self.layout {
            // This desktop's pictures, for this machine's screens: a remote screen's
            // pixel rectangle would cut a piece of the local wallpaper out for it.
            if let Some(pictures) = self
                .desktop_wallpaper
                .poll(&lbm_app::machines::local_view(layout))
            {
                self.desktop_textures.clear();
                for (id, pixels) in pictures {
                    let size = [pixels.width() as usize, pixels.height() as usize];
                    self.desktop_textures.insert(
                        id.clone(),
                        ctx.load_texture(
                            format!("desktop-wallpaper:{id}"),
                            egui::ColorImage::from_rgba_unmultiplied(size, &pixels),
                            egui::TextureOptions::LINEAR,
                        ),
                    );
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if let Some(key) = self.wallpaper_key() {
            self.wallpaper.observes(&key);
            if self.requests.is_some()
                && !self.wallpaper.busy()
                && (self.wallpaper.key.is_none()
                    || (self.wallpaper.stale && !self.wallpaper.dirty()))
            {
                self.wallpaper_request(true);
            }
        } else if self.wallpaper.key.is_some() && !self.wallpaper.stale {
            self.wallpaper.disconnect();
        }
        if self.wallpaper_preview_requested && self.wallpaper_preview_busy.is_none() {
            self.wallpaper_preview_requested = false;
            self.preview_wallpaper(ctx);
        }
    }
    fn preview_wallpaper(&mut self, ctx: &egui::Context) {
        if self.wallpaper_preview_busy.is_some() {
            return;
        }
        let (Some(layout), Some(settings)) = (self.layout.clone(), self.wallpaper.draft.clone())
        else {
            return;
        };
        self.wallpaper.preview_generation += 1;
        let generation = self.wallpaper.preview_generation;
        self.wallpaper_preview_busy = Some(generation);
        self.wallpaper.error = None;
        let found = self.found.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let document = Box::new(lbm_store::LayoutDocument::of(&layout));
            let result = (|| {
                if settings.mode == lbm_store::wallpaper_settings::WallpaperMode::Span {
                    let path = settings
                        .span_image_path
                        .as_deref()
                        .filter(|p| !p.is_empty())
                        .ok_or("Choose a panorama image.")?;
                    let pixels = lbm_wallpaper::render::decode(std::path::Path::new(path))?;
                    let size =
                        lbm_layout::geo::Size::new(pixels.width().into(), pixels.height().into());
                    let pixels = image::DynamicImage::ImageRgba8(pixels)
                        .thumbnail(2048, 2048)
                        .into_rgba8();
                    Ok(WallpaperPreview {
                        screens: Vec::new(),
                        panorama: Some((path.to_owned(), size, pixels)),
                    })
                } else {
                    let screens = if settings.per_screen.is_empty() {
                        Vec::new()
                    } else {
                        // This desktop's screens: the remote ones have wallpapers of
                        // their own, set on their machine.
                        lbm_wallpaper::render::paint(
                            &lbm_app::machines::local_view(&layout),
                            &settings,
                            true,
                        )?
                    };
                    Ok(WallpaperPreview {
                        screens,
                        panorama: None,
                    })
                }
            })();
            let _ = found.send(Found::WallpaperPreview {
                generation,
                document,
                result,
            });
            ctx.request_repaint();
        });
    }
    fn browse_wallpaper(&mut self, ctx: &egui::Context) {
        if self.wallpaper_picking {
            return;
        }
        let Some(choice) = self.begin_file_choice() else {
            return;
        };
        let found = self.found.clone();
        let ctx = ctx.clone();
        let parent = self.picker_parent.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("lbm-image-picker".into())
            .spawn(move || {
                // The worker owns its request; an unwind does not resume a mutated
                // editor. Native parent resources are released by their guards.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    lbm_app::image_picker::choose(parent, choice.current_path())
                }))
                .unwrap_or_else(|_| {
                    Err("The image chooser stopped unexpectedly. You can paste a path or drop an image.".into())
                });
                let _ = found.send(Found::WallpaperFile {
                    choice: Box::new(choice),
                    result,
                });
                ctx.request_repaint();
            })
        {
            self.wallpaper_picking = false;
            self.wallpaper_choice_context = None;
            self.wallpaper.error = Some(format!("Could not open the image chooser: {e}"));
        }
    }
    fn wallpaper_choice_here(&self) -> (View, bool, lbm_ui::mode::Mode, Option<String>) {
        // The settings drawer covers the editor: opening it leaves the choice's context.
        (
            self.view,
            self.settings_open,
            self.mode,
            self.selected.clone(),
        )
    }
    fn begin_file_choice(&mut self) -> Option<lbm_app::wallpaper_editor::FileChoice> {
        let choice = self.wallpaper.choose_file(self.selected.as_deref())?;
        self.wallpaper_picking = true;
        self.wallpaper_choice_context = Some(self.wallpaper_choice_here());
        Some(choice)
    }
    /// The portal dialog is not modal: the user can leave Wallpaper or pick another
    /// screen and come back before answering. Run on every pass, before answers land.
    fn retire_departed_file_choice(&mut self) {
        if self
            .wallpaper_choice_context
            .as_ref()
            .is_some_and(|at| *at != self.wallpaper_choice_here())
        {
            self.wallpaper_choice_context = None;
            self.wallpaper.abandon_file_choice();
        }
    }
    fn wallpaper_file_chosen(
        &mut self,
        choice: lbm_app::wallpaper_editor::FileChoice,
        result: lbm_app::image_picker::Selection,
    ) {
        self.retire_departed_file_choice();
        self.wallpaper_picking = false;
        self.wallpaper_choice_context = None;
        if !self.wallpaper_editable() {
            self.wallpaper.abandon_file_choice();
            return;
        }
        if !self.settings_open
            && matches!(self.view, View::Map | View::List)
            && self.mode == lbm_ui::mode::Mode::Wallpaper
            && self
                .wallpaper
                .file_chosen(choice, self.selected.as_deref(), result)
        {
            self.wallpaper_preview_requested = true;
        }
    }

    /// Whether the wallpaper draft takes edits now: not while the agent works on it, and
    /// not while the layout is about to be read again (a panel's inputs kept apart or
    /// merged, a display change): a draft edited then is made for monitors the next
    /// read replaces, and is left dirty and stale on them (#849 review). File drops,
    /// the file chooser's answer and the panorama framing all go through here.
    fn wallpaper_editable(&self) -> bool {
        !self.wallpaper.busy() && !self.refresh.pending()
    }

    fn wallpaper_panel(&mut self, ui: &mut egui::Ui) {
        if !matches!(self.view, View::Map | View::List)
            || self.mode != lbm_ui::mode::Mode::Wallpaper
        {
            return;
        }
        let stable =
            self.wallpaper_key().is_some() && self.requests.is_some() && !self.wallpaper.stale;
        let can_apply = stable
            && self.wallpaper.supported
            && !self.wallpaper.busy()
            && !self.dirty()
            && !self.state.live
            && !self.agent.previewing
            && !self.agent.suspended
            && !(self.outputs.changing() || self.topology_pending.is_some());
        lbm_ui::properties::panel(ui, |ui| {
            if self.settings_open {
                ui.disable();
            }
            egui::ScrollArea::vertical().show(ui,|ui|{
            lbm_ui::mode::heading(ui, lbm_ui::mode::Mode::Wallpaper);
            self.screen_selector(ui);
            if !stable {
                ui.label("The connection or displays changed. Your wallpaper edits are kept; reload before applying.");
            }
            if !self.wallpaper.supported {
                ui.label("Desktop application is unavailable. You can still preview locally.");
            }
            if self.dirty() || self.state.live || self.agent.previewing {
                ui.label("Save the physical layout and end Live before applying wallpaper.");
            }
            if self.wallpaper.busy() {
                ui.label("Waiting for the agent…");
            }
            if self.wallpaper_picking {ui.label("Choose an image in the file chooser, or cancel there.");}
            if self.wallpaper_preview_busy.is_some() {
                ui.label("Preparing preview…");
            }
            if let Some(e) = &self.wallpaper.error {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            if let Some(status) = &self.wallpaper.status {
                ui.label(status);
            }
            if ui
                .add_enabled(
                    !self.wallpaper.busy()
                        && self.requests.is_some()
                        && self.wallpaper_key().is_some(),
                    egui::Button::new("Reload saved wallpaper (discard edits)"),
                )
                .clicked()
            {
                self.wallpaper_request(true);
            }
            let mut action = None;
            // The wallpaper is this desktop's: a screen showing another machine has its
            // own, set over there.
            let remote = self.selected_remote();
            if let Some(machine) = &remote {
                lbm_ui::machines::on_another_machine(ui, machine);
            }
            let editable = self.wallpaper_editable() && remote.is_none();
            if self.refresh.pending() {
                ui.label("Waiting for the screens to be read again before editing the wallpaper.");
            }
            if let Some(settings) = &mut self.wallpaper.draft {
                let before = settings.clone();
                ui.add_enabled_ui(editable, |ui| {
                    action = lbm_ui::wallpaper_editor::panel(
                        ui,
                        settings,
                        self.selected.as_deref(),
                        can_apply,
                        !self.wallpaper_picking,
                    );
                });
                if *settings != before {
                    self.wallpaper.preview_generation += 1;
                    if settings.span_image_path != before.span_image_path || settings.mode != before.mode {
                        self.panorama_editor = Default::default();
                        self.wallpaper_preview_requested = true;
                    }
                    self.wallpaper.status =
                        Some("Wallpaper edits are not applied to the desktop.".into());
                }
            }
            match action {
                Some(lbm_ui::wallpaper_editor::Action::Browse)=>self.browse_wallpaper(ui.ctx()),
                Some(lbm_ui::wallpaper_editor::Action::Preview) => {
                    self.wallpaper_preview_requested = true
                }
                Some(lbm_ui::wallpaper_editor::Action::Apply) => self.wallpaper_request(false),
                Some(lbm_ui::wallpaper_editor::Action::Reset) => {
                    self.panorama_editor = Default::default();
                    self.wallpaper.reset();
                    self.wallpaper_preview_requested = true;
                }
                None => {}
            }
            });
        });
        if self.wallpaper_preview_requested {
            ui.ctx().request_repaint();
        }
    }

    fn inline_properties<'a>(
        &self,
        ui: &mut egui::Ui,
        placements: impl Iterator<Item = (&'a str, lbm_ui::frame::Drawn)>,
        edits: &mut Vec<(String, lbm_ui::properties::Edit)>,
    ) -> Option<&'a str> {
        use lbm_ui::mode::Mode;
        if !matches!(self.mode, Mode::Info | Mode::Location | Mode::Size) {
            return None;
        }
        let layout = self.layout.as_deref()?;
        let enabled = !layout.is_virtual()
            && !self.refresh.pending()
            && !(self.outputs.changing() || self.topology_pending.is_some())
            && self.drag.is_none()
            && !self.screen_input.active();
        let mut picked = None;
        for (id, drawn) in placements {
            if matches!(self.mode, Mode::Info | Mode::Location) {
                if let Some(info) = lbm_app::properties::monitor_info(layout, id) {
                    let presentation = if self.mode == Mode::Location {
                        lbm_ui::monitor_info::Presentation::Location
                    } else {
                        lbm_ui::monitor_info::Presentation::Info
                    };
                    lbm_ui::monitor_info::draw(ui, drawn.content, &info, presentation);
                }
                if let Some(screen) = self.screens.iter().find(|s| s.id == id) {
                    if let Some(probe) = self.probe.overlay(&screen.source_id, screen.pixels) {
                        probe.draw(ui, drawn.content);
                    }
                }
            }
            let interaction = ui
                .add_enabled_ui(enabled, |ui| match self.mode {
                    Mode::Location => lbm_app::properties::location(layout, id)
                        .map(|value| lbm_ui::inline::location(ui, id, drawn.content, &value)),
                    Mode::Size => lbm_app::properties::size(layout, id)
                        .map(|value| lbm_ui::inline::size(ui, id, &drawn, &value)),
                    _ => None,
                })
                .inner;
            if let Some(interaction) = interaction {
                if interaction.engaged {
                    picked = Some(id);
                }
                edits.extend(
                    interaction
                        .edits
                        .into_iter()
                        .map(|edit| (id.to_owned(), edit)),
                );
            }
        }
        picked
    }

    fn screen_selector(&mut self, ui: &mut egui::Ui) {
        let previous = self.selected.clone();
        let mut single = self.view == View::List;
        let monitors = self
            .layout
            .as_ref()
            .map(|layout| {
                layout
                    .monitors()
                    .iter()
                    .map(|monitor| {
                        let name = layout
                            .model(&monitor.model)
                            .and_then(|model| model.pnp_device_name.as_deref())
                            .unwrap_or(&monitor.id);
                        (monitor.id.as_str(), name)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        lbm_ui::properties::monitor_selector(ui, &mut self.selected, &monitors, &mut single);
        if single != (self.view == View::List) {
            self.view = if single { View::List } else { View::Map };
            self.drag = None;
            self.resistance.cancel();
            self.screen_overlay_mode = lbm_overlay::Mode::Off;
            self.screen_overlay.clear();
        }
        if previous != self.selected {
            self.outputs.panel.confirm = None;
            self.resistance.clear();
            self.property_error = None;
        }
    }

    fn properties(&mut self, ui: &mut egui::Ui) {
        if self.mode == lbm_ui::mode::Mode::Wallpaper {
            return;
        }
        let location = self.mode == lbm_ui::mode::Mode::Location;
        if location && self.requests.is_some() && self.outputs.needs_read() {
            self.output_request("DisplayOutputs", serde_json::json!({}), false);
        }
        lbm_ui::properties::panel(ui, |ui| {
            if self.settings_open {
                ui.disable();
            }
            lbm_ui::mode::heading(ui, self.mode);
            if self.mode == lbm_ui::mode::Mode::Resistance {
                if let Some(layout) = self.layout.as_mut() {
                    let mut defaults = layout.options.resistance_defaults;
                    let enabled = !layout.is_virtual()
                        && !self.refresh.pending()
                        && !(self.outputs.changing() || self.topology_pending.is_some())
                        && !self.resistance.active();
                    if ui
                        .add_enabled_ui(enabled, |ui| {
                            lbm_ui::resistance::defaults(ui, &mut defaults)
                        })
                        .inner
                    {
                        layout.edit_options(|o| o.resistance_defaults = defaults);
                        self.probe.want(None, std::time::Instant::now());
                        self.next_screen_overlay = std::time::Instant::now();
                    }
                    self.resistance.defaults = defaults;
                }
            }
            if location {
                self.placement_properties(ui);
                ui.separator();
            }
            self.screen_selector(ui);
            self.source_switch(ui);
            self.inputs_separate(ui);
            self.screen_overlay_controls(ui);
            egui::ScrollArea::vertical()
                .id_salt(("monitor-properties-scroll", self.mode.id()))
                .show(ui, |ui| {
                    // Of a shared screen, or of one whose other machine is gone with the
                    // link. Too long to stay above the controls of a short window.
                    if let Some(off) = self.selected.as_deref().and_then(|id| self.still_off(id)) {
                        ui.colored_label(ui.visuals().error_fg_color, off);
                        ui.separator();
                    }
                    if location {
                        self.crossing_controls(ui);
                        ui.separator();
                    }
                    self.monitor_properties(ui);
                    // Inside the scrolled part and after the monitor's own controls, so a
                    // short window still reaches brightness and contrast.
                    if self.mode == lbm_ui::mode::Mode::Vcp {
                        ui.separator();
                        self.test_pattern_controls(ui);
                    }
                    if location {
                        self.system_display_properties(ui);
                    }
                });
        });
    }

    fn monitor_properties(&mut self, ui: &mut egui::Ui) {
        if self.mode == lbm_ui::mode::Mode::Vcp {
            self.vcp_properties(ui);
            return;
        }
        let Some(layout) = &self.layout else {
            ui.label("Waiting for displays…");
            return;
        };
        if !matches!(
            self.mode,
            lbm_ui::mode::Mode::Size
                | lbm_ui::mode::Mode::Location
                | lbm_ui::mode::Mode::Info
                | lbm_ui::mode::Mode::Resistance
        ) {
            return;
        }
        let Some(id) = self.selected.clone() else {
            ui.label("Select a screen on the map, in the list or above.");
            return;
        };
        let blocked = self.refresh.pending()
            || (self.outputs.changing() || self.topology_pending.is_some())
            || self.drag.is_some();
        let mut edits = Vec::new();
        let mut section_edit = None;
        ui.push_id(("properties", &id), |ui| {
            ui.vertical(|ui| {
                if self.mode == lbm_ui::mode::Mode::Resistance {
                    let monitors = lbm_app::resistance::monitors(layout);
                    section_edit = ui
                        .add_enabled_ui(
                            !blocked && !layout.is_virtual() && !self.resistance.active(),
                            |ui| {
                                self.resistance.panel(
                                    ui,
                                    &monitors,
                                    &id,
                                    layout.options.max_travel_distance,
                                )
                            },
                        )
                        .inner;
                    return;
                }
                if self.mode == lbm_ui::mode::Mode::Info {
                    lbm_ui::icons::title(
                        ui,
                        lbm_ui::icons::Icon::Chip,
                        "Detected · last display refresh",
                    );
                    let report = layout
                        .monitors()
                        .iter()
                        .find(|m| m.id == id)
                        .and_then(|m| m.device_id.as_ref())
                        .and_then(|device| self.reports.get(device));
                    if let Some(rows) = report {
                        lbm_ui::properties::rows(ui, rows);
                    } else {
                        ui.label("No hardware report available for this monitor.");
                    }
                    ui.separator();
                    lbm_ui::icons::title(ui, lbm_ui::icons::Icon::Layout, "Current layout");
                    lbm_ui::properties::rows(ui, &lbm_app::properties::layout_info(layout, &id));
                    return;
                }
                if self.mode == lbm_ui::mode::Mode::Location {
                    lbm_ui::icons::title(ui, lbm_ui::icons::Icon::Move, "Physical position");
                    if let Some(location) = lbm_app::properties::location(layout, &id) {
                        edits = ui
                            .add_enabled_ui(!blocked && !layout.is_virtual(), |ui| {
                                lbm_ui::properties::location(ui, &id, &location)
                            })
                            .inner;
                    }
                    if let Some(monitor) = layout.monitor(&id) {
                        ui.separator();
                        for (name, value) in
                            details_of(layout, monitor, self.mode).into_iter().skip(2)
                        {
                            ui.label(format!("{name}: {value}"));
                        }
                    }
                    return;
                }
                let Some(size) = lbm_app::properties::size(layout, &id) else {
                    ui.label("No active source for this monitor.");
                    return;
                };
                edits = ui
                    .add_enabled_ui(!blocked && !layout.is_virtual(), |ui| {
                        lbm_ui::properties::size(ui, &id, &size)
                    })
                    .inner;
            });
        });
        if let Some(action) = section_edit {
            self.section_edit(action);
        }
        for edit in edits {
            if let Some(layout) = self.layout.as_mut() {
                match lbm_app::properties::apply(
                    layout,
                    (self.requests.is_some() && !self.agent_keeps_intrinsic_size)
                        .then_some(&self.detected),
                    &id,
                    edit,
                ) {
                    Ok(()) => {
                        self.property_error = None;
                        self.screens = screens_of(layout, self.mode);
                        self.probe.want(None, std::time::Instant::now());
                    }
                    Err(error) => self.property_error = Some(error),
                }
            }
        }
        if let Some(error) = &self.property_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn placement_blocked(&self) -> Option<&'static str> {
        if self.requests.is_none() {
            Some("Connect to the agent to synchronize positions.")
        } else if self.refresh.pending() {
            Some("Reload the screen configuration first.")
        } else if self.layout.as_ref().is_none_or(|l| l.is_virtual()) {
            Some("A local screen layout is required.")
        } else if self.agent.suspended {
            Some("The display session is suspended.")
        } else if self.state.waiting
            || self.outputs.busy()
            || self.topology_pending.is_some()
            || self.drag.is_some()
        {
            Some("Wait for the current operation to finish.")
        } else {
            None
        }
    }

    fn place_from_system(&mut self) {
        if self.placement_blocked().is_some() {
            return;
        }
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        layout.set_locations_from_system_configuration(true);
        self.screens = screens_of(layout, self.mode);
        self.property_error = None;
        self.probe.want(None, std::time::Instant::now());
        self.next_screen_overlay = std::time::Instant::now();
    }

    fn placement_properties(&mut self, ui: &mut egui::Ui) {
        let blocked = self.placement_blocked();
        let needs_stop = cfg!(windows)
            && (self.agent.enabled != Some(false)
                || self.agent.previewing
                || self.state.live
                || matches!(
                    self.state.engine,
                    lbm_ui::Engine::Running | lbm_ui::Engine::Paused
                ));
        let action = self
            .placement
            .show(ui, blocked, needs_stop, cfg!(target_os = "linux"));
        match action {
            Some(lbm_ui::placement::Action::FromSystem) => self.place_from_system(),
            Some(lbm_ui::placement::Action::Preview) => self.dry_run_topology(),
            Some(lbm_ui::placement::Action::Apply) => self.apply_topology(),
            None => {}
        }
    }

    fn system_display_properties(&mut self, ui: &mut egui::Ui) {
        // Linux connectors and Windows target interface paths are both carried here;
        // monitor IDs and display names are not output identities.
        // A monitor showing another machine is no output of this one: nothing in this
        // machine's list stands for it, whatever its connector is called over there.
        let remote = self.selected_remote();
        if let Some(machine) = &remote {
            ui.add_space(12.0);
            ui.separator();
            lbm_ui::machines::on_another_machine(ui, machine);
        }
        let selected = self.layout.as_deref().and_then(|layout| {
            let monitor = layout.monitor(self.selected.as_deref()?)?;
            let source = layout
                .source(monitor.active_source.as_deref()?)
                .filter(|s| s.source.is_local())?;
            source
                .source
                .interface_path
                .as_ref()
                .filter(|path| !path.is_empty())
                .cloned()
        });
        if self.outputs.panel.selected != selected {
            self.outputs.panel.confirm = None;
        }
        self.outputs.panel.selected = selected;
        if !self.outputs.panel.wanted(self.outputs.outputs.as_ref()) {
            return;
        }
        ui.add_space(12.0);
        ui.separator();
        let blocked = self.output_blocked();
        let busy = self.outputs.busy();
        let can_stop = self.requests.is_some()
            && !self.state.waiting
            && (self.agent.enabled == Some(true)
                || self.agent.previewing
                || matches!(
                    self.state.engine,
                    lbm_ui::Engine::Running | lbm_ui::Engine::Paused
                ));
        let warn = self
            .layout
            .as_ref()
            .is_none_or(|l| l.options.show_monitor_action_warning);
        let action = self.outputs.panel.draw(
            ui,
            self.outputs.outputs.as_ref(),
            blocked,
            busy,
            warn,
            can_stop,
        );
        if let Some(error) = &self.outputs.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(action) = action {
            self.output_action(action);
        }
    }

    fn section_edit(&mut self, action: lbm_ui::resistance::Action) {
        if self.refresh.pending() || (self.outputs.changing() || self.topology_pending.is_some()) {
            return;
        }
        if let Some(layout) = self.layout.as_mut() {
            match lbm_app::resistance::apply(layout, action) {
                Ok(selected) => {
                    self.resistance.selected = selected;
                    self.property_error = None;
                    self.probe.want(None, std::time::Instant::now());
                }
                Err(error) => self.property_error = Some(error),
            }
        }
    }

    fn screen_overlay_controls(&mut self, ui: &mut egui::Ui) {
        use lbm_overlay::Mode;
        let (mode, label, selected) = match self.mode {
            // Rulers measure the selected panel, on every screen: this machine's and the
            // remotes' (remote_rulers). A remote's panel measures as well as a local one,
            // its millimetres being the layout's.
            lbm_ui::mode::Mode::Location => {
                (Mode::Rulers, "Rulers on screens", self.selected.is_some())
            }
            lbm_ui::mode::Mode::Resistance => (Mode::Resistance, "Resistance on screens", true),
            _ => return,
        };
        let available = !self.settings_open
            && lbm_overlay::SUPPORTED
            && self.requests.is_some()
            && !self.refresh.pending()
            && !(self.outputs.changing() || self.topology_pending.is_some())
            && !self.agent.suspended
            && self.layout.as_ref().is_some_and(|l| !l.is_virtual());
        let icon = if mode == Mode::Rulers {
            lbm_ui::icons::Icon::Size
        } else {
            lbm_ui::icons::Icon::Border
        };
        if lbm_ui::icons::toggle(
            ui,
            icon,
            label,
            self.screen_overlay_mode == mode,
            available && selected,
        )
        .clicked()
        {
            self.screen_overlay_mode = if self.screen_overlay_mode == mode {
                Mode::Off
            } else {
                mode
            };
            self.screen_overlay_error = None;
            self.next_screen_overlay = std::time::Instant::now();
        }
        if !lbm_overlay::SUPPORTED {
            ui.small("Screen overlays are unavailable on this platform.");
        }
        if self.screen_overlay_mode == mode {
            ui.small(if mode == Mode::Rulers {
                "Drag to align · wheel to scale · Ctrl: fine · Shift: coarse · Esc to cancel/hide"
            } else {
                "Drag to draw/move/resize · double-click to fill · Ctrl: no snap · Delete · Esc"
            });
        }
        if let Some(error) = &self.screen_overlay_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.screen_overlay_mode == mode && mode == Mode::Rulers {
            if let Some(error) = self.remote_rulers.error() {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }
        ui.add_space(5.0);
    }

    fn crossing_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            lbm_ui::icons::glyph(ui, lbm_ui::icons::Icon::Crossing);
            ui.checkbox(&mut self.show_probe, "Show crossings")
        })
        .inner
        .on_hover_text("Green: a passage. Red: a wall. Resistance is bypassed for this geometric report. Probing does not start or change the mouse engine.");
        if !self.show_probe {
            return;
        }
        ui.small("Green: passage · Red: wall · Resistance bypassed");
        if let Some(error) = &self.probe.error {
            ui.colored_label(
                ui.visuals().error_fg_color,
                format!("Crossings unavailable: {error}"),
            );
            if lbm_ui::icons::action(ui, lbm_ui::icons::Icon::Refresh, "Retry crossings", true)
                .clicked()
            {
                self.probe.retry(std::time::Instant::now());
                ui.ctx().request_repaint();
            }
        } else if self.probe.waiting() {
            ui.small("Checking crossings…");
        } else if self.requests.is_none() {
            ui.small("Connect to the agent to show crossings");
        } else if self
            .agent
            .layout
            .as_ref()
            .is_some_and(|s| s.revision.is_none())
        {
            ui.small("Update the agent to show crossings");
        }
    }

    fn screen_overlay_input(&mut self) {
        let allowed = !self.settings_open
            && self.requests.is_some()
            && !self.refresh.pending()
            && !(self.outputs.changing() || self.topology_pending.is_some())
            && !self.agent.suspended
            && matches!(self.view, View::Map | View::List)
            && self.screen_overlay_mode != lbm_overlay::Mode::Off;
        // This machine's surfaces, then the remotes': theirs were checked against what
        // was sent there when they came (remote_rulers::gesture).
        let local = self
            .screen_overlay
            .take_input()
            .into_iter()
            .map(|i| (i, false));
        let remote: Vec<_> = std::iter::from_fn(|| self.remote_overlay_inputs.pop())
            .map(|((), i)| (i, true))
            .collect();
        for (input, remote) in local.chain(remote) {
            if !allowed {
                break;
            }
            let Some(layout) = self.layout.as_mut() else {
                break;
            };
            let valid = remote
                || lbm_overlay::scene::from_layout(
                    &lbm_app::machines::local_view(layout),
                    self.screen_overlay_mode,
                    self.selected.as_deref(),
                )
                .is_ok_and(|bands| {
                    bands.iter().any(|b| {
                        b.monitor == input.band.monitor
                            && b.connector == input.band.connector
                            && b.screen == input.band.screen
                            && b.side == input.band.side
                            && std::mem::discriminant(&b.content)
                                == std::mem::discriminant(&input.band.content)
                    })
                });
            if !valid {
                self.screen_input.cancel(&mut self.resistance);
                continue;
            }
            match self
                .screen_input
                .handle(layout, &mut self.resistance, input)
            {
                Ok(out) => {
                    if out.hide {
                        self.screen_overlay_mode = lbm_overlay::Mode::Off;
                        break;
                    }
                    if let Some(id) = out.selected {
                        self.selected = Some(id);
                    }
                    if out.changed {
                        self.probe.want(None, std::time::Instant::now());
                        self.property_error = None;
                    }
                }
                Err(error) => {
                    self.property_error = Some(error);
                    self.screen_input.cancel(&mut self.resistance);
                }
            }
            self.screens = screens_of(self.screen_input.preview().unwrap_or(layout), self.mode);
            self.next_screen_overlay = std::time::Instant::now();
        }
        if !allowed {
            let active = self.screen_input.active();
            self.screen_input.cancel(&mut self.resistance);
            if active {
                if let Some(layout) = &self.layout {
                    self.screens = screens_of(layout, self.mode);
                }
            }
        }
    }

    fn screen_overlay_tick(&mut self, ctx: &egui::Context, movement: Option<(f64, f64)>) {
        use lbm_overlay::Mode;
        if self.settings_open
            || self.requests.is_none()
            || self.refresh.pending()
            || (self.outputs.changing() || self.topology_pending.is_some())
            || self.agent.suspended
            || !matches!(self.view, View::Map | View::List)
            || self.layout.as_ref().is_none_or(|l| l.is_virtual())
            || ctx
                .input(|i| i.key_pressed(egui::Key::Escape) || i.viewport().minimized == Some(true))
        {
            self.screen_overlay_mode = Mode::Off;
        }
        if self.screen_overlay_mode == Mode::Off {
            let active = self.screen_input.active();
            self.screen_input.cancel(&mut self.resistance);
            if active {
                if let Some(layout) = &self.layout {
                    self.screens = screens_of(layout, self.mode);
                }
            }
            self.screen_overlay.clear();
            self.sync_remote_rulers(None);
            return;
        }
        // Limit CPU rasterization during pointer gestures. Hiding above is immediate.
        let now = std::time::Instant::now();
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
        if now < self.next_screen_overlay {
            return;
        }
        self.next_screen_overlay = now + std::time::Duration::from_millis(50);
        // Rendering follows local gestures; Save/Live only see the original committed layout.
        let mut drawn = self
            .screen_input
            .preview()
            .unwrap_or(self.layout.as_deref().unwrap())
            .clone();
        if let Some(action) = self.resistance.preview_action() {
            let _ = lbm_app::resistance::apply(&mut drawn, action);
        }
        if let (Some(drag), Some((x, y))) = (&self.drag, movement) {
            drawn.offset_location(&drag.id, lbm_layout::geo::Vector::new(x, y));
        }
        let reference = self
            .resistance
            .guide()
            .and_then(lbm_app::resistance::overlay_reference);
        // Bands go on this machine's screens only: a remote one's pixels are another
        // desktop's, and drawn here they would land on top of a local screen.
        let result = lbm_overlay::scene::with_reference(
            &lbm_app::machines::local_view(&drawn),
            self.screen_overlay_mode,
            self.selected.as_deref(),
            reference,
        )
        .and_then(|mut bands| {
            if let Some(selected) = &self.resistance.selected {
                for band in &mut bands {
                    if band.monitor == selected.monitor
                        && lbm_app::screen_input::side(band.side) == selected.side
                    {
                        band.selected = Some(selected.index);
                    }
                }
            }
            self.screen_overlay.sync(&bands)
        });
        if let Err(error) = result {
            self.screen_overlay.clear();
            self.screen_overlay_mode = Mode::Off;
            self.screen_overlay_error = Some(error);
            self.sync_remote_rulers(None);
            return;
        }
        // The remotes' screens get theirs from the same layout, in their own pixels.
        let remote = (self.screen_overlay_mode == Mode::Rulers)
            .then(|| lbm_app::remote_rulers::wanted(&drawn, self.selected.as_deref()));
        self.sync_remote_rulers(remote);
    }

    /// Asks the agent to show `wanted` on the remotes' screens, and nothing else: only
    /// what changed is sent. `None` takes everything down.
    fn sync_remote_rulers(&mut self, wanted: Option<lbm_app::remote_rulers::Wanted>) {
        let changes = match wanted {
            Some((wanted, errors)) => self.remote_rulers.changes(wanted, errors),
            None => self.remote_rulers.clear(),
        };
        let Some(requests) = &self.requests else {
            return;
        };
        for (machine, extra) in changes {
            let id = self.next_id;
            self.next_id += 1;
            self.remote_rulers.sent(id, machine);
            if requests.send((id, "PeerOverlay", extra)).is_err() {
                self.remote_rulers
                    .answered(id, &Err("the agent stopped listening".into()));
            }
        }
    }

    fn test_pattern_target(&self) -> Option<String> {
        if self.mode != lbm_ui::mode::Mode::Vcp
            || self.refresh.pending()
            || self.topology_pending.is_some()
            || self.outputs.changing()
            || self.agent.suspended
            || self.requests.is_none()
        {
            return None;
        }
        let layout = self.layout.as_ref().filter(|l| !l.is_virtual())?;
        let monitor = layout.monitor(self.selected.as_deref()?)?;
        // A remote source's connector names an output on the other machine — often the
        // same name as one of this machine's, which a pattern would then cover.
        let source = layout
            .source(monitor.active_source.as_deref()?)
            .filter(|s| s.source.is_local())?;
        source
            .source
            .interface_path
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
    }

    fn test_pattern_screens(&self) -> Vec<lbm_ui::patterns::Target> {
        if self.mode != lbm_ui::mode::Mode::Vcp
            || self.refresh.pending()
            || self.topology_pending.is_some()
            || self.outputs.changing()
            || self.agent.suspended
            || self.requests.is_none()
        {
            return Vec::new();
        }
        let Some(layout) = self.layout.as_ref().filter(|l| !l.is_virtual()) else {
            return Vec::new();
        };
        let mut screens = Vec::new();
        for monitor in layout.monitors() {
            let Some(source) = monitor
                .active_source
                .as_deref()
                .and_then(|id| layout.source(id))
                .filter(|s| s.source.is_local())
            else {
                continue;
            };
            let Some(connector) = source
                .source
                .interface_path
                .as_ref()
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !source.source.attached_to_desktop
                || screens
                    .iter()
                    .any(|t: &lbm_ui::patterns::Target| &t.connector == connector)
            {
                continue;
            }
            let name = layout
                .model(&monitor.model)
                .and_then(|m| m.pnp_device_name.as_deref())
                .unwrap_or(&monitor.id);
            screens.push(lbm_ui::patterns::Target {
                connector: connector.clone(),
                name: format!("{name} · {connector}"),
            });
        }
        screens
    }

    fn test_pattern_tick(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.test_patterns.stop();
        }
        let available = self.test_pattern_screens();
        let selected = self.test_pattern_target();
        let targets = self.pattern_strip.targets(&available, selected.as_deref());
        if self.test_patterns.active().is_some() && self.test_patterns.targets() != targets {
            if targets.is_empty() {
                self.test_patterns.stop();
            } else {
                self.test_patterns
                    .show(&targets, &self.pattern_strip.settings, ctx);
            }
        }
        self.test_patterns.poll(ctx);
    }

    fn test_pattern_controls(&mut self, ui: &mut egui::Ui) {
        self.test_pattern_tick(ui.ctx());
        let available = self.test_pattern_screens();
        let selected = self.test_pattern_target();
        let blocked = if !lbm_app::patterns::Controller::supported() {
            Some("Native test patterns currently require a Wayland session.")
        } else if available.is_empty() || (!self.pattern_strip.matching && selected.is_none()) {
            Some("Select a local screen after the display configuration has loaded.")
        } else {
            None
        };
        let action = self.pattern_strip.show(
            ui,
            self.test_patterns.active(),
            self.test_patterns.ready(),
            blocked,
            &available,
            selected.as_deref(),
        );
        match action {
            Some(lbm_ui::patterns::Action::Hide) => self.test_patterns.stop(),
            Some(lbm_ui::patterns::Action::Show | lbm_ui::patterns::Action::Update) => {
                let targets = self.pattern_strip.targets(&available, selected.as_deref());
                self.test_patterns
                    .show(&targets, &self.pattern_strip.settings, ui.ctx());
            }
            None => {}
        }
        if let Some(error) = &self.test_patterns.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if let Some(note) = &self.test_patterns.note {
            ui.colored_label(lbm_ui::theme::AMBER, note);
        }
    }

    fn vcp_properties(&mut self, ui: &mut egui::Ui) {
        // DDC is reached from the machine the monitor shows, and this agent's `Vcp` looks
        // a monitor up among its own: a remote one is never selected for it. A network
        // remote goes over the network instead, so a panel this machine is wired to
        // keeps its remote here whichever machine it shows: the macro that brings it
        // back to this machine is set while it shows the other.
        let remote = self.selected_remote();
        let wired_here = self
            .layout
            .as_deref()
            .zip(self.selected.as_deref())
            .is_some_and(|(layout, id)| {
                layout.monitor(id).is_some_and(|m| {
                    m.sources
                        .iter()
                        .any(|s| layout.source(s).is_some_and(|s| s.source.is_local()))
                })
            });
        // A panel this machine is not wired to now keeps the remote it paired with it:
        // a DisplayPort input can drop out of the layout once the panel shows the other
        // machine, and the macro that brings it back is played from here (#870 review).
        // Such a panel keeps the id this machine gave it (the panel memory): for it, and
        // it alone, the agent is asked what it paired, and the remote is shown when it
        // is one. Another machine's own monitor is never asked about.
        let known_here = wired_here
            || self.selected.as_deref().is_some_and(|id| {
                self.agent
                    .panels
                    .as_ref()
                    .is_some_and(|panels| panels.values().any(|p| p.id.as_deref() == Some(id)))
            });
        let key = self
            .wallpaper_key()
            .filter(|_| remote.is_none() || known_here)
            .and_then(|key| {
                Some(lbm_app::vcp::Key {
                    layout: key.layout,
                    revision: key.revision,
                    monitor: self.selected.clone()?,
                })
            });
        self.remote.select(key.clone());
        self.vcp.select(key.filter(|_| remote.is_none()));
        if self.requests.is_none() {
            ui.label("Connect to the agent to control the monitor.");
            return;
        }
        if self.refresh.pending() {
            ui.label("Reload the display layout before controlling the monitor.");
            return;
        }
        if self.selected.is_none() {
            ui.label("Select a screen to read its monitor controls.");
            return;
        }
        if self.layout.as_ref().is_none_or(|l| l.is_virtual()) {
            ui.label("Select a local layout to control physical monitors.");
            return;
        }
        if self.remote.needs_read() {
            self.remote_request(lbm_ipc::remote::Command {
                brand: self.remote.panel.brand,
                action: lbm_ipc::remote::Action::Info,
            });
        }
        if let Some(machine) = &remote {
            lbm_ui::machines::on_another_machine(ui, machine);
            if !wired_here && !self.remote.paired() {
                return;
            }
        }
        let recognized = self.remote.recognized();
        egui::CollapsingHeader::new("Network remote")
            .id_salt(("network-remote", self.selected.clone(), recognized))
            .default_open(recognized)
            .show(ui, |ui| {
                let busy = self.remote.busy();
                match self.remote.panel.show(
                    ui,
                    self.remote.state.as_ref(),
                    busy,
                    self.remote.error.as_deref(),
                ) {
                    Some(lbm_ui::remote::Did::Brand(brand)) => self.remote.switch(brand),
                    Some(lbm_ui::remote::Did::Command(command)) => self.remote_request(command),
                    None => {}
                }
            });
        ui.separator();
        if remote.is_some() {
            return;
        }
        // Smart displays can have no DDC bus at all. Network remotes never wait
        // for a DDC probe; allow an explicit probe on these displays instead.
        if self.vcp.needs_read() && !recognized {
            self.vcp_request(None);
        }
        ui.strong("DDC/CI controls");
        let busy = self.vcp.busy();
        let action = self.vcp.panel.show(
            ui,
            self.vcp.monitor.as_mut(),
            busy,
            self.vcp.error.as_deref(),
        );
        match action {
            Some(lbm_ui::vcp::Action::Refresh) => self.vcp_request(None),
            Some(lbm_ui::vcp::Action::Set(write)) => self.vcp_request(Some(write)),
            None => {}
        }
    }

    fn remote_request(&mut self, command: lbm_ipc::remote::Command) {
        let Some(requests) = &self.requests else {
            return;
        };
        let id = self.next_id;
        let Some(extra) = self.remote.request(id, command) else {
            return;
        };
        self.next_id += 1;
        if requests.send((id, "Remote", extra)).is_err() {
            self.remote
                .answered(id, &Err("The agent stopped listening.".into()));
        }
    }

    fn vcp_request(&mut self, write: Option<lbm_ipc::vcp::Write>) {
        let Some(requests) = &self.requests else {
            return;
        };
        let id = self.next_id;
        let Some(extra) = self.vcp.request(id, write) else {
            return;
        };
        self.next_id += 1;
        if requests.send((id, "Vcp", extra)).is_err() {
            self.vcp
                .answered(id, &Err("The agent stopped listening.".into()));
        }
    }

    fn output_request(&mut self, method: &'static str, extra: serde_json::Value, change: bool) {
        let Some(requests) = &self.requests else {
            return;
        };
        if self.outputs.busy() {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.outputs.sent(id, change);
        if requests.send((id, method, extra)).is_err() {
            self.outputs
                .answered(id, &Err("the agent stopped listening".into()));
        }
    }

    fn output_action(&mut self, action: lbm_ui::displays::Did) {
        use lbm_ui::displays::Did;
        match action {
            Did::Refresh => {
                self.outputs.invalidate();
                self.output_request("DisplayOutputs", serde_json::json!({}), false);
            }
            Did::Stop => {
                self.state.live = false;
                self.send("Stop", serde_json::json!({}));
            }
            Did::Change(connector, change) if self.output_blocked().is_none() => {
                let Some(layout) = &self.layout else {
                    return;
                };
                let Some(revision) = self.agent.layout.as_ref().and_then(|s| s.revision) else {
                    return;
                };
                if let Some(extra) = self
                    .outputs
                    .request(&layout.id, revision, &connector, change)
                {
                    self.output_request("ChangeOutput", extra, true);
                }
            }
            _ => {}
        }
    }
}

// A live preview does not outlive the window that asked for it — and nothing here does
// that. The preview belongs to this window's *connection*: when the process ends, the
// socket closes, and the agent ends the preview on its own.
//
// This window used to send `EndPreview` from `on_exit`, which covered a clean close and
// nothing else: a window that is killed, crashes, or whose session is torn down runs no
// `on_exit` at all, and a preview is a `Load` **and** a `Run` — so the engine would be
// left driving an arrangement the user never saved, with nothing on screen able to turn
// it off. Only the agent can see a connection drop, so only the agent can close that gap,
// and now does (`runtime::left`). A second mechanism here would just be a second way to
// end somebody else's preview.
impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.instance_requests(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = _frame.window_handle() {
                if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                    self.screen_overlay.set_owner(handle.hwnd.get());
                }
            }
        }
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            self.picker_parent = lbm_app::image_picker::Parent::None;
            if let Ok(handle) = _frame.window_handle() {
                self.picker_parent = match handle.as_raw() {
                    RawWindowHandle::Win32(h) => {
                        lbm_app::image_picker::Parent::Windows(h.hwnd.get())
                    }
                    RawWindowHandle::Xlib(h) => {
                        lbm_app::image_picker::Parent::X11(h.window as usize)
                    }
                    RawWindowHandle::Xcb(h) => {
                        lbm_app::image_picker::Parent::X11(h.window.get() as usize)
                    }
                    _ => lbm_app::image_picker::Parent::None,
                };
            }
            #[cfg(target_os = "linux")]
            if let Some(window) = _frame.winit_window() {
                self.picker_parent = lbm_app::image_picker::Parent::Window(window.clone());
            }
        }
        self.retire_departed_file_choice();
        let ctx = ui.ctx().clone();
        // The answer, when it has arrived. Nothing is polled: the thread asks for a
        // repaint after sending, so this runs on the pass that request causes.
        // Everything that has landed, not just the first: several thumbnails can arrive
        // between two passes, and so can a burst of agent states. Taken off the channel
        // before any of it is acted on, because acting on it needs the whole window and
        // the channel is part of it.
        let landed: Vec<Found> = match &self.arriving {
            Some(arriving) => std::iter::from_fn(|| arriving.try_recv().ok()).collect(),
            None => Vec::new(),
        };
        {
            for found in landed {
                match found {
                    Found::Displays {
                        generation,
                        mut layout,
                        reports,
                        detected,
                        excluded,
                        store,
                        read,
                    } => {
                        if self.detecting == Some(generation) {
                            self.detecting = None;
                        }
                        self.split_here = layout.id.contains("~apart").then_some(generation);
                        // The agent's layout, made of the same outputs: a report the
                        // agent has not taken, or no longer has, is read again (#849
                        // review: XRandR kept here, KScreen there).
                        let disagrees = self.refresh.outputs_disagree(read.outputs.as_deref());
                        if !self.refresh.complete_with(
                            generation,
                            &layout.id,
                            read.outputs.as_deref(),
                        ) {
                            if disagrees {
                                self.ask_agent_to_read();
                            }
                            self.retry_display_at =
                                std::time::Instant::now() + std::time::Duration::from_millis(500);
                            self.display_error =
                                Some("Waiting for the displays to match the agent".into());
                            continue;
                        }
                        self.took_report(read.number);
                        self.discard_requested = false;
                        self.pending_options.apply(&mut layout.options);
                        let excluded = self.pending_options.excluded().or(excluded);
                        self.saved = Some(lbm_app::saved::Reference::of(&layout));
                        let established = self.agent_store().as_deref() == Some(store.as_str());
                        self.restore_replacement_draft(&mut layout, &store, established);
                        self.read_from = Some(store);
                        self.screens = screens_of(&layout, self.mode);
                        self.reports = reports;
                        self.detected = detected;
                        self.held_pending.clear();
                        self.resistance.clear();
                        self.property_error = None;
                        self.layout = Some(layout);
                        self.excluded = excluded;
                        self.desktop_wallpaper = Default::default();
                        self.desktop_textures.clear();
                        self.wallpapers.clear();
                        self.wallpaper.preview_generation += 1;
                        self.wallpaper_preview_busy = None;
                        self.drag = None;
                        self.selected = self
                            .selected
                            .take()
                            .filter(|id| self.screens.iter().any(|s| &s.id == id));
                        self.display_error = None;
                    }
                    Found::Session(event) => self.session_event(event),
                    // The same path a hotplug takes: an unsaved edit is kept until the
                    // user chooses to reload.
                    Found::ReportChanged(number) => self.report_changed(number),
                    Found::DetectionFailed { generation } => {
                        if self.detecting == Some(generation) {
                            self.detecting = None;
                        }
                        self.retry_display_at =
                            std::time::Instant::now() + std::time::Duration::from_secs(2);
                        self.display_error = Some("Display detection failed; retrying".into());
                    }
                    Found::WallpaperFile { choice, result } => {
                        self.wallpaper_file_chosen(*choice, result)
                    }
                    Found::WallpaperPreview {
                        generation,
                        document,
                        result,
                    } => {
                        if self.wallpaper_preview_busy == Some(generation) {
                            self.wallpaper_preview_busy = None;
                        }
                        if generation != self.wallpaper.preview_generation {
                            continue;
                        }
                        // A shared source is independent of geometry: project it against
                        // the current layout even if a monitor moved while decoding.
                        let shared_source = result.as_ref().is_ok_and(|p| p.panorama.is_some());
                        if !shared_source
                            && !self
                                .layout
                                .as_ref()
                                .is_some_and(|l| lbm_store::LayoutDocument::of(l) == *document)
                        {
                            self.wallpaper_preview_requested = true;
                            continue;
                        }
                        match result {
                            Ok(painted) => {
                                self.wallpapers.clear();
                                self.panorama = painted.panorama.map(|(path, size, pixels)| {
                                    let image = egui::ColorImage::from_rgba_unmultiplied(
                                        [pixels.width() as usize, pixels.height() as usize],
                                        &pixels,
                                    );
                                    (
                                        path,
                                        size,
                                        ctx.load_texture(
                                            "panorama-source",
                                            image,
                                            egui::TextureOptions::LINEAR,
                                        ),
                                    )
                                });
                                self.panorama_editor = Default::default();
                                for p in painted.screens {
                                    let size =
                                        [p.pixels.width() as usize, p.pixels.height() as usize];
                                    let image =
                                        egui::ColorImage::from_rgba_unmultiplied(size, &p.pixels);
                                    self.wallpapers.insert(
                                        p.id.clone(),
                                        ctx.load_texture(
                                            format!("wallpaper:{}", p.id),
                                            image,
                                            egui::TextureOptions::LINEAR,
                                        ),
                                    );
                                }
                            }
                            Err(e) => self.wallpaper.error = Some(e),
                        }
                    }
                }
            }
        }

        if !self.refresh.pending() {
            self.discard_requested = false;
        }
        self.read_displays(&ctx, self.discard_requested);
        self.sync_wallpaper(&ctx);
        self.sync_remote_wallpapers(&ctx);
        self.screen_overlay_input();
        if self.refresh.pending() && (!self.dirty() || self.discard_requested) {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }

        // One logo per frame, not all of them. Parsing and rasterising an SVG is not
        // free, and doing every screen's on the frame that first needs them is the same
        // stall as detecting on the UI thread, only later.
        let next = self
            .screens
            .iter()
            .filter_map(|s| s.logo.as_ref()?.to_str())
            .find(|path| !self.textures.contains_key(*path))
            .map(str::to_owned);
        if let Some(path) = next {
            let _ = self.logo(&ctx, &path);
            ctx.request_repaint();
        }
        let logos = self.textures.clone();

        let previous_view = self.view;
        let settings_was_open = self.settings_open;
        let previous_mode = self.mode;
        egui::Panel::top("modes")
            .frame(lbm_ui::theme::toolbar())
            .show(ui, |ui| {
                if let Some(action) =
                    lbm_ui::mode::toolbar(ui, self.mode, &self.offered(), self.settings_open)
                {
                    use lbm_ui::mode::ToolbarAction;
                    match action {
                        ToolbarAction::About => {
                            self.about_open = true;
                            self.settings_open = false;
                            self.drag = None;
                            self.resistance.cancel();
                            self.screen_overlay_mode = lbm_overlay::Mode::Off;
                            self.screen_overlay.clear();
                        }
                        ToolbarAction::Options => {
                            self.settings_open = !self.settings_open;
                            if self.settings_open {
                                self.send("SeenProcesses", serde_json::json!({}));
                            }
                        }
                        ToolbarAction::Mode(chosen) => {
                            self.settings_open = false;
                            self.mode = chosen;
                            self.drag = None;
                            if let Some(layout) = self.layout.as_deref() {
                                self.screens = screens_of(layout, chosen);
                            }
                        }
                    }
                }
            });

        if previous_view != self.view
            || previous_mode != self.mode
            || settings_was_open != self.settings_open
            || self.refresh.pending()
        {
            self.drag = None;
            self.resistance.cancel();
            self.screen_overlay_mode = lbm_overlay::Mode::Off;
            self.screen_overlay.clear();
        }
        if self.refresh.pending() {
            egui::Panel::top("display-change").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if let Some(why) = self.merge_rules_mismatch() {
                        // No reload can help, edits or not: the agent must be restarted,
                        // and the edits stay until it is (#849 review).
                        ui.label(why);
                    } else if self.dirty() {
                        ui.label("Displays changed or the agent reconnected. Your unsaved edits are kept until you reload.");
                        if self.discard_requested {
                            // Held until the agent has rebuilt for the machines linked
                            // now: a read before that would be refused all the same.
                            ui.add_enabled(false, egui::Button::new("Waiting for the agent…"));
                        } else if ui.add_enabled(self.detecting.is_none(), egui::Button::new("Discard edits and reload screens")).clicked() {
                            self.discard_requested = true;
                            self.read_displays(&ctx, true);
                        }
                    } else {
                        ui.label(self.display_error.as_deref().unwrap_or("Refreshing screens…"));
                    }
                    if self.requests.is_some() && ui.button("Stop engine").clicked() {
                        self.send("Stop", serde_json::json!({}));
                    }
                });
            });
        }

        if let Some(note) = self.draft_note.clone() {
            egui::Panel::top("kept-drafts").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(note);
                    if ui.button("Dismiss").clicked() {
                        self.draft_note = None;
                    }
                });
            });
        }

        // Only what a hook this agent is driving said: with no agent there is nobody's
        // word to repeat.
        let fallback = self
            .agent
            .input_backend
            .filter(|backend| backend.degraded())
            .filter(|_| self.without_agent.is_none() && !self.degraded_input.hidden);
        if let Some(backend) = fallback {
            egui::Panel::top("degraded-input").show(ui, |ui| {
                let asked = lbm_ui::backend::degraded(
                    ui,
                    backend,
                    self.degraded_input.notification_settings,
                );
                match asked {
                    Some(lbm_ui::backend::Asked::NotificationSettings) => {
                        let error = self.degraded_input.error.clone();
                        *error.lock().unwrap() = None;
                        let later = error.clone();
                        let ctx = ui.ctx().clone();
                        let opened = lbm_app::notification_settings::open(move |failed| {
                            *later.lock().unwrap() = Some(failed);
                            ctx.request_repaint();
                        });
                        if let Err(failed) = opened {
                            *error.lock().unwrap() = Some(failed);
                        }
                    }
                    Some(lbm_ui::backend::Asked::Hide) => self.degraded_input.hidden = true,
                    None => {}
                }
                if let Some(error) = self.degraded_input.error.lock().unwrap().as_deref() {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        }

        egui::Panel::bottom("controls")
            .frame(lbm_ui::theme::toolbar())
            .show(ui, |ui| {
                if self.refresh.pending()
                    || (self.outputs.changing() || self.topology_pending.is_some())
                {
                    ui.disable();
                }
                // Without an agent every button is disabled on its own — `can` asks for a
                // hook — so nothing here has to hide them.
                // From the layout, every frame: the document it would save against the one it
                // loaded or last saved, so the bar cannot fall out of step with what there is
                // to save — and an edit undone by hand takes the buttons back out, which the
                // ported `Saved` latch cannot do. See `lbm_app::saved`.
                //
                // Rebuilt rather than cached: the cache would be one more thing to keep in
                // step with every edit anywhere in the window, which is the failure this is
                // fixing. It is a walk over owned data, the same one the live preview already
                // makes five times a second.
                self.state.saved = match (&self.layout, &self.saved) {
                    (Some(layout), Some(reference)) => reference.holds(layout),
                    // Nothing loaded, or loaded without a reference: nothing to save.
                    _ => true,
                };
                if let Some(lbm_ui::Action::Pressed(press)) =
                    lbm_ui::bottom_bar_with_agent(ui, &self.state, |ui| {
                        match (&self.without_agent, &self.agent.refused) {
                            (Some((why, where_)), _) => {
                                lbm_ui::theme::status(
                                    ui,
                                    if why == "connecting to agent" {
                                        "Connecting…"
                                    } else {
                                        "Agent disconnected"
                                    },
                                    lbm_ui::theme::AMBER,
                                )
                                .on_hover_text(format!("{why}\n{where_}"));
                            }
                            (None, Some(why)) => {
                                ui.colored_label(ui.visuals().error_fg_color, why);
                            }
                            (None, None) => {
                                lbm_ui::theme::status(ui, "Agent connected", lbm_ui::theme::ACCENT);
                            }
                        }
                        self.agent_statuses(ui);
                    })
                {
                    for effect in lbm_ui::update(&mut self.state, lbm_ui::Action::Pressed(press)) {
                        match effect {
                            lbm_ui::Effect::Ask(press) => self.ask(press),
                            lbm_ui::Effect::EndPreview => self.end_preview(),
                        }
                    }
                }
            });

        let settings_bounds = ui.available_rect_before_wrap();
        self.properties(ui);
        self.wallpaper_panel(ui);
        self.probe_tick(&ctx);

        // The `Ui` handed to `App::ui` has no background of its own — the doc says so
        // outright — so the map would be drawn on nothing.
        let mut save_options = false;
        let mut excluded_did = None;
        let resistance_mode = self.mode == lbm_ui::mode::Mode::Resistance;
        let section_monitors = if resistance_mode {
            self.layout
                .as_deref()
                .map(lbm_app::resistance::monitors)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut section_editor = std::mem::take(&mut self.resistance);
        let mut section_action = None;
        let mut inline_edits = Vec::new();
        if self.mode != lbm_ui::mode::Mode::Wallpaper {
            self.panorama_editor = Default::default();
        }
        let mut panorama_editor = std::mem::take(&mut self.panorama_editor);
        let mut panorama_placement = self.wallpaper.draft.as_ref().and_then(|s| s.span_placement);
        let mut panorama_changed = false;
        let acted = egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(lbm_ui::theme::BACKGROUND)
                    .inner_margin(14),
            )
            .show(ui, |ui| {
                if self.settings_open {
                    ui.disable();
                }
                if self.refresh.pending()
                    || (self.outputs.changing() || self.topology_pending.is_some())
                {
                    ui.disable();
                }
                let monitors = self.monitors(&logos);
                let at = ui.max_rect();
                if self.mode == lbm_ui::mode::Mode::Wallpaper
                    && self.wallpaper.draft.as_ref().is_some_and(|s| {
                        s.mode == lbm_store::wallpaper_settings::WallpaperMode::Span
                    })
                {
                    if self.wallpaper.busy() {
                        ui.disable();
                    }
                    if let Some((path, size, texture)) = &self.panorama {
                        if self
                            .wallpaper
                            .draft
                            .as_ref()
                            .and_then(|s| s.span_image_path.as_ref())
                            == Some(path)
                        {
                            let attached: Vec<_> = monitors
                                .iter()
                                .filter(|m| {
                                    self.layout.as_ref().is_some_and(|l| {
                                        l.monitors()
                                            .iter()
                                            .find(|screen| screen.id == m.id)
                                            .and_then(|screen| screen.active_source.as_deref())
                                            .and_then(|id| l.source(id))
                                            .is_some_and(|s| {
                                                // The panorama spans this desktop.
                                                s.source.attached_to_desktop && s.source.is_local()
                                            })
                                    })
                                })
                                .cloned()
                                .collect();
                            panorama_changed = panorama_editor.show(
                                ui,
                                &attached,
                                texture,
                                *size,
                                &mut panorama_placement,
                                self.selected.as_deref(),
                            );
                            return (None, None);
                        }
                    }
                    ui.centered_and_justified(|ui| {
                        ui.label("Choose an image to frame the physical panorama.");
                    });
                    return (None, None);
                }
                match self.view {
                    View::Map => {
                        // **Measured before anything moves.** The Avalonia presenter asks
                        // the layout for its ratio on every move
                        // (`FrameMover.cs:166`) and the layout only republishes its
                        // extent when a position is written — which nothing does until
                        // the drop. So the scale and the corner belong to the desktop as
                        // it was when the gesture started, and a screen dragged past the
                        // edge goes off the map instead of shrinking it under the pointer.
                        let fit = map::fit(map::extent(&monitors), at);
                        // Ctrl held means no anchors: `MonitorLocationView.axaml.cs:185`.
                        let anchors = !ui.input(|i| i.modifiers.ctrl);
                        let held = self.held(&monitors, &fit, anchors);

                        // Drawn where the pointer has it, and **last**, so it stays on top
                        // of whatever it is sliding over.
                        let mut shown = monitors.clone();
                        if let Some((i, total, _)) = &held {
                            let moved = shown.remove(*i);
                            let by = Vector::new(total.0, total.1);
                            shown.push(MapMonitor {
                                mm_outside: moved.mm_outside.translate(by),
                                mm_content: moved.mm_content.translate(by),
                                ..moved
                            });
                        }

                        let tags = self.tags(&shown);
                        let hosts: Vec<_> = tags
                            .iter()
                            .map(|t| t.as_ref().map(lbm_app::machines::Tag::host))
                            .collect();
                        let mut gesture = map::draw_hosted(
                            ui,
                            &shown,
                            &hosts,
                            &fit,
                            self.selected.as_deref(),
                            self.mode == lbm_ui::mode::Mode::Location,
                        );
                        let placements = shown.iter().map(|m| (m.id, fit.place(m)));
                        let picked = self.inline_properties(ui, placements, &mut inline_edits);
                        if let Some(picked) = picked {
                            gesture = Some(map::Gesture::Clicked(picked));
                        }
                        if resistance_mode {
                            if self.layout.as_ref().is_none_or(|l| l.is_virtual()) {
                                ui.disable();
                            }
                            let placements = shown
                                .iter()
                                .map(|m| (m.id.to_owned(), fit.place(m).content))
                                .collect::<Vec<_>>();
                            let interaction =
                                section_editor.bands(ui, &section_monitors, &placements);
                            section_action = interaction.action;
                            let picked =
                                interaction
                                    .monitor
                                    .map(Did::Clicked)
                                    .or_else(|| match gesture {
                                        Some(map::Gesture::Clicked(id)) => {
                                            Some(Did::Clicked(id.to_owned()))
                                        }
                                        _ => None,
                                    });
                            return (picked, None);
                        }
                        // After the frames: the lines are about the screens, so they are
                        // read over them. The C# adds its canvas to the panel the frames
                        // are already in, which puts it on top the same way.
                        if let Some((_, _, snap)) = &held {
                            drag::draw(ui, &fit, snap);
                        }
                        (owned(gesture), held.map(|(_, total, _)| total))
                    }
                    View::List => {
                        let tags = self.tags(&monitors);
                        let hosts: Vec<_> = tags
                            .iter()
                            .map(|t| t.as_ref().map(lbm_app::machines::Tag::host))
                            .collect();
                        list::draw_hosted(ui, at, &monitors, &hosts, self.selected.as_deref());
                        let mut picked = None;
                        let placements = monitors
                            .iter()
                            .filter(|m| Some(m.id) == self.selected.as_deref())
                            .map(|m| {
                                let fit = map::fit_in(list::screen_rect(at), m.mm_outside);
                                (m.id, fit.place(m))
                            });
                        picked = self
                            .inline_properties(ui, placements, &mut inline_edits)
                            .or(picked);
                        if resistance_mode {
                            if self.layout.as_ref().is_none_or(|l| l.is_virtual()) {
                                ui.disable();
                            }
                            let placements = monitors
                                .iter()
                                .find(|m| Some(m.id) == self.selected.as_deref())
                                .map(|m| {
                                    let fit = map::fit_in(list::screen_rect(at), m.mm_outside);
                                    vec![(m.id.to_owned(), fit.place(m).content)]
                                })
                                .unwrap_or_default();
                            let interaction =
                                section_editor.bands(ui, &section_monitors, &placements);
                            section_action = interaction.action;
                        }
                        (picked.map(|id| Did::Clicked(id.to_owned())), None)
                    }
                }
            })
            .inner;
        lbm_ui::properties::paint_measurement_highlights(&ctx);
        self.resistance = section_editor;
        self.panorama_editor = panorama_editor;
        if panorama_changed && self.wallpaper_editable() {
            if let Some(settings) = &mut self.wallpaper.draft {
                settings.span_placement = panorama_placement;
                self.wallpaper.preview_generation += 1;
                self.wallpaper.status =
                    Some("Framing previewed. Apply wallpaper to update the desktop.".into());
            }
        }
        let options_before = self.layout.as_ref().map(|l| l.options.clone());
        let mut settings_open = self.settings_open;
        let mut settings_page = self.settings_page;
        let escape_closes = self.recording != lbm_ui::shortcut::Recording::Yes;
        let mut machines_did = None;
        lbm_ui::options::drawer_among(
            &ctx,
            settings_bounds,
            &mut settings_open,
            &mut settings_page,
            lbm_ui::options::Page::offered(self.machines.offered),
            escape_closes,
            |ui, page| {
                if page == lbm_ui::options::Page::Machines {
                    // Not a layout setting: it does not wait for displays, and a reload
                    // pending is not a reason to keep a machine from being accepted.
                    let busy = self.machines.busy();
                    let rescue = self
                        .layout
                        .as_ref()
                        .map_or(lbm_ipc::shortcut::DEFAULT, |l| {
                            l.options.rescue_shortcut.as_str()
                        });
                    machines_did = lbm_ui::machines::panel(
                        ui,
                        self.machines.state.as_ref(),
                        rescue,
                        &mut self.machines.panel,
                        busy,
                        self.machines.error.as_ref(),
                        &self.agent.sharing,
                    );
                    return;
                }
                if self.refresh.pending()
                    || (self.outputs.changing() || self.topology_pending.is_some())
                {
                    ui.disable();
                }
                if self.requests.is_none() && !self.pending_options.is_empty() {
                    ui.colored_label(
                        lbm_ui::theme::AMBER,
                        "Not saved yet: sent when the agent reconnects.",
                    );
                }
                if page == lbm_ui::options::Page::Applications {
                    excluded_did = lbm_ui::excluded::panel(
                        ui,
                        self.excluded.as_deref(),
                        &mut self.pattern,
                        &self.agent.seen,
                    );
                } else if let Some(layout) = self.layout.as_mut() {
                    let touch = cfg!(windows) && page == lbm_ui::options::Page::Advanced;
                    let touch_displays = if touch {
                        lbm_app::settings::touch_displays(layout)
                    } else {
                        Vec::new()
                    };
                    layout.edit_options(|o| {
                        save_options = lbm_ui::options::panel(
                            ui,
                            o,
                            cfg!(windows),
                            &mut self.recording,
                            self.agent.shortcut_unavailable.as_deref(),
                            page,
                        )
                        .app;
                        if touch {
                            save_options |= lbm_ui::options::touch_panel(ui, o, &touch_displays);
                        }
                    });
                } else {
                    ui.label("Waiting for displays…");
                }
            },
        );
        if !settings_open || settings_page != self.settings_page {
            self.recording = lbm_ui::shortcut::Recording::No;
        }
        self.settings_open = settings_open;
        self.settings_page = settings_page;
        if let Some(did) = machines_did {
            self.machines_did(did);
        }
        for (id, edit) in inline_edits {
            if let Some(layout) = self.layout.as_mut() {
                match lbm_app::properties::apply(
                    layout,
                    (self.requests.is_some() && !self.agent_keeps_intrinsic_size)
                        .then_some(&self.detected),
                    &id,
                    edit,
                ) {
                    Ok(()) => {
                        self.selected = Some(id);
                        self.property_error = None;
                        self.screens = screens_of(layout, self.mode);
                        self.probe.want(None, std::time::Instant::now());
                    }
                    Err(error) => self.property_error = Some(error),
                }
            }
        }
        if let Some(action) = section_action {
            self.section_edit(action);
        }
        let excluded_changed = excluded_did.is_some_and(|did| self.excluded_edit(did));
        if save_options || excluded_changed {
            if let Some(before) = &options_before {
                self.save_options(before, excluded_changed);
            }
        }
        lbm_ui::about::window(&ctx, &mut self.about_open, env!("LBM_RELEASE_VERSION"));
        self.topology_report(&ctx);
        self.acted_on_the_map(acted.0, acted.1, &ctx);
        self.screen_overlay_tick(&ctx, acted.1);
        // Last, so a drag or a setting changed on this frame is in the document this
        // tick sends rather than waiting for the next one.
        self.test_pattern_tick(&ctx);
        self.preview_tick(&ctx);
    }
}

/// The gesture with the screens let go of, so the window can change them.
fn owned(gesture: Option<map::Gesture<'_>>) -> Option<Did> {
    Some(match gesture? {
        map::Gesture::Clicked(id) => Did::Clicked(id.to_owned()),
        map::Gesture::Dragged { id, by } => Did::Dragged {
            id: id.to_owned(),
            by,
        },
        map::Gesture::Dropped { id } => Did::Dropped { id: id.to_owned() },
    })
}

/// The profile a draft was made over: its agent configuration and its layout.
fn draft_key(draft: &serde_json::Value) -> Option<(&str, &str)> {
    Some((draft["Store"].as_str()?, draft["LayoutId"].as_str()?))
}

fn draft_made_over(draft: &serde_json::Value, store: &str, layout: &str) -> bool {
    draft_key(draft) == Some((store, layout))
}

fn main() -> eframe::Result<()> {
    // Before anything opens the display: a stop issued from here on cancels this
    // window's automatic agent launch (session::stop_marker).
    lbm_app::session::process_start();
    // Taken out of the environment at once: the hosts and the agent this window starts
    // must not acknowledge in its place.
    let ack = StartupAck::from_environment();
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("--test-pattern-host") {
        std::process::exit(lbm_pattern::viewer::run(std::env::args().skip(2)));
    }
    #[cfg(target_os = "linux")]
    if std::env::args().nth(1).as_deref() == Some("--screen-overlay-host") {
        std::process::exit(lbm_overlay::linux::run_host());
    }
    let mut replace = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--replace" => replace = true,
            "--help" | "-h" => {
                println!("LittleBigMouse\n\nUsage: lbm-app [--replace]\n\nWithout arguments, open or activate the session's editor.\n--replace  Close the current editor and open this build, carrying its layout draft.\n           The mouse engine keeps running.");
                return Ok(());
            }
            _ => {
                return Err(eframe::Error::AppCreation(Box::new(std::io::Error::other(
                    format!("unknown argument: {arg}"),
                ))))
            }
        }
    }
    let launch = lbm_app::instance::Address::session()
        .and_then(|address| {
            let drafts = address.drafts().to_owned();
            lbm_app::instance::start(address, replace).inspect_err(|e| {
                // The open editor's drafts directory is this one too: logged so that a
                // launcher can name the exact directory when the refusal is a draft
                // that could not be written there (#868 review).
                if lbm_app::instance::refused(e).is_some() {
                    eprintln!("[lbm-app] editor drafts: {}", drafts.display());
                }
            })
        })
        .map_err(|e| {
            // Not a failed start: the open editor stays, and a launcher must leave it
            // the agent it started (#859 review).
            if lbm_app::instance::refused(&e).is_some() {
                ack.send("refused");
            }
            eframe::Error::AppCreation(Box::new(e))
        })?;
    let lbm_app::instance::Launch::Open {
        owner: _owner,
        inbox,
        draft,
        drafts,
    } = launch
    else {
        ack.send("activated");
        return Ok(());
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LittleBigMouse")
            .with_icon(app_icon())
            .with_inner_size([1100.0, 750.0])
            .with_min_inner_size([480.0, 320.0]),
        ..Default::default()
    };
    eframe::run_native(
        "LittleBigMouse",
        options,
        Box::new(move |cc| {
            // The native window and its GL context exist once this runs.
            ack.send("opened");
            inbox.attach(cc.egui_ctx.clone());
            let mut app = App::new(cc.egui_ctx.clone());
            app.instance = Some(inbox);
            app.replacement_draft = draft;
            app.kept_drafts = drafts.kept();
            app.drafts = Some(drafts);
            Ok(Box::new(app))
        }),
    )
}

/// `LBM_STARTUP_ACK=<file>`: a launcher's way to learn that this editor really
/// opened its window ("opened") or handed the request to the session's open editor,
/// which answered ("activated"), or that the open editor refused to be replaced and
/// stays ("refused", the editor exits with an error). Without it a launcher can only guess from timing; an
/// editor that fails exits without writing.
struct StartupAck(Option<std::path::PathBuf>);

impl StartupAck {
    const VARIABLE: &'static str = "LBM_STARTUP_ACK";

    fn from_environment() -> Self {
        let file = std::env::var_os(Self::VARIABLE).filter(|v| !v.is_empty());
        std::env::remove_var(Self::VARIABLE);
        Self(file.map(Into::into))
    }

    fn send(&self, what: &str) {
        if let Some(file) = &self.0 {
            if let Err(error) = std::fs::write(file, format!("{what}\n")) {
                eprintln!(
                    "[lbm-app] could not acknowledge the start in {}: {error}",
                    file.display()
                );
            }
        }
    }
}

/// The default agent configuration, as [`lbm_app::refresh::store_key`] says it: the one
/// an agent started without `--config-dir` reads.
#[cfg(test)]
fn default_store() -> String {
    lbm_app::refresh::store_key(
        &lbm_store::lbm_paths::config_dir(),
        &lbm_store::layout_persistence::default_excluded_list_file(),
    )
}

/// The Little Big Mouse logo for the title bar, taskbar and Alt+Tab. Without it eframe
/// substitutes its own egui logo. Same file as the exe icon (build.rs); the decoder
/// takes its largest picture and the system scales it down.
fn app_icon() -> std::sync::Arc<egui::IconData> {
    let logo = image::load_from_memory_with_format(
        include_bytes!(
            "../../../../LittleBigMouse.Ui/LittleBigMouse.Ui.Avalonia/Assets/lbm-logo.ico"
        ),
        image::ImageFormat::Ico,
    )
    .expect("bundled application icon")
    .into_rgba8();
    std::sync::Arc::new(egui::IconData {
        width: logo.width(),
        height: logo.height(),
        rgba: logo.into_raw(),
    })
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    /// The reload the user asked for takes the report it asked for: a change said while
    /// its read is under way is judged once the read is in, by the report it was made
    /// of — a newer change still reads again (#849 review: Discard and reload needed a
    /// second click).
    #[test]
    fn a_reload_takes_the_report_it_asked_for() {
        let mut app = App::with_config(egui::Context::default(), None);
        app.took_report(3);
        let read = app.refresh.begin(false).unwrap();
        assert!(app.refresh.complete(read, "A"));

        // The reload under way when the report it reads is said to differ.
        app.detecting = Some(app.refresh.begin(false).unwrap_or_default());
        app.report_changed(4);
        assert!(!app.refresh.pending(), "judged once the read is in");
        app.detecting = None;
        app.took_report(4);
        assert!(!app.refresh.pending(), "the read has it");

        // A newer one than the read took.
        app.detecting = Some(0);
        app.report_changed(6);
        app.detecting = None;
        app.took_report(5);
        assert!(app.refresh.pending(), "read again for the newer one");

        // Idle: a report older than the one shown changes nothing.
        let read = app.refresh.begin(false).unwrap();
        assert!(app.refresh.complete(read, "A"));
        app.took_report(6);
        app.report_changed(6);
        assert!(!app.refresh.pending());
        app.report_changed(7);
        assert!(app.refresh.pending());
    }

    /// A read of other outputs than the agent's layout asks the agent to read them
    /// again — once in a while, not at every frame (#849 review).
    #[test]
    fn a_disagreement_with_the_agent_asks_it_to_read_once_in_a_while() {
        let mut app = App::with_config(egui::Context::default(), None);
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        app.ask_agent_to_read();
        assert!(
            incoming.try_recv().is_err(),
            "an agent that cannot be asked"
        );
        app.agent_reads_on_request = true;
        app.ask_agent_to_read();
        app.ask_agent_to_read();
        let (_, method, _) = incoming.try_recv().expect("asked");
        assert_eq!(method, "ReadDisplays", "a read, never a rebuild");
        assert!(incoming.try_recv().is_err(), "not again so soon");
    }

    /// Discard and reload, asked while a read cannot start, is kept for the read that
    /// does — not lost to a retry that would keep the edits (#849 review).
    #[test]
    fn a_reload_asked_for_is_kept_until_a_read_is_taken() {
        let mut app = App::with_config(egui::Context::default(), None);
        app.detecting = Some(1);
        app.read_displays(&egui::Context::default(), true);
        app.read_displays(&egui::Context::default(), false);
        assert!(app.discard_requested, "the retry still discards");
    }

    /// A preference that will not be saved puts its control back: changed while
    /// disconnected and dropped at connection to an agent that does not say where it
    /// reads, or refused by the agent (#849 review: the checkbox kept the value).
    #[test]
    fn a_preference_not_saved_puts_its_control_back() {
        use lbm_app::session::Event;
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[lbm_layout::linux::LinuxMonitor::fallback()],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        layout.id = "A".into();
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        app.read_from = Some(app.store());
        let toggle = |app: &mut App| {
            let before = app.layout.as_ref().unwrap().options.clone();
            app.layout
                .as_mut()
                .unwrap()
                .edit_options(|o| o.load_at_startup = !o.load_at_startup);
            app.save_options(&before, false);
            before.load_at_startup
        };
        let shown = |app: &App| app.layout.as_ref().unwrap().options.load_at_startup;

        // Changed while no agent is there, then an agent that does not say its store.
        let was = toggle(&mut app);
        assert_ne!(shown(&app), was, "kept while waiting for an agent");
        let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot: json!({"LayoutId":"A", "LayoutRevision":1, "Engine":"Stopped"}),
            capabilities: Vec::new(),
        });
        assert_eq!(shown(&app), was, "dropped at connection: put back");
        while receiver.try_recv().is_ok() {}

        // An agent that says its store, and refuses the change.
        says_its_store(&mut app);
        let was = toggle(&mut app);
        let id = std::iter::from_fn(|| receiver.try_recv().ok())
            .find(|(_, method, _)| *method == "SaveOptions")
            .map(|(id, _, _)| id)
            .expect("sent");
        app.agent_said(Message::Answer {
            id,
            result: Err("the autostart entry could not be written".into()),
        });
        assert_eq!(shown(&app), was, "refused: put back");
    }

    /// The agent connected says where it reads, and it is where the layout was read.
    fn says_its_store(app: &mut App) {
        app.agent.config_dir = Some(app.config_dir());
        app.agent.excluded_file = Some(app.excluded_file());
        app.read_from = Some(app.store());
    }
    #[test]
    fn replacement_restores_layout_edits_without_saving_them_or_overwriting_preferences() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut loaded = Layout::new(LayoutOptions {
            vcp_control: true,
            ..Default::default()
        });
        lbm_layout::linux::populate(&mut loaded, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
        let saved = lbm_app::saved::Reference::of(&loaded);
        let mut edited = loaded.clone();
        let monitor = edited.monitors()[0].id.clone();
        edited.set_location(&monitor, lbm_layout::geo::Point::new(123., 45.));
        edited.edit_options(|o| o.vcp_control = false);
        let draft = serde_json::json!({
            "LayoutId": edited.id,
            "Document": lbm_app::settings::document(&edited),
            "Selected": monitor,
            "Mode": "size",
        });
        // A draft that does not say where it was made over: not restored, even over the
        // default configuration — windows that read another one already sent no `Store`
        // (#849 review).
        let mut unsaid = loaded.clone();
        let before = lbm_app::settings::document(&unsaid);
        app.replacement_draft = Some(draft.clone());
        app.restore_replacement_draft(&mut unsaid, &default_store(), true);
        assert_eq!(lbm_app::settings::document(&unsaid), before);
        assert!(app.replacement_draft.is_none(), "dropped, not kept");

        let mut draft = draft;
        draft["Store"] = default_store().into();
        app.replacement_draft = Some(draft.clone());
        app.restore_replacement_draft(&mut loaded, &default_store(), true);
        assert!(
            !saved.holds(&loaded),
            "replacement must keep local edits unsaved"
        );
        assert_eq!(
            lbm_app::settings::document(&loaded),
            lbm_app::settings::document(&edited)
        );
        assert!(
            loaded.options.vcp_control,
            "current preferences belong to the store"
        );
        assert_eq!(app.selected.as_deref(), Some(monitor.as_str()));
        assert_eq!(app.mode, lbm_ui::mode::Mode::Size);
        assert!(app.replacement_draft.is_none());

        let mut other = Layout::new(LayoutOptions::default());
        other.id = "different displays".into();
        let before = lbm_app::settings::document(&other);
        app.replacement_draft = Some(draft.clone());
        app.restore_replacement_draft(&mut other, &default_store(), true);
        assert_eq!(lbm_app::settings::document(&other), before);

        // Nor is it applied to the same id in another configuration than the one it
        // was made over (#849 review).
        let mut elsewhere = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(&mut elsewhere, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
        assert_eq!(elsewhere.id, edited.id);
        let before = lbm_app::settings::document(&elsewhere);
        app.replacement_draft = Some(draft.clone());
        app.restore_replacement_draft(&mut elsewhere, "elsewhere", true);
        assert_eq!(lbm_app::settings::document(&elsewhere), before);

        // The same layout id, read from another agent configuration than the draft was
        // made over: another profile, left as it is (#849 review).
        let mut made_here = draft;
        made_here["Store"] = "here".into();
        let mut fresh = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(&mut fresh, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
        let before = lbm_app::settings::document(&fresh);
        app.replacement_draft = Some(made_here.clone());
        app.restore_replacement_draft(&mut fresh, "elsewhere", true);
        assert_eq!(lbm_app::settings::document(&fresh), before);

        // Read before the agent said where it reads — the default configuration, read
        // provisionally: the draft waits for the agent's (#849 review: it was dropped
        // there, and the edits lost with the window that made them).
        app.replacement_draft = Some(made_here);
        app.restore_replacement_draft(&mut fresh, "elsewhere", false);
        assert_eq!(lbm_app::settings::document(&fresh), before);
        assert!(
            app.replacement_draft.is_some(),
            "kept for the agent's store"
        );
        app.restore_replacement_draft(&mut fresh, "here", true);
        assert_ne!(lbm_app::settings::document(&fresh), before);
        assert!(app.replacement_draft.is_none());
    }

    /// A replacement that never opened left the draft on disk: the next window
    /// restores it, forgets that copy, and keeps the one made over another
    /// configuration (#859 review).
    #[test]
    fn a_kept_draft_comes_back_in_the_next_window_over_its_own_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = lbm_app::instance::Drafts::in_directory(dir.path().join("drafts"));
        let mut loaded = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(&mut loaded, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
        let mut edited = loaded.clone();
        let monitor = edited.monitors()[0].id.clone();
        edited.set_location(&monitor, lbm_layout::geo::Point::new(321., 54.));
        let here = serde_json::json!({
            "Store": "here",
            "LayoutId": edited.id,
            "Document": lbm_app::settings::document(&edited),
            "Selected": monitor,
            "Mode": "size",
        });
        let mut elsewhere = here.clone();
        elsewhere["Store"] = "elsewhere".into();
        drafts.keep(&here).unwrap();
        drafts.keep(&elsewhere).unwrap();

        let mut app = App::with_config(egui::Context::default(), None);
        app.kept_drafts = drafts.kept();
        app.drafts = Some(drafts.clone());
        app.restore_replacement_draft(&mut loaded, "here", true);
        assert_eq!(
            lbm_app::settings::document(&loaded),
            lbm_app::settings::document(&edited)
        );
        assert_eq!(app.selected.as_deref(), Some(monitor.as_str()));
        assert_eq!(
            drafts.kept(),
            vec![elsewhere],
            "adopted, so forgotten; not the other"
        );
        let note = app.draft_note.clone().expect("the window says so");
        assert!(
            note.contains("Restored") && note.contains("another agent configuration"),
            "{note}"
        );
    }

    /// Opened over configuration B with a draft made over A: kept for A, handed on
    /// in place of a freshly read A layout, restored once the window reads A (#859
    /// review: dropped at the first read, then written over by the next handover).
    #[test]
    fn a_draft_for_another_configuration_waits_in_the_window_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = lbm_app::instance::Drafts::in_directory(dir.path().join("drafts"));
        let mut fresh = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(&mut fresh, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
        let mut edited = fresh.clone();
        let monitor = edited.monitors()[0].id.clone();
        edited.set_location(&monitor, lbm_layout::geo::Point::new(77., 7.));
        let over_a = serde_json::json!({
            "Store": "A",
            "LayoutId": edited.id,
            "Document": lbm_app::settings::document(&edited),
        });
        drafts.keep(&over_a).unwrap();

        let mut app = App::with_config(egui::Context::default(), None);
        app.replacement_draft = Some(over_a.clone());
        app.kept_drafts = drafts.kept();
        app.drafts = Some(drafts.clone());
        let mut over_b = fresh.clone();
        app.restore_replacement_draft(&mut over_b, "B", true);
        assert_eq!(
            lbm_app::settings::document(&over_b),
            lbm_app::settings::document(&fresh)
        );
        assert!(app.draft_note.is_some(), "the window says it is kept");
        assert_eq!(drafts.kept(), vec![over_a.clone()], "still on disk");

        // The window now shows A as freshly read: a replacement gets the draft.
        app.layout = Some(Box::new(fresh.clone()));
        app.read_from = Some("A".into());
        assert_eq!(app.handover_draft(), Ok(over_a.clone()));

        let mut over_a_again = fresh.clone();
        app.restore_replacement_draft(&mut over_a_again, "A", true);
        assert_eq!(
            lbm_app::settings::document(&over_a_again),
            lbm_app::settings::document(&edited)
        );
        assert!(drafts.kept().is_empty(), "adopted, so forgotten");
        assert!(app.kept_drafts.is_empty());
    }

    /// Edits made in the window before a draft pending for the same profile was
    /// restored: the replacement is refused rather than one of the two lost; pending
    /// for another profile, the edits are handed over (#859 review).
    #[test]
    fn newer_edits_in_the_window_are_never_handed_over_for_an_older_draft() {
        let mut fresh = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(&mut fresh, &[], |_| Ok::<(), std::io::Error>(())).unwrap();
        let monitor = fresh.monitors()[0].id.clone();
        let mut dragged = fresh.clone();
        dragged.set_location(&monitor, lbm_layout::geo::Point::new(500., 0.));
        let older = serde_json::json!({
            "Store": "A",
            "LayoutId": fresh.id,
            "Document": lbm_app::settings::document(&fresh),
        });
        let mut app = App::with_config(egui::Context::default(), None);
        app.saved = Some(lbm_app::saved::Reference::of(&fresh));
        app.layout = Some(Box::new(dragged.clone()));
        app.read_from = Some("A".into());
        assert!(app.dirty());

        app.replacement_draft = Some(older.clone());
        assert!(app.handover_draft().is_err(), "handed, same profile");
        app.replacement_draft = None;
        app.kept_drafts = vec![older.clone()];
        assert!(app.handover_draft().is_err(), "on disk only, same profile");

        let mut elsewhere = older;
        elsewhere["Store"] = "B".into();
        app.kept_drafts = Vec::new();
        app.replacement_draft = Some(elsewhere);
        let handed = app.handover_draft().unwrap();
        assert_eq!(handed["Store"], "A");
        assert_eq!(
            handed["Document"],
            serde_json::to_value(lbm_app::settings::document(&dragged)).unwrap()
        );
    }

    #[test]
    fn the_window_carries_the_lbm_logo_rather_than_the_egui_default() {
        let icon = app_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
        assert!(
            icon.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 0),
            "transparent corners"
        );
    }

    #[test]
    fn test_patterns_follow_the_selected_connector_without_needing_ddc() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[
                lbm_layout::linux::LinuxMonitor {
                    connector_name: "DP-2".into(),
                    ..lbm_layout::linux::LinuxMonitor::fallback()
                },
                lbm_layout::linux::LinuxMonitor {
                    connector_name: "DP-3".into(),
                    logical_x: 1920.,
                    primary: false,
                    ..lbm_layout::linux::LinuxMonitor::fallback()
                },
            ],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        let ids: Vec<_> = layout.monitors().iter().map(|m| m.id.clone()).collect();
        app.layout = Some(Box::new(layout));
        app.requests = Some(tokio::sync::mpsc::unbounded_channel().0);
        app.refresh = Default::default();
        app.mode = lbm_ui::mode::Mode::Vcp;
        app.selected = Some(ids[0].clone());
        assert_eq!(app.test_pattern_target().as_deref(), Some("DP-2"));
        app.selected = Some(ids[1].clone());
        assert_eq!(app.test_pattern_target().as_deref(), Some("DP-3"));
        app.mode = lbm_ui::mode::Mode::Location;
        assert_eq!(app.test_pattern_target(), None);
        app.mode = lbm_ui::mode::Mode::Vcp;
        app.refresh.invalidate();
        assert_eq!(app.test_pattern_target(), None);
        app.refresh = Default::default();
        app.agent.suspended = true;
        assert_eq!(app.test_pattern_target(), None);
    }

    #[test]
    fn placement_import_can_be_undone_and_export_sends_current_edits() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[
                lbm_layout::linux::LinuxMonitor::fallback(),
                lbm_layout::linux::LinuxMonitor {
                    connector_name: "DP-2".into(),
                    logical_x: 1920.,
                    primary: false,
                    ..lbm_layout::linux::LinuxMonitor::fallback()
                },
            ],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        let monitor = layout.monitors()[1].id.clone();
        layout.set_location(&monitor, lbm_layout::geo::Point::new(123., 456.));
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        let (requests, incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        says_its_store(&mut app);
        app.refresh = Default::default();
        assert_eq!(app.placement_blocked(), None);
        app.place_from_system();
        assert!(app.dirty());
        assert_ne!(
            app.layout
                .as_ref()
                .unwrap()
                .monitor(&monitor)
                .unwrap()
                .location(),
            lbm_layout::geo::Point::new(123., 456.)
        );
        assert!(incoming.is_empty(), "Import only edits the local document");
        app.saved
            .as_ref()
            .unwrap()
            .restore(app.layout.as_mut().unwrap());
        assert!(!app.dirty());
        app.place_from_system();
        let expected = lbm_app::settings::document(app.layout.as_ref().unwrap());
        app.placement.adjust_scale = true;
        app.apply_topology();
        let mut incoming = incoming;
        let (id, method, fields) = incoming.try_recv().unwrap();
        assert_eq!(method, "ApplyTopology");
        assert_eq!(fields["AdjustScale"], true);
        assert_eq!(fields["Document"], serde_json::to_value(expected).unwrap());
        assert_eq!(app.topology_pending, Some(id));
        assert!(app.dirty(), "Sending is not acknowledgement");
        app.agent_said(Message::Answer {
            id,
            result: Ok(serde_json::json!({"Commands": [], "DryRun": false})),
        });
        assert!(app.topology_pending.is_none());
        assert!(
            !app.dirty(),
            "Successful apply saved exactly the sent layout"
        );
    }

    #[test]
    fn only_location_accepts_monitor_dragging_and_other_modes_keep_selection() {
        use lbm_ui::mode::Mode;
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[lbm_layout::linux::LinuxMonitor::fallback()],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        let id = layout.monitors()[0].id.clone();
        let before = lbm_store::LayoutDocument::of(&layout);
        app.layout = Some(Box::new(layout));
        for mode in std::iter::once(Mode::Default).chain(Mode::ALL) {
            if mode == Mode::Location {
                continue;
            }
            app.mode = Mode::Location;
            app.acted_on_the_map(
                Some(Did::Dragged {
                    id: id.clone(),
                    by: egui::vec2(80., 40.),
                }),
                None,
                &ctx,
            );
            assert!(app.drag.is_some());
            app.mode = mode;
            app.acted_on_the_map(
                Some(Did::Dropped { id: id.clone() }),
                Some((80., 40.)),
                &ctx,
            );
            assert!(app.drag.is_none());
            assert_eq!(
                before,
                lbm_store::LayoutDocument::of(app.layout.as_ref().unwrap())
            );
            app.acted_on_the_map(
                Some(Did::Dragged {
                    id: id.clone(),
                    by: egui::vec2(80., 40.),
                }),
                None,
                &ctx,
            );
            assert!(app.drag.is_none(), "{mode:?} accepted a monitor drag");
            app.selected = None;
            app.acted_on_the_map(Some(Did::Clicked(id.clone())), None, &ctx);
            assert_eq!(app.selected.as_ref(), Some(&id));
        }
    }
    use lbm_app::session::Event;
    use serde_json::json;

    #[test]
    fn screen_overlays_stop_on_disconnect_stale_layout_foreign_layout_suspend_or_escape() {
        for cause in 0..7 {
            let ctx = egui::Context::default();
            let mut app = App::with_config(ctx.clone(), None);
            let mut layout = Layout::new(LayoutOptions::default());
            layout.id = "A".into();
            let before = lbm_store::LayoutDocument::of(&layout);
            app.layout = Some(Box::new(layout));
            let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
            app.requests = Some(requests);
            let generation = app.refresh.begin(false).unwrap();
            app.refresh.complete(generation, "A");
            app.screen_overlay_mode = lbm_overlay::Mode::Resistance;
            let mut input = egui::RawInput::default();
            match cause {
                0 => app.requests = None,
                1 => app.refresh.invalidate(),
                2 => {
                    app.layout.as_mut().unwrap().source_kind =
                        lbm_layout::model::LayoutSource::VirtualImport
                }
                3 => app.agent.suspended = true,
                4 => app.settings_open = true,
                5 => input.events.push(egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                }),
                _ => {
                    input
                        .viewports
                        .entry(egui::ViewportId::ROOT)
                        .or_default()
                        .minimized = Some(true)
                }
            }
            let mut output = ctx.run_ui(input, |ui| app.screen_overlay_tick(ui.ctx(), None));
            output.textures_delta.clear();
            assert_eq!(app.screen_overlay_mode, lbm_overlay::Mode::Off);
            assert!(app.screen_overlay_error.is_none());
            assert_eq!(
                before,
                lbm_store::LayoutDocument::of(app.layout.as_ref().unwrap())
            );
            assert!(
                incoming.try_recv().is_err(),
                "overlays never send a Save or Preview request"
            );
        }
    }

    /// A live preview refused because a display change held the displays is sent again
    /// once the interval is up; another refusal is not repeated (#849 review).
    #[test]
    fn a_live_preview_refused_while_the_displays_are_busy_is_sent_again() {
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[lbm_layout::linux::LinuxMonitor::fallback()],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        let id = layout.id.clone();
        app.layout = Some(Box::new(layout));
        let generation = app.refresh.begin(false).unwrap();
        app.refresh.complete(generation, &id);
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        says_its_store(&mut app);
        app.state.live = true;
        let mut sent = |app: &mut App, answer: Result<serde_json::Value, String>| {
            app.preview_tick(&ctx);
            let previews = std::iter::from_fn(|| incoming.try_recv().ok())
                .filter(|(_, method, _)| *method == "Preview")
                .count();
            app.preview_answered(&answer);
            // The interval is up.
            if let Some((_, when)) = app.previewed.as_mut() {
                *when -= lbm_app::settings::PREVIEW_INTERVAL;
            }
            previews
        };
        let busy = || Err(lbm_ipc::displays::DISPLAYS_BUSY.to_owned());
        assert_eq!(sent(&mut app, busy()), 1);
        assert_eq!(sent(&mut app, Err("refused".into())), 1, "sent again");
        assert_eq!(sent(&mut app, Ok(serde_json::Value::Null)), 0, "not again");
    }

    #[test]
    fn resistance_edits_are_previewed_and_a_stale_desktop_cannot_be_edited() {
        use lbm_ui::resistance::{Action, Edit, Side};
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[lbm_layout::linux::LinuxMonitor::fallback()],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        let action = Action::new(
            &lbm_app::resistance::monitors(&layout)[0],
            Side::Right,
            Edit::Insert(lbm_layout::model::BorderSection::new(
                10.0, 50.0, 3.0, false, 0.0, true,
            )),
        );
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        let id = layout.id.clone();
        app.layout = Some(Box::new(layout));
        let generation = app.refresh.begin(false).unwrap();
        app.refresh.complete(generation, &id);
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        says_its_store(&mut app);
        app.state.live = true;
        app.section_edit(action);
        assert!(app.dirty());
        app.preview_tick(&ctx);
        let (_, method, request) = incoming.try_recv().unwrap();
        assert_eq!(method, "Preview");
        let document: lbm_store::LayoutDocument =
            serde_json::from_value(request["Document"].clone()).unwrap();
        assert_eq!(
            document,
            lbm_app::settings::document(app.layout.as_ref().unwrap())
        );
        let action = Action::new(
            &lbm_app::resistance::monitors(app.layout.as_ref().unwrap())[0],
            Side::Right,
            Edit::Delete(0),
        );
        app.refresh.invalidate();
        app.section_edit(action);
        assert_eq!(
            document,
            lbm_app::settings::document(app.layout.as_ref().unwrap())
        );
    }

    /// A remote relinking rebuilds the agent's layout under the same id: the document the
    /// window holds was made for the other set of machines, and the agent refuses it.
    /// Driven as it happens: the agent's `Peers` state first, its rebuild's revision
    /// later. Nothing is previewed in between, not even after a reload that lands before
    /// the rebuild; the rebuild turns Live off, and the user turns it on again on the
    /// reloaded document.
    #[test]
    fn the_live_preview_waits_for_the_agent_rebuild_after_the_machines_changed() {
        use lbm_ui::resistance::{Action, Edit, Side};
        let fresh = || {
            let mut layout = Layout::new(LayoutOptions::default());
            lbm_layout::linux::populate(
                &mut layout,
                &[lbm_layout::linux::LinuxMonitor::fallback()],
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
            layout
        };
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        let layout = fresh();
        let id = layout.id.clone();
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        // Every request sent since the last call, by method: the agent's state brings
        // other reads with it, only the previews matter here.
        let mut previews = move || {
            let mut sent = Vec::new();
            while let Ok((_, method, request)) = incoming.try_recv() {
                if method == "Preview" {
                    sent.push(request);
                }
            }
            sent
        };
        app.agent_said(Message::State(json!({"LayoutId": id, "LayoutRevision": 1})));
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        says_its_store(&mut app);
        let generation = app.refresh.begin(false).unwrap();
        assert!(app.refresh.complete(generation, &id));
        app.state.live = true;
        let action = Action::new(
            &lbm_app::resistance::monitors(app.layout.as_ref().unwrap())[0],
            Side::Right,
            Edit::Insert(lbm_layout::model::BorderSection::new(
                10.0, 50.0, 3.0, false, 0.0, true,
            )),
        );
        app.section_edit(action);
        app.preview_tick(&ctx);
        assert_eq!(previews().len(), 1);

        // The multi-PC state as the window first hears it: no remote yet.
        app.peers_changed(&json!({
            "Enabled": true, "Port": 24817, "Name": "desk", "MachineId": "a1b2c3d4",
            "Peers": [],
        }));
        // The laptop links: the agent says so before it has rebuilt.
        app.peers_changed(&json!({
            "Enabled": true, "Port": 24817, "Name": "desk", "MachineId": "a1b2c3d4",
            "Peers": [{"MachineId": "ff", "Name": "laptop", "Connected": true,
                "Role": "Remote", "State": "Paired",
                "Displays": [{"Id": "HDMI-1", "X": 0, "Y": 0, "Width": 1920,
                    "Height": 1080, "Attached": true}]}],
        }));
        assert!(app.refresh.pending());
        app.previewed = None;
        app.preview_tick(&ctx);
        assert!(previews().is_empty(), "no preview before the agent rebuilt");
        assert_eq!(
            app.refresh.begin(false),
            None,
            "nor a read: it would be a document for the agent's old layout"
        );

        // The rebuild, under the same id: Live ends with the layout it previewed.
        app.agent_said(Message::State(json!({"LayoutId": id, "LayoutRevision": 2,
            "ConfigDir": app.config_dir(), "ExcludedFile": app.excluded_file()})));
        assert!(!app.state.live);
        // The user discards the held edit; the reload brings the desktop as it is now.
        let generation = app.refresh.begin(false).unwrap();
        app.layout = Some(Box::new(fresh()));
        assert!(app.refresh.complete(generation, &id));
        app.preview_tick(&ctx);
        assert!(
            previews().is_empty(),
            "Live stays off until the user turns it on"
        );

        app.state.live = true;
        app.preview_tick(&ctx);
        let sent = previews();
        assert_eq!(sent.len(), 1);
        let document: lbm_store::LayoutDocument =
            serde_json::from_value(sent[0]["Document"].clone()).unwrap();
        assert_eq!(document, lbm_app::settings::document(&fresh()));
    }

    #[cfg(unix)]
    #[test]
    fn another_launch_is_answered_without_waiting_for_a_frame_to_be_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let lbm_app::instance::Launch::Open { owner, inbox, .. } =
            lbm_app::instance::start(lbm_app::instance::Address::in_directory(dir.path()), false)
                .unwrap()
        else {
            panic!("the first launch opens")
        };
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        app.instance = Some(inbox);
        let path = dir.path().to_owned();
        let second = std::thread::spawn(move || {
            lbm_app::instance::start(lbm_app::instance::Address::in_directory(&path), false)
        });
        // What eframe calls even for a minimized window: no `ui`, no painting.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !second.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "the activation was not answered"
            );
            app.instance_requests(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(matches!(
            second.join().unwrap().unwrap(),
            lbm_app::instance::Launch::Activated
        ));
        drop(owner);
    }

    #[test]
    fn a_short_window_still_shows_the_monitor_controls_of_display_lab() {
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        app.mode = lbm_ui::mode::Mode::Vcp;
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(480., 320.),
                )),
                ..Default::default()
            },
            |ui| app.properties(ui),
        );
        output.textures_delta.clear();
        let text = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Connect to the agent to control the monitor."),
            "{text}"
        );
    }

    #[test]
    fn location_properties_load_outputs_and_keep_detached_ones_reachable() {
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                // Tall enough that nothing is scrolled out of the painted shapes.
                egui::vec2(1100., 2400.),
            )),
            ..Default::default()
        };
        app.mode = lbm_ui::mode::Mode::Size;
        let mut output = ctx.run_ui(input(), |ui| app.properties(ui));
        output.textures_delta.clear();
        assert!(incoming.try_recv().is_err());
        app.mode = lbm_ui::mode::Mode::Location;
        let mut output = ctx.run_ui(input(), |ui| app.properties(ui));
        output.textures_delta.clear();
        let (id, method, _) = incoming.try_recv().unwrap();
        assert_eq!(method, "DisplayOutputs");
        let mut output = ctx.run_ui(input(), |ui| app.properties(ui));
        output.textures_delta.clear();
        assert!(
            incoming.try_recv().is_err(),
            "do not poll an outstanding read"
        );
        app.outputs.answered(
            id,
            &Ok(json!({"Signature":"live", "Outputs":[
                {"Connector":"DP-1", "Name":"Attached screen", "Enabled":true, "Primary":true},
                {"Connector":"HDMI-1", "Name":"Detached screen", "Enabled":false, "Primary":false}
            ]})),
        );
        assert!(app.selected.is_none());
        assert!(app.layout.is_none());
        let mut output = ctx.run_ui(input(), |ui| app.properties(ui));
        output.textures_delta.clear();
        let text = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        // No monitor of the layout stands for a detached output: nothing selects it.
        assert!(text.contains("Detached screen · HDMI-1"), "{text}");
        assert!(!text.contains("Attached screen · DP-1"), "{text}");
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[lbm_layout::linux::LinuxMonitor {
                connector_name: "DP-1".into(),
                ..lbm_layout::linux::LinuxMonitor::fallback()
            }],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        app.selected = Some(layout.monitors()[0].id.clone());
        app.layout = Some(Box::new(layout));
        let mut output = ctx.run_ui(input(), |ui| app.properties(ui));
        output.textures_delta.clear();
        assert_eq!(app.outputs.panel.selected.as_deref(), Some("DP-1"));
        let text = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Attached screen · DP-1"), "{text}");
        assert!(text.contains("Detached screen · HDMI-1"), "{text}");
        assert!(
            incoming.try_recv().is_err(),
            "viewing the panel must never change an output"
        );
    }

    #[test]
    fn output_changes_wait_for_saved_edits_and_reload_after_their_own_answer() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        layout.id = "A".into();
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        app.agent.enabled = Some(false);
        app.agent.layout = Some(lbm_app::refresh::Stamp::from_snapshot(
            &json!({"LayoutId":"A", "LayoutRevision":1}),
        ));
        let inventory = json!({"Signature":"live", "Outputs":[{"Connector":"DP-1", "Name":"Main", "Enabled":true, "Primary":false}]});
        app.outputs.sent(99, false);
        app.refresh.complete(app.refresh.begin(false).unwrap(), "A");
        app.agent_said(Message::Answer {
            id: 99,
            result: Ok(inventory.clone()),
        });
        let action =
            lbm_ui::displays::Did::Change("DP-1".into(), lbm_ipc::displays::Change::Primary);
        app.layout
            .as_mut()
            .unwrap()
            .edit_options(|o| o.loop_x = true);
        app.output_action(action.clone());
        assert!(
            incoming.try_recv().is_err(),
            "dirty edits cannot cause an output change"
        );
        app.saved = Some(lbm_app::saved::Reference::of(app.layout.as_ref().unwrap()));
        assert_eq!(app.output_blocked(), None);
        app.output_action(action);
        let (id, method, request) = incoming.try_recv().unwrap();
        assert_eq!(method, "ChangeOutput");
        assert_eq!(request["Signature"], "live");
        assert_eq!(request["LayoutId"], "A");
        assert!(app.outputs.changing());
        app.state.waiting = true;
        app.agent_said(Message::Answer {
            id,
            result: Ok(inventory),
        });
        assert!(app.state.waiting, "output replies never settle Save/Start");
        assert!(!app.outputs.busy());
        assert!(
            app.refresh.pending(),
            "reread the desktop after an output action"
        );
    }

    #[test]
    fn a_probe_answer_does_not_acknowledge_an_outstanding_save() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        layout.id = "A".into();
        app.probe.want(
            Some(lbm_app::probe::Key::of(&layout, 1)),
            std::time::Instant::now(),
        );
        app.probe.sent(12);
        app.agent.asking(13, "SaveLayout");
        app.state.waiting = true;
        app.agent_said(Message::Answer {
            id: 12,
            result: Ok(json!({"LayoutId":"A", "LayoutRevision":1, "Zones":[]})),
        });
        assert!(
            app.state.waiting,
            "only the save's own answer can settle it"
        );
        assert!(!app.probe.waiting());
        app.agent_said(Message::Answer {
            id: 13,
            result: Ok(json!(null)),
        });
        assert!(!app.state.waiting);
    }

    /// #795 review, two saves in one session: under a 0 x 0 detection with no profile,
    /// an old agent takes a first save of 600 x 340 and then compares the next document
    /// with it. A second save of 300 x 340 must not go out to it.
    #[test]
    fn an_old_agent_judges_the_second_save_by_the_first() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(
            &mut layout,
            &[lbm_layout::linux::LinuxMonitor::fallback()],
            |_| Ok::<(), ()>(()),
        )
        .unwrap();
        layout.id = "A".into();
        let model = layout.monitors()[0].model.clone();
        let set = |layout: &mut Layout, w: f64, h: f64| {
            layout.edit_model(&model, |s, _| {
                s.set_fixed_aspect_ratio(false);
                s.set_width(w);
                s.set_height(h);
            });
        };
        set(&mut layout, 0.0, 0.0); // no EDID, nothing stored
        app.detected = lbm_app::properties::Detected::of(&layout).with_loaded(&layout);
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        app.read_from = Some(app.store());
        let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot: json!({"LayoutId":"A", "LayoutRevision":1,
                "DisplaySignature":"1920x1080", "Engine":"Running", "HookConnected":true,
                "ConfigDir": app.config_dir(), "ExcludedFile": app.excluded_file()}),
            capabilities: Vec::new(),
        });
        while receiver.try_recv().is_ok() {}
        let saves = |receiver: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
            let mut ids = Vec::new();
            while let Ok((id, method, _)) = receiver.try_recv() {
                let (id, method, _): (u64, &str, serde_json::Value) = (id, method, json!(null));
                if method == "SaveLayout" {
                    ids.push(id);
                }
            }
            ids
        };

        set(app.layout.as_mut().unwrap(), 600.0, 340.0);
        app.ask(lbm_ui::Press::Save);
        let first = saves(&mut receiver);
        assert_eq!(first.len(), 1, "nothing to decide against yet: it goes out");
        app.agent_said(Message::Answer {
            id: first[0],
            result: Ok(json!(null)),
        });

        set(app.layout.as_mut().unwrap(), 300.0, 340.0);
        app.ask(lbm_ui::Press::Save);
        assert!(
            saves(&mut receiver).is_empty(),
            "the agent holds 600 x 340 now"
        );
        assert_eq!(
            app.property_error.as_deref(),
            Some(lbm_app::properties::OLD_AGENT_WOULD_SWAP)
        );
    }

    /// #795 review: an agent predating `IntrinsicSize` transposes any model size that
    /// crosses the detected shape in the document it is sent, so a bezel edit alone must
    /// not send such a document to it; an agent announcing the capability gets it.
    #[test]
    fn a_document_an_old_agent_would_swap_is_not_sent_even_for_a_bezel_edit() {
        for (capabilities, goes_out) in [
            (Vec::new(), false),
            (vec!["IntrinsicSize".to_owned()], true),
        ] {
            let mut app = App::with_config(egui::Context::default(), None);
            let mut layout = Layout::new(LayoutOptions::default());
            lbm_layout::linux::populate(
                &mut layout,
                &[lbm_layout::linux::LinuxMonitor::fallback()],
                |_| Ok::<(), ()>(()),
            )
            .unwrap();
            layout.id = "A".into();
            app.detected = lbm_app::properties::Detected::of(&layout); // 527 x 296
            let model = layout.monitors()[0].model.clone();
            // Saved by an updated agent: taller than wide, as a PBP half is.
            layout.edit_model(&model, |s, _| {
                s.set_fixed_aspect_ratio(false);
                s.set_width(250.0);
            });
            app.saved = Some(lbm_app::saved::Reference::of(&layout));
            app.layout = Some(Box::new(layout));
            app.read_from = Some(app.store());
            let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            app.session_event(Event::Connected {
                requests,
                snapshot: json!({"LayoutId":"A", "LayoutRevision":1,
                    "DisplaySignature":"1920x1080", "Engine":"Running", "HookConnected":true,
                    "ConfigDir": app.config_dir(), "ExcludedFile": app.excluded_file()}),
                capabilities: capabilities.clone(),
            });
            while receiver.try_recv().is_ok() {}

            app.layout.as_mut().unwrap().edit_model(&model, |s, _| {
                s.set_top_border(15.0);
            });
            app.ask(lbm_ui::Press::Save);
            app.dry_run_topology();

            let (mut saved, mut simulated) = (false, false);
            while let Ok((_, method, extra)) = receiver.try_recv() {
                saved |= method == "SaveLayout";
                simulated |= method == "ApplyTopology" && extra["DryRun"] == true;
            }
            assert_eq!(saved, goes_out, "{capabilities:?}");
            assert_eq!(simulated, goes_out, "System arrangement's Preview changes");
            assert_eq!(
                app.property_error.as_deref() == Some(lbm_app::properties::OLD_AGENT_WOULD_SWAP),
                !goes_out,
                "{capabilities:?}"
            );
        }
    }

    #[test]
    fn a_preference_changed_without_the_agent_is_replayed_and_survives_a_reload() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        layout.id = "A".into();
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        // An agent that says where it reads: the default configuration.
        let snapshot = json!({"LayoutId":"A", "LayoutRevision":1,
            "DisplaySignature":"1920x1080", "Engine":"Running", "HookConnected":true,
            "ConfigDir": app.config_dir(), "ExcludedFile": app.excluded_file()});
        let (requests, _first) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot: snapshot.clone(),
            capabilities: Vec::new(),
        });
        app.session_event(Event::Disconnected("agent restarted".into()));

        let before = app.layout.as_ref().unwrap().options.clone();
        let wanted = !before.start_minimized;
        app.layout
            .as_mut()
            .unwrap()
            .edit_options(|o| o.start_minimized = wanted);
        app.save_options(&before, false);
        assert!(!app.pending_options.is_empty());

        // What a fresh read of the store would give back must not undo the change.
        let mut reloaded = before.clone();
        app.pending_options.apply(&mut reloaded);
        assert_eq!(reloaded.start_minimized, wanted);

        let saves = |receiver: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
            let mut found = Vec::new();
            while let Ok((id, method, extra)) = receiver.try_recv() {
                let (id, method, extra): (u64, &str, serde_json::Value) = (id, method, extra);
                if method == "SaveOptions" {
                    found.push((id, extra));
                }
            }
            found
        };
        let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot: snapshot.clone(),
            capabilities: Vec::new(),
        });
        let sent = saves(&mut receiver);
        assert_eq!(sent.len(), 1);
        let (id, extra) = &sent[0];
        assert_eq!(extra["Options"], json!({"StartMinimized": wanted}));
        assert!(!app.pending_options.is_empty(), "not answered yet");

        app.session_event(Event::Message(Message::Answer {
            id: *id,
            result: Ok(serde_json::Value::Null),
        }));
        assert!(app.pending_options.is_empty());
        let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot,
            capabilities: Vec::new(),
        });
        assert!(saves(&mut receiver).is_empty(), "nothing is left to replay");
    }

    /// A preference changed before any agent answered, over the configuration this
    /// window reads without one: an agent reading another configuration is not sent it
    /// (#849 review: it was, the change having no configuration to tell). One reading
    /// the same is.
    #[test]
    fn a_preference_changed_before_any_agent_goes_only_to_an_agent_of_the_same_configuration() {
        let saves = |receiver: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
            let mut found = 0;
            while let Ok((_, method, _)) = receiver.try_recv() {
                let (method, _): (&str, serde_json::Value) = (method, serde_json::Value::Null);
                found += usize::from(method == "SaveOptions");
            }
            found
        };
        // An agent that does not say where it reads (protocol 3 before `ConfigDir`) may
        // read another directory: nothing is replayed into it (#849 review).
        // Nor into one that says its folder only: its excluded list may be elsewhere.
        for (agent, sent) in [
            ("elsewhere", 0),
            ("same", 1),
            ("unsaid", 0),
            ("folder only", 0),
        ] {
            let mut app = App::with_config(egui::Context::default(), None);
            let mut layout = Layout::new(LayoutOptions::default());
            layout.id = "A".into();
            app.saved = Some(lbm_app::saved::Reference::of(&layout));
            app.layout = Some(Box::new(layout));
            let before = app.layout.as_ref().unwrap().options.clone();
            app.layout
                .as_mut()
                .unwrap()
                .edit_options(|o| o.start_minimized = !o.start_minimized);
            app.save_options(&before, false);
            assert!(!app.pending_options.is_empty());

            let mut snapshot = json!({"LayoutId":"A", "LayoutRevision":1,
                "DisplaySignature":"1920x1080", "Engine":"Running", "HookConnected":true});
            let paths: Option<(std::path::PathBuf, std::path::PathBuf)> = match agent {
                "elsewhere" => Some(("/elsewhere/config".into(), "/elsewhere/Excluded.txt".into())),
                "same" | "folder only" => Some((app.config_dir(), app.excluded_file())),
                _ => None,
            };
            if let Some((config, excluded)) = paths {
                snapshot["ConfigDir"] = json!(config);
                if agent != "folder only" {
                    snapshot["ExcludedFile"] = json!(excluded);
                }
            }
            let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            app.session_event(Event::Connected {
                requests,
                snapshot,
                capabilities: Vec::new(),
            });
            assert_eq!(saves(&mut receiver), sent, "agent: {agent}");
        }
    }

    /// The excluded list edited while connected to an agent that does not say where it
    /// keeps it is not written: the list this window shows was read from the default
    /// file, and the agent's may be another (#849 review: the whole default list went
    /// out in SaveOptions). An agent that says both of its paths is written to.
    #[test]
    fn an_exclusion_edited_over_an_agent_that_does_not_say_its_file_is_not_written() {
        for (agent, sent) in [("unsaid", 0), ("folder only", 0), ("same", 1)] {
            let mut app = App::with_config(egui::Context::default(), None);
            let mut layout = Layout::new(LayoutOptions::default());
            layout.id = "A".into();
            app.saved = Some(lbm_app::saved::Reference::of(&layout));
            app.layout = Some(Box::new(layout));
            let mut snapshot = json!({"LayoutId":"A", "LayoutRevision":1,
                "DisplaySignature":"1920x1080", "Engine":"Running", "HookConnected":true});
            if agent != "unsaid" {
                snapshot["ConfigDir"] = json!(app.config_dir());
            }
            if agent == "same" {
                snapshot["ExcludedFile"] = json!(app.excluded_file());
            }
            let (requests, mut receiver) = tokio::sync::mpsc::unbounded_channel();
            app.session_event(Event::Connected {
                requests,
                snapshot,
                capabilities: Vec::new(),
            });
            while receiver.try_recv().is_ok() {}
            // The connection's read, done.
            let read = app.refresh.begin(false).unwrap();
            assert!(app.refresh.complete(read, "A"));

            app.excluded = Some(vec![r"\steamapps\".to_owned()]);
            let before = app.layout.as_ref().unwrap().options.clone();
            app.layout
                .as_mut()
                .unwrap()
                .edit_options(|o| o.start_minimized = !before.start_minimized);
            app.save_options(&before, true);
            let mut written = Vec::new();
            while let Ok((_, method, extra)) = receiver.try_recv() {
                if method == "SaveOptions" {
                    written.push(extra);
                }
            }
            assert_eq!(written.len(), sent, "agent: {agent}");
            if sent == 1 {
                assert_eq!(written[0]["Excluded"], json!([r"\steamapps\"]));
            }
            assert!(
                app.pending_options.is_empty() || sent == 1,
                "nothing kept to replay"
            );
            // Not left showing as saved: said, and the settings read again (#849
            // review: the checkbox kept the new value, the refusal on stderr only).
            assert_eq!(
                app.agent.refused.as_deref() == Some(AGENT_STORE_UNSAID),
                sent == 0,
                "agent: {agent}"
            );
            let options = &app.layout.as_ref().unwrap().options;
            assert_eq!(
                options.start_minimized != before.start_minimized,
                sent == 1,
                "taken back at once, or kept as sent — agent: {agent}"
            );
            assert_eq!(
                app.excluded.as_deref() == Some(&[r"\steamapps\".to_owned()][..]),
                sent == 1,
                "agent: {agent}"
            );

            // Nor any document made of this window's profile (#849 review: Save, Apply
            // and Preview carried it to an agent on another folder).
            app.read_from = Some(app.store());
            app.ask(lbm_ui::Press::Save);
            app.dry_run_topology();
            let mut documents = 0;
            while let Ok((_, method, _)) = receiver.try_recv() {
                documents += usize::from(matches!(method, "SaveLayout" | "ApplyTopology"));
            }
            assert_eq!(documents, 2 * sent, "agent: {agent}");
        }
    }

    #[test]
    fn reconnect_keeps_the_edit_but_drops_live_mode_and_unacknowledged_saves() {
        let mut app = App::with_config(egui::Context::default(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        layout.id = "A".into();
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.layout = Some(Box::new(layout));
        let snapshot = json!({"LayoutId":"A", "LayoutRevision":1,
            "DisplaySignature":"1920x1080", "Engine":"Running", "HookConnected":true});
        let (requests, _receiver) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot: snapshot.clone(),
            capabilities: Vec::new(),
        });
        app.refresh.complete(app.refresh.begin(false).unwrap(), "A");
        app.layout
            .as_mut()
            .unwrap()
            .edit_options(|o| o.loop_x = !o.loop_x);
        assert!(app.dirty());
        let reference = lbm_app::saved::Reference::of(app.layout.as_ref().unwrap());
        app.agent.asking(10, "SaveLayout");
        app.agent.earning(10, reference);
        app.state.live = true;
        app.state.waiting = true;

        app.session_event(Event::Disconnected("agent restarted".into()));
        assert!(app.dirty());
        assert!(!app.state.live);
        assert!(!app.state.waiting);
        let (requests, _receiver) = tokio::sync::mpsc::unbounded_channel();
        app.session_event(Event::Connected {
            requests,
            snapshot,
            capabilities: Vec::new(),
        });
        assert!(app.dirty());
        assert!(
            !app.refresh.pending(),
            "same desktop: the edit must remain usable"
        );
        assert!(app.state.hook_connected);
        assert!(
            !app.state.live,
            "reconnecting must not restart an unsaved preview"
        );
        assert!(app.agent.earned().is_none());

        app.session_event(Event::Message(Message::State(json!({
            "LayoutId":"A", "LayoutRevision":2, "DisplaySignature":"3840x2160",
            "Engine":"Running", "HookConnected":true
        }))));
        assert!(app.refresh.pending());
        assert_eq!(app.refresh.begin(app.dirty()), None);
        assert!(app.dirty(), "changing resolution must not discard the edit");
    }
    #[test]
    fn desktop_wallpaper_is_visible_without_saved_settings_and_preview_stays_in_its_editor() {
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        app.screens.push(Screen {
            id: "screen".into(),
            source_id: "output".into(),
            name: "Monitor".into(),
            logo: None,
            mm_outside: Rect::new(0., 0., 600., 340.),
            mm_content: Rect::new(0., 0., 600., 340.),
            pixels: Rect::new(0., 0., 1920., 1080.),
            details: vec![],
        });
        let texture = |name, color| {
            ctx.load_texture(
                name,
                egui::ColorImage::filled([2, 2], color),
                Default::default(),
            )
        };
        let desktop = texture("desktop", egui::Color32::BLUE);
        let preview = texture("preview", egui::Color32::RED);
        app.desktop_textures
            .insert("screen".into(), desktop.clone());
        app.wallpapers.insert("screen".into(), preview.clone());
        let logos = HashMap::new();
        assert!(app.wallpaper.draft.is_none());
        assert!(app.requests.is_none());
        for mode in [
            lbm_ui::mode::Mode::Default,
            lbm_ui::mode::Mode::Location,
            lbm_ui::mode::Mode::Resistance,
        ] {
            app.mode = mode;
            assert_eq!(
                app.monitors(&logos)[0].wallpaper.unwrap().id(),
                desktop.id()
            );
        }
        app.mode = lbm_ui::mode::Mode::Wallpaper;
        assert_eq!(
            app.monitors(&logos)[0].wallpaper.unwrap().id(),
            preview.id()
        );
        app.wallpapers.clear();
        assert_eq!(
            app.monitors(&logos)[0].wallpaper.unwrap().id(),
            desktop.id()
        );
    }
    #[test]
    fn wallpaper_requests_belong_to_the_editor_and_reconnect_keeps_the_draft() {
        let ctx = egui::Context::default();
        let mut app = App::with_config(ctx.clone(), None);
        let mut layout = Layout::new(LayoutOptions::default());
        layout.id = "A".into();
        app.layout = Some(Box::new(layout));
        app.agent.layout = Some(lbm_app::refresh::Stamp::from_snapshot(
            &json!({"LayoutId":"A","LayoutRevision":1}),
        ));
        let generation = app.refresh.begin(false).unwrap();
        assert!(app.refresh.complete(generation, "A"));
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        app.sync_wallpaper(&ctx);
        let (id, method, extra) = incoming.try_recv().unwrap();
        assert_eq!(method, "WallpaperSettings");
        assert_eq!(extra["LayoutRevision"], 1);
        app.sync_wallpaper(&ctx);
        assert!(incoming.try_recv().is_err());
        app.agent_said(Message::Answer{id,result:Ok(json!({"Settings":lbm_store::wallpaper_settings::LayoutWallpaperSettings::default(),"Supported":true}))});
        assert!(app.wallpaper.supported);
        assert!(app.wallpaper_preview_requested);
        assert!(!app.state.waiting);
        app.wallpaper.draft.as_mut().unwrap().mode =
            lbm_store::wallpaper_settings::WallpaperMode::Span;
        app.wallpaper_request(false);
        let (id, method, _) = incoming.try_recv().unwrap();
        assert_eq!(method, "ApplyWallpaper");
        app.session_event(Event::Disconnected("test disconnect".into()));
        app.agent_said(Message::Answer {
            id,
            result: Ok(json!({"Saved":true,"Applied":true})),
        });
        assert!(app.wallpaper.dirty());
        assert!(app.wallpaper.stale);
        assert!(!app.wallpaper.busy());
    }
    #[test]
    fn choosing_an_image_requests_only_a_local_preview() {
        let mut app = App::with_config(egui::Context::default(), None);
        // The screens read: a draft takes edits (`App::wallpaper_editable`).
        app.refresh = Default::default();
        let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        app.mode = lbm_ui::mode::Mode::Wallpaper;
        app.wallpaper.draft = Some(lbm_store::wallpaper_settings::LayoutWallpaperSettings {
            mode: lbm_store::wallpaper_settings::WallpaperMode::Span,
            ..Default::default()
        });
        let choice = app.wallpaper.choose_file(None).unwrap();
        app.wallpaper_picking = true;
        app.wallpaper_file_chosen(choice, Ok(Some("/images/chosen.png".into())));
        assert!(!app.wallpaper_picking);
        assert!(app.wallpaper_preview_requested);
        assert!(
            incoming.try_recv().is_err(),
            "choosing a path never sends Save or Apply"
        );
        app.wallpaper_preview_requested = false;
        let choice = app.wallpaper.choose_file(None).unwrap();
        app.settings_open = true;
        app.wallpaper_picking = true;
        app.wallpaper_file_chosen(choice, Ok(Some("/images/late.png".into())));
        assert!(!app.wallpaper_picking);
        assert!(!app.wallpaper_preview_requested);
        assert_eq!(
            app.wallpaper
                .draft
                .as_ref()
                .unwrap()
                .span_image_path
                .as_deref(),
            Some("/images/chosen.png")
        );
    }
    fn per_screen_app() -> App {
        use lbm_store::wallpaper_settings::{
            LayoutWallpaperSettings, ScreenWallpaperKind, ScreenWallpaperSettings, WallpaperMode,
        };
        let mut app = App::with_config(egui::Context::default(), None);
        // The screens read: a draft takes edits (`App::wallpaper_editable`).
        app.refresh = Default::default();
        app.mode = lbm_ui::mode::Mode::Wallpaper;
        let mut draft = LayoutWallpaperSettings {
            mode: WallpaperMode::PerScreen,
            ..Default::default()
        };
        for id in ["A", "B"] {
            let screen = ScreenWallpaperSettings {
                kind: ScreenWallpaperKind::Image,
                ..Default::default()
            };
            draft.per_screen.insert(id.into(), screen);
        }
        app.wallpaper.draft = Some(draft);
        app.selected = Some("A".into());
        app
    }
    fn image_of(app: &App, id: &str) -> Option<String> {
        app.wallpaper.draft.as_ref().unwrap().per_screen[id]
            .image_path
            .clone()
    }
    #[test]
    fn leaving_wallpaper_and_coming_back_before_the_chooser_answers_retires_it() {
        let mut app = per_screen_app();
        let choice = app.begin_file_choice().unwrap();
        app.mode = lbm_ui::mode::Mode::default();
        app.retire_departed_file_choice(); // the pass that shows the other mode
        app.mode = lbm_ui::mode::Mode::Wallpaper;
        app.retire_departed_file_choice();
        app.wallpaper_file_chosen(choice, Ok(Some("/images/late.png".into())));
        assert!(!app.wallpaper_picking);
        assert!(!app.wallpaper_preview_requested);
        assert_eq!(image_of(&app, "A"), None);

        // The same round trip through another view, and through the settings drawer.
        let choice = app.begin_file_choice().unwrap();
        app.view = View::List;
        app.retire_departed_file_choice();
        app.view = View::Map;
        app.wallpaper_file_chosen(choice, Ok(Some("/images/late.png".into())));
        assert_eq!(image_of(&app, "A"), None);
        let choice = app.begin_file_choice().unwrap();
        app.settings_open = true;
        app.retire_departed_file_choice();
        app.settings_open = false;
        app.wallpaper_file_chosen(choice, Ok(Some("/images/late.png".into())));
        assert_eq!(image_of(&app, "A"), None);

        // Staying put, the answer still lands.
        let choice = app.begin_file_choice().unwrap();
        app.retire_departed_file_choice();
        app.wallpaper_file_chosen(choice, Ok(Some("/images/kept.png".into())));
        assert!(app.wallpaper_preview_requested);
        assert_eq!(image_of(&app, "A").as_deref(), Some("/images/kept.png"));
    }
    #[test]
    fn selecting_another_screen_and_back_before_the_chooser_answers_retires_it() {
        let mut app = per_screen_app();
        let choice = app.begin_file_choice().unwrap();
        app.selected = Some("B".into());
        app.retire_departed_file_choice();
        app.selected = Some("A".into());
        app.retire_departed_file_choice();
        app.wallpaper_file_chosen(choice, Ok(Some("/images/late.png".into())));
        assert!(!app.wallpaper_preview_requested);
        assert_eq!(image_of(&app, "A"), None);
        assert_eq!(image_of(&app, "B"), None);

        // A departure in the same pass as the answer is caught when it lands.
        let choice = app.begin_file_choice().unwrap();
        app.selected = Some("B".into());
        app.wallpaper_file_chosen(choice, Ok(Some("/images/late.png".into())));
        assert_eq!(image_of(&app, "B"), None);
    }
    #[test]
    fn a_new_agent_revision_retires_file_choices_before_the_next_frame() {
        let mut app = App::with_config(egui::Context::default(), None);
        app.mode = lbm_ui::mode::Mode::Wallpaper;
        let key = lbm_app::wallpaper_editor::Key {
            layout: "A".into(),
            revision: 1,
        };
        app.wallpaper.read(50, key);
        app.wallpaper.answered(
            50,
            &Ok(json!({"Settings":{"Mode":"Span"},"Supported":true})),
        );
        let choice = app.wallpaper.choose_file(None).unwrap();
        app.agent_said(Message::State(json!({"LayoutId":"A","LayoutRevision":2})));
        app.wallpaper_file_chosen(choice, Ok(Some("/images/obsolete.png".into())));
        assert!(app.wallpaper.stale);
        assert_eq!(app.wallpaper.draft.as_ref().unwrap().span_image_path, None);
        assert!(!app.wallpaper_preview_requested);
    }
}

/// What the agent's state said when a `SetInputsSeparate` was sent
/// (`App::separate_from`).
struct SeparateFrom {
    panels: Option<lbm_layout::model::PanelMemory>,
    layout: Option<lbm_app::refresh::Stamp>,
}

/// The multi-PC mode in the window (docs/multi-pc.md, lot 7): what the window asks, what
/// it shows of another machine's monitors, and what it keeps away from them.
#[cfg(test)]
mod machines_tests {
    use super::*;
    use lbm_layout::remote::{merge_remote, RemoteMonitor};
    use serde_json::json;

    const LAPTOP: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";

    /// A monitor whose stored model is narrower than detected (a half of a panel kept
    /// apart, calibrated, its other machine away): its neighbour is placed against the
    /// stored width, as the agent places it, not the detected one. The window used to
    /// place first and read the store after, which left a gap the agent did not have,
    /// and a save from that map stored it (#849 review).
    #[cfg(not(windows))]
    #[test]
    fn the_window_places_its_monitors_from_their_stored_sizes_as_the_agent_does() {
        use lbm_layout::linux::LinuxMonitor;

        let left = LinuxMonitor {
            connector_name: "DP-1".into(),
            ..LinuxMonitor::fallback()
        };
        let right = LinuxMonitor {
            connector_name: "DP-2".into(),
            logical_x: left.logical_width,
            primary: false,
            ..left.clone()
        };
        let outputs = vec![left, right];
        // The gap between the two monitors' left edges: the left one's width.
        let step = |layout: &Layout| {
            let mut xs: Vec<f64> = layout
                .monitors()
                .iter()
                .map(|m| layout.depth_projection(m).unwrap().x)
                .collect();
            xs.sort_by(f64::total_cmp);
            assert_eq!(xs.len(), 2);
            xs[1] - xs[0]
        };
        let left_model = |layout: &Layout| {
            layout
                .monitors()
                .iter()
                .min_by(|a, b| {
                    let x = |m| layout.depth_projection(m).unwrap().x;
                    x(a).total_cmp(&x(b))
                })
                .unwrap()
                .model
                .clone()
        };

        let dir = tempfile::tempdir().unwrap();
        let mut detected = Layout::new(LayoutOptions::default());
        build_linux(&mut detected, Some(outputs.clone()), &[], dir.path());
        let width = step(&detected);
        assert!(width > 400.0, "{width}");

        let store = lbm_store::JsonLayoutStore::new(dir.path());
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(
            store.models_path(),
            json!({ left_model(&detected): {
                "Width": width / 2.0, "Height": 296.0,
                "IntrinsicSize": true, "EdidTimingChecked": true
            }})
            .to_string(),
        )
        .unwrap();

        let mut layout = Layout::new(LayoutOptions::default());
        build_linux(&mut layout, Some(outputs), &[], dir.path());
        // The stored width, framed in the fallback's 20 mm borders.
        assert_eq!(
            step(&layout),
            width / 2.0 + 40.0,
            "the neighbour placed from the detected width"
        );
    }

    /// This machine: a Dell on DP-1 at the origin.
    fn desk() -> lbm_layout::linux::LinuxMonitor {
        lbm_layout::linux::LinuxMonitor {
            connector_name: "DP-1".into(),
            width_mm: 597.0,
            height_mm: 336.0,
            edid: Some(lbm_layout::linux::LinuxEdid {
                manufacturer_code: Some("DEL".into()),
                product_code: Some("4065".into()),
                serial: Some("00000000".into()),
                serial_number: Some("ABC123".into()),
                model: Some("DELL U2723QE".into()),
                physical_width: 597.0,
                physical_height: 336.0,
                video_interface: Some("DisplayPort".into()),
                rejected_size_mm: None,
            }),
            ..lbm_layout::linux::LinuxMonitor::fallback()
        }
    }

    fn laptop_display(connector: &str, key: Option<String>, x: i32) -> RemoteMonitor {
        RemoteMonitor {
            id: connector.into(),
            connector: connector.into(),
            name: connector.into(),
            pnp_code: key
                .as_ref()
                .map(|k| k.split('_').next().unwrap().to_owned()),
            panel_key: key,
            x,
            width: 1920,
            height: 1080,
            scale: 1.0,
            attached: true,
            width_mm: 302.0,
            height_mm: 188.0,
            ..RemoteMonitor::default()
        }
    }

    /// The desk's layout with the laptop merged in, in the agent's order. `shared`: the
    /// laptop also has the Dell, on its HDMI port.
    fn desk_and_laptop(shared: bool) -> Layout {
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::add_monitor(&mut layout, &desk());
        let key = layout.monitors()[0].panel_key.clone();
        assert!(key.is_some(), "the fixture's Dell has a panel key");
        let mut displays = vec![laptop_display("eDP-1", None, -1920)];
        if shared {
            displays.push(laptop_display("HDMI-1", key, 0));
        }
        merge_remote(&mut layout, LAPTOP, "laptop", &displays);
        layout.id = layout.compute_id();
        layout.set_locations_from_system_configuration(false);
        layout.anchor_on_primary();
        layout
    }

    fn panel_of(layout: &Layout) -> String {
        layout
            .monitors()
            .iter()
            .find(|m| lbm_app::machines::remote_machine(layout, &m.id).is_some())
            .map(|m| m.id.clone())
            .expect("a monitor showing the laptop")
    }

    fn dell_of(layout: &Layout) -> String {
        layout
            .monitors()
            .iter()
            .find(|m| m.panel_key.as_deref().is_some_and(|k| k.starts_with("DEL")))
            .map(|m| m.id.clone())
            .unwrap()
    }

    /// An app holding `layout`, connected, the agent's stamp on that layout.
    fn app_with(
        layout: Layout,
    ) -> (
        App,
        tokio::sync::mpsc::UnboundedReceiver<(u64, &'static str, serde_json::Value)>,
    ) {
        let mut app = App::with_config(egui::Context::default(), None);
        let (requests, incoming) = tokio::sync::mpsc::unbounded_channel();
        app.requests = Some(requests);
        app.agent.layout = Some(lbm_app::refresh::Stamp::from_snapshot(
            &json!({"LayoutId": layout.id, "LayoutRevision": 1}),
        ));
        app.refresh
            .observe(app.agent.layout.clone().unwrap(), false, false);
        let generation = app.refresh.begin(false).unwrap();
        assert!(app.refresh.complete(generation, &layout.id));
        app.saved = Some(lbm_app::saved::Reference::of(&layout));
        app.screens = screens_of(&layout, app.mode);
        app.layout = Some(Box::new(layout));
        (app, incoming)
    }

    fn methods(
        incoming: &mut tokio::sync::mpsc::UnboundedReceiver<(u64, &'static str, serde_json::Value)>,
    ) -> Vec<(u64, &'static str, serde_json::Value)> {
        std::iter::from_fn(|| incoming.try_recv().ok()).collect()
    }

    /// The properties panel, drawn once: its text, and every labelled node of its
    /// accessibility tree with whether it is disabled.
    fn properties(app: &mut App) -> (String, Vec<(String, bool)>) {
        let ctx = egui::Context::default();
        lbm_ui::theme::install(&ctx);
        ctx.enable_accesskit();
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100., 2400.),
                )),
                ..Default::default()
            },
            |ui| app.properties(ui),
        );
        output.textures_delta.clear();
        let text = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let all: HashMap<_, _> = output
            .platform_output
            .accesskit_update
            .map(|update| update.nodes.into_iter().collect())
            .unwrap_or_default();
        // A field's name is often a label beside it (`labelled_by`), as a screen reader
        // reads it, rather than a label of its own.
        let name = |node: &egui::accesskit::Node| {
            node.label().map(str::to_owned).or_else(|| {
                let by = all.get(node.labelled_by().first()?)?;
                by.label().or(by.value()).map(str::to_owned)
            })
        };
        let nodes = all
            .values()
            .filter_map(|node| Some((name(node)?, node.is_disabled())))
            .collect();
        (text, nodes)
    }

    fn disabled(nodes: &[(String, bool)], label: &str) -> bool {
        nodes
            .iter()
            .filter(|(l, _)| l == label)
            .map(|(_, disabled)| *disabled)
            .reduce(|a, b| a && b)
            .unwrap_or_else(|| panic!("no {label:?} in {nodes:?}"))
    }

    #[test]
    fn the_machines_page_is_offered_only_by_an_agent_that_announces_the_mode() {
        for (capabilities, offered) in [
            (vec!["IntrinsicSize".to_owned()], false),
            (vec!["IntrinsicSize".to_owned(), "MultiPc".to_owned()], true),
        ] {
            let mut app = App::with_config(egui::Context::default(), None);
            let (requests, mut incoming) = tokio::sync::mpsc::unbounded_channel();
            app.session_event(lbm_app::session::Event::Connected {
                requests,
                snapshot: json!({"LayoutId": "A", "LayoutRevision": 1}),
                capabilities,
            });
            let asked: Vec<&str> = methods(&mut incoming).into_iter().map(|r| r.1).collect();
            assert_eq!(asked.contains(&"Peers"), offered, "{asked:?}");
            assert_eq!(
                lbm_ui::options::Page::offered(app.machines.offered)
                    .contains(&lbm_ui::options::Page::Machines),
                offered
            );
            app.session_event(lbm_app::session::Event::Disconnected("gone".into()));
            assert!(!app.machines.offered, "the page goes with the agent");
        }
    }

    #[test]
    fn accepting_from_the_page_sends_peer_accept_and_its_answer_settles_nothing_else() {
        let (mut app, mut incoming) = app_with(desk_and_laptop(false));
        app.machines_did(lbm_ui::machines::Did::Accept(LAPTOP.into()));
        let sent = methods(&mut incoming);
        assert_eq!(sent.len(), 1);
        let (id, method, extra) = &sent[0];
        assert_eq!(*method, "PeerAccept");
        assert_eq!(extra["MachineId"], LAPTOP);
        assert!(app.machines.busy());
        app.state.waiting = true;
        app.agent_said(Message::Answer {
            id: *id,
            result: Ok(serde_json::Value::Null),
        });
        assert!(!app.machines.busy());
        assert!(
            app.state.waiting,
            "a pairing answer never settles a Save or a Start"
        );
    }

    /// A held edit, the machines changed, and the user discards it before the agent has
    /// rebuilt: the click is not lost. The read starts once the rebuild is in.
    #[test]
    fn a_reload_asked_while_the_agent_rebuilds_starts_once_it_has() {
        let (mut app, _incoming) = app_with(desk_and_laptop(false));
        let id = app.layout.as_ref().unwrap().id.clone();
        use lbm_ui::resistance::{Action, Edit, Side};
        app.section_edit(Action::new(
            &lbm_app::resistance::monitors(app.layout.as_ref().unwrap())[0],
            Side::Right,
            Edit::Insert(lbm_layout::model::BorderSection::new(
                10.0, 50.0, 3.0, false, 0.0, true,
            )),
        ));
        assert!(app.dirty());
        app.refresh
            .invalidate_for_machines(std::time::Instant::now());
        let ctx = egui::Context::default();

        // The click: nothing can start yet, the request is kept.
        app.discard_requested = true;
        app.read_displays(&ctx, true);
        assert!(app.detecting.is_none());
        assert!(app.discard_requested);
        // Frames go by: still held, still waiting.
        app.read_displays(&ctx, app.discard_requested);
        assert!(app.detecting.is_none());

        // The agent's rebuild: the next frame starts the read, the edit discarded.
        app.agent_said(Message::State(json!({"LayoutId": id, "LayoutRevision": 2})));
        app.read_displays(&ctx, app.discard_requested);
        assert!(app.detecting.is_some(), "the read the user asked for");
        assert!(app.discard_requested, "kept until the read is taken");
    }

    /// The window opens on an agent already linked to a remote: the first `Peers` answer
    /// fills an empty list, but the agent's snapshot already counted that remote, and
    /// no rebuild will come to wait for.
    #[test]
    fn the_first_peers_answer_of_a_connection_reads_the_displays_at_once() {
        let (mut app, mut incoming) = app_with(desk_and_laptop(false));
        app.machines.connected(&["MultiPc".to_owned()]);
        app.machines_request("Peers", json!({}));
        let (id, method, _) = methods(&mut incoming)
            .into_iter()
            .find(|(_, m, _)| *m == "Peers")
            .expect("the Peers request");
        assert_eq!(method, "Peers");
        app.agent_said(Message::Answer {
            id,
            result: Ok(json!({"Enabled": true, "Port": 24817, "Name": "desk",
                "MachineId": "0f", "ListenAddress": null, "Error": null,
                "Peers": [{"MachineId": LAPTOP, "Name": "laptop", "Connected": true,
                    "Role": "Remote", "State": "Paired", "Displays": [{"Id": "eDP-1",
                    "X": 0, "Y": 0, "Width": 1920, "Height": 1080, "Attached": true}]}]})),
        });
        assert_eq!(app.machines.remotes.len(), 1);
        assert!(app.refresh.pending());
        assert!(
            app.refresh.begin(false).is_some(),
            "no wait for a rebuild the agent has no reason to make"
        );
    }

    #[test]
    fn a_peers_event_reads_the_displays_again_only_when_the_remotes_change() {
        let (mut app, _incoming) = app_with(desk_and_laptop(false));
        let state = |peers: serde_json::Value| {
            json!({"Enabled": true, "Port": 24817, "Name": "desk", "MachineId": "0f",
                   "ListenAddress": null, "Error": null, "Peers": peers})
        };
        let connected = state(json!([{"MachineId": LAPTOP, "Name": "laptop",
            "Address": "10.0.0.2:24817", "Connected": true, "Role": "Remote",
            "State": "Paired", "Displays": [{"Id": "eDP-1", "X": 0, "Y": 0,
            "Width": 1920, "Height": 1080, "Attached": true}]}]));
        // The first state since the connection: the agent's snapshot already counted
        // no remote, nothing to rebuild.
        app.agent_said(Message::Peers(state(json!([]))));
        assert!(!app.refresh.pending());
        app.agent_said(Message::Peers(connected.clone()));
        assert!(
            app.refresh.pending(),
            "a remote appeared: the map is read again"
        );
        assert_eq!(app.machines.remotes.len(), 1);
        assert_eq!(
            app.refresh.begin(false),
            None,
            "the read waits for the agent to rebuild for the new machines"
        );
        let id = app.layout.as_ref().unwrap().id.clone();
        app.agent_said(Message::State(json!({"LayoutId": id, "LayoutRevision": 2})));

        let generation = app.refresh.begin(false).unwrap();
        assert!(app.refresh.complete(generation, &id));
        app.agent_said(Message::Peers(connected));
        assert!(!app.refresh.pending(), "nothing on the map changed");

        // A machine waiting to be accepted puts nothing on the map.
        app.agent_said(Message::Peers(state(json!([
            {"MachineId": LAPTOP, "Name": "laptop", "Connected": true, "Role": "Remote",
             "State": "Paired", "Displays": [{"Id": "eDP-1", "X": 0, "Y": 0,
             "Width": 1920, "Height": 1080, "Attached": true}]},
            {"MachineId": "ee", "Name": "stranger", "Connected": true, "Role": "Remote",
             "State": "Pending", "Displays": []}
        ]))));
        assert!(!app.refresh.pending());
    }

    /// The `Peers` state of a desk with the laptop linked, its wallpapers at `revision`.
    fn laptop_linked(revision: u64) -> serde_json::Value {
        json!({"Enabled": true, "Port": 24817, "Name": "desk", "MachineId": "0f",
               "ListenAddress": null, "Error": null, "SelectedRemote": LAPTOP, "Peers": [
            {"MachineId": LAPTOP, "Name": "laptop", "Address": "10.0.0.2:24817",
             "Connected": true, "Role": "Remote", "State": "Paired",
             "WallpaperRevision": revision, "Displays": [
                {"Id": "eDP-1", "X": -1920, "Y": 0, "Width": 1920, "Height": 1080,
                 "Attached": true}]}]})
    }

    /// What each screen of the map is drawn over, by monitor id: the texture's id.
    fn backdrops(app: &App) -> Vec<(String, Option<egui::TextureId>)> {
        let logos = HashMap::new();
        app.monitors(&logos)
            .iter()
            .map(|m| (m.id.to_owned(), m.wallpaper.map(|t| t.id())))
            .collect()
    }

    /// The agent answers the one `PeerWallpapers` the window sent: the laptop's eDP-1 in
    /// red, its HDMI-1 (the Dell, when shared) in green.
    fn answer_wallpapers(
        app: &mut App,
        ctx: &egui::Context,
        incoming: &mut tokio::sync::mpsc::UnboundedReceiver<(u64, &'static str, serde_json::Value)>,
    ) {
        app.sync_remote_wallpapers(ctx);
        let asked: Vec<_> = methods(incoming)
            .into_iter()
            .filter(|(_, method, _)| *method == "PeerWallpapers")
            .collect();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(asked[0].2, json!({ "MachineId": LAPTOP }));
        app.agent_said(Message::Answer {
            id: asked[0].0,
            result: Ok(json!({ "MachineId": LAPTOP, "Revision": 1, "Wallpapers": [
                { "Display": "eDP-1", "Color": "#FF0000" },
                { "Display": "HDMI-1", "Color": "#00FF00" },
            ]})),
        });
        app.sync_remote_wallpapers(ctx);
        app.sync_remote_wallpapers(ctx);
        assert!(methods(incoming).is_empty(), "asked once per revision");
    }

    #[test]
    fn a_remote_screen_shows_its_machines_wallpaper_and_a_shared_panel_the_one_it_shows() {
        let layout = desk_and_laptop(true);
        let (laptop, dell) = (panel_of(&layout), dell_of(&layout));
        let (mut app, mut incoming) = app_with(layout);
        let ctx = egui::Context::default();
        let capabilities = ["MultiPc".to_owned(), "PeerWallpapers".to_owned()];
        app.machines.connected(&capabilities);
        app.remote_wallpapers.connected(&capabilities);
        // This desktop's picture of the Dell, as the watcher reads it.
        let here = ctx.load_texture(
            "desktop",
            egui::ColorImage::filled([2, 2], egui::Color32::BLUE),
            Default::default(),
        );
        app.desktop_textures.insert(dell.clone(), here.clone());
        // Showing this machine: the Dell is local whichever way the merge left it.
        let local_source = |app: &App| {
            let layout = app.layout.as_deref().unwrap();
            layout
                .monitor(&dell)
                .unwrap()
                .sources
                .iter()
                .find(|s| layout.source(s).is_some_and(|s| s.source.is_local()))
                .cloned()
                .unwrap()
        };
        let source = local_source(&app);
        app.layout
            .as_mut()
            .unwrap()
            .set_active_source(&dell, Some(source));

        app.agent_said(Message::Peers(laptop_linked(1)));
        answer_wallpapers(&mut app, &ctx, &mut incoming);
        let drawn: HashMap<_, _> = backdrops(&app).into_iter().collect();
        let red = app.remote_textures[&format!("{LAPTOP}/eDP-1")].id();
        let green = app.remote_textures[&format!("{LAPTOP}/HDMI-1")].id();
        assert_eq!(drawn[&laptop], Some(red), "the laptop's own screen");
        assert_eq!(drawn[&dell], Some(here.id()), "the Dell shows this machine");

        // The Dell switched to the laptop: the laptop's wallpaper on it, and back.
        let remote_source = {
            let layout = app.layout.as_deref().unwrap();
            layout
                .monitor(&dell)
                .unwrap()
                .sources
                .iter()
                .find(|s| layout.source(s).is_some_and(|s| !s.source.is_local()))
                .cloned()
                .unwrap()
        };
        app.layout
            .as_mut()
            .unwrap()
            .set_active_source(&dell, Some(remote_source));
        assert_eq!(
            backdrops(&app).into_iter().collect::<HashMap<_, _>>()[&dell],
            Some(green)
        );
        let source = local_source(&app);
        app.layout
            .as_mut()
            .unwrap()
            .set_active_source(&dell, Some(source));
        assert_eq!(
            backdrops(&app).into_iter().collect::<HashMap<_, _>>()[&dell],
            Some(here.id())
        );
    }

    #[test]
    fn a_local_only_layout_is_drawn_as_before_whatever_the_remotes_send() {
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::add_monitor(&mut layout, &desk());
        layout.id = layout.compute_id();
        let dell = layout.monitors()[0].id.clone();
        let (mut app, mut incoming) = app_with(layout);
        let ctx = egui::Context::default();
        let capabilities = ["MultiPc".to_owned(), "PeerWallpapers".to_owned()];
        app.machines.connected(&capabilities);
        app.remote_wallpapers.connected(&capabilities);
        let here = ctx.load_texture(
            "desktop",
            egui::ColorImage::filled([2, 2], egui::Color32::BLUE),
            Default::default(),
        );
        app.desktop_textures.insert(dell.clone(), here.clone());
        let before = backdrops(&app);
        assert_eq!(before, [(dell, Some(here.id()))]);

        // The laptop links and sends its pictures before this window has rebuilt its map
        // with it: nothing of the laptop's lands on this machine's screen.
        app.agent_said(Message::Peers(laptop_linked(1)));
        answer_wallpapers(&mut app, &ctx, &mut incoming);
        assert_eq!(app.remote_textures.len(), 2);
        assert_eq!(backdrops(&app), before);
    }

    /// #870 review: a panel whose input here dropped out once it showed the laptop is
    /// the laptop's source alone, under the id this machine gave it. Its network remote,
    /// paired here, stays in reach: the macro that brings it back is played from it.
    #[test]
    fn a_panel_known_here_keeps_its_paired_remote_while_only_the_other_machine_has_it() {
        let layout = desk_and_laptop(false);
        let panel = panel_of(&layout);
        let (mut app, mut incoming) = app_with(layout);
        let mut panels = lbm_layout::model::PanelMemory::new();
        panels.insert(
            "SAM7395_HNTX".into(),
            lbm_layout::model::PanelSettings {
                id: Some(panel.clone()),
                ..Default::default()
            },
        );
        app.agent.panels = Some(panels);
        app.mode = lbm_ui::mode::Mode::Vcp;
        app.selected = Some(panel.clone());
        let (text, _) = properties(&mut app);
        assert!(!text.contains("Network remote"), "{text}");
        let asked = methods(&mut incoming);
        let (id, _, request) = asked
            .iter()
            .find(|r| r.1 == "Remote")
            .cloned()
            .expect("the remote it paired is asked about");
        assert_eq!(request["Monitor"], panel.as_str());
        assert!(!asked.iter().any(|r| r.1 == "Vcp"), "no DDC: {asked:?}");
        let mut state = lbm_ipc::remote::State::default();
        state.samsung.paired = true;
        app.agent_said(Message::Answer {
            id,
            result: Ok(serde_json::to_value(state).unwrap()),
        });
        let (text, _) = properties(&mut app);
        assert!(text.contains("Network remote"), "{text}");
    }

    #[test]
    fn a_remote_monitor_carries_its_machine_and_keeps_local_only_controls_away() {
        let layout = desk_and_laptop(false);
        let panel = panel_of(&layout);
        let dell = dell_of(&layout);
        let (mut app, mut incoming) = app_with(layout);

        // On the map: a badge for the laptop's screen, none for the desk's.
        let logos = HashMap::new();
        let monitors = app.monitors(&logos);
        let tags = app.tags(&monitors);
        for (monitor, tag) in monitors.iter().zip(&tags) {
            if monitor.id == panel {
                let tag = tag.as_ref().expect("the remote screen has a badge");
                assert_eq!(tag.machine, "laptop");
                assert!(tag.remote && !tag.shared);
            } else {
                assert_eq!(*tag, None, "a local screen is drawn as it always was");
            }
        }

        // VCP: neither DDC nor the network remote is asked about another machine's
        // monitor.
        app.mode = lbm_ui::mode::Mode::Vcp;
        app.selected = Some(panel.clone());
        let (text, _) = properties(&mut app);
        assert!(text.contains("This screen is showing laptop"), "{text}");
        let asked: Vec<&str> = methods(&mut incoming).into_iter().map(|r| r.1).collect();
        assert!(
            !asked.iter().any(|m| matches!(*m, "Vcp" | "Remote")),
            "{asked:?}"
        );
        // Test patterns cover this machine's outputs only.
        assert_eq!(app.test_pattern_target(), None);
        let targets: Vec<String> = app
            .test_pattern_screens()
            .into_iter()
            .map(|t| t.connector)
            .collect();
        assert_eq!(targets, ["DP-1"]);

        // Location: the place stays editable, and the rulers can measure it, on this
        // machine's screens and on the remote's.
        app.mode = lbm_ui::mode::Mode::Location;
        let (text, nodes) = properties(&mut app);
        assert!(
            !disabled(&nodes, "X position"),
            "a remote screen is placed here"
        );
        if lbm_overlay::SUPPORTED {
            assert!(!disabled(&nodes, "Rulers on screens"));
        }
        assert!(text.contains("This screen is showing laptop"), "{text}");
        assert_eq!(
            app.outputs.panel.selected, None,
            "no local output stands for it"
        );

        // Size: the physical size and the borders stay editable too.
        app.mode = lbm_ui::mode::Mode::Size;
        let (_, nodes) = properties(&mut app);
        assert!(!disabled(&nodes, "Panel width"));
        assert!(!disabled(&nodes, "Left bezel"));

        // The same controls on the desk's own screen, for comparison.
        app.mode = lbm_ui::mode::Mode::Location;
        app.selected = Some(dell);
        let (_, nodes) = properties(&mut app);
        if lbm_overlay::SUPPORTED {
            assert!(!disabled(&nodes, "Rulers on screens"));
        }
        assert_eq!(app.outputs.panel.selected.as_deref(), Some("DP-1"));

        // What the overlays and the desktop thumbnails walk: this machine's screens.
        let layout = app.layout.as_ref().unwrap();
        let local = lbm_app::machines::local_view(layout);
        let attached: Vec<&str> = local
            .sources()
            .filter(|s| s.source.attached_to_desktop)
            .map(|s| s.source.id.as_str())
            .collect();
        assert_eq!(attached, [app.selected.as_deref().unwrap()]);
    }

    #[test]
    fn a_ruler_dragged_on_the_remotes_screen_moves_its_monitor_here() {
        let layout = desk_and_laptop(false);
        let panel = panel_of(&layout);
        let dell = dell_of(&layout);
        let (mut app, mut incoming) = app_with(layout);
        app.remote_rulers.connected(&[
            lbm_app::remote_rulers::CAPABILITY.into(),
            lbm_app::remote_rulers::INPUT_CAPABILITY.into(),
        ]);
        app.mode = lbm_ui::mode::Mode::Location;
        app.selected = Some(dell.clone());
        app.screen_overlay_mode = lbm_overlay::Mode::Rulers;
        let wanted = lbm_app::remote_rulers::wanted(app.layout.as_ref().unwrap(), Some(&dell));
        app.sync_remote_rulers(Some(wanted));
        let sent = methods(&mut incoming);
        let (_, method, extra) = &sent[0];
        assert_eq!(*method, "PeerOverlay");
        assert_eq!(extra["Interactive"], true, "asked to be dragged there");
        let band: lbm_overlay::Band = serde_json::from_value(
            extra["Bands"]
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["side"] == "Top")
                .unwrap()
                .clone(),
        )
        .unwrap();
        assert_eq!(band.monitor, panel);
        let at = |kind, x: f64| {
            serde_json::to_value(lbm_overlay::input::Input::new(
                &band,
                kind,
                (x, 10.0),
                1.0,
                0,
                false,
                false,
            ))
            .unwrap()
        };
        let before = app
            .layout
            .as_ref()
            .unwrap()
            .monitor(&panel)
            .unwrap()
            .location();

        // A gesture from another machine, or on a band never sent, is nobody's.
        let mut elsewhere = band.clone();
        elsewhere.connector = "HDMI-9".into();
        let stray = serde_json::to_value(lbm_overlay::input::Input::new(
            &elsewhere,
            lbm_overlay::input::Kind::Press,
            (0.0, 0.0),
            1.0,
            0,
            false,
            false,
        ))
        .unwrap();
        for (machine, input) in [
            ("somebody", at(lbm_overlay::input::Kind::Press, 100.0)),
            (LAPTOP, stray),
        ] {
            app.agent_said(Message::PeerOverlayInput {
                machine_id: machine.into(),
                input,
            });
        }
        assert!(app.remote_overlay_inputs.is_empty());

        // Pressed at 100 px, released at 300 px: the laptop's monitor moves by as many
        // millimetres of its panel the other way, as a ruler here would move it. All of
        // it comes before the next frame, the moves of a fast drag included (#840
        // review: 1 023 moves put the release beyond a queue of 1 024).
        let drag = std::iter::once((lbm_overlay::input::Kind::Press, 100.0))
            .chain((1..=1023).map(|i| {
                (
                    lbm_overlay::input::Kind::Move,
                    100.0 + 200.0 * f64::from(i) / 1024.0,
                )
            }))
            .chain(std::iter::once((lbm_overlay::input::Kind::Release, 300.0)));
        for (kind, x) in drag {
            app.agent_said(Message::PeerOverlayInput {
                machine_id: LAPTOP.into(),
                input: at(kind, x),
            });
        }
        app.screen_overlay_input();
        assert!(!app.screen_input.active(), "the release committed the drag");
        let after = app
            .layout
            .as_ref()
            .unwrap()
            .monitor(&panel)
            .unwrap()
            .location();
        let expected = -200.0 * band.axis_mm / f64::from(band.axis_pixels());
        assert!(
            (after.x - before.x - expected).abs() < 1e-6 && after.y == before.y,
            "{before:?} -> {after:?}, expected {expected} mm"
        );

        // More presses and releases than wait between two frames: given up, and the
        // gesture under way ended rather than left waiting for its end.
        for i in 0..1100 {
            let kind = if i % 2 == 0 {
                lbm_overlay::input::Kind::Press
            } else {
                lbm_overlay::input::Kind::Release
            };
            app.agent_said(Message::PeerOverlayInput {
                machine_id: LAPTOP.into(),
                input: at(kind, 100.0),
            });
        }
        app.screen_overlay_input();
        assert!(!app.screen_input.active());

        // Turned off: what the laptop might still say is dropped.
        app.screen_overlay_mode = lbm_overlay::Mode::Off;
        app.agent_said(Message::PeerOverlayInput {
            machine_id: LAPTOP.into(),
            input: at(lbm_overlay::input::Kind::Press, 100.0),
        });
        assert!(app.remote_overlay_inputs.is_empty());
    }

    #[test]
    fn a_remote_monitor_is_dragged_and_placed_in_millimetres_like_a_local_one() {
        let layout = desk_and_laptop(false);
        let panel = panel_of(&layout);
        let (mut app, _incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Location;
        let before = app
            .layout
            .as_ref()
            .unwrap()
            .monitor(&panel)
            .unwrap()
            .location();
        let ctx = egui::Context::default();
        app.acted_on_the_map(
            Some(Did::Dragged {
                id: panel.clone(),
                by: egui::vec2(10., 10.),
            }),
            None,
            &ctx,
        );
        app.acted_on_the_map(
            Some(Did::Dropped { id: panel.clone() }),
            Some((0.0, -400.0)),
            &ctx,
        );
        let after = app
            .layout
            .as_ref()
            .unwrap()
            .monitor(&panel)
            .unwrap()
            .location();
        assert_ne!(before, after, "the drop moved it");
        assert!(app.dirty(), "and Save carries it");
        let (method, extra) = lbm_app::settings::save_layout(app.layout.as_ref().unwrap());
        assert_eq!(method, "SaveLayout");
        assert!(
            extra.to_string().contains(&panel),
            "the remote monitor is in the document"
        );
    }

    /// #870 review: the agent took the laptop, then gave it up when its macro failed.
    /// The window shows the source given back, and Save stays as it was.
    #[test]
    fn a_choice_the_agent_gave_up_is_given_up_in_the_window() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let remote = layout
            .monitor(&dell)
            .unwrap()
            .sources
            .iter()
            .find(|s| layout.source(s).is_some_and(|s| s.source.host.is_some()))
            .cloned()
            .unwrap();
        let (mut app, _incoming) = app_with(layout);
        let here = app
            .layout
            .as_ref()
            .unwrap()
            .monitor(&dell)
            .unwrap()
            .active_source
            .clone();
        assert_ne!(here.as_deref(), Some(remote.as_str()));
        app.switch_locally(
            &lbm_app::machines::Switch {
                id: 1,
                layout: app.layout.as_ref().unwrap().id.clone(),
                monitor: dell.clone(),
                source: remote.clone(),
            },
            true,
        );
        let failure = lbm_app::machines::SwitchFailure {
            monitor: dell.clone(),
            source: remote.clone(),
            value: 0,
            error: "Remote TLS connection: reset".into(),
            remote: None,
            remote_error: None,
            r#macro: Some("Laptop".into()),
            restored: None,
            attempt: None,
            run: None,
        };
        // A failure the agent kept the choice through changes nothing.
        app.agent.switch_failures = vec![failure.clone()];
        app.take_given_back();
        let shown = |app: &App| {
            app.layout
                .as_ref()
                .unwrap()
                .monitor(&dell)
                .unwrap()
                .active_source
                .clone()
        };
        assert_eq!(shown(&app).as_deref(), Some(remote.as_str()));
        app.agent.switch_failures = vec![lbm_app::machines::SwitchFailure {
            restored: Some(here.clone()),
            attempt: Some(7),
            run: Some(1),
            ..failure
        }];
        app.take_given_back();
        assert_eq!(shown(&app), here);
        assert!(!app.dirty(), "the reference follows the agent");

        // The panel shows the given-up source again by other means (the TV's own
        // remote): the agent still says the failure, but it was given back already.
        app.switch_locally(
            &lbm_app::machines::Switch {
                id: 2,
                layout: app.layout.as_ref().unwrap().id.clone(),
                monitor: dell.clone(),
                source: remote.clone(),
            },
            true,
        );
        app.take_given_back();
        assert_eq!(shown(&app).as_deref(), Some(remote.as_str()));
        assert!(!app.dirty());

        // A later attempt given up is given back in turn.
        app.agent.switch_failures[0].attempt = Some(8);
        app.take_given_back();
        assert_eq!(shown(&app), here);

        // The connection drops while the agent keeps running, and the panel shows the
        // given-up source again meanwhile: the agent, reconnected, says the same failure,
        // given back already.
        let reconnect = |app: &mut App| {
            let said = std::mem::take(&mut app.agent);
            app.session_event(lbm_app::session::Event::Disconnected("dropped".into()));
            app.agent = said;
            app.switch_locally(
                &lbm_app::machines::Switch {
                    id: 3,
                    layout: app.layout.as_ref().unwrap().id.clone(),
                    monitor: dell.clone(),
                    source: remote.clone(),
                },
                true,
            );
        };
        reconnect(&mut app);
        app.take_given_back();
        assert_eq!(shown(&app).as_deref(), Some(remote.as_str()));

        // A restarted agent numbers its attempts from 1 again: its attempt 8 given up is
        // not the one given back already.
        reconnect(&mut app);
        app.agent.switch_failures[0].run = Some(2);
        app.take_given_back();
        assert_eq!(shown(&app), here);
    }

    #[test]
    fn a_source_chosen_elsewhere_is_taken_and_a_save_keeps_it() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let here = layout.monitor(&dell).unwrap().active_source.clone();
        let there = layout
            .monitor(&dell)
            .unwrap()
            .sources
            .iter()
            .find(|s| Some(*s) != here.as_ref())
            .cloned()
            .unwrap();
        let id = layout.id.clone();
        let (mut app, _incoming) = app_with(layout);
        let shown = |app: &App| {
            app.layout
                .as_ref()
                .unwrap()
                .monitor(&dell)
                .unwrap()
                .active_source
                .clone()
        };
        let state = |layout: &str, active: &str| {
            serde_json::json!({ "Engine": "Stopped", "LayoutId": layout, "LayoutRevision": 1,
                "SharedScreens": [{ "Monitor": dell, "Name": "DELL", "Active": active,
                    "DetachWhenHidden": true }] })
        };
        let say = |app: &mut App, state: serde_json::Value| {
            app.agent.layout = Some(lbm_app::refresh::Stamp::from_snapshot(&state));
            app.agent.shown_sources = Some(lbm_app::machines::shown_sources(&state));
            app.take_shown_sources();
        };

        say(&mut app, state("another layout", &there));
        assert_eq!(shown(&app), here, "not this window's layout");
        say(&mut app, state(&id, "unknown"));
        assert_eq!(shown(&app), here, "a source it does not know");

        // Before the answer to this window's own switch, the state may be older than it.
        app.switching = Some(lbm_app::machines::Switch {
            id: 1,
            layout: id.clone(),
            monitor: dell.clone(),
            source: there.clone(),
        });
        say(&mut app, state(&id, &there));
        app.switching = None;
        app.take_shown_sources();
        assert_eq!(shown(&app), here, "a state from before the answer");

        say(&mut app, state(&id, &there));
        assert_eq!(shown(&app).as_deref(), Some(there.as_str()));
        assert!(!app.dirty(), "the reference follows the agent");

        // An agent that detaches the machines not shown: the option follows too.
        let detaches = |app: &App| {
            let layout = app.layout.as_ref().unwrap();
            layout.monitor(&dell).unwrap().detach_when_hidden
        };
        assert!(!detaches(&app), "an older agent's word on it is no word");
        app.agent_detaches_hidden = true;
        say(&mut app, state(&id, &there));
        assert!(detaches(&app));
        assert!(!app.dirty());

        // A request the connection took along blocks nothing.
        app.detaching = Some((9, dell.clone(), true));
        app.session_event(lbm_app::session::Event::Disconnected("dropped".into()));
        assert!(app.detaching.is_none() && !app.agent_detaches_hidden);
    }

    #[test]
    fn a_failed_switch_is_on_the_panels_badge_and_under_its_switch() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let remote = layout
            .monitor(&dell)
            .unwrap()
            .sources
            .iter()
            .find(|s| layout.source(s).is_some_and(|s| s.source.host.is_some()))
            .cloned()
            .unwrap();
        let (mut app, _incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());
        app.agent.switch_failures = vec![lbm_app::machines::SwitchFailure {
            monitor: dell.clone(),
            source: remote,
            value: 0x11,
            error: "The monitor did not respond in time".into(),
            remote: None,
            remote_error: None,
            r#macro: None,
            restored: None,
            attempt: None,
            run: None,
        }];
        let said = "Could not switch this screen to laptop (input 0x11): \
                    The monitor did not respond in time";

        let logos = HashMap::new();
        let monitors = app.monitors(&logos);
        let tag = app
            .tags(&monitors)
            .into_iter()
            .zip(&monitors)
            .find(|(_, m)| m.id == dell)
            .and_then(|(t, _)| t)
            .unwrap();
        assert_eq!(tag.problem.as_deref(), Some(said));
        assert!(tag.host().badge().ends_with("switch failed"));
        let (text, _) = properties(&mut app);
        assert!(text.contains(said), "{text}");

        // The agent no longer says it: neither does the window.
        app.agent.switch_failures.clear();
        let monitors = app.monitors(&logos);
        assert!(app
            .tags(&monitors)
            .into_iter()
            .flatten()
            .all(|t| t.problem.is_none()));
        let (text, _) = properties(&mut app);
        assert!(!text.contains("Could not switch"), "{text}");
    }

    #[test]
    fn an_output_that_may_still_be_off_is_said_even_once_its_machine_is_gone() {
        for linked in [true, false] {
            // Without the laptop's link, the panel is this machine's alone.
            let layout = desk_and_laptop(linked);
            let dell = dell_of(&layout);
            let (mut app, _incoming) = app_with(layout);
            app.mode = lbm_ui::mode::Mode::Size;
            app.selected = Some(dell.clone());
            let off = lbm_ipc::displays::StillOff {
                monitor: dell.clone(),
                screen: "DELL".into(),
                source: "there".into(),
                machine: Some("laptop".into()),
                error: "the machine did not answer".into(),
            };
            let said = off.text();
            app.agent.still_off = vec![off];
            let (text, _) = properties(&mut app);
            assert!(text.contains(&said), "{linked}: {text}");

            let logos = HashMap::new();
            let monitors = app.monitors(&logos);
            let tags = app.tags(&monitors).into_iter().zip(&monitors);
            let tag = tags.filter(|(_, m)| m.id == dell).find_map(|(tag, _)| tag);
            assert_eq!(tag.is_some(), linked);
            if let Some(tag) = tag {
                assert_eq!(tag.still_off, Some(said));
                assert!(tag.host().badge().ends_with("an output may be off"));
            }

            app.agent.still_off.clear();
            let (text, _) = properties(&mut app);
            assert!(!text.contains("may still be off"), "{text}");
        }
    }

    /// A screen only remotes show leaves the layout with the multi-PC mode: it cannot be
    /// selected, and what is said of it stays within reach.
    #[test]
    fn an_output_to_a_screen_the_layout_lost_is_said_in_the_bottom_bar() {
        let (mut app, _incoming) = app_with(desk_and_laptop(false));
        let statuses = |app: &App| {
            let ctx = egui::Context::default();
            lbm_ui::theme::install(&ctx);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.agent_statuses(ui));
            output.textures_delta.clear();
            let texts = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            });
            texts.collect::<Vec<_>>().join("\n")
        };
        app.without_agent = None;
        assert_eq!(statuses(&app), "");
        let off = lbm_ipc::displays::StillOff {
            monitor: "a screen between two remotes".into(),
            screen: "LG".into(),
            source: "there".into(),
            machine: Some("laptop".into()),
            error: "the machine did not answer".into(),
        };
        app.agent.still_off = vec![off.clone()];
        assert_eq!(statuses(&app), "An output may be off");
        app.agent.still_off.push(off);
        assert_eq!(statuses(&app), "2 outputs may be off");
    }

    #[test]
    fn a_refused_change_of_the_option_is_said_of_its_screen_until_tried_again() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let (mut app, mut incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());
        let mut answered = |app: &mut App, result: Result<serde_json::Value, String>| {
            app.set_detach_when_hidden(&dell, false);
            let (id, method, _) = methods(&mut incoming).remove(0);
            assert_eq!(method, "SetDetachWhenHidden");
            app.agent_said(Message::Answer { id, result });
            properties(app).0
        };
        let refused = "the machine of there is not linked";
        let text = answered(&mut app, Err(refused.into()));
        assert!(text.contains(refused), "{text}");
        let of = app.switch_note.clone();
        app.switch_note = of.clone().map(|(_, note)| ("another".into(), note));
        let (text, _) = properties(&mut app);
        assert!(!text.contains(refused), "said of another screen: {text}");
        app.switch_note = of;
        let text = answered(&mut app, Ok(serde_json::Value::Null));
        assert!(!text.contains(refused), "{text}");
    }

    /// Said above the controls, it would push them out of a short window.
    #[test]
    fn an_output_that_may_still_be_off_leaves_the_controls_within_reach() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let (mut app, _incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Location;
        app.selected = Some(dell.clone());
        // Where what is scrolled starts and ends, by the text `needle` in it.
        let scrolled = |app: &mut App, needle: &str| {
            let ctx = egui::Context::default();
            lbm_ui::theme::install(&ctx);
            let screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100., 480.),
            ));
            let input = || egui::RawInput {
                screen_rect,
                ..Default::default()
            };
            // Laid out once first, as a window that stays open.
            ctx.run_ui(input(), |ui| app.properties(ui))
                .textures_delta
                .clear();
            let mut output = ctx.run_ui(input(), |ui| app.properties(ui));
            output.textures_delta.clear();
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().contains(needle) => {
                        Some(shape.clip_rect.y_range())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{needle} is not shown"))
        };
        let before = scrolled(&mut app, "Show crossings");
        assert!(before.span() > 0.);
        app.agent.still_off = vec![lbm_ipc::displays::StillOff {
            monitor: dell,
            screen: "DELL".into(),
            source: "there".into(),
            machine: Some("laptop".into()),
            error: "the link to it was lost before it answered".into(),
        }];
        assert_eq!(scrolled(&mut app, "may still be off"), before);
    }

    #[test]
    fn a_refused_source_macro_is_said_under_the_shared_screen_switch_in_any_mode() {
        use lbm_ipc::remote::{Action, Brand, Command};
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let (mut app, _incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());
        // Read by an earlier visit to the VCP mode.
        app.remote.select(Some(lbm_app::vcp::Key {
            layout: app.layout.as_ref().unwrap().id.clone(),
            revision: 1,
            monitor: dell.clone(),
        }));
        let busy = "A remote command is already running";
        let refuse = |app: &mut App, id, action| {
            let command = Command {
                brand: Brand::Samsung,
                action,
            };
            assert!(app.remote.request(id, command).is_some());
            assert!(app.remote.answered(id, &Err(busy.into())));
        };
        let choice = || Action::SetSourceMacro {
            source: "laptop".into(),
            macro_id: Some("1".into()),
        };

        refuse(&mut app, 1, choice());
        let (text, _) = properties(&mut app);
        assert!(
            text.contains(&format!("Macro choice refused: {busy}")),
            "{text}"
        );

        // Another command's error is the remote's own, said in its section.
        refuse(&mut app, 2, Action::VolumeRead);
        let (text, _) = properties(&mut app);
        assert!(!text.contains("Macro choice refused"), "{text}");

        // Nor is it said once the choice is made again and awaited, or for another screen.
        refuse(&mut app, 3, choice());
        assert!(app.remote.source_macro_refused("another").is_none());
        let again = Command {
            brand: Brand::Samsung,
            action: choice(),
        };
        assert!(app.remote.request(4, again).is_some());
        let (text, _) = properties(&mut app);
        assert!(!text.contains("Macro choice refused"), "{text}");
    }

    /// The box that keeps a panel's inputs apart: shown for the monitors the agent's
    /// state lists, checked as it says, and a request to the agent when ticked.
    #[test]
    fn keeping_a_panels_inputs_apart_is_asked_of_the_agent() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let (mut app, mut incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());

        let (_, nodes) = properties(&mut app);
        assert!(
            !nodes.iter().any(|(l, _)| l == "Keep inputs separate"),
            "an agent that lists nothing: no box"
        );

        app.agent.separable_panels = vec![lbm_app::machines::SeparablePanel {
            monitor: dell.clone(),
            separate: false,
        }];
        let (_, nodes) = properties(&mut app);
        assert!(!disabled(&nodes, "Keep inputs separate"));

        app.separate_inputs(&dell, true);
        let sent = methods(&mut incoming);
        assert_eq!(sent.len(), 1);
        let (id, method, extra) = &sent[0];
        assert_eq!(*method, "SetInputsSeparate");
        assert_eq!(
            *extra,
            json!({
                "LayoutId": app.layout.as_ref().unwrap().id,
                "Monitor": dell,
                "Separate": true,
            })
        );
        let (_, nodes) = properties(&mut app);
        assert!(disabled(&nodes, "Keep inputs separate"), "one at a time");
        app.separate_inputs(&dell, true);
        assert!(methods(&mut incoming).is_empty());

        app.agent_said(Message::Answer {
            id: *id,
            result: Err("DEL4065_ABC123 is not shown by two machines".into()),
        });
        let refusal = "Refused: DEL4065_ABC123 is not shown by two machines";
        let (text, nodes) = properties(&mut app);
        assert!(!disabled(&nodes, "Keep inputs separate"));
        assert!(text.contains(refusal), "beside the box: {text}");
        // Said of that monitor only.
        app.selected = layout_monitor_other_than(&app, &dell);
        app.agent
            .separable_panels
            .push(lbm_app::machines::SeparablePanel {
                monitor: app.selected.clone().unwrap(),
                separate: false,
            });
        let (text, _) = properties(&mut app);
        assert!(!text.contains(refusal), "{text}");
    }

    /// Any monitor of the app's layout but `id`.
    fn layout_monitor_other_than(app: &App, id: &str) -> Option<String> {
        let layout = app.layout.as_deref()?;
        layout
            .monitors()
            .iter()
            .find(|m| m.id != id)
            .map(|m| m.id.clone())
    }

    /// Splitting or merging makes another layout: an unsaved edit would be one of a
    /// layout the agent no longer has. Saved or undone first.
    #[test]
    fn an_unsaved_edit_keeps_the_inputs_as_they_are() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let (mut app, mut incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());
        app.agent.separable_panels = vec![lbm_app::machines::SeparablePanel {
            monitor: dell.clone(),
            separate: false,
        }];
        let model = app
            .layout
            .as_deref()
            .unwrap()
            .monitor(&dell)
            .unwrap()
            .model
            .clone();
        app.layout.as_mut().unwrap().edit_model(&model, |size, _| {
            size.set_left_border(size.borders().left + 1.0);
        });
        assert!(app.dirty());

        let (text, nodes) = properties(&mut app);
        assert!(disabled(&nodes, "Keep inputs separate"));
        assert!(
            text.contains("Save or undo your edits before keeping"),
            "{text}"
        );
        app.separate_inputs(&dell, true);
        assert!(methods(&mut incoming).is_empty());
    }

    /// From the request to keep a panel's inputs apart to the layout rebuilt with the
    /// choice: the edits are blocked and no read begins, whether or not the agent has
    /// answered; its state saying the choice lets the read go (#849 review). Refused,
    /// the layout and its edits are as they were.
    #[test]
    fn nothing_is_edited_between_a_split_and_the_layout_it_makes() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let (mut app, mut incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());
        app.agent.separable_panels = vec![lbm_app::machines::SeparablePanel {
            monitor: dell.clone(),
            separate: false,
        }];
        let layout_id = app.layout.as_ref().unwrap().id.clone();
        let state = |revision: u64, kept: bool| {
            let panels = if kept {
                json!({"DEL4065_ABC123": {"KeepInputsSeparate": true, "Inputs": ["DEL4065_ABC123"]}})
            } else {
                json!({})
            };
            Message::State(json!({
                "LayoutId": layout_id, "LayoutRevision": revision, "Panels": panels,
            }))
        };
        app.agent_said(state(1, false));
        if let Some(generation) = app.refresh.begin(false) {
            app.refresh.complete(generation, &layout_id);
        }
        assert!(!app.refresh.pending());

        app.separate_inputs(&dell, true);
        let sent = methods(&mut incoming);
        assert_eq!(sent.len(), 1);
        let id = sent[0].0;
        assert!(app.refresh.pending(), "held from the request");
        app.agent_said(Message::Answer {
            id,
            result: Ok(serde_json::Value::Bool(true)),
        });
        assert!(app.refresh.pending(), "answered, not rebuilt yet");
        assert_eq!(app.refresh.begin(false), None, "no read of the old layout");

        // The choice stored, the layout not rebuilt with it yet.
        app.agent_said(state(1, true));
        assert_eq!(
            app.refresh.begin(false),
            None,
            "the memory alone comes before the rebuild"
        );

        app.agent_said(state(2, true));
        assert!(app.refresh.pending());
        assert!(
            app.refresh.begin(false).is_some(),
            "the read with the choice"
        );

        // Gone after the answer: whatever the agent did, the layout is read again
        // rather than edited.
        let layout = desk_and_laptop(true);
        let (mut app, mut incoming) = app_with(layout);
        app.separate_inputs(&dell, true);
        let id = methods(&mut incoming)[0].0;
        app.agent_said(Message::Answer {
            id,
            result: Ok(serde_json::Value::Bool(true)),
        });
        app.session_event(lbm_app::session::Event::Disconnected("gone".into()));
        assert!(app.refresh.pending(), "read again");
        assert!(app.refresh.begin(false).is_some());

        // A wallpaper edit not applied: the choice waits for it, as for a layout edit.
        let layout = desk_and_laptop(true);
        let (mut app, mut incoming) = app_with(layout);
        app.wallpaper.draft = Some(Default::default());
        assert!(app.wallpaper.dirty());
        app.separate_inputs(&dell, true);
        assert!(methods(&mut incoming).is_empty());

        // Refused: nothing held.
        let layout = desk_and_laptop(true);
        let (mut app, mut incoming) = app_with(layout);
        app.separate_inputs(&dell, true);
        let id = methods(&mut incoming)[0].0;
        app.agent_said(Message::Answer {
            id,
            result: Err("no".into()),
        });
        assert!(!app.refresh.pending());
        assert!(app.wallpaper_editable());

        // Accepted: the wallpaper draft takes no edit until the layout made with the
        // choice is read, a file chosen meanwhile included (#849 review).
        let layout = desk_and_laptop(true);
        let (mut app, mut incoming) = app_with(layout);
        app.separate_inputs(&dell, true);
        let id = methods(&mut incoming)[0].0;
        app.agent_said(Message::Answer {
            id,
            result: Ok(serde_json::Value::Bool(true)),
        });
        assert!(
            !app.wallpaper_editable(),
            "a draft for the layout being replaced"
        );
    }

    /// An agent older than the rules this window builds a layout with other machines
    /// by: every read would build another layout than the agent's. The window says so,
    /// and reads nothing (#849 review).
    #[test]
    fn an_agent_that_merges_otherwise_is_said_rather_than_waited_on() {
        let layout = desk_and_laptop(true);
        let (mut app, _incoming) = app_with(layout);
        app.machines.offered = true;
        app.machines.remotes = vec![lbm_app::machines::Remote {
            machine_id: "a1".into(),
            name: "laptop".into(),
            displays: Vec::new(),
        }];
        app.refresh.invalidate();
        app.read_displays(&egui::Context::default(), false);
        assert!(app.detecting.is_none());
        assert!(app
            .display_error
            .as_deref()
            .is_some_and(|e| e.contains("older than this window")));

        app.agent_merges_as_here = true;
        app.display_error = None;
        assert_eq!(app.merge_rules_mismatch(), None);

        // No other machine, a panel kept apart read here: the older agent makes no half,
        // and is said so as well (#849 review).
        app.agent_merges_as_here = false;
        app.machines.remotes.clear();
        assert_eq!(app.merge_rules_mismatch(), None);
        app.split_here = Some(app.refresh.generation());
        assert!(app.merge_rules_mismatch().is_some());
        // The displays changed since: read again, to say whether a half is still made
        // (#849 review).
        app.refresh.observe(
            lbm_app::refresh::Stamp::from_snapshot(&json!({"LayoutId":"B",
                "LayoutRevision":1, "DisplaySignature":"another panel"})),
            false,
            false,
        );
        assert_eq!(app.merge_rules_mismatch(), None);
    }

    #[test]
    fn switching_a_shared_panel_asks_the_agent_and_the_map_follows() {
        let layout = desk_and_laptop(true);
        let dell = dell_of(&layout);
        let local = layout
            .monitor(&dell)
            .unwrap()
            .active_source
            .clone()
            .unwrap();
        let remote = layout
            .monitor(&dell)
            .unwrap()
            .sources
            .iter()
            .find(|s| **s != local)
            .cloned()
            .unwrap();
        let (mut app, mut incoming) = app_with(layout);
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(dell.clone());

        let (text, nodes) = properties(&mut app);
        assert!(text.contains("Showing this machine"), "{text}");
        assert!(!disabled(&nodes, "Show laptop"));

        app.switch_source(&dell, &remote);
        let sent = methods(&mut incoming);
        assert_eq!(sent.len(), 1);
        let (id, method, extra) = &sent[0];
        assert_eq!(*method, "SetActiveSource");
        assert_eq!(extra["Monitor"], dell.as_str());
        assert_eq!(extra["Source"], remote.as_str());
        assert_eq!(extra["LayoutId"], app.layout.as_ref().unwrap().id.as_str());
        let (_, nodes) = properties(&mut app);
        assert!(disabled(&nodes, "Show laptop"), "one switch at a time");

        app.agent_said(Message::Answer {
            id: *id,
            result: Ok(serde_json::Value::Null),
        });
        let layout = app.layout.as_ref().unwrap();
        assert_eq!(
            layout.monitor(&dell).unwrap().active_source.as_deref(),
            Some(remote.as_str())
        );
        let screen = app.screens.iter().find(|s| s.id == dell).unwrap();
        assert_eq!(
            screen.source_id, remote,
            "the map shows the laptop's source"
        );
        let logos = HashMap::new();
        let monitors = app.monitors(&logos);
        let tag = app
            .tags(&monitors)
            .into_iter()
            .zip(&monitors)
            .find(|(_, m)| m.id == dell)
            .and_then(|(t, _)| t)
            .unwrap();
        assert_eq!(
            tag,
            lbm_app::machines::Tag {
                machine: "laptop".into(),
                remote: true,
                shared: true,
                problem: None,
                still_off: None,
            }
        );
        assert!(!app.dirty(), "the agent holds the switch: nothing to save");
        let (text, _) = properties(&mut app);
        assert!(text.contains("Showing laptop"), "{text}");

        // An agent that does not know the request: the switch is an edit to save.
        app.switch_source(&dell, &local);
        let (id, _, _) = methods(&mut incoming).remove(0);
        app.agent_said(Message::Answer {
            id,
            result: Err("bad request: unknown variant `SetActiveSource`".into()),
        });
        assert_eq!(
            app.layout
                .as_ref()
                .unwrap()
                .monitor(&dell)
                .unwrap()
                .active_source
                .as_deref(),
            Some(local.as_str())
        );
        assert!(app.dirty(), "Save carries the choice");
        assert!(app.switch_note.is_some());

        // A refusal changes nothing, and says why.
        app.switch_source(&dell, &remote);
        let (id, _, _) = methods(&mut incoming).remove(0);
        app.agent_said(Message::Answer {
            id,
            result: Err("the laptop is not connected".into()),
        });
        assert_eq!(
            app.layout
                .as_ref()
                .unwrap()
                .monitor(&dell)
                .unwrap()
                .active_source
                .as_deref(),
            Some(local.as_str())
        );
        assert!(app
            .switch_note
            .as_ref()
            .is_some_and(|(_, n)| n.contains("not connected")));
    }

    #[test]
    fn a_layout_without_other_machines_is_drawn_and_gated_as_before() {
        let mut layout = Layout::new(LayoutOptions::default());
        lbm_layout::linux::populate(&mut layout, &[desk()], |_| Ok::<(), ()>(())).unwrap();
        let (mut app, _incoming) = app_with(layout);
        let logos = HashMap::new();
        let monitors = app.monitors(&logos);
        assert!(app.tags(&monitors).iter().all(Option::is_none));
        assert!(matches!(
            lbm_app::machines::local_view(app.layout.as_ref().unwrap()),
            std::borrow::Cow::Borrowed(_)
        ));
        app.mode = lbm_ui::mode::Mode::Size;
        app.selected = Some(app.layout.as_ref().unwrap().monitors()[0].id.clone());
        let (text, _) = properties(&mut app);
        assert!(!text.contains("Shared screen"), "{text}");
        assert!(!text.contains("This screen is showing"), "{text}");
    }
}
