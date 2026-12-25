//! Command dispatch — port of `LittleBigMouseDaemon`.
//!
//! Phase 0 handles the control commands and reports state (`Running`/`Stopped`/
//! `Paused`) without any real hooking: `Run`/`Stop` just flip a flag and announce
//! it. Phase 1 wires these to the actual hook install/uninstall on the pump
//! thread; Phase 2 gives `Load` a real layout to parse.

use std::sync::atomic::Ordering;

use crate::geometry::Rect;
use crate::hook;
use crate::ipc::protocol::{self, Command};
use crate::ipc::server::{ClientId, ServerHandle};
use crate::shared::Shared;
use crate::zones::ZonesLayout;

/// Dispatch one received line.
///
/// Returns `true` if this client just became a listening client, so the reader
/// stops reading and leaves the socket open for event pushes.
pub fn receive_message(
    line: &str,
    client_id: ClientId,
    server: &ServerHandle,
    shared: &Shared,
) -> bool {
    // C++ `ReceiveClientMessage`: an empty message just re-reports state.
    if line.trim().is_empty() {
        send_state(server, Some(client_id), shared);
        return false;
    }

    let mut became_listening = false;
    // A `Load` in this frame did not parse. The `Run` behind it would hook the layout
    // the Load was meant to replace — the one the UI no longer believes in — so it is
    // refused, exactly as the startup replay refuses it (see `replay`).
    let mut load_failed = false;

    let commands = protocol::parse(line);
    let rehooks = frame_rehooks(&commands);

    for command in commands {
        match command {
            Command::Listen => {
                server.set_listening(client_id);
                send_state(server, Some(client_id), shared);
                became_listening = true;
            }
            Command::Run => {
                if !load_failed {
                    run(shared);
                }
            }
            Command::Stop => {
                // C++ Stop: unhook and clear the pause flag. `Stopped` is
                // broadcast from the unhook path.
                hook::stand_down(shared);
                shared.paused.store(false, Ordering::SeqCst);
            }
            Command::State => {
                send_state(server, Some(client_id), shared);
            }
            Command::Load(xml) => {
                // Report the outcome to every listening client: a Load-without-Run
                // (virtual-layout inspection) has no later Running event to prove
                // the zones were accepted.
                match load_layout(shared, &xml, rehooks) {
                    Some(info) => {
                        server.broadcast(&protocol::loaded(
                            info.zones,
                            info.main,
                            info.virtual_layout,
                        ));
                        // A virtual layout is loaded to be INSPECTED: probe it right
                        // away so the UI gets the edge report without a round-trip.
                        if info.virtual_layout {
                            probe_loaded(shared, server);
                        }
                    }
                    None => {
                        load_failed = true;
                        server.broadcast(protocol::LOAD_FAILED);
                    }
                }
            }
            Command::Probe => probe_loaded(shared, server),
            // Always reconciles, even when the text is unchanged: the answer is what
            // the user is waiting for, and a re-registration is cheap.
            Command::Shortcut(text) => {
                adopt_rescue_shortcut(shared, &text);
                hook::rescue_shortcut_changed(shared);
            }
            Command::LoadFromFile(path) => {
                load_from_file(shared, &path);
            }
            Command::Quit => {
                // Post WM_QUIT so the pump unwinds and `main` returns cleanly.
                hook::request_quit(shared);
            }
            Command::Unknown(_) => {}
        }
    }

    became_listening
}

/// The panic shortcut fired. Runs on the listener's own thread.
///
/// One thing, always: free the cursor and take the engine down. That is the whole of
/// what can be decided without knowing anything — and knowing nothing is the point,
/// because this runs when the UI may be unreachable behind the very cursor it is
/// freeing, or not running at all.
///
/// What it should *mean* is the UI's to decide, and the UI is where the knowledge
/// is. Previewing a layout? Then there is an experiment to throw away: it reloads
/// the saved one and starts again. Not previewing? Then the layout that trapped the
/// user is the one they committed to, and staying stopped is the answer — so the
/// ordinary case needs no second press.
///
/// `Rescued` is broadcast before the unhook is requested, so a listening UI always
/// sees it ahead of the `Stopped` the unhook produces. The other order would have
/// the UI drop live preview on the stop and then find nothing left to act on.
pub fn rescue_fired(shared: &'static Shared) {
    eprintln!("[LittleBigMouse.Hook] rescue: freeing the cursor and stopping");
    crate::platform::cursor::force_release_clip();
    shared.broadcast(protocol::RESCUED);
    hook::stand_down(shared);
    shared.paused.store(false, Ordering::SeqCst);
}

/// Adopt the panic shortcut a freshly loaded layout names, and tell the listener.
/// It travels with the layout like every other daemon-side setting, so it arrives
/// with the startup `LoadFromFile` too.
fn adopt_rescue_shortcut(shared: &Shared, wanted: &str) {
    let wanted = if wanted.trim().is_empty() {
        crate::shortcut::DEFAULT
    } else {
        wanted
    };
    let changed = {
        let mut current = shared
            .rescue_shortcut
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if *current == wanted {
            false
        } else {
            *current = wanted.to_string();
            true
        }
    };
    if changed {
        hook::rescue_shortcut_changed(shared);
    }
}

