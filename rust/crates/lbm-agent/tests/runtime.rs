//! The agent end to end: the event loop, a world standing in for the machine, and the
//! fake hook over a private endpoint.

use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lbm_agent::fake_hook::FakeHook;
use lbm_agent::hook::HookClient;
use lbm_agent::reconcile::{Input, LayoutState, Timings, World};
use lbm_agent::runtime::{Agent, SleepSignal};
use lbm_agent::world::AgentWorld;
use lbm_ipc::protocol::{self, Command, Event};

const ZONES: &str = r#"<ZonesLayout><MainZones><Zone Id="0"></Zone></MainZones></ZonesLayout>"#;

#[derive(Default)]
struct Record {
    rebuilds: u32,
    enabled_saves: Vec<bool>,
}

/// One monitor, an enabled layout; what was asked of it is recorded.
struct FakeWorld {
    layout: Option<LayoutState>,
    /// What the user asked for: does the engine stop with the agent?
    bound: bool,
    record: Arc<Mutex<Record>>,
}

impl World for FakeWorld {
    fn display_signature(&mut self) -> String {
        "one-monitor".into()
    }

    fn rebuild_layout(&mut self) {
        self.record.lock().unwrap().rebuilds += 1;
        self.layout.get_or_insert(LayoutState {
            enabled: true,
            is_virtual: false,
            saved: true,
        });
    }

    fn layout(&self) -> Option<LayoutState> {
        self.layout
    }

    fn set_enabled(&mut self, enabled: bool) {
        if let Some(layout) = &mut self.layout {
            layout.enabled = enabled;
        }
    }
}

impl AgentWorld for FakeWorld {
    fn zones(&self) -> Option<(String, bool)> {
        self.layout.map(|l| (ZONES.to_owned(), l.is_virtual))
    }

    /// The desktop the fixture's zones sit on. Named rather than inferred, as the real
    /// world names it: a world that answered None would be exercising the fallback.
    fn desktop(&self) -> Option<lbm_ipc::protocol::Desktop> {
        self.layout.map(|_| lbm_ipc::protocol::Desktop {
            left: 0,
            top: 0,
            width: 3840,
            height: 1080,
        })
    }

    /// Answers as the real world does — a value as soon as there are options to ask.
    /// A world that answered None would leave the declaration untested.
    fn bound_to_agent(&self) -> Option<bool> {
        self.layout.map(|_| self.bound)
    }

