//! The agent's event loop: every input — from the hook, the display poll, the timers
//! the reconciler asked for — goes through the reconciler, one at a time, and its
//! effects are carried out here, in order.

use std::future::Future;

use lbm_ipc::protocol::{self, Command, Event};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::api::{self, Call, Request, Snapshot};
use crate::hook::{HookClient, HookSignal};
use crate::input_switch::{self, InputRead, InputSwitch, Outcome};
use crate::output_return::{Asked, Returns};
use crate::output_swap::{Hidden, Side};
use crate::peers::{Answer, Notice, PeerRequest, PeerState};
use crate::reconcile::{Effect, EngineState, HookEvent, Input, Reconciler, Timings};
use crate::supervise::{HookLauncher, Launch};
use crate::world::AgentWorld;

/// What the system is doing (see `sleep`, on Linux).
#[derive(Debug)]
pub enum SleepSignal {
    /// About to sleep: take the hook down, then answer (the machine waits for it).
    Starting(tokio::sync::oneshot::Sender<()>),
    /// Awake again.
    Ended,
}

/// A hook event as the reconciler knows it. The two vocabularies are deliberately not
/// the same one: the reconciler also reasons about a hook that is not there
/// (`Connected`, `Dead`), which is not something a hook can say.
fn hook_event(message: Event) -> HookEvent {
    match message {
        Event::Running => HookEvent::Running,
        Event::Stopped => HookEvent::Stopped,
        Event::Paused => HookEvent::Paused,
        Event::Dead => HookEvent::Dead,
        Event::SettingsChanged => HookEvent::SettingsChanged,
        Event::DisplayChanged => HookEvent::DisplayChanged,
        Event::DesktopChanged => HookEvent::DesktopChanged,
        Event::FocusChanged { process } => HookEvent::FocusChanged(process),
        Event::Suspended => HookEvent::Suspended,
        Event::Resumed => HookEvent::Resumed,
        Event::Loaded { .. } => HookEvent::Loaded,
        Event::LoadFailed { .. } => HookEvent::LoadFailed,
        Event::Rescued => HookEvent::Rescued,
        Event::ShortcutUnavailable { .. } => HookEvent::ShortcutUnavailable,
        Event::ShortcutAvailable { .. } => HookEvent::ShortcutAvailable,
        // The peers' state carries it; the reconciler has nothing to do about it.
        Event::PointerLocked { .. }
        | Event::InjectionBlocked { .. }
        | Event::InputBackend { .. } => HookEvent::Unknown,
        // The handshake never comes through here: the connection answers it and
        // reports what it learned as `HookSignal::Greeted`. An event this version does
        // not know is one it has nothing to do about.
        Event::Hello { .. } | Event::Unknown => HookEvent::Unknown,
    }
}

/// What the monitor work done away from the loop (`input_switch`) reports back to it.
enum VcpEvent {
    /// A command on a network remote ended: it may have paired it, or given a source its
    /// macro, which the state published after this says ([`Agent::shared_screens`]).
    RemoteDone,
    /// The inputs read after the rebuild `rebuild`.
    Read {
        rebuild: u64,
        results: Vec<(InputRead, Result<u16, String>)>,
    },
    /// A switch this machine attempted, as the attempt numbered `attempt`
    /// (`input_switch::Failures::begin`).
    Switched {
        switch: Box<InputSwitch>,
        attempt: u64,
        outcome: Outcome,
    },
    /// A change of this machine's output `connector` ended, for `then`.
    OutputChanged {
        then: OutputFor,
        connector: String,
        attach: bool,
        result: Result<(), String>,
    },
    /// The displays are free for the first change of [`Agent::waiting`], reserved for it;
    /// `None`: not in time.
    DisplaysFree(Option<Reserved>),
    /// A remote asked to attach its output for the choice numbered `attempt` has had its
    /// time to answer.
    AttachDue { attempt: u64 },
    /// A remote asked to attach its output again, by the request numbered `number`, has
    /// had its time to answer.
    ReturnDue { number: u64 },
    /// The remote `from`, asked to switch its `display` to `value` for the choice numbered
    /// `attempt`, has had its time to answer.
    SwitchDue {
        from: String,
        display: String,
        value: u16,
        attempt: u64,
    },
    /// The remote macro `name` played to show `source` on `monitor`, as the attempt
    /// numbered `attempt`.
    Played {
        monitor: String,
        source: String,
        name: String,
        attempt: u64,
        result: Result<(), String>,
    },
    /// A switch this machine's master `from` asked for, and whether it wrote.
    Selected {
        from: String,
        display: String,
        value: u16,
        request: Option<u64>,
        result: Result<bool, String>,
    },
}

/// Why a window older than this agent is refused while the multi-PC mode is on.
pub const OLDER_WINDOW: &str = "This LittleBigMouse window is older than the agent running \
     and builds the layout with the other machines differently: close it and open \
     LittleBigMouse again.";

/// The agent: the reconciler, the world it acts on, the hook it drives.
pub struct Agent<W> {
    reconciler: Reconciler,
    world: W,
    hook: HookClient,
    inputs: UnboundedSender<Input>,
    launcher: Option<HookLauncher>,
    /// The frontends' requests, when the agent serves them.
    calls: Option<UnboundedReceiver<Call>>,
    subscribers: Vec<api::Client>,
    /// The connection a live preview belongs to, while one is running.
    previewing_for: Option<api::Client>,
    /// The rulers shown on remotes (`PeerOverlay`): for each remote, the frontend that
    /// wrote its rulers last, the only one whose word or departure takes them down.
    overlay_owners: std::collections::BTreeMap<String, api::Client>,
    /// What the subscribers last saw.
    published: Option<Snapshot>,
    hook_connected: bool,
    /// A frontend asked the agent to leave.
    quitting: bool,
    /// How long the way out (`leave`) may take, whatever is left undone then.
    quit_deadline: std::time::Duration,
    seen: api::SeenProcesses,
    /// System sleep, where the platform reports it to the agent (Linux: logind).
    sleep: Option<UnboundedReceiver<SleepSignal>>,
    /// The zones the hook was last handed; `None`: unknown.
    on_the_wire: Option<String>,
    /// The rescue shortcut the hook was last told (Windows).
    shortcut: Option<String>,
    /// The shortcut the hook last said it could not arm, on this connection.
    shortcut_unavailable: Option<String>,
    /// The backend the hook said it routes with, on this connection (Linux).
    input_backend: Option<protocol::Backend>,
    /// Whether the hook was last told it belongs to this agent; `None` on a fresh
    /// connection, so a hook that just adopted us is always told.
    bound: Option<bool>,
    /// The exclusion list the hook was last handed; `None` on a fresh connection.
    excluded: Option<Vec<String>>,
    /// The desktop the hook was last told, by a `Load` or on its own; `None` on a
    /// fresh connection.
    desktop_told: Option<lbm_ipc::protocol::Desktop>,
    /// Whether the hook of this connection has said it is one of ours: nothing is
    /// told before (`HookSignal::Greeted`).
    hook_greeted: bool,
    /// Retire prepared work when a newer request or rebuilt layout replaces it.
    wallpaper_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    wallpaper_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// Where the wallpaper is painted: nowhere ([`NoDesktop`](crate::desktop::NoDesktop))
    /// unless `main` installs the session's (`with_desktop`). A test cannot reach the
    /// developer's desktop by forgetting a double.
    desktop: std::sync::Arc<dyn crate::desktop::Desktop>,
    /// Counts the reads of this machine's wallpapers for its masters: only the latest
    /// one's pictures are sent.
    wallpaper_reads: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Where the desktop's watch says the wallpapers may have changed, and the watch
    /// itself: held only while a master is linked (`peers_changed`), so a machine nobody
    /// looks at watches nothing.
    wallpaper_changes: crate::wallpaper_watch::Changes,
    wallpaper_changes_rx: Option<UnboundedReceiver<()>>,
    wallpaper_watch: Option<crate::wallpaper_watch::Watching>,
    /// Topology changes back from their fresh read of the outputs, off the event loop
    /// ([`AgentWorld::fresh_probe`]), to be handled with it.
    freshened: UnboundedSender<(Call, Option<lbm_display::linux::Report>, Reserved)>,
    freshened_rx: Option<UnboundedReceiver<(Call, Option<lbm_display::linux::Report>, Reserved)>>,
    /// Held by whatever changes the displays — a monitor action, a topology change, the
    /// gaps opened or closed, the engine's start — from its checks to its last write:
    /// one at a time, so that two cannot pass the same checks and both act (#849
    /// review: two Detach left no output on).
    display_lock: std::sync::Arc<tokio::sync::Mutex<()>>,
    /// The changes of this machine's outputs waiting for that lock, in the order asked
    /// ([`Self::change_local_output`]).
    waiting: std::collections::VecDeque<WaitingOutput>,
    /// A Start once the displays are free and its prologue done, with its generation
    /// ([`Self::start_generation`]) and the display change kept off until it is sent.
    started: UnboundedSender<Started>,
    started_rx: Option<UnboundedReceiver<Started>>,
    /// Counts the Starts and Stops: a Start that comes back from waiting after a later
    /// Start or Stop is not sent, and its prologue moves nothing.
    start_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Says a display change made by a job, and counts them: a Start that waited
    /// through one is not sent on the layout of before (#849 review).
    moved: DisplaysMoved,
    /// Topology changes checked off the event loop, back to be saved and adopted
    /// ([`crate::world::Applied::SaveThen`]), or put back.
    commits: UnboundedSender<Committing>,
    commits_rx: Option<UnboundedReceiver<Committing>>,
    /// The property panel's monitor control, when this agent offers it
    /// (`with_monitor_control`); the lock is also the one DDC/CI bus of this machine, so
    /// the input switching holds it too, with or without a panel to serve.
    vcp: std::sync::Arc<tokio::sync::Mutex<Option<crate::vcp::Service>>>,
    /// The network TV remotes, when this agent has a configuration to read them from
    /// (`with_remote_config`): none by default, so a test never loads the user's pairings.
    remote: Option<std::sync::Arc<tokio::sync::Mutex<crate::remote::Service>>>,
    /// The monitors those remotes are paired with, read while a command holds them.
    remote_pairings: crate::remote::Pairings,
    /// The multi-PC mode, when this agent offers it.
    peers: Option<crate::peers::Service>,
    /// Where the Windows service's offer is said to have changed, and the watch saying it
    /// (`service_offer`); none off Windows.
    service_offers: Option<UnboundedReceiver<()>>,
    #[cfg(windows)]
    service_offer_watch: Option<crate::service_offer::Watch>,
    /// The monitors' input, read and written for the multi-PC mode (`input_switch`).
    /// [`NoDdc`](crate::vcp::NoDdc) unless `main` or a test hands one over.
    ddc: std::sync::Arc<dyn crate::vcp::Ddc>,
    vcp_events: UnboundedSender<VcpEvent>,
    vcp_events_rx: Option<UnboundedReceiver<VcpEvent>>,
    /// This machine's monitors' inputs, as last read, by monitor id: what a master is
    /// told selects this machine on each.
    readings: std::collections::HashMap<String, u16>,
    /// Why a monitor's input could not be read, as last said: said again only when it
    /// changes, not at every display event.
    read_failures: std::collections::HashMap<String, String>,
    /// The input switches that failed, for the frontends (`InputSwitchFailures`).
    input_failures: input_switch::Failures,
    /// The choices whose panel detaches its hidden machines, under way, by the number of
    /// their attempt (`crate::output_swap`): one per panel, the latest.
    swaps: std::collections::HashMap<u64, Swap>,
    /// The last choice made good on each panel that detaches its hidden machines: its
    /// output was said attached, and its switch went well.
    shows: std::collections::HashMap<String, u64>,
    /// The outputs being attached for a choice, by its number, overtaken ones included.
    attaching: std::collections::HashMap<u64, Attaching>,
    /// The outputs asked back since their panel's option was turned off.
    returns: Returns,
    /// Whether a master is linked: only then are the panels this machine alone has
    /// read, to tell it what selects this machine on them.
    has_master: bool,
    /// The name of the remote that receives the input now (`PeersState::driven`), for
    /// the state; `None` when this machine does.
    driven_machine: Option<String>,
    /// The remotes that say Windows drops what this machine sends them
    /// (`PeerEntry::injection_blocked`), for the state.
    injection_blocked: Vec<crate::peers::BlockedRemote>,
    /// The pointer is locked on the machine it is on (`PeersState::pointer_locked`).
    pointer_locked: bool,
    /// The name of the master that drives this machine now (`PeersState::driven_by`),
    /// for the state; `None` when none does.
    driven_by: Option<String>,
    /// The pointer lock's shortcut the hook is to watch for: the one of the settings
    /// while the mode is on, none otherwise.
    pointer_lock: String,
    /// What the hook was last told of it on this connection; `None` is nothing, which
    /// to a hook is none.
    pointer_lock_sent: Option<String>,
    /// The selected remote of the last `Peers` state, with that state's number for the
    /// choice (`PeersState::selection`); `None` before any. The zones this agent hands
    /// the hook never lead to another remote ([`Agent::zones_fit`]).
    selection_seen: Option<(u64, Option<String>)>,
    /// The last `Peers` state drives every linked remote (`PeersState::drives_all`): the
    /// zones may then lead to any of them, the hook walling those it is not told of.
    drives_all_seen: bool,
    /// The hook names the machine of every crossing once told which ones it may drive
    /// (`lbm_ipc::input::HOSTS_CAPABILITY`), as it said in its greeting.
    hook_names_hosts: bool,
    /// The remotes the multi-PC manager relays to now (`PeersState::drivable`), and what
    /// the hook was last told of them on this connection (`Command::Drivable`).
    drivable: Vec<String>,
    drivable_sent: Option<Vec<String>>,
    /// The other machines the zones the hook holds lead to, and the same for every
    /// `Load` sent and not yet answered, each by the id its answer names.
    hook_zones: crate::hook_zones::HookZones,
    /// What the multi-PC manager was last told of the hook's zones.
    told_hook_ready: Option<Option<u64>>,
    /// The other sharing tools found at the last look (`InputSharing` in the state).
    input_sharing: Vec<lbm_ipc::sharing::Running>,
    /// How to look for them: [`crate::input_sharing::scan`] in `main`, nothing in a test
    /// that did not ask (a test must not report the machine it runs on).
    scan_input_sharing: fn() -> Vec<lbm_ipc::sharing::Running>,
    /// The end of each process found, as an event: `None` unless asked for (`main`),
    /// so that a test's made-up pids are never watched.
    sharing_exits: Option<crate::sharing_exits::Exits>,
    /// The multi-PC mode was on in the last `Peers` state: turning it on is a moment
    /// to look for the other tools.
    multi_pc_on: bool,
    /// The machines linked in the last `Peers` state: a new one is a moment to look.
    linked: Vec<String>,
    /// The windows that greeted the agent without [`api::CAPABILITIES`]'
    /// `SeparateInputs`: older than its rules for the layout with other machines. Let in
    /// while the multi-PC mode is off, and refused from the moment it is on, the mode
    /// turned on after they greeted included (#849 review).
    older_windows: Vec<api::Client>,
    /// Older windows subscribed while the layout followed rules they do not know: their
    /// subscription held, and given back, with the state then, once it no longer does.
    older_held: Vec<api::Client>,
    /// The multi-PC state last heard ([`Self::peers_changed`]): what an older window
    /// given back its subscription is told, whatever gave it back (#849 review).
    peers_seen: Option<crate::peers::PeersState>,
}

/// How long an agent that quits may take to leave (`Agent::with_quit_deadline`): less
/// than a launcher waits after its SIGTERM.
pub const QUIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(8);

/// How long the runtime may wait, once the agent has returned, for the blocking work
/// still running (a probe of the displays): not the deadline over again.
pub const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// Runs `main` on `runtime` to its end, then drops the runtime without waiting past
/// [`SHUTDOWN_GRACE`] for blocking tasks: dropped plainly, it would wait for every one
/// of them, however long the agent's deadline (#859 review).
pub fn run_to_end<T>(runtime: tokio::runtime::Runtime, main: impl Future<Output = T>) -> T {
    let ended = runtime.block_on(main);
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    ended
}

impl<W: AgentWorld> Agent<W> {
    /// `inputs` is where timers (and any other source) send their inputs back; its
    /// receiving end is what [`run`](Self::run) reads.
    pub fn new(
        world: W,
        timings: Timings,
        hook: HookClient,
        inputs: UnboundedSender<Input>,
    ) -> Self {
        let (vcp_events, vcp_events_rx) = tokio::sync::mpsc::unbounded_channel();
        let (wallpaper_changes, wallpaper_changes_rx) = crate::wallpaper_watch::channel();
        let (freshened, freshened_rx) = tokio::sync::mpsc::unbounded_channel();
        let (started, started_rx) = tokio::sync::mpsc::unbounded_channel();
        let (commits, commits_rx) = tokio::sync::mpsc::unbounded_channel();
        let hook_inputs = inputs.clone();
        Agent {
            reconciler: Reconciler::new(timings),
            world,
            hook,
            inputs,
            launcher: None,
            calls: None,
            subscribers: Vec::new(),
            previewing_for: None,
            overlay_owners: std::collections::BTreeMap::new(),
            published: None,
            hook_connected: false,
            quitting: false,
            quit_deadline: QUIT_DEADLINE,
            seen: api::SeenProcesses::default(),
            sleep: None,
            on_the_wire: None,
            shortcut: None,
            shortcut_unavailable: None,
            input_backend: None,
            bound: None,
            excluded: None,
            desktop_told: None,
            hook_greeted: false,
            wallpaper_generation: Default::default(),
            wallpaper_lock: Default::default(),
            desktop: std::sync::Arc::new(crate::desktop::NoDesktop),
            wallpaper_reads: Default::default(),
            wallpaper_changes,
            wallpaper_changes_rx: Some(wallpaper_changes_rx),
            wallpaper_watch: None,
            freshened,
            freshened_rx: Some(freshened_rx),
            display_lock: Default::default(),
            waiting: Default::default(),
            started,
            started_rx: Some(started_rx),
            start_generation: Default::default(),
            moved: DisplaysMoved {
                inputs: hook_inputs,
                count: Default::default(),
            },
            commits,
            commits_rx: Some(commits_rx),
            vcp: Default::default(),
            remote: None,
            remote_pairings: Default::default(),
            peers: None,
            service_offers: None,
            #[cfg(windows)]
            service_offer_watch: None,
            ddc: std::sync::Arc::new(crate::vcp::NoDdc),
            vcp_events,
            vcp_events_rx: Some(vcp_events_rx),
            readings: Default::default(),
            read_failures: Default::default(),
            input_failures: Default::default(),
            returns: Default::default(),
            swaps: Default::default(),
            shows: Default::default(),
            attaching: Default::default(),
            has_master: false,
            driven_machine: None,
            injection_blocked: Vec::new(),
            driven_by: None,
            pointer_locked: false,
            pointer_lock: String::new(),
            pointer_lock_sent: None,
            selection_seen: None,
            drives_all_seen: false,
            hook_names_hosts: false,
            drivable: Vec::new(),
            drivable_sent: None,
            hook_zones: crate::hook_zones::HookZones::new(),
            told_hook_ready: None,
            input_sharing: Vec::new(),
            scan_input_sharing: Vec::new,
            sharing_exits: None,
            multi_pc_on: false,
            linked: Vec::new(),
            older_windows: Vec::new(),
            older_held: Vec::new(),
            peers_seen: None,
        }
    }

    /// Looks for the other sharing tools with `scan` at the moments it matters
    /// ([`crate::input_sharing`]).
    pub fn with_input_sharing_scan(mut self, scan: fn() -> Vec<lbm_ipc::sharing::Running>) -> Self {
        self.scan_input_sharing = scan;
        self
    }

    /// Says a process found is gone as soon as it ends ([`crate::sharing_exits`]).
    pub fn with_input_sharing_exits(mut self) -> Self {
        self.sharing_exits = Some(crate::sharing_exits::Exits::new());
        self
    }

    /// A process found has ended: it is no longer said running.
    fn input_sharing_ended(&mut self, pid: u32) {
        if let Some(exits) = &mut self.sharing_exits {
            exits.forget(pid);
        }
        let before = self.input_sharing.len();
        self.input_sharing.retain(|running| running.pid != pid);
        if self.input_sharing.len() != before {
            eprintln!("[lbm-agent] sharing tool process {pid} ended");
        }
    }

    /// One look for the other sharing tools, for the state. `why` is for the log, which
    /// says only what changed.
    fn look_for_input_sharing(&mut self, why: &str) {
        let found = (self.scan_input_sharing)();
        if found != self.input_sharing {
            if found.is_empty() {
                eprintln!("[lbm-agent] no other sharing tool runs any more ({why})");
            }
            for warning in lbm_ipc::sharing::warnings(&found) {
                eprintln!("[lbm-agent] {warning} ({why})");
            }
            self.input_sharing = found;
        }
        if let Some(exits) = &mut self.sharing_exits {
            exits.follow(&self.input_sharing);
        }
    }

    /// Reads and writes the monitors' input through `ddc`: the system's DDC/CI in `main`
    /// ([`SystemDdc`](crate::vcp::SystemDdc)), the tests' recording double elsewhere.
    pub fn with_ddc(mut self, ddc: std::sync::Arc<dyn crate::vcp::Ddc>) -> Self {
        self.ddc = ddc;
        self
    }

    /// Paints the wallpaper on `desktop`: the session's in `main`
    /// ([`SystemDesktop`](crate::desktop::SystemDesktop)), a recording double in a test.
    pub fn with_desktop(mut self, desktop: std::sync::Arc<dyn crate::desktop::Desktop>) -> Self {
        self.desktop = desktop;
        self
    }