/// Sweep the last loaded layout with the edge prober and broadcast the report.
/// Runs on a re-parsed private layout, so the live engine and its lock are
/// never touched (the hook thread cannot be stalled by a probe).
fn probe_loaded(shared: &Shared, server: &ServerHandle) {
    let xml = shared
        .last_layout_xml
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    match crate::engine::probe::probe_xml(&xml) {
        Some(report) => {
            eprintln!("[LittleBigMouse.Hook] probe: report {} bytes", report.len());
            server.broadcast(&protocol::probed(&report));
        }
        None => eprintln!("[LittleBigMouse.Hook] probe: no layout to probe"),
    }
}

/// What a successful `Load` accepted — echoed back to the UI in the `Loaded` event.
pub struct LoadInfo {
    pub zones: usize,
    pub main: usize,
    pub virtual_layout: bool,
}

/// Does this frame put the hook straight back up after its `Load`?
///
/// Every Apply sends `Load`+`Run`, and so does every tick of the UI's live preview.
/// Taking the hook down in between is pure loss: `do_unhook` tears down the mouse,
/// focus, desktop and display hooks and destroys the display window, `do_hook` builds
/// all of it again, and the pair broadcasts `Stopped` then `Running` — which the UI
/// shows as the tray icon blinking off and on. Once per Apply that is merely wasteful;
/// several times a second under live preview it is visible.
fn frame_rehooks(commands: &[Command]) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, Command::Run))
}

/// Take the hook down on account of a `Load`: it would route by a layout that no `Run`
/// asked for.
fn take_down(shared: &Shared) {
    shared.unhook_requests.fetch_add(1, Ordering::SeqCst);
    hook::stand_down(shared);
}

/// C++ `LittleBigMouseDaemon::ReceiveLoadMessage`: stop hooking, parse the
/// layout into the engine, and adopt its priorities for the next hook.
///
/// `keep_hooked` is for the `Load`+`Run` frames described on
/// [`frame_rehooks`]: the engine swap itself is safe under a live hook (the
/// callback takes the same lock), the teardown was only ever there because the
/// hook had no reason to stay up across a layout it no longer knew.
fn load_layout(shared: &Shared, xml: &str, keep_hooked: bool) -> Option<LoadInfo> {
    if !keep_hooked {
        take_down(shared);
    }
    if let Some(layout) = ZonesLayout::from_xml(xml) {
        let info = LoadInfo {
            zones: layout.zones.len(),
            main: layout.main_zones.len(),
            virtual_layout: layout.virtual_layout,
        };
        let tag = if info.virtual_layout { " VIRTUAL" } else { "" };
        shared
            .priority
            .store(layout.priority.as_u8(), Ordering::SeqCst);
        shared
            .priority_unhooked
            .store(layout.priority_unhooked.as_u8(), Ordering::SeqCst);
        // Recover from a poisoned lock (a prior panic under the lock): a fresh Load fully replaces
        // the layout and resets tracking, so it is exactly the right place to shrug off the poison —
        // this is what lets a Stop/Start (Load) heal crossing instead of staying broken.
        // Before the move: the layout is about to be handed to the engine.
        let touch_mouse_independent = layout.touch_mouse_independent;
        let restore_keyboard_focus = layout.restore_keyboard_focus;
        let touch_policy = crate::hook::touch_policy::TouchPolicy::from_layout(&layout);
        adopt_rescue_shortcut(shared, &layout.rescue_shortcut);
        {
            let mut engine = shared.engine.lock().unwrap_or_else(|p| p.into_inner());
            // A Load+Run keeps the hook alive. Restore the outgoing engine's clip
            // BEFORE replacing its tracking state, but only when that exact LBM
            // clip is still active. A game-owned replacement must survive reload.
            if keep_hooked {
                crate::platform::cursor::restore_managed_clip(&mut engine);
            }
            engine.load(layout);
            *shared
                .touch_policy
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = std::sync::Arc::new(touch_policy);
            shared
                .touch_mouse_independent
                .store(touch_mouse_independent, Ordering::SeqCst);
            shared
                .restore_keyboard_focus
                .store(restore_keyboard_focus, Ordering::SeqCst);
            shared.touch_generation.fetch_add(1, Ordering::SeqCst);
        }
        hook::touch_options_changed(shared);
        // Kept for the edge prober, which re-parses rather than touching the
        // live engine.
        *shared
            .last_layout_xml
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = xml.to_string();
        eprintln!(
            "[LittleBigMouse.Hook] layout loaded: {} zones ({} main){tag}",
            info.zones, info.main
        );
        Some(info)
    } else {
        eprintln!("[LittleBigMouse.Hook] layout load FAILED to parse");
        // The engine still holds the layout this Load was meant to replace. A frame
        // carrying a Run kept the hook up for a swap that is not going to happen:
        // take it down rather than keep confining the cursor to a geometry the UI
        // has already moved on from (#607).
        if keep_hooked {
            take_down(shared);
        }
        None
    }
}