    fn excluded(&self) -> Option<Vec<String>> {
        self.layout.map(|_| vec![r"\steamapps\".to_owned()])
    }

    fn save_enabled(&mut self) -> io::Result<()> {
        let enabled = self.layout.is_some_and(|l| l.enabled);
        self.record.lock().unwrap().enabled_saves.push(enabled);
        Ok(())
    }

    fn save_layout(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn quick() -> Timings {
    Timings {
        debounce: Duration::from_millis(5),
        stability_step: Duration::from_millis(5),
        ..Timings::default()
    }
}

#[cfg(unix)]
fn endpoint(dir: &tempfile::TempDir) -> String {
    dir.path().join("hook.sock").to_string_lossy().into_owned()
}

#[cfg(windows)]
fn endpoint(_dir: &tempfile::TempDir) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        r"\\.\pipe\lbm-agent-runtime-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Waits (up to 5 s) until `done` holds.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

/// A new hook at the endpoint of one that just went away. On Windows the pipe is
/// created as its first instance, which is refused ("access denied") while any instance
/// of the old one remains — until its tasks are dropped and the agent has let go of its
/// end — so the new hook retries, as a hook started right after a crash would.
async fn rebind(endpoint: &str) -> FakeHook {
    for _ in 0..250 {
        match FakeHook::bind(endpoint) {
            Ok(fake) => return fake,
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    panic!("the endpoint {endpoint} never came free");
}

/// What the hook received, each `Load`'s id checked and then blanked: every `Load` goes
/// with an id its answer can name, never the same one twice, and which one is the
/// agent's business.
fn without_load_ids(received: Vec<Command>) -> Vec<Command> {
    let mut ids = std::collections::HashSet::new();
    received
        .into_iter()
        .map(|command| match command {
            Command::Load { zones, desktop, id } => {
                let id = id.expect("every Load goes with an id");
                assert!(ids.insert(id), "an id names one Load");
                Command::Load {
                    zones,
                    desktop,
                    id: None,
                }
            }
            other => other,
        })
        .collect()
}

fn runs(fake: &FakeHook) -> usize {
    fake.received()
        .iter()
        .filter(|c| matches!(c, Command::Run))
        .count()
}

#[tokio::test]
async fn the_agent_hands_its_layout_to_the_hook_and_keeps_it_hooked() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let record = Arc::new(Mutex::new(Record::default()));
    let world = FakeWorld {
        layout: None,
        bound: false,
        record: record.clone(),
    };

    let (hook, signals) = HookClient::spawn(endpoint);
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let control = inputs.clone();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });

    // Booted with a layout the user wants: the hook, asking for one, gets it, hooked.
    until("the first layout is running", || fake.hooked()).await;
    assert_eq!(record.lock().unwrap().rebuilds, 1);
    assert_eq!(
        without_load_ids(fake.received()),
        [
            Command::Hello {
                protocol: protocol::PROTOCOL
            },
            Command::Listen,
            // Declared on every connection, even when it is "no": a hook taken over
            // from another agent holds whatever that one asked of it.
            Command::BindToAgent { bound: false },
            // The list the engine stands aside for, before any layout: the first Run of
            // a connection must be decided against the user's list, not an empty one.
            Command::Excluded {
                processes: vec![r"\steamapps\".to_owned()]
            },
            // The desktop travels with the layout: the hook cannot work it out, and
            // the absolute pointing device it builds has to span exactly this.
            Command::Load {
                zones: ZONES.into(),
                desktop: Some(lbm_ipc::protocol::Desktop {
                    left: 0,
                    top: 0,
                    width: 3840,
                    height: 1080
                }),
                id: None,
            },
            Command::Run
        ]
    );

    // The hook unhooks itself over a display change and reports it. The first one after
    // boot rebuilds (as in C#, the guard does not know the configuration yet)...
    fake.broadcast(&Event::Stopped);
    fake.broadcast(&Event::DisplayChanged);
    until("rebuilt and handed over again", || runs(&fake) == 2).await;
    assert!(fake.hooked());
    assert_eq!(record.lock().unwrap().rebuilds, 2);

    // ...then a change that settles back to the built configuration is re-hooked, not
    // rebuilt.
    fake.broadcast(&Event::Stopped);
    fake.broadcast(&Event::DisplayChanged);
    until("re-hooked", || runs(&fake) == 3).await;
    assert!(fake.hooked());
    assert_eq!(record.lock().unwrap().rebuilds, 2);

    // The user's Stop is recorded, then unhooks.
    control.send(Input::UserStop).unwrap();
    until("stopped", || !fake.hooked()).await;
    assert_eq!(record.lock().unwrap().enabled_saves, [false]);
    assert!(matches!(fake.received().last(), Some(Command::Stop)));

    stop.send(()).unwrap();
    agent.await.unwrap();
}

#[tokio::test]
async fn a_hook_that_comes_late_or_comes_back_gets_the_layout() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let record = Arc::new(Mutex::new(Record::default()));
    let world = FakeWorld {
        layout: None,
        bound: false,
        record,
    };

    let (hook, signals) = HookClient::spawn(endpoint.clone());
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });

    // No hook at boot; it shows up later.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let fake = FakeHook::bind(&endpoint).unwrap();
    until("the late hook runs the layout", || fake.hooked()).await;

    // It goes away (a crash) and a new one takes its place.
    drop(fake);
    let fake = rebind(&endpoint).await;
    until("the new hook runs the layout", || fake.hooked()).await;

    stop.send(()).unwrap();
    agent.await.unwrap();
}

#[tokio::test]
async fn the_hook_is_let_go_before_the_system_sleeps_and_taken_back_after() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let record = Arc::new(Mutex::new(Record::default()));
    let world = FakeWorld {
        layout: None,
        bound: false,
        record: record.clone(),
    };

    let (hook, signals) = HookClient::spawn(endpoint);
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (sleep, sleep_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs).with_sleep(sleep_rx);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });
    until("the first layout is running", || fake.hooked()).await;

    // logind waits for the answer: by then, the hook is down.
    let (done, done_rx) = tokio::sync::oneshot::channel();
    sleep.send(SleepSignal::Starting(done)).unwrap();
    done_rx.await.unwrap();
    until("unhooked", || !fake.hooked()).await;
    assert!(matches!(fake.received().last(), Some(Command::Stop)));

    // A display change while asleep is left to the wake.
    fake.broadcast(&Event::DisplayChanged);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!fake.hooked());

    // Awake: the wake goes through the display flow (the first one after boot rebuilds,
    // as above) and the hook is back. Nothing was recorded: the user stopped nothing.
    sleep.send(SleepSignal::Ended).unwrap();
    until("re-hooked after the wake", || fake.hooked()).await;
    assert_eq!(record.lock().unwrap().rebuilds, 2);
    assert!(record.lock().unwrap().enabled_saves.is_empty());

    stop.send(()).unwrap();
    agent.await.unwrap();
}