    /// Serves the property panel's monitor controls through `service` (`ddcutil`, dxva2).
    pub fn with_monitor_control(mut self, service: crate::vcp::Service) -> Self {
        self.vcp = std::sync::Arc::new(tokio::sync::Mutex::new(Some(service)));
        self
    }

    /// Offers the multi-PC mode (see [`crate::peers`]).
    pub fn with_peers(mut self, peers: crate::peers::Service) -> Self {
        self.peers = Some(peers);
        // The Windows service's offer, announced to the masters while it lasts.
        #[cfg(windows)]
        {
            let (changed, changes) = tokio::sync::mpsc::unbounded_channel();
            self.service_offer_watch = crate::service_offer::watch(changed);
            self.service_offers = Some(changes);
        }
        self
    }

    /// Follows system sleep from `signals` (Linux: `sleep::watch`).
    pub fn with_sleep(mut self, signals: UnboundedReceiver<SleepSignal>) -> Self {
        self.sleep = Some(signals);
        self
    }

    /// The system is about to sleep. What the Windows hook does on its own when the
    /// display goes off: the hook is taken down (the frame written before the machine
    /// is let go), and the agent stands down until the wake (`Suspended`).
    async fn sleep_starting(&mut self) {
        eprintln!("[lbm-agent] the system is going to sleep: -> Stop");
        self.hook.send(protocol::frame(&[Command::Stop]));
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), self.hook.flush()).await;
        self.handle(Input::Hook(HookEvent::Suspended));
    }

    /// Drives the network TV remotes paired in `path` (`samsung-tizen.json`, …).
    pub fn with_remote_config(mut self, path: std::path::PathBuf) -> Self {
        let mut service = crate::remote::Service::new(path);
        self.remote_pairings = service.pairings();
        self.remote = Some(std::sync::Arc::new(tokio::sync::Mutex::new(service)));
        self
    }

    /// Bounds the way out to `deadline` rather than [`QUIT_DEADLINE`].
    pub fn with_quit_deadline(mut self, deadline: std::time::Duration) -> Self {
        self.quit_deadline = deadline;
        self
    }

    /// Serves the frontends' requests coming out of `calls` (see [`api`]).
    pub fn with_api(mut self, calls: UnboundedReceiver<Call>) -> Self {
        self.calls = Some(calls);
        self
    }

    /// What a frontend sees of the agent now.
    pub fn snapshot(&self) -> Snapshot {
        let layout = crate::reconcile::World::layout(&self.world);
        Snapshot {
            agent_version: env!("CARGO_PKG_VERSION").to_owned(),
            hook_connected: self.hook_connected,
            engine: match self.reconciler.engine() {
                EngineState::Running => "Running",
                EngineState::Stopped => "Stopped",
                EngineState::Paused => "Paused",
                EngineState::Dead => "Dead",
            }
            .to_owned(),
            suspended: self.reconciler.suspended(),
            layout_id: self.world.layout_id(),
            layout_revision: self.reconciler.rebuild_count(),
            display_signature: self.reconciler.last_built_signature().to_owned(),
            outputs_signature: self.world.outputs_signature(),
            enabled: layout.map(|l| l.enabled),
            saved: layout.map(|l| l.saved),
            load_at_startup: self.world.app_options().map(|(startup, _)| startup),
            hide_tray_icon: self.world.app_options().map(|(_, hidden)| hidden),
            auto_update: self.world.update_options().map(|(auto, _)| auto),
            include_beta_updates: self.world.update_options().map(|(_, beta)| beta),
            previewing: self.reconciler.previewing(),
            shortcut_unavailable: unavailable_now(
                self.shortcut_unavailable.as_deref(),
                self.world.rescue_shortcut().as_deref(),
            ),
            input_switch_failures: self.input_failures.current(),
            outputs_still_off: self.returns.current(),
            separable_panels: self.world.separable_panels(),
            panels: self
                .world
                .known_panels()
                .map(|memory| lbm_store::panel_memory::to_dtos(&memory, Default::default())),
            config_dir: self
                .world
                .config_dir()
                .map(|dir| dir.to_string_lossy().into_owned()),
            excluded_file: self
                .world
                .excluded_file()
                .map(|file| file.to_string_lossy().into_owned()),
            driven_machine: self.driven_machine.clone(),
            injection_blocked: self.injection_blocked.clone(),
            driven_by: self.driven_by.clone(),
            pointer_locked: self.pointer_locked,
            input_sharing: self.input_sharing.clone(),
            shared_screens: self.shared_screens(),
            input_backend: self.input_backend,
        }
    }

    /// Sweeps the current layout's edges. `None` when there is no layout to sweep.
    /// The report goes out as a `Probed` event — the shape the hook used to answer in,
    /// so the frontends did not have to learn a second one.
    fn probe(&mut self) -> Option<String> {
        let (zones, _) = self.world.zones()?;
        lbm_engine::probe::probe_xml(&zones)
    }

    /// Sends the state to the subscribers when it changed since they last saw it.
    fn publish(&mut self) {
        // A panel gone from the layout takes what was said of it along: plugged back,
        // it starts with nothing.
        let world = &self.world;
        self.input_failures
            .retain(|monitor| world.has_monitor(monitor));
        // The machines paired are known with the mode off too, and may be forgotten then.
        let peers = self.peers_seen.as_ref();
        self.returns.retain(
            |machine| {
                peers.is_none_or(|p| {
                    p.peers
                        .iter()
                        .any(|p| p.state == PeerState::Paired && p.peer.machine_id == machine)
                })
            },
            |monitor| world.has_monitor(monitor),
        );
        self.returns.settle(
            |asked| {
                // The layout has one remote only when the hook names none: another one
                // linked says by itself what is on.
                world
                    .source_attached(&asked.source)
                    .or_else(|| match &asked.side {
                        Side::Remote {
                            machine_id,
                            display,
                        } => peers?.output_attached(machine_id, display),
                        Side::Local { .. } => None,
                    })
            },
            |asked| {
                self.reconciler.up_to_date()
                    && match &asked.side {
                        Side::Remote { machine_id, .. } => {
                            !peers.is_some_and(|p| p.displays_stale(machine_id))
                        }
                        Side::Local { .. } => true,
                    }
            },
        );
        // Nor does its choice go on, holding the network remote.
        let choices = &self.input_failures;
        let gone: Vec<String> = self
            .swaps
            .iter()
            .filter(|(attempt, swap)| !choices.is_latest(&swap.monitor, **attempt))
            .map(|(_, swap)| swap.monitor.clone())
            .collect();
        for monitor in gone {
            self.swaps.retain(|_, swap| swap.monitor != monitor);
            self.world.choice_ended(&monitor);
        }
        let snapshot = self.snapshot();
        // Held before the state goes out, given back after: once each.
        self.hold_older_windows();
        if self.published.as_ref() != Some(&snapshot) {
            let event = api::state_event(&snapshot);
            self.subscribers.retain(|s| s.send(event.clone()));
        }
        self.restore_older_windows(&snapshot);
        self.published = Some(snapshot);
    }

    /// Whether the layout follows rules a window older than this agent does not know:
    /// the multi-PC mode on, or a panel kept apart even with no other machine there (its
    /// half is `~apart`, `Layout::compute_id`) — such a window builds another layout,
    /// whose id never matches (#849 review).
    fn older_windows_refused(&self) -> bool {
        self.multi_pc_on
            || self
                .world
                .layout_id()
                .is_some_and(|id| id.contains("~apart"))
    }

    /// Holds the older windows' subscriptions while [`Self::older_windows_refused`], and
    /// gives them back once it no longer is, with `state` at once: what changed while
    /// they were held would otherwise reach them at the next change only (#849 review).
    fn serve_older_windows(&mut self, state: &Snapshot) {
        self.hold_older_windows();
        self.restore_older_windows(state);
    }

    /// The holding half of [`Self::serve_older_windows`].
    fn hold_older_windows(&mut self) {
        if self.older_windows.is_empty() {
            return;
        }
        if self.older_windows_refused() {
            let older = &self.older_windows;
            let (held, served): (Vec<api::Client>, Vec<api::Client>) =
                std::mem::take(&mut self.subscribers)
                    .into_iter()
                    .partition(|s| older.iter().any(|w| w.is(s)));
            if !held.is_empty() {
                eprintln!("[lbm-agent] an older window connected is no longer served");
            }
            self.subscribers = served;
            self.older_held.extend(held);
        }
    }

    /// The giving back half of [`Self::serve_older_windows`]: the state, and the
    /// multi-PC state as it is now — whichever change gave them back, a rebuild that
    /// removed a half kept apart as much as the mode turned off, or they show the mode
    /// as they last heard it (#849 review: `Enabled=false` never reached a window given
    /// back by the rebuild that followed).
    fn restore_older_windows(&mut self, state: &Snapshot) {
        if !self.older_held.is_empty() && !self.older_windows_refused() {
            let event = api::state_event(state);
            let peers = self.peers_seen.as_ref().map(api::peers_event);
            let held = std::mem::take(&mut self.older_held);
            self.subscribers.extend(held.into_iter().filter(|s| {
                s.send(event.clone()) && peers.as_ref().is_none_or(|p| s.send(p.clone()))
            }));
        }
    }

    /// One frontend request, or one frontend leaving.
    fn call(&mut self, call: Call) {
        self.serve(call, None);
    }

    /// A topology change back with the outputs as a fresh read gave them, the displays
    /// still reserved for it.
    fn freshened(
        &mut self,
        call: Call,
        report: Option<lbm_display::linux::Report>,
        reserved: Reserved,
    ) {
        self.world.fresh_report(report);
        self.serve(call, Some(reserved));
    }

    /// The panels more than one machine shows, and the sources of theirs that can be
    /// chosen: a network remote may have a macro for one nothing else brings.
    fn shared_screens(&self) -> Vec<api::SharedScreen> {
        let mut screens = self.world.shared_screens();
        for screen in &mut screens {
            if screen.sources.iter().all(|s| s.selectable) {
                continue;
            }
            if self.world.remote_target(&screen.monitor).is_err() {
                continue;
            }
            for source in &mut screen.sources {
                source.selectable |= self
                    .remote_pairings
                    .has_source_macro(&screen.monitor, &source.id);
            }
        }
        screens
    }

    /// The displays for one change, if no other is under way ([`Self::display_lock`]).
    fn reserve_display(&self) -> Option<Reserved> {
        self.display_lock.clone().try_lock_owned().ok()
    }

    /// `call`, `fresh` once a topology change has the outputs as they are now. One that
    /// has not is sent off to read them first, off the event loop, and comes back
    /// ([`Self::freshened`]): deciding it on the last report there is could place
    /// outputs gone since (#849 review).
    ///
    /// The displays are reserved for it before anything is checked, and stay so through
    /// the read, the checks and the writes ([`Self::display_lock`]); a change asked
    /// meanwhile is refused, every other request still served.
    fn serve(&mut self, call: Call, mut reserved: Option<Reserved>) {
        if reserved.is_none() {
            if let Call::Asked {
                id,
                request: Request::ApplyTopology { .. },
                client,
            } = &call
            {
                let Some(reservation) = self.reserve_display() else {
                    client.send(api::answer(*id, Err(DISPLAYS_BUSY.to_owned())));
                    return;
                };
                if let Some(probe) = self.world.fresh_probe() {
                    let back = self.freshened.clone();
                    tokio::spawn(async move {
                        let report = tokio::task::spawn_blocking(probe).await.ok().flatten();
                        let _ = back.send((call, report, reservation));
                    });
                    return;
                }
                reserved = Some(reservation);
            }
        }
        let (id, request, client) = match call {
            Call::Asked {
                id,
                request,
                client,
            } => (id, request, client),
            Call::Gone(client) => return self.left(&client),
        };
        // Held until the answer has gone out: a frontend that asks and then listens
        // must not have the report arrive before the acknowledgement it is waiting on.
        let mut report = None;
        let older = self.older_windows.iter().any(|w| w.is(&client));
        let result = match request {
            Request::Hello {
                client: name,
                capabilities,
            } => {
                let older_now =
                    name == "lbm-app" && !capabilities.iter().any(|c| c == "SeparateInputs");
                if older_now && !older {
                    self.older_windows.push(client.clone());
                } else if !older_now {
                    self.older_windows.retain(|w| !w.is(&client));
                }
                if older_now && self.older_windows_refused() {
                    // A window predating this agent's rules for the layout with other
                    // machines builds another one, whose id never matches: it would wait
                    // for it for ever. Told why instead (#849 review).
                    Err(OLDER_WINDOW.to_owned())
                } else {
                    Ok(serde_json::json!({
                        "Agent": "lbm-agent",
                        "Version": env!("CARGO_PKG_VERSION"),
                        "Protocol": api::PROTOCOL,
                        "Capabilities": api::CAPABILITIES,
                    }))
                }
            }
            // Whatever an older window asks while the mode is on, the mode turned on
            // after it greeted the agent included: it would act on a layout it cannot
            // make (#849 review).
            _ if older && self.older_windows_refused() => Err(OLDER_WINDOW.to_owned()),
            Request::Snapshot => serde_json::to_value(self.snapshot()).map_err(|e| e.to_string()),
            Request::WallpaperSettings {
                layout_id,
                layout_revision,
            } => {
                if layout_revision != self.reconciler.rebuild_count() {
                    Err("The displays changed; reload the wallpaper editor.".into())
                } else {
                    match self.world.wallpaper_settings(&layout_id) {
                        Err(e) => Err(e),
                        Ok(settings) => {
                            let desktop = self.desktop.clone();
                            tokio::spawn(async move {
                                let supported = tokio::time::timeout(
                                    std::time::Duration::from_secs(5),
                                    desktop.is_supported(),
                                )
                                .await
                                .unwrap_or(false);
                                client.send(api::answer(
                                    id,
                                    Ok(serde_json::json!({
                                        "Settings": settings,
                                        "Supported": supported
                                    })),
                                ));
                            });
                            return;
                        }
                    }
                }
            }
            Request::ApplyWallpaper {
                layout_id,
                layout_revision,
                settings,
            } => {
                if layout_revision != self.reconciler.rebuild_count()
                    || self.snapshot().suspended
                    || self.snapshot().previewing
                {
                    Err("The displays changed or the desktop is suspended; reload the wallpaper editor.".into())
                } else {
                    match self.world.wallpaper_job(&layout_id, *settings) {
                        Err(e) => Err(e),
                        Ok(job) => {
                            use std::sync::atomic::Ordering;
                            let generation = self.wallpaper_generation.clone();
                            let expected = generation.fetch_add(1, Ordering::SeqCst) + 1;
                            let lock = self.wallpaper_lock.clone();
                            let desktop = self.desktop.clone();
                            tokio::spawn(async move {
                                let _guard = lock.lock().await;
                                let cache = job.images.clone();
                                let store = job.store.clone();
                                let mut applied_successfully = false;
                                let result = async {
                                    let supported = tokio::time::timeout(
                                        std::time::Duration::from_secs(5),
                                        desktop.is_supported(),
                                    ).await.unwrap_or(false);
                                    if !supported {
                                        return Err("This desktop has no supported wallpaper service.".into());
                                    }
                                    let g = generation.clone();
                                    let screens = tokio::task::spawn_blocking(move || job.prepare(g, expected))
                                        .await.map_err(|e| e.to_string())??;
                                    let applied = if generation.load(Ordering::SeqCst) != expected {
                                        Err("Settings saved, but the displays changed before application.".into())
                                    } else {
                                        desktop.apply(screens).await
                                    };
                                    applied_successfully = applied.is_ok();
                                    Ok(serde_json::json!({
                                        "Saved": true,
                                        "Applied": applied.is_ok(),
                                        "Error": applied.err()
                                    }))
                                }.await;
                                client.send(api::answer(id, result));
                                if applied_successfully {
                                    crate::wallpaper_cache::cleanup(cache, store, desktop).await;
                                }
                            });
                            return;
                        }
                    }
                }
            }
            Request::Remote {
                layout_id,
                layout_revision,
                monitor,
                command,
            } => {
                let state = self.snapshot();
                if state.layout_id.as_deref() != Some(&layout_id)
                    || state.layout_revision != layout_revision
                    || state.suspended
                {
                    Err("The display layout changed; reload before using the remote.".into())
                } else if let Err(error) = self.world.remote_target(&monitor) {
                    Err(error)
                } else if let Some(remote) = self.remote.clone() {
                    let wired = self.world.remote_target(&monitor) == Ok(true);
                    match remote.try_lock_owned() {
                        Err(_) => Err(
                            "A remote command is already running. Try again when it finishes."
                                .into(),
                        ),
                        Ok(mut remote) => {
                            let events = self.vcp_events.clone();
                            tokio::spawn(async move {
                                // A panel this machine is not wired to now is driven by the
                                // remote it paired with it, and only read otherwise.
                                let allowed = wired
                                    || matches!(command.action, lbm_ipc::remote::Action::Info)
                                    || remote.paired(&monitor, command.brand);
                                let result = if allowed {
                                    remote.execute(monitor, command).await.and_then(|s| {
                                        serde_json::to_value(s).map_err(|e| e.to_string())
                                    })
                                } else {
                                    Err("This monitor is on another machine.".into())
                                };
                                client.send(api::answer(id, result));
                                let _ = events.send(VcpEvent::RemoteDone);
                            });
                            return;
                        }
                    }
                } else {
                    Err("This agent drives no network remote.".into())
                }
            }
            Request::Vcp {
                layout_id,
                layout_revision,
                monitor,
                write,
            } => {
                let state = self.snapshot();
                if state.layout_id.as_deref() != Some(&layout_id)
                    || state.layout_revision != layout_revision
                    || state.suspended
                {
                    Err("The displays changed or are suspended; reload before controlling the monitor.".into())
                } else {
                    match self.world.vcp_target(&monitor) {
                        Err(error) => Err(error),
                        Ok(target) => match self.vcp.clone().try_lock_owned() {
                            Err(_) => Err(
                                "A monitor request is already running. Try again when it finishes."
                                    .into(),
                            ),
                            Ok(mut service) => {
                                tokio::spawn(async move {
                                    let result = match service.as_mut() {
                                        Some(service) => service.execute(target, write).await,
                                        None => {
                                            Err("This agent offers no monitor control.".to_owned())
                                        }
                                    }
                                    .and_then(|state| {
                                        serde_json::to_value(state).map_err(|e| e.to_string())
                                    });
                                    client.send(api::answer(id, result));
                                });
                                return;
                            }
                        },
                    }
                }
            }
            // Asked of the tools off the event loop (#849 review: a stalled xrandr held
            // the agent for its deadline).
            Request::DisplayOutputs => match self.world.display_outputs() {
                Err(error) => Err(error),
                Ok(job) => {
                    tokio::spawn(async move {
                        let result = run_job(job).await.and_then(|outputs| {
                            serde_json::to_value(outputs).map_err(|e| e.to_string())
                        });
                        client.send(api::answer(id, result));
                    });
                    return;
                }
            },
            Request::ChangeOutput {
                layout_id,
                layout_revision,
                signature,
                connector,
                change,
            } => {
                let state = self.snapshot();
                let reservation = self.reserve_display();
                if reservation.is_none() {
                    Err(DISPLAYS_BUSY.into())
                } else if state.layout_id.as_deref() != Some(&layout_id)
                    || state.layout_revision != layout_revision
                {
                    Err("the displays changed; reload the layout before changing an output".into())
                } else if state.enabled != Some(false)
                    || state.previewing
                    || state.suspended
                    || matches!(
                        self.reconciler.engine(),
                        EngineState::Running | EngineState::Paused
                    )
                {
                    Err("stop the engine and end the preview before changing an output".into())
                } else if self.world.layout().is_none_or(|l| l.is_virtual) {
                    Err("a foreign layout cannot change system outputs".into())
                } else {
                    match self.world.change_output(&connector, change, &signature) {
                        Err(error) => Err(error),
                        Ok(job) => {
                            let moved = self.moved.clone();
                            tokio::spawn(async move {
                                let _reserved = reservation;
                                let result = run_job(job).await;
                                // Even a failed tool may have partially changed the desktop.
                                moved.say();
                                client.send(api::answer(
                                    id,
                                    result.and_then(|outputs| {
                                        serde_json::to_value(outputs).map_err(|e| e.to_string())
                                    }),
                                ));
                            });
                            return;
                        }
                    }
                }
            }
            Request::Subscribe => {
                // A window opening is where a user who wonders who moves the mouse looks.
                self.look_for_input_sharing("a frontend subscribed");
                let snapshot = serde_json::to_value(self.snapshot()).map_err(|e| e.to_string());
                self.subscribers.push(client.clone());
                snapshot
            }
            // "Apply and start" sends the edit along: it becomes the current layout first.
            Request::Start {
                keep_layout,
                layout_id,
                document,
            } => match document {
                Some(document) => self.edit(layout_id.as_deref(), &document).map(|()| {
                    // "Apply and start" saves the edit too, so the screens may have moved.
                    self.handle(Input::UserStart { keep_layout: true });
                    self.repaint_desktop();
                }),
                None => {
                    self.handle(Input::UserStart { keep_layout });
                    Ok(())
                }
            }
            .map(|()| serde_json::Value::Null),
            // The agent is the only writer: the frontend sends what it would have saved.
            Request::SaveLayout {
                layout_id,
                document,
            } => self
                .edit(Some(&layout_id), &document)
                .and_then(|()| self.world.save_layout().map_err(|e| e.to_string()))
                .map(|()| {
                    // The screens moved: a span cut for where they were is wrong now.
                    // C# re-sliced on Saved for the same reason.
                    self.repaint_desktop();
                    serde_json::Value::Null
                }),
            Request::ApplyTopology {
                layout_id,
                layout_revision,
                document,
                adjust_scale,
                dry_run,
            } => {
                use lbm_display::linux::topology::How;
                let how = if dry_run { How::DryRun } else { How::ForReal };
                let state = self.snapshot();
                let reservation = reserved.take();
                if reservation.is_none() {
                    Err(DISPLAYS_BUSY.into())
                } else if layout_revision.is_some_and(|r| r != state.layout_revision) {
                    // Asked of a layout made again since: its outputs may have moved
                    // (#849 review).
                    Err("the displays changed; reload the layout before applying".into())
                } else if self.world.topology_requires_stopped_engine()
                    && (state.layout_id.as_deref() != Some(&layout_id)
                        || layout_revision != Some(state.layout_revision))
                {
                    Err("the displays changed or the layout revision is missing; reload before applying Windows display positions".into())
                } else if self.world.topology_requires_stopped_engine()
                    && (state.enabled != Some(false)
                        || state.previewing
                        || state.suspended
                        || matches!(
                            self.reconciler.engine(),
                            EngineState::Running | EngineState::Paused
                        ))
                {
                    Err("stop the engine and end the preview before applying Windows display positions".into())
                } else {
                    // Decided (and saved) here; carried out off the event loop.
                    let decided =
                        self.world
                            .apply_topology(&layout_id, &document, adjust_scale, how);
                    // A driver may partially apply before reporting failure. Dry runs must
                    // never rebuild: that would discard an edit for a change not performed —
                    // unless the outputs the edit names are no longer the ones reported,
                    // when the layout itself is out of date (#849 review).
                    let stale = self.world.take_stale_displays();
                    let changed = (!dry_run || stale).then(|| self.moved.clone());
                    let revision = state.layout_revision;
                    let job = match decided {
                        Ok(job) => job,
                        Err(error) => Box::new(move || Err(error)) as crate::world::Job<_>,
                    };
                    let commits = self.commits.clone();
                    tokio::spawn(async move {
                        let reserved = reservation;
                        match run_job(job).await {
                            Ok(crate::world::Applied::SaveThen {
                                layout_id,
                                document,
                                apply,
                            }) => {
                                // Saved and adopted on the loop, then carried out.
                                let _ = commits.send(Committing::Commit(Commit {
                                    layout_id,
                                    document,
                                    revision,
                                    apply,
                                    reserved,
                                    id,
                                    client,
                                    changed,
                                }));
                            }
                            done => {
                                let result = done.map(|applied| match applied {
                                    crate::world::Applied::Done(commands) => commands,
                                    crate::world::Applied::SaveThen { .. } => Vec::new(),
                                });
                                topology_answered(id, &client, result, dry_run, changed);
                            }
                        }
                    });
                    return;
                }
            }
            // The preview starts the hook: not between a display change's checks and its
            // writes (#849 review).
            Request::Preview { .. } if self.display_lock.try_lock().is_err() => {
                Err(DISPLAYS_BUSY.to_owned())
            }
            Request::Preview {
                layout_id,
                document,
            } => self.world.set_preview(&layout_id, &document).map(|()| {
                // Whoever asked now owns it, and it ends when their connection does.
                self.previewing_for = Some(client.clone());
                self.handle(Input::Preview);
                serde_json::Value::Null
            }),
            Request::EndPreview => {
                self.previewing_for = None;
                self.handle(Input::EndPreview);
                Ok(serde_json::Value::Null)
            }
            Request::SaveOptions {
                options,
                excluded,
                load_at_startup,
            } => {
                let saved = self.world.save_options(
                    options.as_deref(),
                    excluded.as_deref(),
                    load_at_startup,
                );
                // Told whatever the answer: a session autostart that could not be set
                // up refuses the request, yet the other options were applied and stored
                // — and the hook must run on what the store says. Each one is sent only
                // if it changed, so a request refused outright sends nothing.
                self.tell_shortcut();
                self.tell_binding();
                self.tell_excluded();
                self.reload_changed_zones();
                saved.map(|()| serde_json::Value::Null)
            }
            Request::SaveWallpaper {
                layout_id,
                settings,
            } => self
                .world
                .save_wallpaper(&layout_id, *settings)
                .map(|screens| {
                    self.paint_desktop(screens);
                    serde_json::Value::Null
                }),
            Request::Stop => {
                self.handle(Input::UserStop);
                Ok(serde_json::Value::Null)
            }
            Request::Refresh => {
                self.handle(Input::Refresh);
                Ok(serde_json::Value::Null)
            }
            // A display event of the frontend's: a fresh report is asked for, and the
            // signatures decide (#849 review: a Refresh here rebuilt an unchanged
            // desktop, ending the preview, every few seconds).
            Request::ReadDisplays => {
                self.handle(Input::DisplayChanged);
                Ok(serde_json::Value::Null)
            }
            Request::Quit => {
                self.quit("the tray's Quit");
                Ok(serde_json::Value::Null)
            }
            // A command, not a question: the report comes back as a Probed event.
            //
            // Answered here rather than by the hook: the report is a pure function of
            // the zones, which the agent holds — so it can be asked for a layout no
            // hook has, or has yet, which is exactly the foreign-layout case the
            // editor uses it for.
            Request::Probe => match self.probe() {
                Some(sweep) => {
                    report = Some(sweep);
                    Ok(serde_json::Value::Null)
                }
                None => Err("no layout to probe".to_owned()),
            },
            Request::ProbeLayout {
                layout_id,
                layout_revision,
                document,
            } => {
                if layout_revision != self.reconciler.rebuild_count() {
                    Err("the displays changed; refresh the layout before probing".into())
                } else {
                    self.world
                        .probe_zones(&layout_id, &document)
                        .and_then(|xml| crate::probe::report(layout_id, layout_revision, &xml))
                        .and_then(|report| serde_json::to_value(report).map_err(|e| e.to_string()))
                }
            }
            Request::SeenProcesses => Ok(serde_json::json!(self.seen.list())),
            Request::Peers => return self.ask_peers(id, client, PeerRequest::State),
            Request::SetMultiPc {
                enabled,
                port,
                name,
                pointer_lock_shortcut,
                clipboard_send,
                clipboard_receive,
                clipboard_max_bytes,
                clipboard_files_max_bytes,
                clipboard_folder,
            } => {
                return self.ask_peers(
                    id,
                    client,
                    PeerRequest::Set {
                        enabled,
                        port,
                        name,
                        pointer_lock_shortcut,
                        clipboard: crate::peers::ClipboardChange {
                            send: clipboard_send,
                            receive: clipboard_receive,
                            max_bytes: clipboard_max_bytes,
                            files_max_bytes: clipboard_files_max_bytes,
                            folder: clipboard_folder,
                        },
                    },
                )
            }
            Request::PeerConnect { address } => {
                return self.ask_peers(id, client, PeerRequest::Connect(address))
            }
            Request::PeerAccept { machine_id } => {
                return self.ask_peers(id, client, PeerRequest::Accept(machine_id))
            }
            Request::PeerRefuse { machine_id } => {
                return self.ask_peers(id, client, PeerRequest::Refuse(machine_id))
            }
            Request::PeerForget { machine_id } => {
                return self.ask_peers(id, client, PeerRequest::Forget(machine_id))
            }
            Request::PeerDiscover => return self.ask_peers(id, client, PeerRequest::Discover),
            Request::PeerWallpapers { machine_id } => {
                return self.ask_peers(id, client, PeerRequest::Wallpapers(machine_id))
            }
            Request::PeerOverlay {
                machine_id,
                bands,
                interactive,
            } => self.peer_overlay(&client, machine_id, bands, interactive),
            Request::SetDetachWhenHidden {
                layout_id,
                monitor,
                detach,
            } => self.set_detach_when_hidden(&layout_id, &monitor, detach),
            Request::SetInputsSeparate {
                layout_id,
                monitor,
                separate,
            } => self
                .world
                .set_inputs_separate(&layout_id, &monitor, separate)
                .map(|changed| {
                    if changed {
                        // Which monitors the merge makes has changed: a display change,
                        // which the settle loop turns into a rebuild.
                        self.handle(Input::DisplayChanged);
                    }
                    serde_json::Value::Bool(changed)
                }),
            Request::SetActiveSource {
                layout_id,
                monitor,
                source,
            } => {
                // A panel with no known input value, wired to a network remote, is shown
                // by the macro the user gave that source. The remote is held while the
                // macro plays: a remote command meanwhile is refused rather than mixed
                // into it.
                let remote = self
                    .remote
                    .clone()
                    .filter(|_| self.world.remote_target(&monitor).is_ok())
                    .map(|remote| remote.try_lock_owned());
                let suspended = self.reconciler.suspended();
                match remote {
                    // One command holds the remotes of every panel. A panel paired with
                    // one may have a macro for this source, or one being played: the
                    // choice is refused rather than taken without it. A panel paired with
                    // none has no macro, and does not wait (#870 review).
                    Some(Err(_)) if self.remote_pairings.may_have_remote(&monitor) => {
                        Err("A network remote is busy. Try again when it finishes.".into())
                    }
                    Some(Ok(mut remote)) => {
                        match remote.source_macro(&monitor, &source) {
                            // Asleep, the agent plays nothing on a remote (`Remote` is
                            // refused as well).
                            Some(_) if suspended => {
                                Err("The desktop is suspended; try again once it is back.".into())
                            }
                            // Let go, for `play_source_macro` to take: right now, or once
                            // the output of `source` is attached.
                            by_macro => {
                                drop(remote);
                                self.choose_source(layout_id, monitor, source, by_macro)
                            }
                        }
                    }
                    Some(Err(_)) | None => self.choose_source(layout_id, monitor, source, None),
                }
            }
        };
        client.send(api::answer(id, result));
        if let Some(report) = report {
            self.forward("Probed", &report);
        }
    }

    /// `SetActiveSource` taken: `by_macro`, the macro that shows `source`, when one does.
    fn choose_source(
        &mut self,
        layout_id: String,
        monitor: String,
        source: String,
        by_macro: Option<(lbm_ipc::remote::Brand, lbm_ipc::remote::Macro)>,
    ) -> Result<serde_json::Value, String> {
        // A panel that detaches its hidden machines brings a detached source back by
        // attaching it, and detaches the one it leaves once the switch is done.
        let outputs = self.world.output_swap(&monitor, &source)?;
        if let Some(outputs) = &outputs {
            if self.reconciler.suspended() {
                return Err("The desktop is suspended; try again once it is back.".into());
            }
            // Refused before the choice is taken, rather than given up right after it.
            let sides = std::iter::once(&outputs.attach)
                .chain(outputs.detach.iter().map(|hidden| &hidden.side));
            self.free_for(sides)?;
        }
        let brought = by_macro.is_some() || outputs.is_some();
        self.world
            .set_active_source(&layout_id, &monitor, &source, brought)
            .map(|switch| {
                eprintln!("[lbm-agent] {monitor} now shows {source}");
                // Numbered now, not once this machine's DDC/CI has had its go: what
                // is said meanwhile of an earlier choice is no news about this one.
                let attempt = self.input_failures.begin(&monitor);
                let (mut left, shown) = self.overtaken(&monitor, &source);
                // A panel wired to both machines on two inputs is switched too, away
                // from the loop: the answer never waits on a monitor. Without a known
                // input value only the routing follows the choice, which is all a
                // hardware KVM needs.
                let then = match (switch, by_macro) {
                    (Some(switch), _) => Showing::Input(Box::new(switch)),
                    (None, Some((brand, m))) => Showing::Macro(brand, m),
                    (None, None) => Showing::Nothing,
                };
                if let Some(outputs) = outputs {
                    for hidden in outputs.detach {
                        if !left.contains(&hidden) {
                            left.push(hidden);
                        }
                    }
                    let swap = Swap {
                        monitor: monitor.clone(),
                        source: source.clone(),
                        // Overtaken before its switch, a choice never showed: the panel
                        // still shows what it did before that one.
                        previous: shown.or(outputs.previous),
                        attached: None,
                        detach: left,
                        then: Some(then),
                    };
                    self.swaps.insert(attempt, swap);
                    self.world.choice_begun(&monitor, &source);
                    self.attach_output(&monitor, &source, attempt, outputs.attach);
                } else {
                    // One overtaken, from before the option was turned off, has nobody
                    // else to end it.
                    self.world.choice_ended(&monitor);
                    self.show_source(&monitor, &source, attempt, then);
                }
                // The zone of the panel has changed hands: a running engine must
                // route it to the machine now shown.
                self.reload_changed_zones();
                serde_json::Value::Null
            })
    }

    /// Drops the choice of `monitor` under way, overtaken by that of `source`. What it had
    /// still to detach, and what it had attached: hidden too once `source` shows. Then
    /// the source the panel shows, when that choice had not come to its switch.
    fn overtaken(&mut self, monitor: &str, source: &str) -> (Vec<Hidden>, Option<String>) {
        let mut left = Vec::new();
        let mut shown = None;
        self.swaps.retain(|_, swap| {
            if swap.monitor != monitor {
                return true;
            }
            if swap.then.is_some() {
                shown = swap.previous.take();
            }
            left.append(&mut swap.detach);
            left.extend(swap.attached.take().map(|side| Hidden {
                source: swap.source.clone(),
                side,
            }));
            false
        });
        left.retain(|hidden| hidden.source != source);
        (left, shown)
    }

    /// Whether this machine's outputs can be changed now, when `sides` has one of them.
    fn free_for<'a>(&self, mut sides: impl Iterator<Item = &'a Side>) -> Result<(), String> {
        if sides.any(|side| matches!(side, Side::Local { .. })) && self.reserve_display().is_none()
        {
            return Err(DISPLAYS_BUSY.into());
        }
        Ok(())
    }

    /// `SetDetachWhenHidden`. Turned off, the outputs it had detached are attached again:
    /// nothing else would, once a choice changes no output.
    fn set_detach_when_hidden(
        &mut self,
        layout_id: &str,
        monitor: &str,
        detach: bool,
    ) -> Result<serde_json::Value, String> {
        let back = if detach {
            Vec::new()
        } else {
            self.world.hidden_outputs(monitor)?
        };
        if !back.is_empty() {
            if self.reconciler.suspended() {
                return Err("The desktop is suspended; try again once it is back.".into());
            }
            self.free_for(back.iter().map(|hidden| &hidden.side))?;
        }
        self.world
            .set_detach_when_hidden(layout_id, monitor, detach)?;
        // Off already, as when two windows turn it off, nothing is asked again: what was
        // asked is still followed.
        if detach || !back.is_empty() {
            self.returns.forget(monitor);
        }
        for hidden in back {
            self.bring_back(monitor, hidden);
        }
        Ok(serde_json::Value::Null)
    }

    /// Attaches the output of `hidden` to `monitor` again, the option turned off. That it
    /// could not be is said ([`Self::returns`]): nothing else attaches it.
    fn bring_back(&mut self, monitor: &str, hidden: Hidden) {
        let Hidden { source, side } = hidden;
        let screens = self.world.shared_screens();
        let screen = screens.iter().find(|s| s.monitor == monitor);
        let asked = Asked {
            monitor: monitor.to_owned(),
            screen: screen.map_or_else(|| monitor.to_owned(), |s| s.name.clone()),
            machine: screen
                .and_then(|s| s.sources.iter().find(|s| s.id == source))
                .and_then(|s| s.machine.clone()),
            source: source.clone(),
            side: side.clone(),
        };
        let number = self.input_failures.number();
        self.returns.ask(number, asked);
        if matches!(side, Side::Remote { .. }) {
            let events = self.vcp_events.clone();
            tokio::spawn(async move {
                tokio::time::sleep(ATTACH_PATIENCE).await;
                let _ = events.send(VcpEvent::ReturnDue { number });
            });
        }
        self.change_side(monitor, &source, side, Some(number));
    }

    /// The remote asked to attach its output again as the request `number` had its time.
    fn return_due(&mut self, number: u64) {
        self.returns.due(number);
    }

    /// Makes `monitor` show `source`, whose output is attached, for the choice numbered
    /// `attempt`.
    fn show_source(&mut self, monitor: &str, source: &str, attempt: u64, then: Showing) {
        match then {
            Showing::Input(switch) => self.switch_input(*switch, attempt),
            Showing::Macro(brand, m) => self.play_source_macro(monitor, source, brand, m, attempt),
            // Nothing to switch (a KVM, a monitor that follows the signal): the machine
            // left goes now.
            Showing::Nothing => self.detach_hidden(attempt, Left::Done),
        }
    }

    /// `PeerOverlay`: the rulers a frontend wants on a remote's screens, handed to the
    /// manager. The frontend that wrote a remote's rulers last owns them: only it takes
    /// them down, by asking for none or by going ([`Self::left`]). Another frontend asking
    /// for none there is answered and changes nothing — its own rulers were replaced —
    /// so that a window closing its rulers never takes down those of a window still open.
    fn peer_overlay(
        &mut self,
        client: &api::Client,
        machine_id: String,
        bands: Vec<serde_json::Value>,
        interactive: bool,
    ) -> Result<serde_json::Value, String> {
        let Some(peers) = self.peers.as_mut().filter(|p| p.enabled()) else {
            return Err("the multi-PC mode is off".into());
        };
        let shown = !bands.is_empty();
        if !shown
            && self
                .overlay_owners
                .get(&machine_id)
                .is_some_and(|owner| !owner.is(client))
        {
            return Ok(serde_json::Value::Null);
        }
        if !peers.overlay(&machine_id, bands, interactive) {
            return Err("the multi-PC mode is not running".into());
        }
        if shown {
            self.overlay_owners.insert(machine_id, client.clone());
        } else {
            self.overlay_owners.remove(&machine_id);
        }
        Ok(serde_json::Value::Null)
    }

    /// A gesture on the rulers of remote `machine_id`: for the frontend that showed them
    /// there, and nobody else — another window has no drag of its own to continue.
    fn peer_overlay_input(&mut self, machine_id: &str, input: &serde_json::Value) {
        if let Some(owner) = self.overlay_owners.get(machine_id) {
            owner.send(api::peer_overlay_input_event(machine_id, input));
        }
    }

    /// A multi-PC request. What needs the network is answered from a task of its own,
    /// as the TV remote's and the VCP's are: the loop never waits on another machine.
    fn ask_peers(&mut self, id: u64, client: api::Client, request: PeerRequest) {
        let turning_on = matches!(request, PeerRequest::Set { enabled: true, .. });
        let Some(peers) = &mut self.peers else {
            client.send(api::answer(
                id,
                Err("this agent does not offer the multi-PC mode".into()),
            ));
            return;
        };
        match peers.request(request) {
            Answer::Now(result) => {
                client.send(api::answer(id, result));
            }
            Answer::Later(result) => {
                tokio::spawn(async move {
                    client.send(api::answer(id, result.await));
                });
            }
        }
        // A manager just started has no screens to tell its masters yet.
        if turning_on {
            self.tell_peers_the_displays();
        }
    }

    /// This machine's screens to the multi-PC manager, while the mode is on: they are
    /// what a master is told this remote shows. Read again from the system only then,
    /// so that an agent with the mode off pays nothing for it.
    fn tell_peers_the_displays(&mut self) {
        if !self.peers.as_ref().is_some_and(|p| p.enabled()) {
            return;
        }
        // Nothing published before the first report: none would say "no screen" to a
        // master (#849 review).
        if !self.world.displays_read() {
            return;
        }
        let mut displays = self.world.peer_displays();
        for display in &mut displays {
            display.input_source = self
                .world
                .display_monitor(&display.id)
                .and_then(|monitor| self.readings.get(&monitor))
                .copied();
        }
        if let Some(peers) = &mut self.peers {
            peers.local_displays(displays);
        }
    }

    /// Reads the input of the panels this machine shows (`input_switch::reads`), away
    /// from the loop. Asked after a rebuild — a display event — and when a master links;
    /// never on a timer.
    fn read_inputs(&mut self) {
        if !self.peers.as_ref().is_some_and(|p| p.enabled()) {
            return;
        }
        let reads = self.world.input_reads(self.has_master);
        if reads.is_empty() {
            if !self.readings.is_empty() {
                self.readings.clear();
                self.tell_peers_the_displays();
            }
            return;
        }
        let rebuild = self.reconciler.rebuild_count();
        let (ddc, bus, events) = (self.ddc.clone(), self.vcp.clone(), self.vcp_events.clone());
        tokio::spawn(async move {
            // One request at a time on the monitors, the property panel's included.
            let _bus = bus.lock_owned().await;
            let mut results = Vec::with_capacity(reads.len());
            for read in reads {
                let result = ddc.read(read.target.clone(), crate::vcp::INPUT).await;
                results.push((read, result));
            }
            let _ = events.send(VcpEvent::Read { rebuild, results });
        });
    }

    /// What the reads found: remembered on the sources shown, and told to the masters.
    fn inputs_read(&mut self, rebuild: u64, results: Vec<(InputRead, Result<u16, String>)>) {
        // A newer rebuild has read, or is reading, the panels as they are now.
        if rebuild != self.reconciler.rebuild_count() {
            return;
        }
        let mut learnt = Vec::new();
        let mut readings = std::collections::HashMap::new();
        for (read, result) in results {
            match result {
                Ok(value) => {
                    self.read_failures.remove(&read.monitor);
                    readings.insert(read.monitor.clone(), value);
                    learnt.push((read, value));
                }
                // A monitor without DDC/CI, behind a KVM, or a machine without ddcutil:
                // its input stays unknown, which only means it is never switched.
                Err(error) => {
                    if self.read_failures.get(&read.monitor) != Some(&error) {
                        eprintln!(
                            "[lbm-agent] the input of {} could not be read: {error}",
                            read.monitor
                        );
                        self.read_failures.insert(read.monitor.clone(), error);
                    }
                }
            }
        }
        for (read, value) in &learnt {
            if self.readings.get(&read.monitor) != Some(value) {
                eprintln!("[lbm-agent] {} shows input {value:#04x}", read.monitor);
            }
        }
        self.world.learn_inputs(&learnt);
        if readings != self.readings {
            self.readings = readings;
            self.tell_peers_the_displays();
        }
    }

    /// Switches a panel's input for the user's choice, away from the loop.
    fn switch_input(&mut self, switch: InputSwitch, attempt: u64) {
        eprintln!(
            "[lbm-agent] switching {} to input {:#04x}",
            switch.monitor, switch.value
        );
        let (ddc, bus, events) = (self.ddc.clone(), self.vcp.clone(), self.vcp_events.clone());
        tokio::spawn(async move {
            let mut service = bus.lock_owned().await;
            let outcome = input_switch::execute(&*ddc, &switch).await;
            // Whatever the property panel read of that monitor may be wrong now.
            if let Some(service) = service.as_mut() {
                service.forget();
            }
            let _ = events.send(VcpEvent::Switched {
                switch: Box::new(switch),
                attempt,
                outcome,
            });
        });
    }

    /// Attaches the output `side`, which brings `source` to `monitor`, for the choice
    /// numbered `attempt`; [`Self::attach_ended`] goes on from there.
    fn attach_output(&mut self, monitor: &str, source: &str, attempt: u64, side: Side) {
        // What a machine never answered of an earlier choice is not waited for any more.
        self.attaching
            .retain(|_, a| !(a.given_up && a.monitor == monitor));
        self.attaching.insert(
            attempt,
            Attaching {
                monitor: monitor.to_owned(),
                source: source.to_owned(),
                side: side.clone(),
                given_up: false,
            },
        );
        match side {
            Side::Local { connector } => {
                eprintln!("[lbm-agent] {monitor}: attaching {connector} here");
                if let Err(why) =
                    self.change_local_output(&connector, true, OutputFor::Choice { attempt })
                {
                    self.attach_ended(attempt, Err(why));
                }
            }
            Side::Remote {
                machine_id,
                display,
            } => {
                eprintln!("[lbm-agent] {monitor}: asking {machine_id} to attach {display}");
                let sent = self
                    .peers
                    .as_mut()
                    .is_some_and(|p| p.set_output(&machine_id, &display, true, Some(attempt)));
                if !sent {
                    self.attach_ended(attempt, Err("the multi-PC mode is off".into()));
                    return;
                }
                // Unlinked meanwhile, or too old to know the request: no answer comes.
                let events = self.vcp_events.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(ATTACH_PATIENCE).await;
                    let _ = events.send(VcpEvent::AttachDue { attempt });
                });
            }
        }
    }

    /// How attaching an output for the choice numbered `attempt` went: the panel is
    /// switched, or the choice given up. An output attached for a choice overtaken or
    /// given up since is hidden, and goes again.
    fn attach_ended(&mut self, attempt: u64, result: Result<(), String>) {
        let Some(ended) = self.attaching.remove(&attempt) else {
            return;
        };
        let Attaching {
            monitor,
            source,
            side,
            given_up,
        } = ended;
        if given_up || !self.input_failures.is_latest(&monitor, attempt) {
            self.swaps.remove(&attempt);
            if result.is_err() {
                return;
            }
            // It goes with the others once the newer choice shows, or now if it does
            // already. After one given up it stays: whether the machine the panel went
            // back to still is there, nobody said.
            let newer = self.swaps.values_mut().find(|s| s.monitor == monitor);
            if let Some(newer) = newer {
                if newer.source != source {
                    newer.detach.push(Hidden { source, side });
                }
            } else if self
                .shows
                .get(&monitor)
                .is_some_and(|shown| self.input_failures.is_latest(&monitor, *shown))
            {
                self.hide(&monitor, &source, side);
            }
            return;
        }
        if let Err(why) = result {
            return self.attach_failed(&monitor, &source, &why);
        }
        let Some(swap) = self.swaps.get_mut(&attempt) else {
            return;
        };
        swap.attached = Some(side);
        // Asleep, the agent plays nothing on a remote, and a monitor may not answer.
        if self.reconciler.suspended() {
            return self.attach_failed(&monitor, &source, "the desktop was suspended meanwhile");
        }
        if let Some(then) = swap.then.take() {
            self.show_source(&monitor, &source, attempt, then);
        }
    }

    /// The remote asked to attach its output for the choice numbered `attempt` did not
    /// answer in time: given up. Should it have done it all the same, its late answer
    /// has the output detached again ([`Self::attach_ended`]).
    fn attach_due(&mut self, attempt: u64) {
        let Some(waited) = self.attaching.get_mut(&attempt) else {
            return;
        };
        waited.given_up = true;
        let (monitor, source) = (waited.monitor.clone(), waited.source.clone());
        if self.input_failures.is_latest(&monitor, attempt) {
            self.attach_failed(
                &monitor,
                &source,
                "the machine did not answer; it may be unlinked, or run an older LittleBigMouse",
            );
        }
        // Whatever became of the panel.
        if self.swaps.remove(&attempt).is_some() {
            self.world.choice_ended(&monitor);
        }
    }

    /// The output a choice needed could not be attached: nothing is switched nor
    /// detached, and the choice is given up as a switch nobody could make.
    fn attach_failed(&mut self, monitor: &str, source: &str, why: &str) {
        eprintln!("[lbm-agent] {monitor}: the output of {source} could not be attached: {why}");
        self.input_failures.output_failed(monitor, source, why);
        self.give_up(monitor, source);
    }

    /// The choice of `source` on `monitor` could not be made good: the panel is given back
    /// to what it showed, when a detach waited for the choice, else to the source the rule
    /// picks when only the switch could have brought `source`. No output is detached, not
    /// even the one attached for the choice: the machine the panel goes back to may be
    /// gone since. The next choice detaches it.
    fn give_up(&mut self, monitor: &str, source: &str) {
        let attempt = self
            .swaps
            .iter()
            .find_map(|(attempt, swap)| (swap.monitor == monitor).then_some(*attempt));
        let swap = attempt.and_then(|attempt| self.swaps.remove(&attempt));
        let previous = swap
            .as_ref()
            .and_then(|swap| swap.previous.clone())
            .filter(|previous| self.world.show_again(monitor, source, previous));
        let now = match previous {
            Some(previous) => Some(Some(previous)),
            None => self.world.switch_failed(monitor, source),
        };
        if let Some(now) = now {
            self.input_failures.restored(monitor, now);
            self.reload_changed_zones();
        }
        self.world.choice_ended(monitor);
    }

    /// Detaches the output `side` of `source`, unless `monitor` is to show it as things
    /// are now ([`AgentWorld::hides`]).
    fn hide(&mut self, monitor: &str, source: &str, side: Side) {
        if self.world.hides(monitor, source) {
            self.change_side(monitor, source, side, None);
        }
    }

    /// Detaches the output `side`, which brings `source` to `monitor`, or attaches it again
    /// as the request `back`.
    fn change_side(&mut self, monitor: &str, source: &str, side: Side, back: Option<u64>) {
        let attach = back.is_some();
        let verb = if attach { "attach" } else { "detach" };
        match side {
            Side::Local { connector } => {
                eprintln!("[lbm-agent] {monitor}: {verb}ing {connector} here");
                let then = OutputFor::Panel {
                    monitor: monitor.to_owned(),
                    source: source.to_owned(),
                };
                let started = if self.reconciler.suspended() {
                    Err("the desktop is suspended".to_owned())
                } else {
                    self.change_local_output(&connector, attach, then)
                };
                if let Err(error) = started {
                    eprintln!("[lbm-agent] {monitor}: cannot {verb} {connector}: {error}");
                    if attach {
                        self.returns
                            .ended(&Side::Local { connector }, None, Err(error));
                    }
                }
            }
            Side::Remote {
                machine_id,
                display,
            } => {
                eprintln!("[lbm-agent] {monitor}: asking {machine_id} to {verb} {display}");
                let sent = self
                    .peers
                    .as_mut()
                    .is_some_and(|p| p.set_output(&machine_id, &display, attach, back));
                if !sent && attach {
                    let side = Side::Remote {
                        machine_id,
                        display,
                    };
                    let off = Err("the multi-PC mode is off".to_owned());
                    self.returns.ended(&side, back, off);
                }
            }
        }
    }

    /// Starts changing this machine's output `connector`, off the event loop: what
    /// `ChangeOutput` does, but while the engine runs — to the engine, a detach is an
    /// unplug, which it follows already. How it went comes back to the loop for `then`
    /// ([`VcpEvent::OutputChanged`]). An error now when it cannot even start.
    ///
    /// While another change holds the displays, it waits for them, in the order asked: a
    /// master asks to attach what it has just asked to detach, and refused, the output
    /// would stay detached. Of the masters' orders for one output, the last one takes the
    /// place of the one still waiting.
    fn change_local_output(
        &mut self,
        connector: &str,
        attach: bool,
        mut then: OutputFor,
    ) -> Result<(), String> {
        let first = self.waiting.is_empty();
        let free = if first { self.reserve_display() } else { None };
        if let Some(reservation) = free {
            return self.start_output(reservation, connector, attach, then);
        }
        let mut overtaken = None;
        if let OutputFor::Masters(orders) = &mut then {
            let before = self
                .waiting
                .iter()
                .position(|w| w.connector == connector && matches!(w.then, OutputFor::Masters(_)));
            match before.and_then(|at| self.waiting.remove(at)) {
                // The same again: answered with it.
                Some(WaitingOutput {
                    attach: same,
                    then: OutputFor::Masters(older),
                    ..
                }) if same == attach => orders.extend(older),
                other => overtaken = other,
            }
        }
        self.waiting.push_back(WaitingOutput {
            connector: connector.to_owned(),
            attach,
            then,
            until: tokio::time::Instant::now() + DISPLAYS_PATIENCE,
        });
        // Otherwise a wait is under way already, whichever change it was begun for.
        if first {
            self.wait_for_displays();
        }
        if let Some(older) = overtaken {
            self.retired(older);
        }
        Ok(())
    }

    /// A master's order to have its output to `display` attached, or not, was refused at
    /// once. One to the contrary still waiting is not its last word all the same: carried
    /// out later, it would leave the output as it is no longer wanted.
    fn retire_contrary(&mut self, display: &str, attach: bool) {
        let contrary = |w: &WaitingOutput| {
            w.attach != attach
                && matches!(&w.then, OutputFor::Masters(orders)
                    if orders.iter().any(|o| o.display == display))
        };
        // The wait begun for it goes on, for the next change or for none
        // ([`Self::displays_free`]).
        while let Some(at) = self.waiting.iter().position(contrary) {
            if let Some(older) = self.waiting.remove(at) {
                self.retired(older);
            }
        }
    }

    /// `older`, no longer waiting, is answered: it is not carried out.
    fn retired(&mut self, older: WaitingOutput) {
        let why = "a newer request for that output took its place".to_owned();
        self.output_changed(older.then, older.connector, older.attach, Err(why));
    }

    /// Waits for the displays for the first change of [`Self::waiting`]
    /// ([`VcpEvent::DisplaysFree`]).
    fn wait_for_displays(&self) {
        let Some(until) = self.waiting.front().map(|w| w.until) else {
            return;
        };
        let (lock, events) = (self.display_lock.clone(), self.vcp_events.clone());
        tokio::spawn(async move {
            let free = tokio::time::timeout_at(until, lock.lock_owned()).await.ok();
            let _ = events.send(VcpEvent::DisplaysFree(free));
        });
    }

    /// The displays are free for the change that has waited longest, or its time is up.
    fn displays_free(&mut self, reservation: Option<Reserved>) {
        // Begun for a change overtaken since, the wait ended before that of the next one.
        let now = tokio::time::Instant::now();
        if reservation.is_none() && self.waiting.front().is_some_and(|w| w.until > now) {
            return self.wait_for_displays();
        }
        let Some(WaitingOutput {
            connector,
            attach,
            then,
            ..
        }) = self.waiting.pop_front()
        else {
            return;
        };
        // Things may have changed while it waited: the panel may show that output now.
        let unwanted = !attach
            && matches!(&then, OutputFor::Panel { monitor, source }
                if !self.world.hides(monitor, source));
        if !unwanted {
            let started = match reservation {
                None => Err(DISPLAYS_BUSY.to_owned()),
                Some(_) if self.reconciler.suspended() => {
                    Err("the desktop is suspended".to_owned())
                }
                Some(reservation) => {
                    self.start_output(reservation, &connector, attach, then.clone())
                }
            };
            if let Err(why) = started {
                self.output_changed(then, connector, attach, Err(why));
            }
        }
        self.wait_for_displays();
    }

    /// Starts the change of [`Self::change_local_output`], the displays reserved for it.
    fn start_output(
        &mut self,
        reservation: Reserved,
        connector: &str,
        attach: bool,
        then: OutputFor,
    ) -> Result<(), String> {
        use lbm_ipc::displays::Change;
        let change = if attach {
            Change::Attach
        } else {
            Change::Detach
        };
        let job = self.world.change_output_now(connector, change)?;
        let (moved, events, connector) = (
            self.moved.clone(),
            self.vcp_events.clone(),
            connector.to_owned(),
        );
        tokio::spawn(async move {
            let result = run_job(job).await.map(|_| ());
            // Even a failed tool may have partially changed the desktop.
            moved.say();
            // Before the loop hears of it: what it does next may change an output too.
            drop(reservation);
            let _ = events.send(VcpEvent::OutputChanged {
                then,
                connector,
                attach,
                result,
            });
        });
        Ok(())
    }

    /// How a change of this machine's output went, for what it was for.
    fn output_changed(
        &mut self,
        then: OutputFor,
        connector: String,
        attach: bool,
        result: Result<(), String>,
    ) {
        let verb = if attach { "attach" } else { "detach" };
        if attach && !matches!(then, OutputFor::Masters(_)) {
            let side = Side::Local {
                connector: connector.clone(),
            };
            self.returns.ended(&side, None, result.clone());
        }
        match then {
            OutputFor::Choice { attempt } => self.attach_ended(attempt, result),
            OutputFor::Panel { monitor, .. } => match result {
                Ok(()) => eprintln!("[lbm-agent] {monitor}: {connector} {verb}ed here"),
                Err(error) => {
                    eprintln!("[lbm-agent] {monitor}: cannot {verb} {connector}: {error}")
                }
            },
            OutputFor::Masters(orders) => {
                for Order {
                    from,
                    display,
                    request,
                } in orders
                {
                    match &result {
                        Ok(()) => {
                            eprintln!("[lbm-agent] {display} ({connector}) {verb}ed for {from}")
                        }
                        Err(error) => {
                            eprintln!("[lbm-agent] {from} asked to {verb} {display}: {error}")
                        }
                    }
                    if let Some(peers) = self.peers.as_mut() {
                        peers.output_set(&from, &display, attach, request, result.clone().err());
                    }
                }
            }
        }
    }

    /// The switch numbered `attempt` went well: the output of the machine left, when its
    /// panel detaches its hidden machines, goes — unless the panel was chosen again since.
    /// Found on the input wanted, the panel may still show a machine whose input is that
    /// one or is not known; written, it shows the machine whose input that is, should two
    /// have it. Those keep their outputs.
    fn detach_hidden(&mut self, attempt: u64, how: Left) {
        let Some(swap) = self.swaps.remove(&attempt) else {
            return;
        };
        if !self.input_failures.is_latest(&swap.monitor, attempt) {
            return;
        }
        self.world.choice_ended(&swap.monitor);
        self.shows.insert(swap.monitor.clone(), attempt);
        for left in swap.detach {
            let apart = self.world.inputs_apart(&swap.source, &left.source);
            let gone = match how {
                Left::Done => true,
                Left::Written => apart != Some(false),
                Left::Found => apart == Some(true),
            };
            if gone {
                self.hide(&swap.monitor, &left.source, left.side);
            } else {
                eprintln!(
                    "[lbm-agent] {}: {} is not detached: its input is not known to be another than that of {}",
                    swap.monitor, left.source, swap.source
                );
            }
        }
    }

    /// This machine's master asks for its output to `display` to be attached or detached.
    fn output_asked(&mut self, from: String, display: String, attach: bool, request: Option<u64>) {
        let then = OutputFor::Masters(vec![Order {
            from: from.clone(),
            display: display.clone(),
            request,
        }]);
        let started = if self.reconciler.suspended() {
            Err("the desktop is suspended".to_owned())
        } else {
            self.world
                .display_connector(&display)
                .and_then(|connector| self.change_local_output(&connector, attach, then))
        };
        // Started: answered once done. Not even started: answered now.
        if let Err(error) = started {
            eprintln!("[lbm-agent] {from} asked to change {display}: {error}");
            self.retire_contrary(&display, attach);
            if let Some(peers) = self.peers.as_mut() {
                peers.output_set(&from, &display, attach, request, Some(error));
            }
        }
    }

    /// A remote says how the `SetOutput` this machine sent it went.
    fn remote_output_set(
        &mut self,
        from: String,
        display: String,
        attach: bool,
        request: Option<u64>,
        error: Option<String>,
    ) {
        match &error {
            None => eprintln!(
                "[lbm-agent] {from} {}ed {display}",
                if attach { "attach" } else { "detach" }
            ),
            Some(error) => eprintln!("[lbm-agent] {from} could not change {display}: {error}"),
        }
        // Only the machine asked, about the output it was asked for, answers a choice.
        let asked = Side::Remote {
            machine_id: from,
            display,
        };
        if attach {
            let result = error.clone().map_or(Ok(()), Err);
            self.returns.ended(&asked, request, result);
        }
        if let Some(attempt) =
            request.filter(|r| attach && self.attaching.get(r).is_some_and(|a| a.side == asked))
        {
            self.attach_ended(attempt, error.map_or(Ok(()), Err));
        }
    }

    /// Plays the macro that shows `source` on `monitor`. A network remote taken by another
    /// command since the choice fails it: nothing is mixed into that command.
    fn play_source_macro(
        &mut self,
        monitor: &str,
        source: &str,
        brand: lbm_ipc::remote::Brand,
        m: lbm_ipc::remote::Macro,
        attempt: u64,
    ) {
        let free = self.remote.clone().and_then(|r| r.try_lock_owned().ok());
        let Some(mut remote) = free else {
            let busy = Err("a network remote is busy; try again when it finishes".to_owned());
            return self.macro_played(monitor, source, &m.name, attempt, busy);
        };
        eprintln!(
            "[lbm-agent] switching {monitor} to {source} with the remote macro \"{}\"",
            m.name
        );
        let (monitor, source, events) = (
            monitor.to_owned(),
            source.to_owned(),
            self.vcp_events.clone(),
        );
        tokio::spawn(async move {
            let command = lbm_ipc::remote::Command {
                brand,
                action: lbm_ipc::remote::Action::RunMacro { id: m.id },
            };
            let result = remote.execute(monitor.clone(), command).await.map(|_| ());
            drop(remote);
            let _ = events.send(VcpEvent::Played {
                monitor,
                source,
                name: m.name,
                attempt,
                result,
            });
        });
    }

    fn macro_played(
        &mut self,
        monitor: &str,
        source: &str,
        name: &str,
        attempt: u64,
        result: Result<(), String>,
    ) {
        if !self
            .input_failures
            .played(monitor, source, name, attempt, &result)
        {
            eprintln!("[lbm-agent] {monitor}: a macro overtaken by a newer choice went {result:?}");
            return;
        }
        match result {
            Ok(()) => {
                eprintln!("[lbm-agent] {monitor}: macro \"{name}\" played for {source}");
                self.detach_hidden(attempt, Left::Done);
            }
            Err(why) => {
                eprintln!("[lbm-agent] {monitor}: macro \"{name}\" for {source} failed: {why}");
                // A choice that only the macro could have made good is given up.
                self.give_up(monitor, source);
            }
        }
    }

    fn input_switched(&mut self, switch: InputSwitch, attempt: u64, outcome: Outcome) {
        let (monitor, value) = (&switch.monitor, switch.value);
        if !self.input_failures.switched(&switch, attempt, &outcome) {
            // The panel was chosen again since: this result is no longer the user's
            // choice, and acting on it could give the latest one up.
            eprintln!(
                "[lbm-agent] {monitor}: a switch overtaken by a newer choice went {outcome:?}"
            );
            return;
        }
        let request = Some(attempt);
        match outcome {
            Outcome::AlreadyShown => {
                eprintln!("[lbm-agent] {monitor} already shows input {value:#04x}");
                self.detach_hidden(attempt, Left::Found);
            }
            Outcome::Written => {
                eprintln!("[lbm-agent] {monitor} switched to input {value:#04x}");
                self.detach_hidden(attempt, Left::Written);
            }
            Outcome::Ask(ask, why) => {
                eprintln!(
                    "[lbm-agent] {monitor} cannot be switched from here ({why}): asking {}",
                    ask.machine_id
                );
                let sent = self
                    .peers
                    .as_mut()
                    .is_some_and(|p| p.select_input(&ask.machine_id, &ask.display, value, request));
                if !sent {
                    self.switch_given_up(&switch, &format!("{why}; the multi-PC mode is off"));
                } else if self.swaps.contains_key(&attempt) {
                    // Asleep or unlinked meanwhile: no answer comes, and the choice must
                    // not stay under way.
                    let events = self.vcp_events.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(SWITCH_PATIENCE).await;
                        let _ = events.send(VcpEvent::SwitchDue {
                            from: ask.machine_id,
                            display: ask.display,
                            value,
                            attempt,
                        });
                    });
                }
            }
            Outcome::Failed(why) => self.switch_given_up(&switch, &why),
        }
    }

    /// The remote asked to switch a panel for the choice numbered `attempt` had its time:
    /// as if it had said it could not, unless it answered.
    fn switch_due(&mut self, from: String, display: String, value: u16, attempt: u64) {
        if self.input_failures.awaits(&from, attempt) {
            let why = "the machine did not answer; it may be asleep or unlinked";
            self.remote_switched(from, display, value, Some(attempt), false, Some(why.into()));
        }
    }

    /// Nobody could switch the panel: said, and a choice that only the switch could
    /// have made good is given up.
    fn switch_given_up(&mut self, switch: &InputSwitch, why: &str) {
        eprintln!(
            "[lbm-agent] {} could not be switched to input {:#04x}: {why}",
            switch.monitor, switch.value
        );
        self.input_failures.failed(switch, why);
        self.abandon(switch);
    }

    /// A choice that only the switch could have made good is given up.
    fn abandon(&mut self, switch: &InputSwitch) {
        self.give_up(&switch.monitor, &switch.source);
    }

    /// This machine's master asks for one of its monitors to be switched.
    fn select_input(&mut self, from: String, display: String, value: u16, request: Option<u64>) {
        let target = match self.world.select_input_target(&display) {
            Ok(target) => target,
            Err(error) => {
                eprintln!("[lbm-agent] {from} asked to switch {display}: {error}");
                self.tell_master_switched(&from, &display, value, request, false, Some(error));
                return;
            }
        };
        let (ddc, bus, events) = (self.ddc.clone(), self.vcp.clone(), self.vcp_events.clone());
        tokio::spawn(async move {
            let mut service = bus.lock_owned().await;
            let result = input_switch::switch_locally(&*ddc, target, value).await;
            if let Some(service) = service.as_mut() {
                service.forget();
            }
            let _ = events.send(VcpEvent::Selected {
                from,
                display,
                value,
                request,
                result,
            });
        });
    }

    /// How a switch this machine's master asked for went: said, and told to the master,
    /// whose user is the one waiting on it.
    fn selected(
        &mut self,
        from: String,
        display: String,
        value: u16,
        request: Option<u64>,
        result: Result<bool, String>,
    ) {
        let wrote = result == Ok(true);
        let error = match result {
            Ok(true) => {
                eprintln!("[lbm-agent] {display} switched to input {value:#04x}");
                None
            }
            Ok(false) => {
                eprintln!("[lbm-agent] {display} already shows input {value:#04x}");
                None
            }
            Err(error) => {
                eprintln!(
                    "[lbm-agent] {display} could not be switched to input {value:#04x}: {error}"
                );
                Some(error)
            }
        };
        self.tell_master_switched(&from, &display, value, request, wrote, error);
    }

    fn tell_master_switched(
        &mut self,
        from: &str,
        display: &str,
        value: u16,
        request: Option<u64>,
        wrote: bool,
        error: Option<String>,
    ) {
        if let Some(peers) = &mut self.peers {
            peers.input_switched(from, display, value, request, wrote, error);
        }
    }

    /// What a remote of this machine answered about a switch this machine asked of it.
    fn remote_switched(
        &mut self,
        from: String,
        display: String,
        value: u16,
        request: Option<u64>,
        wrote: bool,
        error: Option<String>,
    ) {
        let failed = error.clone();
        // Of a machine not asked, or no more: nothing is detached for it.
        let awaited = request.filter(|r| self.input_failures.awaits(&from, *r));
        match self.input_failures.answered(&from, request, error) {
            Some(switch) => {
                eprintln!(
                    "[lbm-agent] {} could not be switched to input {value:#04x}: {from} could not either: {}",
                    switch.monitor,
                    failed.unwrap_or_default()
                );
                self.abandon(&switch);
            }
            None if failed.is_none() => {
                eprintln!("[lbm-agent] {from} switched {display} to input {value:#04x}");
                if let Some(attempt) = awaited {
                    let left = if wrote { Left::Written } else { Left::Found };
                    self.detach_hidden(attempt, left);
                }
            }
            None => {}
        }
    }

    /// What the multi-PC manager reports changed: a machine paired, linked, left, or —
    /// for a remote of this machine — reported its screens.
    ///
    /// The screens of the remotes of this machine are part of its layout: a remote
    /// linking, leaving or changing its screens is a display change, and goes the way
    /// of one — the debounce and the settle loop, then the rebuild, the profile of the
    /// new set of monitors, and the hook handed the result if the user wants it hooked.
    /// The same path as a local change, so that a link flapping is absorbed as a
    /// compositor's burst of notifications is.
    fn peers_changed(&mut self, state: crate::peers::PeersState) {
        let has_master = state.enabled
            && state.peers.iter().any(|p| {
                p.state == PeerState::Paired
                    && p.role == lbm_net::wire::Role::Master
                    && p.peer.connected
            });
        let master_linked = has_master && !self.has_master;
        let linked = state.linked();
        let moment = crate::input_sharing::moment(
            (self.multi_pc_on, &self.linked),
            (state.enabled, &linked),
        );
        self.multi_pc_on = state.enabled;
        self.peers_seen = Some(state.clone());
        // Their layout is no longer the agent's, or is again: no state they would build
        // another one from while it is not, and their requests refused with why
        // ([`OLDER_WINDOW`]).
        let now = self.snapshot();
        self.serve_older_windows(&now);
        // To every subscriber, those just given back included, which were told it with
        // their state ([`Self::restore_older_windows`]): twice is harmless.
        let event = api::peers_event(&state);
        self.subscribers.retain(|s| s.send(event.clone()));
        self.returns.linked(&linked);
        self.linked = linked;
        if let Some(why) = moment {
            self.look_for_input_sharing(why);
        }
        self.has_master = has_master;
        let named = |machine_id: &Option<String>| {
            machine_id
                .as_ref()
                .filter(|_| state.enabled)
                .map(|machine_id| {
                    state
                        .peers
                        .iter()
                        .find(|p| &p.peer.machine_id == machine_id)
                        .map_or_else(|| machine_id.clone(), |p| p.peer.name.clone())
                })
        };
        self.driven_machine = named(&state.driven);
        self.driven_by = named(&state.driven_by);
        self.injection_blocked = crate::peers::blocked_remotes(&state);
        self.pointer_locked = state.enabled && state.pointer_locked;
        self.pointer_lock = if state.enabled {
            state.pointer_lock_shortcut.clone()
        } else {
            String::new()
        };
        self.tell_pointer_lock();
        self.drivable = if state.enabled {
            state.drivable.clone()
        } else {
            Vec::new()
        };
        self.tell_drivable();
        self.selection_seen = Some((
            state.selection,
            state.selected_remote.clone().filter(|_| state.enabled),
        ));
        self.drives_all_seen = state.enabled && state.drives_all;
        if self.world.set_remote_screens(state.remote_screens()) {
            eprintln!("[lbm-agent] the remote machines' screens changed");
            self.handle(Input::DisplayChanged);
        }
        self.tell_peers_the_hook_zones();
        // A master that links needs what selects this machine on its panels, which a
        // machine without a master does not read — and what its screens show.
        if master_linked {
            self.read_inputs();
            self.read_wallpapers();
        }
        self.watch_wallpapers();
    }

    /// Holds a watch on the desktop's wallpapers exactly while a master is linked: the
    /// only one who would see a change. Taken down with the last master, and with the
    /// mode — `has_master` is false then.
    fn watch_wallpapers(&mut self) {
        if !self.has_master {
            if self.wallpaper_watch.take().is_some() {
                eprintln!(
                    "[lbm-agent] multi-PC: no master left: the wallpapers are no longer watched"
                );
            }
        } else if self.wallpaper_watch.is_none() {
            self.wallpaper_watch = self.desktop.watch(self.wallpaper_changes.clone());
            if self.wallpaper_watch.is_some() {
                eprintln!("[lbm-agent] multi-PC: watching the wallpapers for the master");
            }
        }
    }

    /// Whether zones leading to `hosts` may be handed to the hook now: only if they lead to
    /// no machine but the selected remote, as the agent last heard of it. The layout is
    /// rebuilt for a new choice only after the display-change debounce; a `Load` of the
    /// layout built for the previous one (a user's Start, the watchdog) meanwhile would
    /// put that remote's zones back under a connection relaying to another. The rebuild
    /// that is on its way sends the right ones.
    fn zones_fit(&self, hosts: &std::collections::BTreeSet<String>) -> bool {
        // Every linked remote is driven: the batches name their machine, and the hook
        // walls every one it is not told of (`Command::Drivable`).
        if self.drives_all_seen {
            return true;
        }
        let selected = self
            .selection_seen
            .as_ref()
            .and_then(|(_, selected)| selected.as_ref());
        hosts.iter().all(|host| Some(host) == selected)
    }

    /// Tells the multi-PC manager whether the hook's zones are fit for the selected remote
    /// (`peers::Service::hook_ready`): every zone it holds and every one on its way leads
    /// to no other machine. Until then the manager keeps no connection to the hook's input
    /// endpoint, and the borders to the other machines are walls.
    fn tell_peers_the_hook_zones(&mut self) {
        let ready = self.selection_seen.as_ref().and_then(|(selection, _)| {
            let fit = self.hook_zones.holds().is_some_and(|h| self.zones_fit(h))
                && self.hook_zones.in_flight().all(|h| self.zones_fit(h));
            fit.then_some(*selection)
        });
        if self.told_hook_ready == Some(ready) {
            return;
        }
        if let Some(peers) = &mut self.peers {
            peers.hook_ready(ready);
            self.told_hook_ready = Some(ready);
        }
    }

    /// The zones the hook holds are unknown from now on (a new connection, or none).
    fn hook_zones_unknown(&mut self) {
        self.hook_zones.unknown();
        self.tell_peers_the_hook_zones();
    }

    /// Reads what this machine's screens show and hands it, drawn small, to the masters
    /// it is a remote of (docs/multi-pc.md, "Wallpapers"). Away from the loop: the
    /// desktop can take its time and the drawing is work. Asked after a rebuild — a
    /// display event —, when a master links, and when the desktop says its wallpapers
    /// changed (`wallpaper_watch`); never on a timer, so on a desktop that cannot say, a
    /// wallpaper changed with no display event reaches the master at the next one.
    ///
    /// Only while a master is linked: a machine nobody watches reads nothing.
    fn read_wallpapers(&mut self) {
        if !self.has_master {
            return;
        }
        let Some(sink) = self.peers.as_ref().and_then(|p| p.wallpaper_sink()) else {
            return;
        };
        let displays = self.world.peer_displays();
        let desktop = self.desktop.clone();
        use std::sync::atomic::Ordering;
        let generation = self.wallpaper_reads.clone();
        let expected = generation.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::spawn(async move {
            let shown = match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                desktop.shown(),
            )
            .await
            {
                Ok(Ok(shown)) => shown,
                Ok(Err(error)) => {
                    eprintln!("[lbm-agent] multi-PC: the wallpapers cannot be read: {error}");
                    return;
                }
                Err(_) => {
                    eprintln!("[lbm-agent] multi-PC: the desktop did not say what it shows");
                    return;
                }
            };
            let drawn = tokio::task::spawn_blocking(move || {
                crate::peers::wallpapers::thumbnails(&displays, &shown)
            })
            .await;
            // A newer read is under way, or done: this one is about screens that were.
            if generation.load(Ordering::SeqCst) != expected {
                return;
            }
            match drawn {
                Ok(wallpapers) => sink.send(wallpapers),
                Err(error) => eprintln!("[lbm-agent] multi-PC: drawing the wallpapers: {error}"),
            }
        });
    }

    /// A frontend's connection ended.
    ///
    /// **A live preview belongs to the connection that asked for it.** It is a `Load`
    /// *and* a `Run`, so a frontend that goes away without ending it — killed, crashed,
    /// its machine asleep — would otherwise leave the engine driving an arrangement
    /// nobody saved and nothing on screen to stop it. A clean exit sends `EndPreview` and
    /// this finds nothing left to do; this is for every other way of leaving.
    ///
    /// Only the owner's departure counts. Another frontend closing its window, or the
    /// tray reconnecting, must not end somebody else's preview.
    fn left(&mut self, client: &api::Client) {
        self.subscribers.retain(|s| !s.is(client));
        self.older_windows.retain(|w| !w.is(client));
        self.older_held.retain(|w| !w.is(client));
        let machines: Vec<String> = self
            .overlay_owners
            .iter()
            .filter(|(_, owner)| owner.is(client))
            .map(|(machine_id, _)| machine_id.clone())
            .collect();
        if !machines.is_empty() {
            eprintln!(
                "[lbm-agent] the frontend showing rulers has gone: taking them down on the remotes"
            );
        }
        for machine_id in machines {
            self.overlay_owners.remove(&machine_id);
            if let Some(peers) = &mut self.peers {
                peers.overlay(&machine_id, Vec::new(), false);
            }
        }
        if self.previewing_for.as_ref().is_some_and(|o| o.is(client)) {
            eprintln!("[lbm-agent] the frontend previewing has gone: ending the preview");
            self.previewing_for = None;
            self.handle(Input::EndPreview);
        }
    }

    /// Applies a frontend's edit to the current layout.
    fn edit(
        &mut self,
        layout_id: Option<&str>,
        document: &lbm_store::LayoutDocument,
    ) -> Result<(), String> {
        let layout_id = layout_id.ok_or("a document comes with the LayoutId it edits")?;
        self.world.edit(layout_id, document)
    }

    /// Saved settings are rendered in a worker, including after layout Save/rebuild.
    fn repaint_desktop(&mut self) {
        let Some(job) = self.world.saved_wallpaper_job() else {
            let screens = self.world.wallpaper();
            self.paint_desktop(screens);
            return;
        };
        use std::sync::atomic::Ordering;
        let generation = self.wallpaper_generation.clone();
        let expected = generation.fetch_add(1, Ordering::SeqCst) + 1;
        let lock = self.wallpaper_lock.clone();
        let desktop = self.desktop.clone();
        tokio::spawn(async move {
            let _guard = lock.lock().await;
            if generation.load(Ordering::SeqCst) != expected {
                return;
            }
            let cache = job.images.clone();
            let store = job.store.clone();
            let prepared = tokio::task::spawn_blocking(move || {
                crate::wallpaper_job::screens(&job.layout, &job.settings, &job.images)
            })
            .await;
            match prepared {
                Ok(Ok(screens)) if generation.load(Ordering::SeqCst) == expected => {
                    if desktop.apply(screens).await.is_ok() {
                        crate::wallpaper_cache::cleanup(cache, store, desktop).await;
                    }
                }
                Ok(Err(error)) => eprintln!("[lbm-agent] wallpaper: {error}"),
                Err(error) => eprintln!("[lbm-agent] wallpaper worker: {error}"),
                _ => {}
            }
        });
    }

    /// Serialize background repainting with editor applications; obsolete work is skipped.
    ///
    /// The call reaches the desktop environment, which can take its time (or hang), so it
    /// goes to a task of its own: nothing the agent does may wait on a wallpaper. Nothing
    /// waits for the answer either — a desktop that refused is a background that stayed
    /// as it was, and the next apply tries again.
    fn paint_desktop(&mut self, screens: Vec<crate::desktop::ScreenWallpaper>) {
        let generation = self.wallpaper_generation.clone();
        let expected = generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if screens.is_empty() {
            return;
        }
        let pending = match crate::wallpaper_cache::pin(&screens) {
            Ok(pending) => pending,
            Err(e) => {
                eprintln!("[lbm-agent] wallpaper: {e}");
                return;
            }
        };
        let lock = self.wallpaper_lock.clone();
        let desktop = self.desktop.clone();
        tokio::spawn(async move {
            let _pending = pending;
            let _guard = lock.lock().await;
            if generation.load(std::sync::atomic::Ordering::SeqCst) != expected {
                return;
            }
            let _ = desktop.apply(screens).await;
        });
    }

    /// Tells the hook whether it belongs to this agent, when that is known and is not
    /// what it was last told.
    ///
    /// Sent on every connection rather than carried by the layout: a hook this agent
    /// has just taken over from another one holds whatever that other one asked for,
    /// and a hook that outlives an agent (D5) must not inherit a binding to a process
    /// that is gone. The cache is cleared on connecting, so "not what it was told" is
    /// always true for a hook that has not been told yet.
    /// Hands the hook the list it stands aside for, when it is known and is not what it
    /// was last handed.
    ///
    /// The decision stays in the hook: it is the only one that can ask who is in front
    /// at the instant it is about to grab, and asking then is what fixed #541. What
    /// moves here is only the list, which the agent owns because the agent is what
    /// writes `Excluded.txt` and what the user edits it through.
    ///
    /// Sent before any layout, so the first `Run` of a connection is decided against
    /// the user's list and not against an empty one.
    /// Some options travel inside the layout the hook holds (the touchscreen ones), and
    /// so does which machine a shared panel shows: a running engine only gets them with
    /// a new Load. Nothing is sent when the zones did not change, and a stopped engine
    /// picks them up at its next Start.
    fn reload_changed_zones(&mut self) {
        if !matches!(
            self.reconciler.engine(),
            EngineState::Running | EngineState::Paused
        ) {
            return;
        }
        let changed = self
            .world
            .zones()
            .is_some_and(|(zones, _)| self.on_the_wire.as_ref() != Some(&zones));
        if changed {
            self.apply(Effect::Preview);
        }
    }

    fn tell_excluded(&mut self) {
        let Some(excluded) = self.world.excluded() else {
            return;
        };
        if self.excluded.as_ref() == Some(&excluded) {
            return;
        }
        eprintln!("[lbm-agent] -> Excluded ({} entries)", excluded.len());
        self.hook.send(protocol::frame(&[Command::Excluded {
            processes: excluded.clone(),
        }]));
        self.excluded = Some(excluded);
    }

    /// The desktop, for a hook that has had no `Load` carrying it — a stopped engine
    /// on a machine another one drives: its injector places the remote pointer on
    /// this desktop, and without one injects no pointer at all. Arms nothing.
    fn tell_desktop(&mut self) {
        // An enabled layout is on its way to the hook with its desktop (`Load`).
        if self.world.layout().is_some_and(|l| l.enabled) {
            return;
        }
        let Some(desktop) = self.world.desktop() else {
            return;
        };
        if self.desktop_told == Some(desktop) {
            return;
        }
        eprintln!(
            "[lbm-agent] -> Desktop ({},{} {}x{})",
            desktop.left, desktop.top, desktop.width, desktop.height
        );
        self.hook
            .send(protocol::frame(&[Command::Desktop { desktop }]));
        self.desktop_told = Some(desktop);
    }

    fn tell_binding(&mut self) {
        let Some(bound) = self.world.bound_to_agent() else {
            return;
        };
        if self.bound == Some(bound) {
            return;
        }
        eprintln!("[lbm-agent] -> BindToAgent({bound})");
        self.hook
            .send(protocol::frame(&[Command::BindToAgent { bound }]));
        self.bound = Some(bound);
    }

    /// Tells the hook the pointer lock's shortcut, when it is not what it was last told.
    /// A hook told nothing watches for none, so none is not said to a new one.
    fn tell_pointer_lock(&mut self) {
        if !self.hook_connected
            || self.pointer_lock_sent.as_deref().unwrap_or("") == self.pointer_lock
        {
            return;
        }
        eprintln!("[lbm-agent] -> PointerLock({:?})", self.pointer_lock);
        self.hook.send(protocol::frame(&[Command::PointerLock {
            shortcut: self.pointer_lock.clone(),
        }]));
        self.pointer_lock_sent = Some(self.pointer_lock.clone());
    }

    /// Tells a hook that names the machine of every crossing which remotes it may drive
    /// (`Command::Drivable`), when it is not what it was last told. Said to every such
    /// hook after its greeting — the hook forgets it at every `Hello` — and again at
    /// every change; never to a hook that would not read it.
    fn tell_drivable(&mut self) {
        if !self.hook_greeted
            || !self.hook_names_hosts
            || self.drivable_sent.as_ref() == Some(&self.drivable)
        {
            return;
        }
        eprintln!("[lbm-agent] -> Drivable({:?})", self.drivable);
        self.hook.send(protocol::frame(&[Command::Drivable {
            hosts: self.drivable.clone(),
        }]));
        self.drivable_sent = Some(self.drivable.clone());
    }

    /// The hook locked the pointer or let it go — or is down, which lets it go.
    fn hook_locked(&mut self, locked: bool) {
        if let Some(peers) = &mut self.peers {
            peers.hook_locked(locked);
        }
    }

    fn tell_shortcut(&mut self) {
        if !cfg!(windows) {
            return;
        }
        let Some(shortcut) = self.world.rescue_shortcut() else {
            return;
        };
        if shortcut.trim().is_empty() || self.shortcut.as_ref() == Some(&shortcut) {
            return;
        }
        self.hook.send(protocol::frame(&[Command::Shortcut {
            text: shortcut.clone(),
        }]));
        self.shortcut = Some(shortcut);
        // The hook starts over on it, and says so only if it fails again.
        self.shortcut_unavailable = None;
    }

    /// Forwards what the hook said to the subscribers (see [`api`]).
    fn forward(&mut self, name: &str, payload: &str) {
        if self.subscribers.is_empty() {
            return;
        }
        let event = api::hook_event(name, payload);
        self.subscribers.retain(|s| s.send(event.clone()));
    }

    /// Launches a hook when none answers (D5); without one, the agent waits for a hook.
    pub fn with_launcher(mut self, launcher: HookLauncher) -> Self {
        self.launcher = Some(launcher);
        self
    }

    pub fn world(&self) -> &W {
        &self.world
    }

    /// The agent's way out (C#: QuitAsync), for the tray's Quit and for a termination
    /// signal alike: the hook is told to leave — it releases what it holds — and the
    /// outputs the engine gapped go back where they were. The run loop then flushes the
    /// Quit to the hook and returns.
    fn quit(&mut self, why: &str) {
        eprintln!("[lbm-agent] -> Quit ({why})");
        // A Start still waiting is not sent, and its prologue gaps nothing, after it.
        self.start_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.hook.send(protocol::frame(&[Command::Quit]));
        // The engine's epilogue, as a Stop has it, is decided by the loop on its way
        // out, once the display work under way is over (`leave`).
        self.quitting = true;
    }

    /// The last of a run that quits. The Quit reaches the hook; the outputs the engine
    /// gapped go back, decided once the display work under way is over (a prologue
    /// still running would otherwise gap after the decision); the other machines are
    /// told. Bounded as a whole, so that a KScreen that no longer answers cannot hold
    /// the exit past what a launcher waits for a SIGTERM.
    async fn leave(&mut self) {
        let deadline = tokio::time::Instant::now() + self.quit_deadline;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), self.hook.flush()).await;
        let lock = self.display_lock.clone();
        match tokio::time::timeout_at(deadline, lock.lock_owned()).await {
            Ok(_reserved) => {
                if let Some(job) = self.world.restore_after_engine() {
                    // On a thread of its own, not `spawn_blocking`: the runtime waits for
                    // its blocking tasks when it goes, and a restoration retrying against
                    // a KScreen that no longer answers would hold the exit past the
                    // deadline (#859 review). Past it, the process ends under it.
                    let (done, finished) = tokio::sync::oneshot::channel();
                    let spawned = std::thread::Builder::new()
                        .name("lbm-restore-outputs".into())
                        .spawn(move || {
                            let _ = done.send(job());
                        });
                    match spawned {
                        Ok(_) => {
                            if tokio::time::timeout_at(deadline, finished).await.is_err() {
                                eprintln!("[lbm-agent] the outputs could not be put back in time");
                            }
                        }
                        Err(error) => {
                            eprintln!("[lbm-agent] the outputs could not be put back: {error}")
                        }
                    }
                }
            }
            Err(_) => eprintln!("[lbm-agent] the displays stayed busy: outputs not put back"),
        }
        // The other machines are told rather than left to notice the silence.
        if let Some(peers) = &mut self.peers {
            peers.stop().await;
        }
    }

    /// Boots (the first layout), then handles inputs until the hook connection and
    /// every input source are gone, or until it quits. A completed `shutdown` takes the
    /// same way out as the tray's Quit (`quit`): the Quit is flushed to the
    /// hook and the peers are stopped before it returns.
    pub async fn run(
        &mut self,
        mut signals: crate::hook::HookSignals,
        mut inputs: UnboundedReceiver<Input>,
        shutdown: impl Future<Output = ()>,
    ) {
        // A previous run died with the outputs gapped: put them back before anything is
        // built on top (C#: LinuxDisplayController's constructor).
        // Off the event loop, on the positions as they are then (#849 review).
        if let Some(job) = self.world.recover_stale() {
            let moved = self.moved.clone();
            let lock = self.display_lock.clone();
            tokio::spawn(async move {
                let _reserved = lock.lock_owned().await;
                if tokio::task::spawn_blocking(job).await.unwrap_or(false) {
                    // Run, not necessarily confirmed: the guard says when the outputs
                    // did not come back, and keeps its journal then (#867 review).
                    eprintln!(
                        "[lbm-agent] asked KScreen to put back the outputs a previous run left gapped"
                    );
                    moved.say();
                }
            });
        }
        self.handle(Input::Boot);
        tokio::pin!(shutdown);
        let mut calls = self.calls.take();
        let mut sleep = self.sleep.take();
        let mut peer_notices = self.peers.as_mut().and_then(|p| p.take_notices());
        let mut vcp_events = self.vcp_events_rx.take();
        let mut wallpaper_changes = self.wallpaper_changes_rx.take();
        let mut sharing_ended = self.sharing_exits.as_mut().and_then(|e| e.take_events());
        let mut service_offers = self.service_offers.take();
        let mut freshened = self.freshened_rx.take();
        let mut started = self.started_rx.take();
        let mut commits = self.commits_rx.take();
        // The events of one wallpaper change, read once. No event, no deadline.
        let mut wallpaper_burst = crate::wallpaper_watch::Burst::default();
        loop {
            self.publish();
            if self.quitting {
                // What is queued for the loop may hold the displays (a probe back, a
                // Start ready, a commit, an output's change that waited): dropped with its
                // reservation, and anything sent later is dropped at the send.
                drop((
                    freshened.take(),
                    started.take(),
                    commits.take(),
                    vcp_events.take(),
                ));
                self.leave().await;
                return;
            }
            let input = tokio::select! {
                // SIGINT/SIGTERM take the tray's way out: returning straight away would
                // leave the outputs gapped and the hook holding whatever it held. The
                // next turn sees `quitting` and leaves before polling this again.
                _ = &mut shutdown => {
                    self.quit("a termination signal");
                    continue;
                },
                call = async {
                    match &mut calls {
                        Some(calls) => calls.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match call {
                        Some(call) => self.call(call),
                        // The endpoint is gone: serve no more, but keep running.
                        None => calls = None,
                    }
                    continue;
                },
                back = async {
                    match &mut freshened {
                        Some(back) => back.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match back {
                        Some((call, report, reserved)) => self.freshened(call, report, reserved),
                        None => freshened = None,
                    }
                    continue;
                },
                back = async {
                    match &mut started {
                        Some(back) => back.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match back {
                        Some(started) => self.started(started),
                        None => started = None,
                    }
                    continue;
                },
                back = async {
                    match &mut commits {
                        Some(back) => back.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match back {
                        Some(commit) => self.commit(commit),
                        None => commits = None,
                    }
                    continue;
                },
                signal = async {
                    match &mut sleep {
                        Some(sleep) => sleep.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match signal {
                        Some(SleepSignal::Starting(done)) => {
                            self.sleep_starting().await;
                            let _ = done.send(());
                        }
                        Some(SleepSignal::Ended) => {
                            eprintln!("[lbm-agent] the system woke up");
                            self.handle(Input::Hook(HookEvent::Resumed));
                        }
                        None => sleep = None,
                    }
                    continue;
                },
                offer = async {
                    match &mut service_offers {
                        Some(offers) => offers.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match offer {
                        Some(()) => {
                            if let Some(peers) = &mut self.peers {
                                peers.set_secure_input(crate::service_offer::read());
                            }
                        }
                        None => service_offers = None,
                    }
                    continue;
                },
                notice = async {
                    match &mut peer_notices {
                        Some(notices) => notices.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match notice {
                        Some(Notice::Peers(state)) => self.peers_changed(state),
                        Some(Notice::SelectInput { from, display, value, request }) => {
                            self.select_input(from, display, value, request)
                        }
                        Some(Notice::InputSwitched { from, display, value, request, wrote, error }) => {
                            self.remote_switched(from, display, value, request, wrote, error)
                        }
                        Some(Notice::SetOutput { from, display, attach, request }) => {
                            self.output_asked(from, display, attach, request)
                        }
                        Some(Notice::OutputSet { from, display, attach, request, error }) => {
                            self.remote_output_set(from, display, attach, request, error)
                        }
                        Some(Notice::OverlayInput { from, input }) => {
                            self.peer_overlay_input(&from, &input)
                        }
                        None => peer_notices = None,
                    }
                    continue;
                },
                event = async {
                    match &mut vcp_events {
                        Some(events) => events.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match event {
                        Some(VcpEvent::Read { rebuild, results }) => {
                            self.inputs_read(rebuild, results)
                        }
                        Some(VcpEvent::Switched { switch, attempt, outcome }) => {
                            self.input_switched(*switch, attempt, outcome)
                        }
                        Some(VcpEvent::OutputChanged { then, connector, attach, result }) => {
                            self.output_changed(then, connector, attach, result)
                        }
                        Some(VcpEvent::DisplaysFree(free)) => self.displays_free(free),
                        Some(VcpEvent::AttachDue { attempt }) => self.attach_due(attempt),
                        Some(VcpEvent::ReturnDue { number }) => self.return_due(number),
                        Some(VcpEvent::SwitchDue { from, display, value, attempt }) => {
                            self.switch_due(from, display, value, attempt)
                        }
                        Some(VcpEvent::Played { monitor, source, name, attempt, result }) => {
                            self.macro_played(&monitor, &source, &name, attempt, result)
                        }
                        Some(VcpEvent::Selected { from, display, value, request, result }) => {
                            self.selected(from, display, value, request, result)
                        }
                        // The loop publishes what changed.
                        Some(VcpEvent::RemoteDone) => {}
                        None => vcp_events = None,
                    }
                    continue;
                },
                pid = async {
                    match &mut sharing_ended {
                        Some(ended) => ended.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match pid {
                        Some(pid) => self.input_sharing_ended(pid),
                        None => sharing_ended = None,
                    }
                    continue;
                },
                change = async {
                    match &mut wallpaper_changes {
                        Some(changes) => changes.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match change {
                        // What a watch said before it was let go of is nobody's any more.
                        Some(()) if self.wallpaper_watch.is_some() => {
                            wallpaper_burst.event(tokio::time::Instant::now())
                        }
                        Some(()) => {}
                        None => wallpaper_changes = None,
                    }
                    continue;
                },
                _ = async {
                    match wallpaper_burst.due() {
                        Some(due) => tokio::time::sleep_until(due).await,
                        None => std::future::pending().await,
                    }
                } => {
                    wallpaper_burst.clear();
                    self.read_wallpapers();
                    continue;
                },
                signal = signals.recv() => match signal {
                    Some(HookSignal::Connected) => {
                        eprintln!("[lbm-agent] hook connected");
                        self.forward("Connected", "");
                        self.hook_connected = true;
                        // A hook repeats this to whoever starts listening to it.
                        self.shortcut_unavailable = None;
                        self.input_backend = None;
                        self.on_the_wire = None;
                        self.bound = None;
                        self.pointer_lock_sent = None;
                        self.drivable_sent = None;
                        self.excluded = None;
                        self.desktop_told = None;
                        self.hook_greeted = false;
                        self.hook_zones_unknown();
                        if let Some(launcher) = &mut self.launcher {
                            launcher.on_connected();
                        }
                        Input::Hook(HookEvent::Connected)
                    }
                    Some(HookSignal::Greeted {
                        layout,
                        reads_locks,
                        names_hosts,
                    }) => {
                        // What a master's input relayed to it may carry, and whether
                        // it can drive several remotes.
                        self.hook_names_hosts = names_hosts;
                        if let Some(peers) = &mut self.peers {
                            peers.hook_reads_locks(reads_locks);
                            peers.hook_names_hosts(names_hosts);
                        }
                        eprintln!(
                            "[lbm-agent] hook greeting: layout {}",
                            if layout.is_empty() { "none" } else { &layout }
                        );
                        // Now that it has said it is one of ours, say what we want of
                        // it — before any layout, so a hook told to be bound is bound
                        // for the whole of this connection and not only once it runs.
                        self.tell_binding();
                        self.tell_excluded();
                        self.hook_greeted = true;
                        self.tell_desktop();
                        self.tell_pointer_lock();
                        self.tell_drivable();
                        self.hook_greeted_with(&layout);
                        Input::Hook(HookEvent::Greeted(layout))
                    }
                    Some(HookSignal::Message(message)) => {
                        // C#: EventTrace.
                        eprintln!("[lbm-agent] hook: {}", message.name());
                        match &message {
                            Event::ShortcutUnavailable { shortcut } => {
                                self.shortcut_unavailable = Some(shortcut.clone());
                            }
                            Event::ShortcutAvailable { shortcut }
                                if self.shortcut_unavailable.as_ref() == Some(shortcut) =>
                            {
                                self.shortcut_unavailable = None;
                            }
                            // The answer to the Load it names; one this agent does not
                            // count leaves the hook holding what it cannot name.
                            Event::Loaded { id, .. } => {
                                self.hook_zones.loaded(*id);
                                self.tell_peers_the_hook_zones();
                            }
                            // A document the hook could not read: it keeps what it held.
                            Event::LoadFailed { id } => {
                                self.hook_zones.load_failed(*id);
                                self.tell_peers_the_hook_zones();
                            }
                            Event::InputBackend { backend } => {
                                self.input_backend = Some(*backend);
                            }
                            Event::PointerLocked { locked } => self.hook_locked(*locked),
                            Event::InjectionBlocked { block } => {
                                if let Some(peers) = &mut self.peers {
                                    peers.injection_blocked(block.clone());
                                }
                            }
                            // The hook's routing went down, and its lock with it.
                            Event::Stopped | Event::Paused | Event::Suspended => {
                                self.hook_locked(false);
                            }
                            _ => {}
                        }
                        self.forward(message.name(), &message.payload());
                        Input::Hook(hook_event(message))
                    }
                    // C#: the client synthesizes Dead when the connection drops.
                    Some(HookSignal::Lost) => {
                        eprintln!("[lbm-agent] hook connection lost");
                        self.forward("Dead", "");
                        self.hook_connected = false;
                        self.hook_greeted = false;
                        self.shortcut_unavailable = None;
                        // This hook's backend died with it; the next one says its own.
                        self.input_backend = None;
                        self.on_the_wire = None;
                        self.pointer_lock_sent = None;
                        self.drivable_sent = None;
                        self.hook_names_hosts = false;
                        self.hook_locked(false);
                        // The next hook says again what it reads, and what it cannot
                        // inject: this one's word died with it.
                        if let Some(peers) = &mut self.peers {
                            peers.hook_reads_locks(false);
                            peers.hook_names_hosts(false);
                            peers.injection_blocked(None);
                        }
                        self.hook_zones_unknown();
                        Input::Hook(HookEvent::Dead)
                    }
                    Some(HookSignal::Unreachable) => {
                        self.unreachable();
                        continue;
                    }
                    None => return,
                },
                input = inputs.recv() => match input {
                    Some(input) => input,
                    None => return,
                },
            };
            self.handle(input);
        }
    }

    /// What a hook that just greeted this agent holds: nothing, the zones this agent would
    /// hand it now (the same document, by its fingerprint), or a layout it cannot name —
    /// one a previous life of the agent sent, perhaps with a remote's zones that are not
    /// the selected one's. That one is unknown, and fit for nothing until replaced.
    fn hook_greeted_with(&mut self, layout: &str) {
        let holds = if layout.is_empty() {
            Some(Default::default())
        } else {
            self.world
                .zones()
                .filter(|(zones, _)| protocol::fingerprint(zones) == layout)
                .map(|(zones, _)| zone_hosts(&zones))
        };
        self.hook_zones.greeted(holds);
        self.tell_peers_the_hook_zones();
    }

    /// No hook answers: launch one, if this agent launches hooks.
    fn unreachable(&mut self) {
        let Some(launcher) = &mut self.launcher else {
            eprintln!("[lbm-agent] no hook answers");
            return;
        };
        match launcher.on_unreachable(std::time::Instant::now()) {
            Launch::Started(pid) => {
                eprintln!(
                    "[lbm-agent] started {} ({pid})",
                    launcher.program().display()
                )
            }
            Launch::Starting => eprintln!("[lbm-agent] the hook started is not answering yet"),
            Launch::AlreadyRunning => {
                eprintln!("[lbm-agent] a hook runs but does not answer at the endpoint")
            }
            Launch::Waiting => {}
            Launch::Failed(error) => eprintln!(
                "[lbm-agent] could not start {}: {error}",
                launcher.program().display()
            ),
        }
    }

    /// One input through the reconciler, then its effects.
    pub fn handle(&mut self, input: Input) {
        let rebuilds = self.reconciler.rebuild_count();
        let was_up_to_date = self.reconciler.up_to_date();
        let effects = self.reconciler.handle(input, &mut self.world);
        for effect in effects {
            self.apply(effect);
        }
        // After the effects: a Load among them has told the hook already.
        if self.hook_connected && self.hook_greeted {
            self.tell_desktop();
        }
        // Every rebuild is this machine's display change, decided by the reconciler:
        // the masters it is a remote of hear of it from here, with no watcher of its own.
        if self.reconciler.rebuild_count() != rebuilds {
            self.tell_peers_the_displays();
            // The panels' inputs as they are after this display change; what is read
            // only ever reaches the layout and the masters, never a monitor.
            self.read_inputs();
            self.read_wallpapers();
        }
        // After the screens themselves: told they are up to date, a master believes them.
        let up_to_date = self.reconciler.up_to_date();
        if up_to_date != was_up_to_date {
            if let Some(peers) = &mut self.peers {
                peers.displays_stale(!up_to_date);
            }
        }
    }

    /// Whether `zones` may be handed to the hook ([`Agent::zones_fit`]), and if so, the
    /// id their `Load` goes with: they count as on their way until the hook answers it.
    fn loading(&mut self, zones: &str) -> Option<u64> {
        let hosts = zone_hosts(zones);
        if !self.zones_fit(&hosts) {
            eprintln!(
                "[lbm-agent] the layout still leads to a machine no longer selected: \
                 the rebuild on its way is sent instead"
            );
            return None;
        }
        let id = self.hook_zones.sending(hosts);
        self.tell_peers_the_hook_zones();
        Some(id)
    }

    /// The current layout's zones to the hook: loaded, and run unless foreign (simulated:
    /// loaded, never run). The zones of now, never those of the moment the Start was
    /// decided.
    fn load_and_run(&mut self) {
        let Some((zones, foreign)) = self.world.zones() else {
            return;
        };
        let Some(id) = self.loading(&zones) else {
            return;
        };
        let load = Command::Load {
            zones: zones.clone(),
            desktop: self.world.desktop(),
            id: Some(id),
        };
        if let Command::Load { desktop, .. } = &load {
            self.desktop_told = *desktop;
        }
        let frame = if foreign {
            protocol::frame(&[load])
        } else {
            protocol::frame(&[load, Command::Run])
        };
        eprintln!(
            "[lbm-agent] -> {} ({} zones)",
            if foreign { "Load" } else { "Load+Run" },
            zones.matches("<Zone ").count()
        );
        self.hook.send(frame);
        self.on_the_wire = Some(zones);
    }

    /// A Start back from waiting for the displays: sent unless a Start or a Stop came
    /// since, the display went off, or a display change was made meanwhile — then the
    /// zones are of a desktop that is going away, and the rebuild that change brings
    /// starts the engine again (#849 review). The displays are kept for it until then.
    fn started(&mut self, started: Started) {
        let Started {
            generation,
            moves,
            reserved,
        } = started;
        use std::sync::atomic::Ordering::SeqCst;
        if generation == self.start_generation.load(SeqCst)
            && moves == self.moved.count.load(SeqCst)
            && !self.reconciler.suspended()
        {
            self.load_and_run();
        }
        drop(reserved);
    }

    /// A topology change checked off the event loop: saved and adopted here, then
    /// carried out off it.
    ///
    /// Refused when the layout was made again since it was asked for; made again on the
    /// layout as it is, so what was saved meanwhile stays; put back when the placements
    /// are refused in the end (#849 review).
    fn commit(&mut self, committing: Committing) {
        let commit = match committing {
            Committing::Commit(commit) => commit,
            Committing::RollBack(previous) => return self.world.roll_back_topology(previous),
        };
        let Commit {
            layout_id,
            document,
            revision,
            apply,
            reserved,
            id,
            client,
            changed,
        } = commit;
        if revision != self.reconciler.rebuild_count() {
            client.send(api::answer(
                id,
                Err("the displays changed; reload the layout before applying".into()),
            ));
            return;
        }
        let previous = match self.world.commit_topology(&layout_id, &document) {
            Ok(previous) => previous,
            Err(error) => {
                client.send(api::answer(id, Err(error)));
                return;
            }
        };
        let back = self.commits.clone();
        tokio::spawn(async move {
            let _reserved = reserved;
            let result = run_job(apply).await;
            if result.is_err() {
                let _ = back.send(Committing::RollBack(previous));
            }
            topology_answered(id, &client, result, false, changed);
        });
    }

    fn apply(&mut self, effect: Effect) {
        match effect {
            Effect::Start => {
                self.look_for_input_sharing("the engine starts");
                use std::sync::atomic::Ordering::SeqCst;
                let generation = self.start_generation.fetch_add(1, SeqCst) + 1;
                let moves = self.moved.count.load(SeqCst);
                let Some((_, foreign)) = self.world.zones() else {
                    return;
                };
                // The topology prologue — never for a foreign layout, which must not move
                // local outputs — off the event loop, and after any display change under
                // way: a Start must not slip in between a monitor action's checks and its
                // write (#849 review).
                let prologue = if foreign {
                    None
                } else {
                    let current = self.start_generation.clone();
                    self.world
                        .engine_prologue(Box::new(move || current.load(SeqCst) == generation))
                };
                match (prologue, self.reserve_display()) {
                    (None, Some(_free)) => self.load_and_run(),
                    (prologue, reserved) => {
                        let lock = self.display_lock.clone();
                        let started = self.started.clone();
                        let said = self.moved.clone();
                        tokio::spawn(async move {
                            let reserved = match reserved {
                                Some(reserved) => reserved,
                                None => lock.lock_owned().await,
                            };
                            let moved = match prologue {
                                Some(job) => {
                                    tokio::task::spawn_blocking(job).await.unwrap_or(false)
                                }
                                None => false,
                            };
                            // When it moved outputs, the zones describe a desktop that
                            // is going away: the display change rebuilds and starts
                            // again in the new geometry (C#: StartAsync).
                            if moved {
                                eprintln!(
                                    "[lbm-agent] outputs moved for the engine: waiting for them"
                                );
                                said.say();
                            } else {
                                let _ = started.send(Started {
                                    generation,
                                    moves,
                                    reserved,
                                });
                            }
                        });
                    }
                }
            }
            Effect::Preview => {
                let Some((zones, false)) = self.world.zones() else {
                    return;
                };
                // C# `LiveLayoutUpdater`: the hook is never made to swap a layout for an
                // identical one — unless it is down, when the preview is what puts it up.
                if self.reconciler.engine() == EngineState::Running
                    && self.on_the_wire.as_ref() == Some(&zones)
                {
                    return;
                }
                let Some(id) = self.loading(&zones) else {
                    return;
                };
                eprintln!(
                    "[lbm-agent] -> Preview ({} zones)",
                    zones.matches("<Zone ").count()
                );
                self.desktop_told = self.world.desktop();
                self.hook.send(protocol::frame(&[
                    Command::Load {
                        zones: zones.clone(),
                        desktop: self.world.desktop(),
                        id: Some(id),
                    },
                    Command::Run,
                ]));
                self.on_the_wire = Some(zones);
            }
            Effect::Stop => {
                eprintln!("[lbm-agent] -> Stop");
                // A Start still waiting is not sent after it.
                self.start_generation
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.hook.send(protocol::frame(&[Command::Stop]));
                // Nobody to deliver it to: end the hook this agent launched instead (C#:
                // a lost IPC Stop falls back to stopping the process).
                if !self.hook_connected {
                    if let Some(launcher) = &mut self.launcher {
                        if launcher.stop_launched() {
                            eprintln!("[lbm-agent] the hook could not be told to stop: ended it");
                        }
                    }
                }
                // The epilogue: the outputs go back where they were (C#: StopAsync).
                // Off the event loop, on the positions as they are then (#849 review).
                if let Some(job) = self.world.restore_after_engine() {
                    let moved = self.moved.clone();
                    let lock = self.display_lock.clone();
                    tokio::spawn(async move {
                        let _reserved = lock.lock_owned().await;
                        if tokio::task::spawn_blocking(job).await.unwrap_or(false) {
                            moved.say();
                        }
                    });
                }
            }
            Effect::SaveEnabled => {
                if let Err(error) = self.world.save_enabled() {
                    eprintln!("[lbm-agent] could not save Enabled: {error}");
                }
            }
            Effect::SaveLayout => {
                if let Err(error) = self.world.save_layout() {
                    eprintln!("[lbm-agent] could not save the layout: {error}");
                }
            }
            Effect::WakeAfter { wake, after } => {
                let inputs = self.inputs.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(after).await;
                    let _ = inputs.send(Input::Wake(wake));
                });
            }
            Effect::Wallpaper => {
                self.repaint_desktop();
            }
            Effect::ProcessSeen(process) => {
                if self.seen.add(&process) {
                    eprintln!("[lbm-agent] seen: {process}");
                }
            }
        }
    }
}

/// The other machines the zones of a document lead to (their `Host`), read as the hook
/// reads them. A document that does not read leads nowhere: the hook refuses it.
fn zone_hosts(zones: &str) -> std::collections::BTreeSet<String> {
    lbm_zones::ZonesLayout::from_xml(zones)
        .map(|layout| {
            layout
                .all_zones
                .iter()
                .filter_map(|&zone| layout.arena[zone].host.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// What the hook said about the shortcut, if it is about the one wanted now: a verdict on
/// a combination since replaced says nothing of this one. With no layout yet, the hook is
/// on its own and what it said stands. An empty option means the default, for the hook too.
fn unavailable_now(said: Option<&str>, current: Option<&str>) -> Option<String> {
    let said = said?;
    let current = current.map(|text| {
        if text.trim().is_empty() {
            lbm_ipc::shortcut::DEFAULT
        } else {
            text
        }
    });
    current
        .is_none_or(|current| current == said)
        .then(|| said.to_owned())
}

/// The displays reserved for one change ([`Agent::display_lock`]).
type Reserved = tokio::sync::OwnedMutexGuard<()>;

/// Why a display change is refused while another is under way.
use lbm_ipc::displays::DISPLAYS_BUSY;

/// A topology change checked off the event loop, to be saved and adopted on it before
/// `apply` carries it out ([`crate::world::Applied::SaveThen`]).
struct Commit {
    layout_id: String,
    document: Box<lbm_store::LayoutDocument>,
    /// The layout revision it was asked of.
    revision: u64,
    apply: crate::world::Job<Vec<String>>,
    reserved: Option<Reserved>,
    id: u64,
    client: api::Client,
    changed: Option<DisplaysMoved>,
}

/// Back to the event loop from a topology change's jobs.
enum Committing {
    /// Checked: to be saved and adopted, then carried out.
    Commit(Commit),
    /// Refused in the end: the layout as it was before the commit.
    RollBack(Box<lbm_layout::model::Layout>),
}

/// A Start back from waiting for the displays ([`Agent::started`]).
struct Started {
    generation: u64,
    /// Display changes said when it was decided ([`DisplaysMoved::count`]).
    moves: u64,
    reserved: Reserved,
}

/// How long a remote has to attach its output before the choice that needs it is given
/// up: a desktop environment takes seconds to bring a screen back.
const ATTACH_PATIENCE: std::time::Duration = std::time::Duration::from_secs(15);

/// How long a change of this machine's output waits for another display change: less than
/// a master waits for its answer ([`ATTACH_PATIENCE`]).
const DISPLAYS_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a remote has to switch a panel's input, for a choice that detaches the
/// machines hidden: DDC/CI takes seconds, and waits for what else is asked of it.
const SWITCH_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// What tells that a panel left the machines it showed ([`Agent::detach_hidden`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Left {
    /// All there was to do was done: a macro played, or nothing to switch.
    Done,
    /// Another input was written.
    Written,
    /// The monitor was only found on the input wanted, or may have been.
    Found,
}

/// A choice of a panel that detaches its hidden machines, under way.
struct Swap {
    monitor: String,
    /// The source chosen.
    source: String,
    /// The source the panel showed before.
    previous: Option<String>,
    /// Its output, once attached for this choice.
    attached: Option<Side>,
    /// What goes once the panel shows `source`: the source left, and what a choice
    /// overtaken by this one had still to detach or had attached.
    detach: Vec<Hidden>,
    /// How the panel is made to show `source`: taken once its output is attached.
    then: Option<Showing>,
}

/// An output being attached to bring `source` to `monitor`.
struct Attaching {
    monitor: String,
    source: String,
    side: Side,
    /// Not waited for any more.
    given_up: bool,
}

/// How a panel is made to show the source chosen.
enum Showing {
    /// Its input written over DDC/CI.
    Input(Box<InputSwitch>),
    /// A macro of its network remote. The remote is not held meanwhile: a newer choice,
    /// of any panel, may need it.
    Macro(lbm_ipc::remote::Brand, lbm_ipc::remote::Macro),
    /// It follows by itself, or by a KVM.
    Nothing,
}

/// A change of this machine's output waiting for the displays
/// ([`Agent::change_local_output`]).
struct WaitingOutput {
    connector: String,
    attach: bool,
    then: OutputFor,
    /// Given up then.
    until: tokio::time::Instant,
}

/// What a change of this machine's output is for (`crate::output_swap`).
#[derive(Clone)]
enum OutputFor {
    /// Attached for the choice numbered `attempt`.
    Choice { attempt: u64 },
    /// `source`, detached from `monitor`, which shows another machine, or attached to it
    /// again.
    Panel { monitor: String, source: String },
    /// A master of this machine asked for it: every order it answers.
    Masters(Vec<Order>),
}

/// This machine's master `from` asked for its output to `display` (`SetOutput`), numbered
/// `request`.
#[derive(Clone)]
struct Order {
    from: String,
    display: String,
    request: Option<u64>,
}

/// Says a display change a job made, and counts it.
#[derive(Clone)]
struct DisplaysMoved {
    inputs: UnboundedSender<Input>,
    count: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl DisplaysMoved {
    fn say(&self) {
        self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _ = self.inputs.send(Input::DisplayChanged);
    }
}

/// A topology change's answer: the commands, run or not, logged and sent; and the
/// display change it may have made, said to the loop.
fn topology_answered(
    id: u64,
    client: &api::Client,
    result: Result<Vec<String>, String>,
    dry_run: bool,
    changed: Option<DisplaysMoved>,
) {
    let result = result.map(|commands| {
        for line in &commands {
            eprintln!(
                "[lbm-agent] {} {line}",
                if dry_run { "would run:" } else { "ran:" }
            );
        }
        // Self-describing: the answer says which it was, so a frontend does not have to
        // remember what it asked for to label it.
        serde_json::json!({ "Commands": commands, "DryRun": dry_run })
    });
    if let Some(moved) = changed {
        moved.say();
    }
    client.send(api::answer(id, result));
}

/// A [`crate::world::Job`] run off the event loop.
async fn run_job<T: Send + 'static>(job: crate::world::Job<T>) -> Result<T, String> {
    tokio::task::spawn_blocking(job)
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::unavailable_now;

    #[test]
    fn a_verdict_only_speaks_for_the_shortcut_it_was_about() {
        let said = Some("Ctrl+Alt+F9");
        assert_eq!(unavailable_now(said, Some("Ctrl+Alt+F9")).as_deref(), said);
        assert_eq!(unavailable_now(said, Some("Ctrl+Alt+F8")), None);
        assert_eq!(unavailable_now(said, None).as_deref(), said);
        assert_eq!(unavailable_now(None, Some("Ctrl+Alt+F9")), None);
    }

    #[test]
    fn an_empty_option_is_the_default_shortcut() {
        let default = lbm_ipc::shortcut::DEFAULT;
        assert_eq!(
            unavailable_now(Some(default), Some("  ")).as_deref(),
            Some(default)
        );
    }
}

/// The order of a choice at a panel that detaches its hidden machines: attach, switch,
/// detach (`crate::output_swap`).
#[cfg(test)]
mod swap_tests {
    use super::*;
    use crate::output_swap::OutputSwap;
    use crate::reconcile::{LayoutState, World};
    use lbm_ipc::displays::Change;

    /// A panel with a source here ("here", on DP-3) and others elsewhere, detaching those
    /// it does not show.
    #[derive(Default)]
    struct Desk {
        shown: String,
        plan: Option<OutputSwap>,
        under_way: Option<String>,
        /// Whether the inputs of its sources differ, when known.
        apart: Option<bool>,
        /// What the option has detached.
        gone: Vec<Hidden>,
        /// Whether its source here is attached by a tool that fails.
        fails: bool,
        /// Its layout lacks the monitors a master names.
        unknown: bool,
        /// The changes of this machine's outputs, in order.
        changes: Vec<(String, Change)>,
        /// How many times the outputs were put back, on the way out.
        restored: usize,
    }
    impl World for Desk {
        fn display_signature(&mut self) -> String {
            String::new()
        }
        fn rebuild_layout(&mut self) {}
        fn layout(&self) -> Option<LayoutState> {
            None
        }
        fn set_enabled(&mut self, _: bool) {}
    }
    impl AgentWorld for Desk {
        fn zones(&self) -> Option<(String, bool)> {
            None
        }
        fn desktop(&self) -> Option<lbm_ipc::protocol::Desktop> {
            None
        }
        fn save_enabled(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn save_layout(&mut self) -> std::io::Result<()> {
            Ok(())
        }
        fn output_swap(&self, _: &str, _: &str) -> Result<Option<OutputSwap>, String> {
            Ok(self.plan.clone())
        }
        fn show_again(&mut self, _: &str, source: &str, previous: &str) -> bool {
            assert_eq!(self.shown, source);
            self.shown = previous.to_owned();
            true
        }
        fn hidden_outputs(&self, _: &str) -> Result<Vec<Hidden>, String> {
            Ok(self.gone.clone())
        }
        fn choice_begun(&mut self, _: &str, source: &str) {
            self.under_way = Some(source.to_owned());
        }
        fn choice_ended(&mut self, _: &str) {
            self.under_way = None;
        }
        fn inputs_apart(&self, _: &str, _: &str) -> Option<bool> {
            self.apart
        }
        fn set_detach_when_hidden(&mut self, _: &str, _: &str, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn hides(&self, _: &str, source: &str) -> bool {
            self.shown != source
        }
        fn set_active_source(
            &mut self,
            _: &str,
            _: &str,
            source: &str,
            _: bool,
        ) -> Result<Option<InputSwitch>, String> {
            self.shown = source.to_owned();
            Ok(None)
        }
        fn display_connector(&self, _: &str) -> Result<String, String> {
            if self.unknown {
                return Err("not a monitor of this machine".into());
            }
            Ok("DP-3".into())
        }
        fn restore_after_engine(&mut self) -> Option<crate::world::GapJob> {
            self.restored += 1;
            None
        }
        fn change_output_now(
            &mut self,
            connector: &str,
            change: Change,
        ) -> Result<crate::world::Job<lbm_ipc::displays::Outputs>, String> {
            self.changes.push((connector.to_owned(), change));
            crate::world::done(if self.fails {
                Err("the tool failed".into())
            } else {
                Ok(crate::displays::outputs(
                    lbm_display::linux::Backend::KScreen,
                    Vec::new(),
                ))
            })
        }
    }

    fn agent(world: Desk) -> Agent<Desk> {
        let dir = tempfile::tempdir().unwrap();
        let (hook, _) = HookClient::spawn(dir.path().join("nobody").display().to_string());
        let (inputs, _) = tokio::sync::mpsc::unbounded_channel();
        Agent::new(world, Default::default(), hook, inputs)
    }

    fn local() -> Side {
        Side::Local {
            connector: "DP-3".into(),
        }
    }
    fn laptop() -> Side {
        Side::Remote {
            machine_id: "laptop".into(),
            display: "P".into(),
        }
    }
    fn hidden(source: &str, side: Side) -> Hidden {
        Hidden {
            source: source.into(),
            side,
        }
    }
    fn choose(agent: &mut Agent<Desk>, source: &str, plan: Option<OutputSwap>) {
        agent.world.plan = plan;
        agent
            .choose_source("l".into(), "PHL".into(), source.into(), None)
            .expect("taken");
    }
    /// The choice of "there", its output attached by the laptop, as if just asked: these
    /// agents have no peer to ask.
    fn asked_the_laptop(agent: &mut Agent<Desk>) -> u64 {
        choose(agent, "there", None);
        let attempt = agent.input_failures.begin("PHL");
        agent.swaps.insert(
            attempt,
            Swap {
                monitor: "PHL".into(),
                source: "there".into(),
                previous: Some("here".into()),
                attached: None,
                detach: vec![hidden("here", local())],
                then: Some(Showing::Nothing),
            },
        );
        agent.attaching.insert(
            attempt,
            Attaching {
                monitor: "PHL".into(),
                source: "there".into(),
                side: laptop(),
                given_up: false,
            },
        );
        attempt
    }
    async fn output_done(agent: &mut Agent<Desk>) {
        let event = agent.vcp_events_rx.as_mut().unwrap().recv();
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), event)
            .await
            .expect("an output changes");
        let Some(VcpEvent::OutputChanged {
            then,
            connector,
            attach,
            result,
        }) = event
        else {
            panic!("an output's change");
        };
        agent.output_changed(then, connector, attach, result);
    }
    fn detached() -> Vec<(String, Change)> {
        vec![("DP-3".to_owned(), Change::Detach)]
    }

    #[tokio::test]
    async fn the_source_left_is_detached_only_once_the_one_chosen_is_attached() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        assert!(agent.world.changes.is_empty());
        // Neither another machine, nor another output, nor a detach answers it.
        for (from, display, attach) in [
            ("desk", "P", true),
            ("laptop", "Q", true),
            ("laptop", "P", false),
        ] {
            agent.remote_output_set(from.into(), display.into(), attach, Some(attempt), None);
            assert!(agent.world.changes.is_empty());
        }
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        assert_eq!(agent.world.changes, detached());
        assert!(agent.swaps.is_empty() && agent.attaching.is_empty());
    }

    #[tokio::test]
    async fn an_attach_that_fails_gives_the_choice_up_and_detaches_nothing() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        let error = Some("no such output".to_owned());
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), error);
        assert!(agent.world.changes.is_empty());
        assert_eq!(agent.world.shown, "here");
        let failures = agent.input_failures.current();
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].error, "no such output");
        assert_eq!(failures[0].source, "there");
        assert!(agent.swaps.is_empty() && agent.attaching.is_empty());
    }

    #[tokio::test]
    async fn a_machine_that_does_not_answer_is_not_waited_for_for_ever() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        agent.attach_due(attempt);
        assert_eq!(agent.world.shown, "here");
        assert!(agent.world.changes.is_empty());
        assert_eq!(agent.input_failures.current().len(), 1);
        // It had done it after all: the panel is not switched, nothing here is detached.
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        assert_eq!(agent.world.shown, "here");
        assert!(agent.world.changes.is_empty());
        assert!(agent.attaching.is_empty());

        // Answered in time, the end of the wait changes nothing.
        let attempt = asked_the_laptop(&mut agent);
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        agent.attach_due(attempt);
        assert!(agent.input_failures.current().is_empty());
    }

    #[tokio::test]
    async fn an_output_attached_for_a_choice_overtaken_goes_again() {
        let mut agent = agent(Desk::default());
        let back = OutputSwap {
            attach: local(),
            detach: vec![],
            previous: Some("there".into()),
        };
        choose(&mut agent, "here", Some(back));
        let attempt = asked_the_laptop(&mut agent);
        output_done(&mut agent).await;
        assert_eq!(agent.world.changes.len(), 1, "the laptop has not answered");
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        output_done(&mut agent).await;
        assert_eq!(
            agent.world.changes,
            [
                ("DP-3".to_owned(), Change::Attach),
                ("DP-3".to_owned(), Change::Detach)
            ]
        );
    }

    #[tokio::test]
    async fn an_output_attached_for_a_choice_made_again_since_stays() {
        let mut agent = agent(Desk::default());
        let back = OutputSwap {
            attach: local(),
            detach: vec![],
            previous: Some("there".into()),
        };
        choose(&mut agent, "here", Some(back));
        choose(&mut agent, "there", None);
        choose(&mut agent, "here", None);
        output_done(&mut agent).await;
        assert_eq!(agent.world.changes, [("DP-3".to_owned(), Change::Attach)]);
    }

    #[tokio::test]
    async fn a_choice_waits_for_its_output_before_anything_else() {
        let mut agent = agent(Desk::default());
        let other = Side::Local {
            connector: "DP-1".into(),
        };
        let swap = OutputSwap {
            attach: local(),
            detach: vec![hidden("there", other)],
            previous: Some("there".into()),
        };
        choose(&mut agent, "here", Some(swap));
        let attach = ("DP-3".to_owned(), Change::Attach);
        assert_eq!(agent.world.changes, std::slice::from_ref(&attach));
        assert_eq!(agent.world.under_way.as_deref(), Some("here"));
        assert!(agent.swaps.values().all(|swap| swap.then.is_some()));
        output_done(&mut agent).await;
        let detach = ("DP-1".to_owned(), Change::Detach);
        assert_eq!(agent.world.changes, [attach, detach]);
        assert_eq!(agent.world.under_way, None);
    }

    /// Asked to switch to the laptop's input, which is asked for it in turn.
    fn asked_to_switch(agent: &mut Agent<Desk>) -> (u64, InputSwitch) {
        let attempt = asked_the_laptop(agent);
        agent.swaps.get_mut(&attempt).unwrap().then = None;
        let switch = InputSwitch {
            monitor: "PHL".into(),
            source: "there".into(),
            value: 0x0f,
            local: Err("no DDC/CI".into()),
            remote: None,
        };
        (attempt, switch)
    }

    #[tokio::test]
    async fn an_input_found_shown_detaches_only_a_machine_known_to_be_on_another() {
        for apart in [None, Some(false), Some(true)] {
            let expected = |detaches| if detaches { detached() } else { vec![] };
            let (found, written) = (
                expected(apart == Some(true)),
                expected(apart != Some(false)),
            );
            let desk = || Desk {
                apart,
                ..Default::default()
            };
            let mut agent = agent(desk());
            let (attempt, switch) = asked_to_switch(&mut agent);
            agent.input_switched(switch, attempt, Outcome::AlreadyShown);
            assert_eq!(agent.world.changes, found, "{apart:?}, found here");

            for (wrote, expected) in [(false, &found), (true, &written)] {
                let mut agent = self::agent(desk());
                let attempt = asked_to_switch_there(&mut agent);
                agent.remote_switched(
                    "laptop".into(),
                    "P".into(),
                    0x0f,
                    Some(attempt),
                    wrote,
                    None,
                );
                assert_eq!(&agent.world.changes, expected, "{apart:?}, there: {wrote}");
            }

            // Written, the panel has moved: to the machine left, if that is its input.
            let mut agent = self::agent(desk());
            let (attempt, switch) = asked_to_switch(&mut agent);
            agent.input_switched(switch, attempt, Outcome::Written);
            assert_eq!(agent.world.changes, written, "{apart:?}, written here");
        }
    }

    /// Asked to switch, and the laptop in turn, which has not answered.
    fn asked_to_switch_there(agent: &mut Agent<Desk>) -> u64 {
        let (attempt, switch) = asked_to_switch(agent);
        let ask = input_switch::RemoteAsk {
            machine_id: "laptop".into(),
            display: "P".into(),
        };
        let asked = Outcome::Ask(ask, "no DDC/CI".into());
        assert!(agent.input_failures.switched(&switch, attempt, &asked));
        attempt
    }

    #[tokio::test]
    async fn a_switch_never_answered_is_given_up() {
        let mut agent = agent(Desk::default());
        let attempt = asked_to_switch_there(&mut agent);
        agent.switch_due("laptop".into(), "P".into(), 0x0f, attempt);
        assert_eq!(agent.world.shown, "here");
        assert!(agent.world.changes.is_empty() && agent.swaps.is_empty());
        let failures = agent.input_failures.current();
        assert_eq!(failures[0].remote.as_deref(), Some("laptop"));

        // Answered in time, the end of the wait changes nothing.
        let attempt = asked_to_switch_there(&mut agent);
        let laptop = || ("laptop".to_owned(), "P".to_owned());
        let (from, display) = laptop();
        agent.remote_switched(from, display, 0x0f, Some(attempt), true, None);
        let (from, display) = laptop();
        agent.switch_due(from, display, 0x0f, attempt);
        assert_eq!(agent.world.shown, "there");
        assert!(agent.input_failures.current().is_empty());
    }

    #[tokio::test]
    async fn a_choice_made_once_the_option_is_off_ends_the_one_under_way() {
        let mut agent = agent(Desk::default());
        let swap = OutputSwap {
            attach: local(),
            detach: vec![],
            previous: Some("there".into()),
        };
        choose(&mut agent, "here", Some(swap));
        assert_eq!(agent.world.under_way.as_deref(), Some("here"));
        choose(&mut agent, "there", None);
        assert_eq!(agent.world.under_way, None);
        output_done(&mut agent).await;
        assert_eq!(agent.world.under_way, None);
        assert_eq!(agent.world.shown, "there");
        // Nothing tells that "there" shows: what was attached stays.
        assert_eq!(agent.world.changes, [("DP-3".to_owned(), Change::Attach)]);
    }

    #[tokio::test]
    async fn an_output_attached_late_goes_once_the_newer_choice_shows() {
        let mut agent = agent(Desk::default());
        let back = OutputSwap {
            attach: local(),
            detach: vec![],
            previous: Some("there".into()),
        };
        choose(&mut agent, "here", Some(back));
        let attempt = asked_the_laptop(&mut agent);
        // Known to the newer choice only by its late attach.
        agent.swaps.get_mut(&attempt).unwrap().detach.clear();
        output_done(&mut agent).await;
        assert_eq!(agent.world.changes.len(), 1);
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        assert_eq!(agent.world.changes[1..], detached());
    }

    #[tokio::test]
    async fn a_source_the_panel_shows_again_meanwhile_keeps_its_output() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        // A rebuild gave the panel back to this machine.
        agent.world.shown = "here".into();
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        assert!(agent.world.changes.is_empty());
    }

    #[tokio::test]
    async fn what_an_overtaken_choice_had_to_detach_goes_with_the_next() {
        let mut agent = agent(Desk::default());
        let third = Side::Local {
            connector: "DP-9".into(),
        };
        let swap = |source: &str| OutputSwap {
            attach: third.clone(),
            detach: vec![],
            previous: Some(source.into()),
        };
        // "here" was to go once "there" shows; a third source is chosen meanwhile.
        asked_the_laptop(&mut agent);
        choose(&mut agent, "third", Some(swap("there")));
        let (_, waiting) = agent.swaps.iter().next().expect("under way");
        assert_eq!(waiting.previous.as_deref(), Some("here"), "still shown");
        output_done(&mut agent).await;
        let attach = ("DP-9".to_owned(), Change::Attach);
        let detach = ("DP-3".to_owned(), Change::Detach);
        assert_eq!(agent.world.changes, [attach.clone(), detach]);
        output_done(&mut agent).await;

        // Chosen again itself, it stays.
        agent.world.changes.clear();
        asked_the_laptop(&mut agent);
        choose(&mut agent, "here", Some(swap("there")));
        assert!(agent.swaps.values().all(|swap| swap.detach.is_empty()));
        output_done(&mut agent).await;
        assert_eq!(agent.world.changes, [attach]);
    }

    #[tokio::test]
    async fn asleep_nothing_goes_on_once_the_output_is_attached() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        agent
            .reconciler
            .handle(Input::Hook(HookEvent::Suspended), &mut agent.world);
        agent.remote_output_set("laptop".into(), "P".into(), true, Some(attempt), None);
        assert_eq!(agent.world.shown, "here");
        assert!(agent.world.changes.is_empty());
        assert!(agent.swaps.is_empty());
        assert_eq!(agent.input_failures.current().len(), 1);
    }

    #[tokio::test]
    async fn an_answer_about_no_switch_asked_detaches_nothing() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        agent.remote_switched("laptop".into(), "P".into(), 0x11, Some(attempt), true, None);
        assert!(agent.world.changes.is_empty());
        assert_eq!(agent.swaps.len(), 1, "still waiting for its output");
    }

    #[tokio::test]
    async fn a_wait_ends_for_a_panel_gone_meanwhile() {
        let mut agent = agent(Desk::default());
        let attempt = asked_the_laptop(&mut agent);
        // The panel left the layout meanwhile.
        agent.input_failures.retain(|_| false);
        agent.attach_due(attempt);
        assert!(agent.swaps.is_empty());
        assert!(agent.input_failures.current().is_empty());
    }

    /// The network remote serves every panel: a choice that waits for its output leaves it
    /// to a newer one, and takes it again to play its macro.
    #[tokio::test]
    async fn a_choice_that_waits_for_its_output_leaves_the_network_remote_free() {
        let dir = tempfile::tempdir().unwrap();
        for busy in [false, true] {
            let mut agent = agent(Desk::default()).with_remote_config(dir.path().join("none"));
            choose(&mut agent, "there", None);
            agent.world.plan = Some(OutputSwap {
                attach: local(),
                detach: vec![hidden("there", laptop())],
                previous: Some("there".into()),
            });
            let m = lbm_ipc::remote::Macro {
                id: "1".into(),
                name: "to here".into(),
                sequence: "KEY_SOURCE".into(),
            };
            let by_macro = Some((lbm_ipc::remote::Brand::Samsung, m));
            agent
                .choose_source("l".into(), "PHL".into(), "here".into(), by_macro)
                .expect("taken");
            let remote = agent.remote.clone().unwrap();
            let other = remote.clone().try_lock_owned().expect("free meanwhile");
            if busy {
                output_done(&mut agent).await;
                assert_eq!(agent.world.shown, "there", "given up");
                let failures = agent.input_failures.current();
                assert!(failures[0].error.contains("busy"), "{}", failures[0].error);
                assert!(agent.swaps.is_empty());
                continue;
            }
            drop(other);
            output_done(&mut agent).await;
            assert!(remote.try_lock().is_err(), "held while the macro plays");
            let event = agent.vcp_events_rx.as_mut().unwrap().recv().await;
            assert!(matches!(event, Some(VcpEvent::Played { .. })));
        }
    }

    /// The displays said free for the first change that waits, or its time up.
    async fn displays_freed(agent: &mut Agent<Desk>) {
        let event = agent.vcp_events_rx.as_mut().unwrap().recv().await;
        let Some(VcpEvent::DisplaysFree(free)) = event else {
            panic!("the displays");
        };
        agent.displays_free(free);
    }

    /// A master that detached this machine's output has it attached again before the detach
    /// is over: that is done next, and of what else it asks meanwhile, the last only.
    #[tokio::test]
    async fn what_a_master_asks_waits_for_the_change_under_way() {
        let mut agent = agent(Desk::default());
        let ask = |agent: &mut Agent<Desk>, attach| {
            agent.output_asked("desk".into(), "P".into(), attach, None);
        };
        ask(&mut agent, false);
        for attach in [true, false, true, true] {
            ask(&mut agent, attach);
            assert_eq!(agent.waiting.len(), 1);
        }
        output_done(&mut agent).await;
        displays_freed(&mut agent).await;
        output_done(&mut agent).await;
        let changes: Vec<Change> = agent.world.changes.iter().map(|(_, c)| *c).collect();
        assert_eq!(changes, [Change::Detach, Change::Attach]);
        assert!(agent.waiting.is_empty());
        ask(&mut agent, false);
        assert_eq!(agent.world.changes.len(), 3, "at once, nothing waiting");
    }

    /// The master's last word is refused at once, while its older one waits: that one is
    /// not carried out once the displays are free, whatever the state then. The same
    /// asked twice still is, and what waits behind is.
    #[tokio::test]
    async fn an_order_refused_at_once_overtakes_the_one_that_waits() {
        for (suspended, last, made) in [
            (true, true, &[Change::Attach][..]),
            (false, true, &[Change::Attach]),
            (true, false, &[Change::Detach, Change::Attach]),
        ] {
            let mut agent = agent(Desk {
                shown: "here".into(),
                ..Default::default()
            });
            let held = agent.reserve_display();
            agent.output_asked("desk".into(), "P".into(), false, None);
            // This machine's own change, behind it.
            let own = OutputFor::Panel {
                monitor: "PHL".into(),
                source: "here".into(),
            };
            agent.change_local_output("DP-3", true, own).unwrap();
            if suspended {
                agent.handle(Input::Hook(HookEvent::Suspended));
            } else {
                agent.world.unknown = true;
            }
            agent.output_asked("desk".into(), "P".into(), last, None);
            assert_eq!(agent.waiting.len(), made.len());
            if suspended {
                agent.handle(Input::Hook(HookEvent::Resumed));
            }
            agent.world.unknown = false;
            drop(held);
            for _ in made {
                displays_freed(&mut agent).await;
                output_done(&mut agent).await;
            }
            let changes: Vec<Change> = agent.world.changes.iter().map(|(_, c)| *c).collect();
            assert_eq!(changes, made, "suspended {suspended}, last {last}");
            // Nothing waits any more, and the next is done at once.
            assert!(agent.waiting.is_empty());
            agent.output_asked("desk".into(), "P".into(), false, None);
            assert_eq!(agent.world.changes.len(), made.len() + 1);
        }
    }

    /// A master's order takes the place of its own only: this machine's change goes first,
    /// as it was asked first.
    #[tokio::test]
    async fn a_masters_order_does_not_overtake_a_change_of_this_machine() {
        let mut agent = agent(Desk {
            shown: "there".into(),
            ..Default::default()
        });
        let held = agent.reserve_display();
        agent.output_asked("desk".into(), "P".into(), true, None);
        agent.hide("PHL", "here", local());
        agent.output_asked("desk".into(), "P".into(), true, None);
        drop(held);
        for _ in 0..2 {
            displays_freed(&mut agent).await;
            output_done(&mut agent).await;
        }
        let changes: Vec<Change> = agent.world.changes.iter().map(|(_, c)| *c).collect();
        assert_eq!(changes, [Change::Detach, Change::Attach]);
    }

    /// The order that takes the place of another has its own time to wait.
    #[tokio::test(start_paused = true)]
    async fn an_order_does_not_end_with_the_wait_of_the_one_it_replaced() {
        let mut agent = agent(Desk::default());
        let held = agent.reserve_display();
        agent.output_asked("desk".into(), "P".into(), false, None);
        tokio::time::advance(DISPLAYS_PATIENCE / 2).await;
        agent.output_asked("desk".into(), "P".into(), true, None);
        displays_freed(&mut agent).await;
        assert_eq!(agent.waiting.len(), 1, "only the first one's time is up");
        drop(held);
        displays_freed(&mut agent).await;
        assert_eq!(agent.world.changes, [("DP-3".to_owned(), Change::Attach)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_does_not_wait_for_the_displays_for_ever() {
        let mut agent = agent(Desk::default());
        let held = agent.reserve_display();
        agent.output_asked("desk".into(), "P".into(), false, None);
        displays_freed(&mut agent).await;
        assert!(agent.world.changes.is_empty() && agent.waiting.is_empty());
        drop(held);
        assert!(agent.reserve_display().is_some(), "nothing holds them");
    }

    /// The change that waits gets the displays before the way out does, and nobody is left
    /// to make it: it lets them go, and the outputs are put back.
    #[tokio::test(start_paused = true)]
    async fn a_change_that_waits_does_not_hold_the_way_out() {
        let mut agent = agent(Desk::default());
        let held = agent.reserve_display();
        agent.output_asked("desk".into(), "P".into(), false, None);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            drop(held);
        });
        let dir = tempfile::tempdir().unwrap();
        let (_, signals) = HookClient::spawn(dir.path().join("nobody").display().to_string());
        let (_inputs, inputs) = tokio::sync::mpsc::unbounded_channel();
        let began = tokio::time::Instant::now();
        agent.run(signals, inputs, std::future::ready(())).await;
        assert!(began.elapsed() < agent.quit_deadline, "waited in vain");
        assert!(agent.world.changes.is_empty());
        assert_eq!(agent.world.restored, 1);
    }

    /// What holds when a change was asked may not once the displays are free.
    #[tokio::test]
    async fn a_change_that_waited_is_decided_again() {
        let mut agent = agent(Desk {
            shown: "there".into(),
            ..Default::default()
        });
        // Asked while the panel shows the laptop, which it no longer does.
        let held = agent.reserve_display();
        agent.hide("PHL", "here", local());
        assert_eq!(agent.waiting.len(), 1);
        agent.world.shown = "here".into();
        drop(held);
        displays_freed(&mut agent).await;
        assert!(agent.world.changes.is_empty());
        // Asleep since.
        let held = agent.reserve_display();
        agent.output_asked("desk".into(), "P".into(), true, None);
        agent
            .reconciler
            .handle(Input::Hook(HookEvent::Suspended), &mut agent.world);
        drop(held);
        displays_freed(&mut agent).await;
        assert!(agent.world.changes.is_empty());
        assert!(agent.reserve_display().is_some(), "let go");
    }

    #[tokio::test]
    async fn turning_the_option_off_attaches_what_it_detached() {
        let mut agent = agent(Desk {
            gone: vec![hidden("here", local())],
            ..Default::default()
        });
        assert!(agent.set_detach_when_hidden("l", "PHL", true).is_ok());
        assert!(agent.world.changes.is_empty());
        let held = agent.reserve_display();
        assert!(agent.set_detach_when_hidden("l", "PHL", false).is_err());
        drop(held);
        assert!(agent.set_detach_when_hidden("l", "PHL", false).is_ok());
        assert_eq!(agent.world.changes, [("DP-3".to_owned(), Change::Attach)]);
    }

    #[tokio::test]
    async fn an_output_the_option_leaves_detached_is_said() {
        let mut agent = agent(Desk {
            gone: vec![hidden("here", local()), hidden("there", laptop())],
            fails: true,
            ..Default::default()
        });
        assert!(agent.set_detach_when_hidden("l", "PHL", false).is_ok());
        let errors = |agent: &mut Agent<Desk>| {
            agent.returns.settle(|_| None, |_| true);
            let off = agent.returns.current().into_iter();
            off.map(|off| (off.source, off.error)).collect::<Vec<_>>()
        };
        // These agents have no peer to ask.
        let mode_off = ("there".to_owned(), "the multi-PC mode is off".to_owned());
        assert_eq!(errors(&mut agent), std::slice::from_ref(&mode_off));
        output_done(&mut agent).await;
        let failed = ("here".to_owned(), "the tool failed".to_owned());
        assert_eq!(errors(&mut agent), [mode_off, failed]);
        // Turned off once more, by a window that did not know yet: nothing left to ask.
        agent.world.gone.clear();
        assert!(agent.set_detach_when_hidden("l", "PHL", false).is_ok());
        assert_eq!(errors(&mut agent).len(), 2);
        // Attached for a choice since, or the option set again.
        agent.output_changed(
            OutputFor::Choice { attempt: 99 },
            "DP-3".into(),
            true,
            Ok(()),
        );
        assert_eq!(errors(&mut agent).len(), 1);
        assert!(agent.set_detach_when_hidden("l", "PHL", true).is_ok());
        assert!(errors(&mut agent).is_empty());
    }

    /// An agent that says the laptop's output may still be off, the laptop not linked.
    fn laptop_said_off() -> Agent<Desk> {
        let mut agent = agent(Desk {
            gone: vec![hidden("there", laptop())],
            ..Default::default()
        });
        assert!(agent.set_detach_when_hidden("l", "PHL", false).is_ok());
        agent.peers_changed(peers(true, false, true));
        agent.publish();
        assert_eq!(agent.returns.current().len(), 1);
        agent
    }

    /// The laptop paired, linked or not, its output on or not; another remote is selected.
    fn peers(enabled: bool, connected: bool, attached: bool) -> crate::peers::PeersState {
        use crate::peers::tests::{entry, state};
        let mut laptop = entry(
            "laptop",
            lbm_net::wire::Role::Remote,
            PeerState::Paired,
            connected,
        );
        laptop.peer.displays[0].id = "P".into();
        laptop.peer.displays[0].attached = attached;
        state(enabled, "tower", vec![laptop])
    }

    #[tokio::test]
    async fn a_remote_the_layout_does_not_have_says_itself_that_its_output_is_back() {
        let mut agent = laptop_said_off();
        agent.peers_changed(peers(true, true, false));
        agent.publish();
        assert_eq!(agent.returns.current().len(), 1);
        agent.peers_changed(peers(true, true, true));
        agent.publish();
        assert!(agent.returns.current().is_empty());
    }

    /// The laptop detached its output and was suspended before it could say so. What it
    /// reported is old for as long as it is suspended.
    #[tokio::test(start_paused = true)]
    async fn a_suspended_remote_does_not_make_a_failure_forgotten() {
        for suspended in [true, false] {
            let mut agent = agent(Desk::default());
            let mut asleep = peers(true, true, true);
            asleep.peers[0].displays_stale = suspended;
            agent.peers_changed(asleep);
            let asked = Asked {
                monitor: "PHL".into(),
                screen: "Philips".into(),
                source: "there".into(),
                machine: Some("laptop".into()),
                side: laptop(),
            };
            agent.returns.ask(1, asked);
            let refused = Err("the desktop is suspended".into());
            agent.returns.ended(&laptop(), Some(1), refused);
            agent.publish();
            tokio::time::advance(std::time::Duration::from_secs(3600)).await;
            // Awake, and its screens read again a moment later.
            agent.peers_changed(peers(true, true, true));
            agent.publish();
            tokio::time::advance(std::time::Duration::from_secs(5)).await;
            agent.peers_changed(peers(true, true, false));
            agent.publish();
            assert_eq!(agent.returns.current().len(), usize::from(suspended));
        }
    }

    /// The laptop said off is linked again while suspended: it tells what it knew of its
    /// output, on, which takes nothing back until it has read its screens again.
    #[tokio::test]
    async fn a_suspended_remote_linked_again_does_not_take_back_a_failure() {
        for on in [true, false] {
            let mut agent = laptop_said_off();
            agent.peers_changed(peers(false, false, false));
            agent.publish();
            let mut asleep = peers(true, true, true);
            asleep.peers[0].displays_stale = true;
            agent.peers_changed(asleep);
            agent.publish();
            assert_eq!(agent.returns.current().len(), 1);
            agent.peers_changed(peers(true, true, on));
            agent.publish();
            assert_eq!(agent.returns.current().len(), usize::from(!on));
        }
    }

    #[tokio::test]
    async fn a_machine_forgotten_with_the_mode_off_takes_what_was_said_of_it_along() {
        let mut agent = laptop_said_off();
        agent.peers_changed(peers(false, false, true));
        agent.publish();
        assert_eq!(agent.returns.current().len(), 1, "paired still");
        agent.peers_changed(crate::peers::tests::state(false, "tower", Vec::new()));
        agent.publish();
        assert!(agent.returns.current().is_empty());
    }

    #[tokio::test]
    async fn a_switch_that_fails_after_the_attach_detaches_nothing() {
        let mut agent = agent(Desk::default());
        choose(&mut agent, "here", None);
        let attempt = agent.input_failures.begin("PHL");
        agent.swaps.insert(
            attempt,
            Swap {
                monitor: "PHL".into(),
                source: "here".into(),
                previous: Some("there".into()),
                attached: Some(local()),
                detach: vec![hidden("there", laptop())],
                then: None,
            },
        );
        agent.macro_played("PHL", "here", "m", attempt, Err("no answer".into()));
        assert_eq!(agent.world.shown, "there");
        assert!(agent.world.changes.is_empty(), "the laptop may be gone");
        assert!(agent.swaps.is_empty());
    }

    #[tokio::test]
    async fn an_output_here_that_cannot_be_attached_gives_the_choice_up() {
        let mut agent = agent(Desk {
            fails: true,
            ..Default::default()
        });
        let back = OutputSwap {
            attach: local(),
            detach: vec![hidden("there", laptop())],
            previous: Some("there".into()),
        };
        choose(&mut agent, "here", Some(back.clone()));
        output_done(&mut agent).await;
        assert_eq!(agent.world.shown, "there");
        assert_eq!(agent.input_failures.current()[0].error, "the tool failed");

        // Another change holds the displays: refused, the choice not even taken.
        let _held = agent.reserve_display().expect("free again");
        agent.world.plan = Some(back);
        let refused = agent.choose_source("l".into(), "PHL".into(), "here".into(), None);
        assert_eq!(refused, Err(DISPLAYS_BUSY.to_owned()));
        assert_eq!(agent.world.shown, "there");
    }
}