/// C++ `Run` handling: load the exclusion list and install the hook, unless
/// paused by an excluded foreground app.
///
/// `want_hook` is desired state — always express it. The C++ early-returned
/// while `hooked` was still true, but a preceding Load just requested an ASYNC
/// unhook, so Load+Run over a running engine raced into a stopped one: the UI
/// play button "applied" an options change by killing the engine, and only a
/// second click restarted it. Re-asserting the flag makes the swap seamless
/// (the router never observes the transient false) or at worst a quick
/// re-arm — both correct.
pub(crate) fn run(shared: &Shared) {
    // Ask the desktop before taking the engine lock: enumerating monitors is an OS
    // round-trip, and the hook callback is waiting on a `try_lock` of that engine.
    let monitors = (shared.monitors_now)();

    let (virtual_layout, phantom) = {
        let engine = shared.engine.lock().unwrap_or_else(|p| p.into_inner());
        let phantom = match &monitors {
            Some(monitors) => phantom_zones(&engine.layout, monitors),
            None => Vec::new(),
        };
        (engine.layout.virtual_layout, phantom)
    };

    // A virtual (foreign) layout is loaded for inspection only: hooking it would
    // confine the local mouse inside a geometry that does not exist on this
    // machine. The refusal lives daemon-side, keyed on the wire flag, so no UI
    // path — present or future — can capture the mouse with a client's layout.
    if virtual_layout {
        refuse_run(shared, "the loaded layout is virtual (inspection only)");
        return;
    }

    // The same refusal for a local layout the desktop has moved out from under: a
    // dock unplugged, a laptop woken alone (#607). Hooking it would clip the cursor
    // to the edges of monitors that are no longer there — the exact trap reported —
    // and the daemon is the last place that can tell, whichever path the layout
    // arrived by (a late Start, the startup replay, a UI that lost the race).
    if !phantom.is_empty() {
        refuse_run(
            shared,
            &format!(
                "the layout does not match the attached displays: no display under {}",
                phantom.join(", ")
            ),
        );
        return;
    }

    load_excluded(shared);

    // Ask who is in front rather than wait to be told. The list was just
    // (re)read, and `Run` is the one moment the daemon decides to hook — reading
    // a pause flag that only a focus *change* ever sets is what let the engine
    // hook straight over an excluded game that was already running (#541).
    let excluded = hook::adopt_foreground(shared);
    hook_unless(shared, excluded);
}

/// The end of [`run`]: hook, unless an excluded application has the foreground. Split
/// from that question so the decision can be tested without a desktop.
fn hook_unless(shared: &Shared, excluded: bool) {
    if excluded {
        // Do not hook over it, and let go if an earlier Run already did — or is about
        // to, its request still waiting for the hook loop. This Run is honoured once the
        // application is left.
        hook::request_unhook(shared);
        shared.resume.store(true, Ordering::SeqCst);
        // Left since that was asked: `on_focus_changed` cleared `paused` before looking at
        // `resume`, so one of the two sees the other. Its hook was taken back just above.
        if !shared.paused.load(Ordering::SeqCst) && shared.resume.swap(false, Ordering::SeqCst) {
            hook::request_hook(shared);
        }
    } else {
        hook::request_hook(shared);
    }
}

/// Decline a `Run`, out loud. Whatever the reason, an engine that is up is running a
/// layout that was just judged unfit — a `Load`+`Run` frame swaps the layout in place
/// and keeps the hook alive for the Run — so it comes down as well.
fn refuse_run(shared: &Shared, reason: &str) {
    eprintln!("[LittleBigMouse.Hook] Run refused: {reason}");
    // One still to come up, for the hook loop or an excluded application to be left,
    // would come up on it, so it is taken back too.
    hook::stand_down(shared);
    shared.broadcast(&protocol::run_refused(reason));
}

/// The main zones whose pixels lie on none of `monitors`: a layout drawn for a
/// desktop other than the one in front of the user. Overlap is the test, not
/// equality — the UI and the daemon read the same OS rectangles, but a stricter
/// match would turn any rounding into a refusal, and a refused Run is LBM not working.
pub(crate) fn phantom_zones(layout: &ZonesLayout, monitors: &[Rect<i32>]) -> Vec<String> {
    layout
        .main_zones
        .iter()
        .map(|id| &layout.arena[*id])
        .filter(|zone| {
            let bounds = zone.pixels_bounds();
            !monitors.iter().any(|monitor| monitor.intersects(&bounds))
        })
        .map(|zone| zone.name.clone())
        .collect()
}

/// C++ `LoadExcluded`: read `Excluded.txt`, skipping blank lines and `:` comments.
pub fn load_excluded(shared: &Shared) {
    let mut list = Vec::new();
    if let Some(path) = crate::platform::paths::lbm_data_file("Excluded.txt") {
        if let Ok(content) = std::fs::read_to_string(&path) {
            for line in content.lines() {
                if line.is_empty() || line.starts_with(':') {
                    continue;
                }
                list.push(line.to_string());
            }
        }
    }
    if let Ok(mut excluded) = shared.excluded.lock() {
        *excluded = list;
    }
}