/// A world whose engine prologue opens gaps once (as the KWin gap guard does), which
/// changes the display signature; the epilogue closes them.
struct GappingWorld {
    layout: Option<LayoutState>,
    gapped: bool,
    rebuilds: Arc<Mutex<u32>>,
    restores: Arc<Mutex<u32>>,
    /// How long reading the outputs before a topology change takes; `None`: no read.
    probe: Option<std::time::Duration>,
    /// How long putting the outputs back takes.
    restoring: std::time::Duration,
}

impl World for GappingWorld {
    fn display_signature(&mut self) -> String {
        if self.gapped { "gapped" } else { "one-monitor" }.into()
    }

    fn rebuild_layout(&mut self) {
        *self.rebuilds.lock().unwrap() += 1;
        self.layout.get_or_insert(LayoutState {
            enabled: true,
            is_virtual: false,
            saved: true,
        });
    }

    fn layout(&self) -> Option<LayoutState> {
        self.layout
    }

    fn set_enabled(&mut self, enabled: bool) {
        if let Some(layout) = &mut self.layout {
            layout.enabled = enabled;
        }
    }
}

impl AgentWorld for GappingWorld {
    fn zones(&self) -> Option<(String, bool)> {
        self.layout.map(|_| (ZONES.to_owned(), false))
    }

    /// The desktop the fixture's zones sit on. Named rather than inferred, as the real
    /// world names it: a world that answered None would be exercising the fallback.
    fn desktop(&self) -> Option<lbm_ipc::protocol::Desktop> {
        self.layout.map(|_| lbm_ipc::protocol::Desktop {
            left: 0,
            top: 0,
            width: 3840,
            height: 1080,
        })
    }

    fn bound_to_agent(&self) -> Option<bool> {
        self.layout.map(|_| false)
    }

    fn excluded(&self) -> Option<Vec<String>> {
        self.layout.map(|_| vec![r"\steamapps\".to_owned()])
    }

    fn save_enabled(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn save_layout(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn engine_prologue(
        &mut self,
        _: lbm_agent::world::StillWanted,
    ) -> Option<lbm_agent::world::GapJob> {
        let moved = !std::mem::replace(&mut self.gapped, true);
        moved.then(|| Box::new(|| true) as lbm_agent::world::GapJob)
    }

    fn fresh_probe(&self) -> Option<lbm_agent::discovery::FreshProbe> {
        let delay = self.probe?;
        Some(Box::new(move || {
            std::thread::sleep(delay);
            None
        }))
    }

    /// Counted when the job runs, not when it is made: a job made and dropped puts
    /// nothing back.
    fn restore_after_engine(&mut self) -> Option<lbm_agent::world::GapJob> {
        let moved = std::mem::replace(&mut self.gapped, false);
        let restores = self.restores.clone();
        let restoring = self.restoring;
        moved.then(|| {
            Box::new(move || {
                std::thread::sleep(restoring);
                *restores.lock().unwrap() += 1;
                true
            }) as lbm_agent::world::GapJob
        })
    }
}

#[tokio::test]
async fn a_start_that_moves_the_outputs_waits_for_the_new_geometry() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let rebuilds = Arc::new(Mutex::new(0));
    let restores = Arc::new(Mutex::new(0));
    let world = GappingWorld {
        layout: None,
        gapped: false,
        rebuilds: rebuilds.clone(),
        restores: restores.clone(),
        probe: None,
        restoring: std::time::Duration::ZERO,
    };

    let (hook, signals) = HookClient::spawn(endpoint);
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let control = inputs.clone();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });

    // The first Start opens the gaps: its zones describe the old desktop and are never
    // sent. The display change rebuilds, and the Start in the gapped geometry goes out.
    until("running in the gapped geometry", || fake.hooked()).await;
    assert_eq!(*rebuilds.lock().unwrap(), 2);
    assert_eq!(
        without_load_ids(fake.received()),
        [
            Command::Hello {
                protocol: protocol::PROTOCOL
            },
            Command::Listen,
            // Declared on every connection, even when it is "no": a hook taken over
            // from another agent holds whatever that one asked of it.
            Command::BindToAgent { bound: false },
            // The list the engine stands aside for, before any layout: the first Run of
            // a connection must be decided against the user's list, not an empty one.
            Command::Excluded {
                processes: vec![r"\steamapps\".to_owned()]
            },
            // The desktop travels with the layout: the hook cannot work it out, and
            // the absolute pointing device it builds has to span exactly this.
            Command::Load {
                zones: ZONES.into(),
                desktop: Some(lbm_ipc::protocol::Desktop {
                    left: 0,
                    top: 0,
                    width: 3840,
                    height: 1080
                }),
                id: None,
            },
            Command::Run
        ],
        "one hand-over, the one computed after the gaps"
    );

    // Stopping closes them.
    control.send(Input::UserStop).unwrap();
    until("stopped", || !fake.hooked()).await;
    until("the gaps closed", || *restores.lock().unwrap() == 1).await;

    stop.send(()).unwrap();
    agent.await.unwrap();
}

/// A termination signal (the run's shutdown future) leaves as the tray's Quit does: the
/// hook is told to quit, and the outputs the engine gapped go back, before `run` returns.
#[tokio::test]
async fn a_termination_signal_quits_the_hook_and_closes_the_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let restores = Arc::new(Mutex::new(0));
    let world = GappingWorld {
        layout: None,
        gapped: false,
        rebuilds: Arc::new(Mutex::new(0)),
        restores: restores.clone(),
        probe: None,
        restoring: std::time::Duration::ZERO,
    };

    let (hook, signals) = HookClient::spawn(endpoint);
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });

    until("running in the gapped geometry", || fake.hooked()).await;
    assert_eq!(*restores.lock().unwrap(), 0);

    stop.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the agent leaves")
        .unwrap();
    assert_eq!(*restores.lock().unwrap(), 1, "the gaps closed");
    until("the hook told to quit", || {
        fake.received().last() == Some(&Command::Quit)
    })
    .await;
}