/// C++ `LoadFromFile`: read `Current.xml` and replay its command lines
/// (`Load` then `Run`) — the standalone/autostart path.
pub fn load_from_file(shared: &Shared, path: &str) {
    // A file that parses into a layout is authoritative even if it holds no
    // Run line (a stopped state is a valid persisted state — falling back to
    // the .bak then would auto-start an older layout). The backup only covers
    // unreadable or corrupt primaries, written atomically by the UI.
    let primary_ok = std::fs::read_to_string(path)
        .map(|content| replay(shared, &content))
        .unwrap_or(false);
    if primary_ok {
        return;
    }

    let backup = format!("{path}.bak");
    match std::fs::read_to_string(&backup) {
        Ok(content) if replay(shared, &content) => {
            eprintln!("[LittleBigMouse.Hook] recovered startup configuration from {backup}")
        }
        Ok(_) => eprintln!("[LittleBigMouse.Hook] startup configuration and backup are invalid"),
        Err(error) => eprintln!(
            "[LittleBigMouse.Hook] cannot recover startup configuration from {path} or {backup}: {error}"
        ),
    }
}

/// Replay the `Load`/`Run` command lines from a serialized layout file. Runs
/// without a socket client, so it only handles the commands the file contains.
/// Returns whether a layout was successfully loaded; `Run` is only honoured
/// after a successful `Load` (a Run alone must not hook a stale engine).
fn replay(shared: &Shared, content: &str) -> bool {
    let mut loaded = false;
    for line in content.lines() {
        for command in protocol::parse(line) {
            match command {
                // One command per line here, so a Run is never in sight when the Load
                // is handled. It costs nothing: this is the startup path, where there
                // is no hook up to take down.
                Command::Load(xml) => loaded = load_layout(shared, &xml, false).is_some(),
                Command::Run if loaded => run(shared),
                _ => {}
            }
        }
    }
    loaded
}