/// The tray's Quit takes the same way out: the hook is told to quit and the outputs go
/// back before `run` returns, with no shutdown signal at all.
#[tokio::test]
async fn the_trays_quit_quits_the_hook_and_closes_the_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let restores = Arc::new(Mutex::new(0));
    let world = GappingWorld {
        layout: None,
        gapped: false,
        rebuilds: Arc::new(Mutex::new(0)),
        restores: restores.clone(),
        probe: None,
        restoring: std::time::Duration::ZERO,
    };

    let (hook, signals) = HookClient::spawn(endpoint);
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (calls, calls_rx) = tokio::sync::mpsc::unbounded_channel();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs).with_api(calls_rx);
        agent.run(signals, inputs_rx, std::future::pending()).await;
    });

    until("running in the gapped geometry", || fake.hooked()).await;
    assert_eq!(*restores.lock().unwrap(), 0);

    let (tray, _frames) = lbm_agent::api::in_process();
    calls
        .send(lbm_agent::api::Call::Asked {
            id: 1,
            request: lbm_agent::api::Request::Quit,
            client: tray,
        })
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), agent)
        .await
        .expect("the agent leaves")
        .unwrap();
    assert_eq!(*restores.lock().unwrap(), 1, "the gaps closed");
    until("the hook told to quit", || {
        fake.received().last() == Some(&Command::Quit)
    })
    .await;
}

/// A Quit while a topology change is reading the outputs: the read comes back holding
/// the displays, and the way out must not wait on it for ever — the outputs still go
/// back, at once.
#[tokio::test]
async fn a_quit_during_a_topology_read_still_closes_the_gaps() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let restores = Arc::new(Mutex::new(0));
    let world = GappingWorld {
        layout: None,
        gapped: false,
        rebuilds: Arc::new(Mutex::new(0)),
        restores: restores.clone(),
        restoring: std::time::Duration::ZERO,
        probe: Some(std::time::Duration::from_millis(100)),
    };

    let (hook, signals) = HookClient::spawn(endpoint);
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (calls, calls_rx) = tokio::sync::mpsc::unbounded_channel();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs).with_api(calls_rx);
        agent.run(signals, inputs_rx, std::future::pending()).await;
    });

    until("running in the gapped geometry", || fake.hooked()).await;
    let (window, _answers) = lbm_agent::api::in_process();
    let apply: lbm_agent::api::RequestFrame = serde_json::from_value(serde_json::json!({
        "Id": 1,
        "Method": "ApplyTopology",
        "LayoutId": "TESTMON1",
        "Document": { "Layout": { "Options": {}, "Monitors": {} } },
        "AdjustScale": false
    }))
    .unwrap();
    calls
        .send(lbm_agent::api::Call::Asked {
            id: 1,
            request: apply.request,
            client: window,
        })
        .unwrap();
    let (tray, _frames) = lbm_agent::api::in_process();
    calls
        .send(lbm_agent::api::Call::Asked {
            id: 2,
            request: lbm_agent::api::Request::Quit,
            client: tray,
        })
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), agent)
        .await
        .expect("the agent leaves without waiting out its bound")
        .unwrap();
    assert_eq!(*restores.lock().unwrap(), 1, "the gaps closed");
}

/// The option reaches the hook, and reaches it again on a fresh connection.
///
/// Declared rather than carried by the layout: a hook this agent took over from
/// another one holds whatever that other one asked of it, and a hook that outlived an
/// agent (D5) must not stay bound to a process that is gone.
#[tokio::test]
async fn the_engine_is_told_whether_it_belongs_to_this_agent() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let record = Arc::new(Mutex::new(Record::default()));
    let world = FakeWorld {
        layout: Some(LayoutState {
            enabled: true,
            is_virtual: false,
            saved: true,
        }),
        bound: true,
        record,
    };

    let (hook, signals) = HookClient::spawn(endpoint.clone());
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });

    until("the hook is told it belongs to this agent", || fake.bound()).await;
    assert!(
        fake.received()
            .contains(&Command::BindToAgent { bound: true }),
        "{:?}",
        fake.received()
    );

    let _ = stop.send(());
    let _ = agent.await;
}

/// A machine another one drives may keep its own engine stopped: its hook is told the
/// desktop all the same — the remote pointer is placed on it, and without one no pointer
/// is injected at all — and is never handed a layout to run.
#[tokio::test]
async fn a_stopped_engine_still_tells_the_hook_its_desktop() {
    let dir = tempfile::tempdir().unwrap();
    let endpoint = endpoint(&dir);
    let fake = FakeHook::bind(&endpoint).unwrap();
    let world = FakeWorld {
        layout: Some(LayoutState {
            enabled: false,
            is_virtual: false,
            saved: true,
        }),
        bound: false,
        record: Arc::new(Mutex::new(Record::default())),
    };

    let (hook, signals) = HookClient::spawn(endpoint.clone());
    let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let agent = tokio::spawn(async move {
        let mut agent = Agent::new(world, quick(), hook, inputs);
        agent
            .run(signals, inputs_rx, async {
                let _ = stopped.await;
            })
            .await;
    });

    let desktop = Command::Desktop {
        desktop: lbm_ipc::protocol::Desktop {
            left: 0,
            top: 0,
            width: 3840,
            height: 1080,
        },
    };
    let told = |fake: &FakeHook| fake.received().iter().filter(|c| **c == desktop).count();
    until("the desktop is told", || told(&fake) == 1).await;
    // Long enough for the boot's rebuild and its Stop to have gone out too.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let received = fake.received();
    assert_eq!(told(&fake), 1, "told once: {received:?}");
    assert!(
        !received
            .iter()
            .any(|c| matches!(c, Command::Load { .. } | Command::Run)),
        "nothing to route: {received:?}"
    );
    assert!(!fake.hooked());

    // A hook that comes back is a new connection: told again.
    drop(fake);
    let fake = rebind(&endpoint).await;
    until("the new hook is told the desktop", || told(&fake) == 1).await;
    assert!(!fake.hooked());

    stop.send(()).unwrap();
    agent.await.unwrap();
}

/// A restoration that hangs — a KScreen that no longer answers, retried for 30 s —
/// does not hold the exit, runtime destruction included (#859 review: the runtime
/// waited for it when dropped, and the agent outlived its SIGTERMs).
#[test]
fn a_restoration_that_hangs_does_not_hold_the_exit() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let began = std::time::Instant::now();
    lbm_agent::runtime::run_to_end(runtime, async {
        let dir = tempfile::tempdir().unwrap();
        let endpoint = endpoint(&dir);
        let fake = FakeHook::bind(&endpoint).unwrap();
        let world = GappingWorld {
            layout: None,
            gapped: false,
            rebuilds: Arc::new(Mutex::new(0)),
            restores: Arc::new(Mutex::new(0)),
            probe: None,
            restoring: std::time::Duration::from_secs(30),
        };
        let (hook, signals) = HookClient::spawn(endpoint);
        let (inputs, inputs_rx) = tokio::sync::mpsc::unbounded_channel();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let agent = tokio::spawn(async move {
            let mut agent = Agent::new(world, quick(), hook, inputs)
                .with_quit_deadline(std::time::Duration::from_millis(300));
            agent
                .run(signals, inputs_rx, async {
                    let _ = stopped.await;
                })
                .await;
        });
        until("running in the gapped geometry", || fake.hooked()).await;
        stop.send(()).unwrap();
        agent.await.unwrap();
    });
    assert!(
        began.elapsed() < std::time::Duration::from_secs(10),
        "the exit waited {:?} for the restoration",
        began.elapsed()
    );
}