/// Report current state (C++ `SendState`): `Running` when hooked, else `Paused`
/// when paused, else `Stopped`. `to = Some(id)` replies to one client; `None`
/// broadcasts to all listening clients.
fn send_state(server: &ServerHandle, to: Option<ClientId>, shared: &Shared) {
    let msg = if shared.hooked.load(Ordering::SeqCst) {
        protocol::RUNNING
    } else if shared.paused.load(Ordering::SeqCst) {
        protocol::PAUSED
    } else {
        protocol::STOPPED
    };

    match to {
        Some(id) => server.send_to(id, msg),
        None => server.broadcast(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A serialized Load command (as the UI writes to Current.xml) plus a Run,
    // exactly the two lines the standalone path replays.
    const LOAD_LINE: &str = concat!(
        r#"<CommandMessage Command="Load"><Payload>"#,
        r#"<ZonesLayout Algorithm="Strait" MaxTravelDistance="200"><MainZones>"#,
        r#"<Zone Id="0" Name="A"><PixelsBounds><Rect Left="0" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="500" Height="280"></Rect></PhysicalBounds></Zone>"#,
        r#"</MainZones></ZonesLayout></Payload></CommandMessage>"#,
    );

    #[test]
    fn replay_loads_layout_and_requests_hook() {
        let shared = Shared::new();
        let content = format!("{LOAD_LINE}\n<CommandMessage Command=\"Run\" Payload=\"\"/>\n");
        replay(&shared, &content);

        // Load populated the engine's layout...
        assert_eq!(shared.engine.lock().unwrap().layout.zones.len(), 1);
        // ...and Run requested hooking (pump_tid is 0 in the test, so the posted
        // WM_BREAK_LOOP is a no-op, but the desired state is set).
        assert!(shared.want_hook.load(Ordering::SeqCst));
    }

    #[test]
    fn load_run_over_a_hooked_engine_still_requests_hook() {
        // Load requests an ASYNC unhook; with the old `hooked` early-return in
        // run(), the Run right behind it was a silent no-op (the hook thread
        // had not processed the unhook yet) and the engine ended up stopped —
        // the UI play button needed a second click to apply an options change.
        let shared = Shared::new();
        shared.hooked.store(true, Ordering::SeqCst);
        let content = format!("{LOAD_LINE}\n<CommandMessage Command=\"Run\" Payload=\"\"/>\n");
        replay(&shared, &content);

        assert!(
            shared.want_hook.load(Ordering::SeqCst),
            "Run must express the desired state even while the previous hook is still up"
        );
    }

    // Same layout flagged as virtual: the daemon must accept the Load (so the
    // engine can be inspected) but refuse the Run that follows.
    const VIRTUAL_LOAD_LINE: &str = concat!(
        r#"<CommandMessage Command="Load"><Payload>"#,
        r#"<ZonesLayout Algorithm="Strait" MaxTravelDistance="200" Virtual="True"><MainZones>"#,
        r#"<Zone Id="0" Name="A"><PixelsBounds><Rect Left="0" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="500" Height="280"></Rect></PhysicalBounds></Zone>"#,
        r#"</MainZones></ZonesLayout></Payload></CommandMessage>"#,
    );

    #[test]
    fn virtual_layout_loads_but_run_never_hooks() {
        let shared = Shared::new();
        let content =
            format!("{VIRTUAL_LOAD_LINE}\n<CommandMessage Command=\"Run\" Payload=\"\"/>\n");
        replay(&shared, &content);

        // The layout IS loaded (inspection works)...
        let engine = shared.engine.lock().unwrap();
        assert_eq!(engine.layout.zones.len(), 1);
        assert!(engine.layout.virtual_layout, "the wire flag must be parsed");
        drop(engine);

        // ...but the hook must never be requested for it.
        assert!(
            !shared.want_hook.load(Ordering::SeqCst),
            "Run must be refused on a virtual layout"
        );
    }

    // The payload alone, as `load_layout` receives it once the CommandMessage
    // envelope is off.
    const ZONES_XML: &str = concat!(
        r#"<ZonesLayout Algorithm="Strait" MaxTravelDistance="200"><MainZones>"#,
        r#"<Zone Id="0" Name="A"><PixelsBounds><Rect Left="0" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="500" Height="280"></Rect></PhysicalBounds></Zone>"#,
        r#"</MainZones></ZonesLayout>"#,
    );

    #[test]
    fn a_frame_is_recognized_as_rehooking_by_its_run() {
        // The shape the UI actually sends for an Apply, and for every live-preview
        // tick: both commands in one frame.
        let frame = format!(
            "<Messages><CommandMessage Command=\"Load\"><Payload>{ZONES_XML}</Payload></CommandMessage><CommandMessage Command=\"Run\" Payload=\"\"/></Messages>"
        );
        assert!(frame_rehooks(&protocol::parse(&frame)));

        let load_only = format!(
            "<CommandMessage Command=\"Load\"><Payload>{ZONES_XML}</Payload></CommandMessage>"
        );
        assert!(
            !frame_rehooks(&protocol::parse(&load_only)),
            "a Load on its own — the virtual-layout inspection path — has nothing putting the hook back"
        );
    }

    #[test]
    fn a_load_a_run_follows_never_takes_the_hook_down() {
        let shared = Shared::new();
        shared.hooked.store(true, Ordering::SeqCst);
        shared.want_hook.store(true, Ordering::SeqCst);

        assert!(load_layout(&shared, ZONES_XML, true).is_some());

        assert_eq!(
            shared.unhook_requests.load(Ordering::SeqCst),
            0,
            "tearing the hooks down to put them straight back up is the whole cost being avoided"
        );
        assert!(shared.want_hook.load(Ordering::SeqCst));
        assert_eq!(shared.engine.lock().unwrap().layout.zones.len(), 1);
    }

    #[test]
    fn a_load_on_its_own_still_takes_the_hook_down() {
        // Nothing is putting it back, so leaving it up would hold the cursor to a
        // geometry the engine no longer knows.
        let shared = Shared::new();
        shared.hooked.store(true, Ordering::SeqCst);
        shared.want_hook.store(true, Ordering::SeqCst);

        assert!(load_layout(&shared, ZONES_XML, false).is_some());

        assert_eq!(shared.unhook_requests.load(Ordering::SeqCst), 1);
        assert!(!shared.want_hook.load(Ordering::SeqCst));
    }

    const DESKTOP: &str = r"C:\Windows\explorer.exe";

    /// A Load alone behind a Run the hook loop has not honoured yet: nothing is putting
    /// the hook back for this layout, so the one about to come up is taken back.
    #[test]
    fn a_load_on_its_own_takes_back_a_hook_not_installed_yet() {
        let shared = Shared::new();
        hook::request_hook(&shared);

        assert!(load_layout(&shared, ZONES_XML, false).is_some());

        assert!(!shared.want_hook.load(Ordering::SeqCst));
    }

    /// The same for a Run that finds an excluded application in front.
    #[test]
    fn a_run_over_an_excluded_application_takes_back_a_hook_not_installed_yet() {
        let shared = Shared::new();
        hook::request_hook(&shared);
        shared.paused.store(true, Ordering::SeqCst);

        hook_unless(&shared, true);

        assert!(!shared.want_hook.load(Ordering::SeqCst));

        hook::on_focus_changed(&shared, DESKTOP.to_string());
        assert!(
            shared.want_hook.load(Ordering::SeqCst),
            "leaving the application honours the Run"
        );
    }

    /// A UI listens. Its end is leaked: a client that is gone is dropped at the first
    /// broadcast, and the daemon would be standalone.
    fn with_a_ui(shared: &Shared) {
        let (server, ui) = ServerHandle::listened();
        std::mem::forget(ui);
        assert!(shared.server.set(server).is_ok());
    }

    /// An engine paused over an excluded application, as `on_focus_changed` leaves it,
    /// with a UI listening.
    fn paused_engine() -> Shared {
        let shared = Shared::new();
        with_a_ui(&shared);
        shared.paused.store(true, Ordering::SeqCst);
        shared.resume.store(true, Ordering::SeqCst);
        shared
    }

    /// A layout loaded for inspection while the engine is paused: leaving the
    /// application must not hook it. The Run that comes later is still honoured.
    #[test]
    fn a_load_on_its_own_withdraws_the_resume_of_a_paused_engine() {
        let shared = paused_engine();
        assert!(load_layout(&shared, ZONES_XML, false).is_some());
        hook::on_focus_changed(&shared, DESKTOP.to_string());
        assert!(!shared.want_hook.load(Ordering::SeqCst));

        let shared = paused_engine();
        assert!(load_layout(&shared, ZONES_XML, false).is_some());
        hook_unless(&shared, true);
        hook::on_focus_changed(&shared, DESKTOP.to_string());
        assert!(shared.want_hook.load(Ordering::SeqCst));
    }

    /// A game that changes the displays, start to finish: paused, the hook taken back, the
    /// new layout handed over by the UI while the game is still in front, the game left.
    /// The engine runs, on the new layout. The same through a screen gone off and back.
    #[test]
    fn a_game_that_changes_the_displays_gives_the_engine_back_when_it_is_left() {
        const GAME: &str = r"C:\Games\game.exe";
        for screen_off in [false, true] {
            let mut shared = Shared::new();
            with_a_ui(&shared);
            shared.monitors_now = laptop_docked;
            *shared.excluded.lock().unwrap() = vec![r"\Games\".to_string()];
            assert!(load_layout(&shared, ZONES_XML, true).is_some());
            hook::request_hook(&shared);
            shared.hooked.store(true, Ordering::SeqCst);

            hook::on_focus_changed(&shared, GAME.to_string());
            shared.hooked.store(false, Ordering::SeqCst);
            if screen_off {
                hook::on_suspend(&shared);
                hook::on_resume(&shared);
            } else {
                hook::on_display_changed(&shared);
            }

            // The UI's Load+Run; what `run` asks the desktop is answered here.
            assert!(load_layout(&shared, DOCKED_XML, true).is_some());
            let excluded = hook::adopt_foreground_path(&shared, Some(GAME));
            hook_unless(&shared, excluded);
            assert!(!shared.want_hook.load(Ordering::SeqCst), "over the game");

            hook::on_focus_changed(&shared, DESKTOP.to_string());
            assert!(shared.want_hook.load(Ordering::SeqCst), "{screen_off}");
            assert_eq!(shared.engine.lock().unwrap().layout.main_zones.len(), 2);
        }
    }

    /// The application left between the question and the answer: the focus thread put the
    /// hook back, and refusing the Run must not take that away for good.
    #[test]
    fn an_application_left_while_its_run_is_refused_still_gives_the_engine_back() {
        let shared = Shared::new();
        shared.paused.store(true, Ordering::SeqCst);
        shared.resume.store(true, Ordering::SeqCst);

        hook::on_focus_changed(&shared, DESKTOP.to_string());
        hook_unless(&shared, true);

        assert!(shared.want_hook.load(Ordering::SeqCst));
        assert!(!shared.resume.load(Ordering::SeqCst));
    }

    /// Stopped by the user after such a Run: leaving the application, or loading a
    /// layout, starts nothing.
    #[test]
    fn a_stop_after_a_refused_run_stays_a_stop() {
        let shared = Shared::new();
        shared.paused.store(true, Ordering::SeqCst);
        hook_unless(&shared, true);
        // `Command::Stop`
        hook::stand_down(&shared);
        shared.paused.store(false, Ordering::SeqCst);

        hook::on_focus_changed(&shared, DESKTOP.to_string());
        assert!(load_layout(&shared, ZONES_XML, false).is_some());

        assert!(!shared.want_hook.load(Ordering::SeqCst));
    }

    /// A refused Run, or a frame whose layout does not parse, over a hook that has not
    /// been installed yet: it would come up on a layout just judged unfit (#607).
    #[test]
    fn an_unfit_layout_takes_back_a_hook_not_installed_yet() {
        let mut shared = Shared::new();
        shared.monitors_now = laptop_alone;
        hook::request_hook(&shared);
        receive(&shared, &docked_frame());
        assert!(!shared.want_hook.load(Ordering::SeqCst), "refused");

        hook::request_hook(&shared);
        assert!(load_layout(&shared, "not a layout", true).is_none());
        assert!(!shared.want_hook.load(Ordering::SeqCst), "not parsed");
    }

    /// Standalone, no UI is there to send a Run: the application left, the engine comes
    /// back if the layout still fits the desktop, and only then.
    #[test]
    fn standalone_a_withdrawn_resume_is_decided_on_the_desktop_of_the_moment() {
        for (monitors, fits) in [
            (laptop_docked as fn() -> Option<Vec<Rect<i32>>>, true),
            (laptop_alone, false),
        ] {
            let mut shared = paused_engine();
            shared.server = Default::default();
            shared.monitors_now = monitors;
            assert!(load_layout(&shared, DOCKED_XML, true).is_some());
            hook::on_display_changed(&shared);
            hook::on_focus_changed(&shared, DESKTOP.to_string());
            assert_eq!(shared.want_hook.load(Ordering::SeqCst), fits);
        }
    }

    /// The same with the engine paused: leaving the application is no way around it.
    #[test]
    fn an_unfit_layout_withdraws_the_resume_of_a_paused_engine() {
        let mut shared = paused_engine();
        shared.monitors_now = laptop_alone;
        receive(&shared, &docked_frame());
        hook::on_focus_changed(&shared, DESKTOP.to_string());
        assert!(!shared.want_hook.load(Ordering::SeqCst), "refused");

        let shared = paused_engine();
        assert!(load_layout(&shared, "not a layout", true).is_none());
        hook::on_focus_changed(&shared, DESKTOP.to_string());
        assert!(!shared.want_hook.load(Ordering::SeqCst), "not parsed");
    }

    #[test]
    fn touch_option_replays_and_old_layout_clears_it() {
        let shared = Shared::new();
        let line = LOAD_LINE.replace(
            r#"<ZonesLayout Algorithm="Strait""#,
            r#"<ZonesLayout TouchMouseIndependent="True" RestoreKeyboardFocus="True" Algorithm="Strait""#,
        );
        replay(&shared, &format!("{line}\n"));
        assert!(shared.touch_mouse_independent.load(Ordering::SeqCst));
        assert!(shared.restore_keyboard_focus.load(Ordering::SeqCst));
        let generation = shared.touch_generation.load(Ordering::SeqCst);
        replay(&shared, &format!("{LOAD_LINE}\n"));
        assert!(!shared.touch_mouse_independent.load(Ordering::SeqCst));
        assert!(!shared.restore_keyboard_focus.load(Ordering::SeqCst));
        assert_ne!(shared.touch_generation.load(Ordering::SeqCst), generation);
    }

    #[test]
    fn a_layout_carries_the_rescue_shortcut() {
        // It travels with the layout like every other daemon-side setting, which is
        // what gets it to a standalone daemon replaying Current.xml at boot.
        let shared = Shared::new();
        let line = LOAD_LINE.replace(
            r#"<ZonesLayout Algorithm="Strait""#,
            r#"<ZonesLayout RescueShortcut="Ctrl+Alt+F9" Algorithm="Strait""#,
        );
        replay(&shared, &format!("{line}\n"));

        assert_eq!(
            *shared.rescue_shortcut.lock().unwrap(),
            "Ctrl+Alt+F9",
            "the daemon must adopt what the layout names"
        );
    }

    #[test]
    fn a_layout_naming_no_shortcut_keeps_the_default() {
        // Layouts written by an older UI have no such attribute; the rescue must
        // still exist for them.
        let shared = Shared::new();
        replay(&shared, &format!("{LOAD_LINE}\n"));

        assert_eq!(
            *shared.rescue_shortcut.lock().unwrap(),
            crate::shortcut::DEFAULT
        );
    }

    // Two monitors side by side, as a docked laptop sees them.
    const DOCKED_XML: &str = concat!(
        r#"<ZonesLayout Algorithm="Strait" MaxTravelDistance="200"><MainZones>"#,
        r#"<Zone Id="0" Name="Laptop"><PixelsBounds><Rect Left="0" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="344" Height="194"></Rect></PhysicalBounds></Zone>"#,
        r#"<Zone Id="1" Name="Dock"><PixelsBounds><Rect Left="1920" Top="0" Width="2560" Height="1440"></Rect></PixelsBounds><PhysicalBounds><Rect Left="344" Top="0" Width="597" Height="336"></Rect></PhysicalBounds></Zone>"#,
        r#"</MainZones></ZonesLayout>"#,
    );

    fn docked_frame() -> String {
        format!(
            "<Messages><CommandMessage Command=\"Load\"><Payload>{DOCKED_XML}</Payload></CommandMessage><CommandMessage Command=\"Run\" Payload=\"\"/></Messages>"
        )
    }

    fn laptop_alone() -> Option<Vec<Rect<i32>>> {
        Some(vec![Rect::new(0, 0, 1920, 1080)])
    }

    fn laptop_docked() -> Option<Vec<Rect<i32>>> {
        Some(vec![
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 2560, 1440),
        ])
    }

    fn desktop_unknown() -> Option<Vec<Rect<i32>>> {
        None
    }

    fn receive(shared: &Shared, frame: &str) {
        receive_message(frame, 1, &ServerHandle::detached(), shared);
    }

    #[test]
    fn a_layout_drawn_for_an_unplugged_display_is_not_hooked() {
        // #607: the dock is gone, the laptop woke alone, and the layout that arrives
        // still has a zone where the dock's monitor used to be. Hooking it would clip
        // the cursor to the edge of a display that is not there.
        let mut shared = Shared::new();
        shared.monitors_now = laptop_alone;

        receive(&shared, &docked_frame());

        assert!(
            !shared.want_hook.load(Ordering::SeqCst),
            "a Run over a layout the desktop no longer matches must be refused"
        );
        // The layout itself is loaded — it parsed — only the Run is declined.
        assert_eq!(shared.engine.lock().unwrap().layout.main_zones.len(), 2);
    }

    #[test]
    fn a_layout_matching_the_attached_displays_is_hooked() {
        let mut shared = Shared::new();
        shared.monitors_now = laptop_docked;

        receive(&shared, &docked_frame());

        assert!(shared.want_hook.load(Ordering::SeqCst));
    }

    #[test]
    fn a_desktop_the_platform_cannot_describe_leaves_the_layout_unjudged() {
        // Linux today: no monitor enumeration, so nothing is refused on its account.
        let mut shared = Shared::new();
        shared.monitors_now = desktop_unknown;

        receive(&shared, &docked_frame());

        assert!(shared.want_hook.load(Ordering::SeqCst));
    }

    #[test]
    fn a_stale_layout_loaded_over_a_hooked_engine_takes_the_hook_down() {
        // A Load+Run frame keeps the hook alive across the swap. When the swapped-in
        // layout is then refused, the engine must not be left running it.
        let mut shared = Shared::new();
        shared.monitors_now = laptop_alone;
        shared.hooked.store(true, Ordering::SeqCst);
        shared.want_hook.store(true, Ordering::SeqCst);

        receive(&shared, &docked_frame());

        assert!(
            !shared.want_hook.load(Ordering::SeqCst),
            "the hook must be asked down along with the refusal"
        );
    }

    #[test]
    fn phantom_zones_are_the_main_zones_on_no_display() {
        let layout = ZonesLayout::from_xml(DOCKED_XML).unwrap();

        assert!(phantom_zones(&layout, &laptop_docked().unwrap()).is_empty());
        assert_eq!(
            phantom_zones(&layout, &laptop_alone().unwrap()),
            vec!["Dock".to_string()]
        );
        // The desktop reshaped rather than shrank: the remaining monitor moved to the
        // origin, so the stale laptop zone now sits on nothing at all.
        assert_eq!(
            phantom_zones(&layout, &[Rect::new(-1920, 0, 1920, 1080)]),
            vec!["Laptop".to_string(), "Dock".to_string()]
        );
        // Overlap, not equality: a monitor reporting a slightly different rectangle
        // (a mode change the UI has not rebuilt for yet) is still a display under
        // the zone, not a phantom.
        assert!(phantom_zones(
            &layout,
            &[Rect::new(0, 0, 1600, 900), Rect::new(1600, 0, 3840, 2160)]
        )
        .is_empty());
        // A shared border is not shared area.
        assert_eq!(
            phantom_zones(&layout, &[Rect::new(4480, 0, 1920, 1080)]),
            vec!["Laptop".to_string(), "Dock".to_string()]
        );
    }

    #[test]
    fn a_run_behind_a_failed_load_does_not_hook_the_previous_layout() {
        // The live-frame twin of `run_without_a_successful_load_is_ignored`: the UI
        // sent a layout the daemon could not parse, then Run. The engine still holds
        // the previous layout, which is not what the UI believes is running.
        let mut shared = Shared::new();
        shared.monitors_now = laptop_docked;
        receive(&shared, &docked_frame());
        assert!(shared.want_hook.load(Ordering::SeqCst));
        shared.hooked.store(true, Ordering::SeqCst);

        receive(
            &shared,
            // Well-formed as a frame, so both commands are seen; not a layout at all.
            "<Messages><CommandMessage Command=\"Load\"><Payload><NotALayout/></Payload></CommandMessage><CommandMessage Command=\"Run\" Payload=\"\"/></Messages>",
        );

        assert!(
            !shared.want_hook.load(Ordering::SeqCst),
            "a Run behind a Load that did not parse must not re-hook the old layout"
        );
        assert_eq!(
            shared.unhook_requests.load(Ordering::SeqCst),
            1,
            "and the hook that was kept up for the swap must come down"
        );
        // The previous layout is still what the engine holds — only the hook is gone.
        assert_eq!(shared.engine.lock().unwrap().layout.main_zones.len(), 2);
    }

    #[test]
    fn run_without_a_successful_load_is_ignored() {
        let shared = Shared::new();
        replay(&shared, "<CommandMessage Command=\"Run\" Payload=\"\"/>\n");
        assert!(
            !shared.want_hook.load(Ordering::SeqCst),
            "a Run alone must not hook an engine with no layout"
        );
    }

    #[test]
    fn corrupt_primary_recovers_last_good_backup() {
        let shared = Shared::new();
        let id = format!("{}-{:?}", std::process::id(), std::thread::current().id());
        let path = std::env::temp_dir().join(format!("lbm-current-{id}.xml"));
        let backup = format!("{}.bak", path.display());
        std::fs::write(&path, "<truncated").unwrap();
        std::fs::write(
            &backup,
            format!("{LOAD_LINE}\n<CommandMessage Command=\"Run\" Payload=\"\"/>\n"),
        )
        .unwrap();

        load_from_file(&shared, path.to_str().unwrap());

        assert_eq!(shared.engine.lock().unwrap().layout.zones.len(), 1);
        assert!(shared.want_hook.load(Ordering::SeqCst));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&backup);
    }

    #[test]
    fn valid_stopped_primary_does_not_fall_back_to_backup() {
        // A primary holding only a Load (user stopped, state persisted) is
        // authoritative: the backup must not auto-start an older layout.
        let shared = Shared::new();
        let id = format!("{}-{:?}", std::process::id(), std::thread::current().id());
        let path = std::env::temp_dir().join(format!("lbm-stopped-{id}.xml"));
        let backup = format!("{}.bak", path.display());
        std::fs::write(&path, format!("{LOAD_LINE}\n")).unwrap();
        std::fs::write(
            &backup,
            format!("{LOAD_LINE}\n<CommandMessage Command=\"Run\" Payload=\"\"/>\n"),
        )
        .unwrap();

        load_from_file(&shared, path.to_str().unwrap());

        assert_eq!(shared.engine.lock().unwrap().layout.zones.len(), 1);
        assert!(
            !shared.want_hook.load(Ordering::SeqCst),
            "backup must not override a valid stopped state"
        );
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&backup);
    }
}
