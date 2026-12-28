//! The reconciler against its specification: the C# tests of
//! `DisplayChangeCoordinator` and `EngineController` (`LittleBigMouse.Ui.Avalonia.Tests`),
//! one Rust test per C# test, on a virtual clock instead of shrunk real delays.
//!
//! The C# classes were tested in isolation, each with fakes for the other; here they
//! are one state machine, so where a C# test counted calls into its neighbour (a
//! "reconcile" of the coordinator is the engine's re-hook), the Rust test checks what
//! that call does.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use lbm_agent::reconcile::{
    Effect, EngineState, HookEvent, Input, LayoutState, Reconciler, Timings, Wake, World,
};

/// C#'s `Fast` timings: the debounce and the settle steps of `DisplayChangeCoordinatorTests`
/// (cap 4), the watchdog of `EngineControllerTests` (3 stable steps, 6 restarts, 60 steps).
fn fast() -> Timings {
    Timings {
        debounce: Duration::from_millis(1),
        stability_step: Duration::from_millis(1),
        stability_max_steps: 4,
        incomplete_step: Duration::from_millis(100),
        incomplete_max_checks: 3,
        watchdog_step: Duration::from_millis(1),
        watchdog_stable_steps: 3,
        watchdog_max_restarts: 6,
        watchdog_max_steps: 60,
    }
}

/// The display configuration and the layout, as the reconciler sees them.
struct FakeWorld {
    signature: Box<dyn FnMut() -> String>,
    signature_reads: u32,
    rebuilds: u32,
    layout: Option<LayoutState>,
    /// A preview is held (set by the test, as the runtime does before `Input::Preview`).
    preview: bool,
    /// The fingerprint of the zones this agent would send, if it has a layout.
    wanted: Option<String>,
    /// What each rebuild adopts, when the world says ([`World::built_signature`]).
    adopts: Option<Box<dyn FnMut() -> String>>,
    adopted: Option<String>,
    /// The read begun at the last change is still under way ([`World::displays_read_since`]).
    reading: bool,
}

/// The display of the desktop a [`Harness::over`] reading with `-short` leaves out.
const MISSING: &str = r"\\.\DISPLAY1";

impl World for FakeWorld {
    fn display_signature(&mut self) -> String {
        self.signature_reads += 1;
        (self.signature)()
    }

    fn rebuild_layout(&mut self) {
        self.rebuilds += 1;
        self.adopted = self.adopts.as_mut().map(|adopts| adopts());
    }

    fn built_signature(&mut self) -> Option<String> {
        self.adopted.clone()
    }

    fn displays_read_since(&self) -> bool {
        !self.reading
    }

    fn missing_displays(&self) -> Vec<String> {
        match &self.adopted {
            Some(adopted) if adopted.contains("-short") => vec![MISSING.to_owned()],
            _ => Vec::new(),
        }
    }

    fn layout(&self) -> Option<LayoutState> {
        self.layout
    }

    fn set_enabled(&mut self, enabled: bool) {
        if let Some(layout) = &mut self.layout {
            layout.enabled = enabled;
        }
    }

    fn end_preview(&mut self) {
        self.preview = false;
    }

    fn wanted_fingerprint(&mut self) -> Option<String> {
        self.wanted.clone()
    }
}

/// C#'s `FakeDaemon` and `FakePersistence`: the commands sent, the writes made; a Start
/// "sticks" (the hook reports Running) once `starts_before_it_sticks` Starts were sent.
struct Harness {
    reconciler: Reconciler,
    world: FakeWorld,
    now: Duration,
    timers: Vec<(Duration, Wake)>,
    commands: Vec<&'static str>,
    starts_before_it_sticks: u32,
    enabled_writes: Vec<bool>,
    layout_writes: u32,
    /// Times the desktop background was asked to be put back.
    repaints: u32,
}

impl Harness {
    fn new(timings: Timings, layout: Option<LayoutState>) -> Self {
        let mut h = Harness {
            reconciler: Reconciler::new(timings),
            world: FakeWorld {
                signature: Box::new(|| "one-monitor".to_owned()),
                signature_reads: 0,
                rebuilds: 0,
                layout,
                preview: false,
                wanted: None,
                adopts: None,
                adopted: None,
                reading: false,
            },
            now: Duration::ZERO,
            timers: Vec::new(),
            commands: Vec::new(),
            starts_before_it_sticks: 0,
            enabled_writes: Vec::new(),
            layout_writes: 0,
            repaints: 0,
        };
        // C#'s FakeDaemon starts out Stopped.
        h.send(Input::Hook(HookEvent::Stopped));
        h
    }

    fn enabled() -> Self {
        Self::new(fast(), Some(layout(true)))
    }

    /// Displays read as the cell says, each rebuild adopting what it says then: the
    /// real world's one read. A reading with `-short` in it lacks [`MISSING`].
    fn over(first: &'static str) -> (Self, Rc<Cell<&'static str>>) {
        let mut h = Self::enabled();
        let now = Rc::new(Cell::new(first));
        let (read, adopt) = (now.clone(), now.clone());
        h.world.signature = Box::new(move || read.get().to_owned());
        h.world.adopts = Some(Box::new(move || adopt.get().to_owned()));
        (h, now)
    }

    /// The timers of the display flow still to come, stale ones included.
    fn display_timers(&self) -> usize {
        self.timers
            .iter()
            .filter(|(_, wake)| matches!(wake, Wake::Display(_)))
            .count()
    }

    fn set_signature(&mut self, signature: &'static str) {
        self.world.signature = Box::new(move || signature.to_owned());
    }

    fn starts(&self) -> usize {
        self.commands.iter().filter(|c| **c == "Start").count()
    }

    fn send(&mut self, input: Input) {
        let effects = self.reconciler.handle(input.clone(), &mut self.world);
        if std::env::var_os("TRACE").is_some() {
            eprintln!("{:?} {input:?} -> {effects:?}", self.now);
        }
        for effect in effects {
            match effect {
                Effect::Start => {
                    self.commands.push("Start");
                    if self.starts() >= self.starts_before_it_sticks as usize {
                        self.send(Input::Hook(HookEvent::Running));
                    }
                }
                Effect::Preview => {
                    // Load+Run in one frame: the hook ends up hooked.
                    self.commands.push("Preview");
                    self.send(Input::Hook(HookEvent::Running));
                }
                Effect::Stop => {
                    self.commands.push("Stop");
                    self.send(Input::Hook(HookEvent::Stopped));
                }
                Effect::SaveEnabled => self
                    .enabled_writes
                    .push(self.world.layout.is_some_and(|l| l.enabled)),
                Effect::SaveLayout => self.layout_writes += 1,
                Effect::WakeAfter { wake, after } => self.timers.push((self.now + after, wake)),
                Effect::ProcessSeen(_) => {}
                Effect::Wallpaper => self.repaints += 1,
            }
        }
    }

    /// Runs the timers due within `span`, in time order.
    fn advance(&mut self, span: Duration) {
        let end = self.now + span;
        while let Some(i) = (0..self.timers.len())
            .filter(|&i| self.timers[i].0 <= end)
            .min_by_key(|&i| self.timers[i].0)
        {
            let (at, wake) = self.timers.remove(i);
            self.now = at;
            self.send(Input::Wake(wake));
        }
        self.now = end;
    }

    /// Runs every timer until none is left (a hung flow would fail the cap).
    fn settle(&mut self) {
        for _ in 0..10_000 {
            if self.timers.is_empty() {
                return;
            }
            self.advance(Duration::from_millis(1));
        }
        panic!("timers never ran out: {:?}", self.timers);
    }
}

fn layout(enabled: bool) -> LayoutState {
    LayoutState {
        enabled,
        is_virtual: false,
        saved: true,
    }
}

//==================//
// Display changes  //
//==================//

/// Every rebuild repaints: the span was cut for screens that are no longer where they
/// were, so a desktop change that leaves the wallpaper alone leaves it wrong.
#[test]
fn a_rebuild_puts_the_desktop_background_back() {
    let mut h = Harness::enabled();
    let at_boot = h.repaints;

    h.set_signature("two-monitors");
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.repaints, at_boot + 1);
}

/// And a change that settles back onto the same configuration does not: nothing was
/// rebuilt, so the slices still describe the screens that are there.
#[test]
fn a_change_that_rebuilds_nothing_repaints_nothing() {
    let mut h = Harness::enabled();
    h.set_signature("two-monitors");
    h.send(Input::DisplayChanged);
    h.settle();
    let after_the_rebuild = h.repaints;

    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 1, "the same configuration");
    assert_eq!(h.repaints, after_the_rebuild);
}

/// The manual Refresh (#443) is a rebuild like any other.
#[test]
fn a_refresh_repaints_too() {
    let mut h = Harness::enabled();
    let before = h.repaints;

    h.send(Input::Refresh);
    h.settle();

    assert_eq!(h.repaints, before + 1);
}

/// C#: `DisplayChangeCoordinatorTests.TheFirstChangeAlwaysRebuilds`.
#[test]
fn the_first_change_always_rebuilds() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.starts(), 1);
    assert_eq!(h.reconciler.last_built_signature(), "one-monitor");
}

/// C#: `ABurstOfChangesCollapsesIntoASingleRebuild` — ten notifications, one layout.
#[test]
fn a_burst_of_changes_collapses_into_a_single_rebuild() {
    let mut h = Harness::enabled();
    for _ in 0..10 {
        h.send(Input::DisplayChanged);
    }
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.starts(), 1);
}

/// C#: `ABurstThatKeepsChangingTheConfigurationStillRebuildsOnce` — the wake-from-sleep
/// shape: only the final, settled signature is built.
#[test]
fn a_burst_that_keeps_changing_the_configuration_still_rebuilds_once() {
    let mut h = Harness::enabled();
    for step in ["detaching", "one-monitor", "two-monitors"] {
        h.set_signature(step);
        h.send(Input::DisplayChanged);
    }
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.reconciler.last_built_signature(), "two-monitors");
}

/// C#: `AConfigurationThatSettlesBackToItselfIsReHookedNotRebuilt` — a DPMS blink, a
/// mode re-apply: the hook unhooked itself over the change, so it is re-hooked, and
/// nothing is rebuilt.
#[test]
fn a_configuration_that_settles_back_to_itself_is_re_hooked_not_rebuilt() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();

    h.send(Input::Hook(HookEvent::DisplayChanged));
    h.send(Input::Hook(HookEvent::Stopped)); // the hook unhooks itself over any change
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.starts(), 2, "re-hooked");
}

/// C#: `AChangedConfigurationRebuildsAgain`.
#[test]
fn a_changed_configuration_rebuilds_again() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.set_signature("two-monitors");
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 2);
    assert_eq!(h.reconciler.last_built_signature(), "two-monitors");
}

/// C#: `WhileTheDisplayIsOffNothingIsEvenRead` — no work starts at all.
#[test]
fn while_the_display_is_off_nothing_is_even_read() {
    let mut h = Harness::enabled();
    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.signature_reads, 0);
    assert_eq!(h.world.rebuilds, 0);
    assert!(h.commands.is_empty());
}

/// What the layout says of the displays is only to be believed once their changes are in it.
#[test]
fn the_layout_is_up_to_date_once_a_change_is_looked_into() {
    let mut h = Harness::enabled();
    assert!(h.reconciler.up_to_date());
    h.send(Input::DisplayChanged);
    assert!(!h.reconciler.up_to_date());
    h.settle();
    assert!(h.reconciler.up_to_date());

    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::DisplayChanged);
    h.settle();
    assert!(!h.reconciler.up_to_date(), "nothing is read meanwhile");
    h.send(Input::Hook(HookEvent::Resumed));
    assert!(!h.reconciler.up_to_date(), "still to be read");
    h.settle();
    assert!(h.reconciler.up_to_date());
}

/// C#: `ADisplayGoingOffMidSettleDropsTheRebuild`.
#[test]
fn a_display_going_off_mid_settle_drops_the_rebuild() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(1)); // debounced, settling
    h.send(Input::Hook(HookEvent::Suspended));
    h.settle();

    assert_eq!(h.world.rebuilds, 0);
    assert_eq!(h.reconciler.last_built_signature(), "");
}

/// C#: `RefreshRebuildsWhatTheGuardWouldHaveSkipped` (#443) — and realigns the guard.
#[test]
fn refresh_rebuilds_what_the_guard_would_have_skipped() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Refresh);

    assert_eq!(h.world.rebuilds, 2);
    assert_eq!(h.starts(), 2);

    h.send(Input::Hook(HookEvent::Stopped));
    h.send(Input::DisplayChanged);
    h.settle();
    assert_eq!(
        h.world.rebuilds, 2,
        "the guard knows the refreshed signature"
    );
    assert_eq!(h.starts(), 3, "re-hooked instead");
}

/// C#: `RefreshDoesNothingWhileTheDisplayIsOff`.
#[test]
fn refresh_does_nothing_while_the_display_is_off() {
    let mut h = Harness::enabled();
    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::Refresh);

    assert_eq!(h.world.rebuilds, 0);
}

/// The layout made of one report, the signature read after it of a newer one: the
/// guard keeps what the layout was made of, and the change the newer report is gets
/// its rebuild (#849 review: during a Refresh the signature read took the new
/// connector, the layout kept the old one, and the settle that followed skipped it).
#[test]
fn the_guard_keeps_what_the_layout_was_made_of_not_a_newer_read() {
    for refresh in [false, true] {
        let mut h = Harness::enabled();
        h.set_signature("old");
        h.world.adopts = Some(Box::new(|| "old".to_owned()));
        h.send(Input::DisplayChanged);
        h.settle();
        assert_eq!(h.world.rebuilds, 1);

        // The next rebuild adopts the old report; a newer one is what is read after.
        h.set_signature("new");
        if refresh {
            h.send(Input::Refresh);
        } else {
            h.send(Input::DisplayChanged);
            h.settle();
        }
        assert_eq!(h.world.rebuilds, 2);
        assert_eq!(
            h.reconciler.last_built_signature(),
            "old",
            "refresh: {refresh}"
        );

        // The newer report's own notice: rebuilt, not taken for done.
        h.world.adopts = Some(Box::new(|| "new".to_owned()));
        h.send(Input::DisplayChanged);
        h.settle();
        assert_eq!(h.world.rebuilds, 3, "refresh: {refresh}");
        assert_eq!(h.reconciler.last_built_signature(), "new");
    }
}

/// C#: `AFlappingConfigurationDoesNotHangTheSettleLoop` — it builds what it last saw.
#[test]
fn a_flapping_configuration_does_not_hang_the_settle_loop() {
    let mut h = Harness::enabled();
    let mut flapping = 0;
    h.world.signature = Box::new(move || {
        flapping += 1;
        format!("flap-{flapping}")
    });
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    // One read after the debounce, then the four capped re-reads.
    assert_eq!(h.reconciler.last_built_signature(), "flap-5");
}

//======================//
// Incomplete layouts   //
//======================//
//
// After a wake the desktop can list a display the devices do not have yet (#855, fixed
// on master by #856): the layout is made without it, and the cursor meets a wall.

/// The devices catch up without a word: no display event follows, the agent looks again
/// by itself.
#[test]
fn a_layout_short_of_a_display_is_rebuilt_once_the_display_is_there() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(50));
    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.starts(), 1, "hooked meanwhile, short as it is");

    now.set("three");
    h.settle();

    assert_eq!(h.world.rebuilds, 2);
    assert_eq!(h.starts(), 2);
    assert_eq!(h.reconciler.last_built_signature(), "three");
}

/// A display never listed (some virtual ones): the re-reads end, and cost neither a
/// rebuild nor a word to the hook. Nor do later events start them again, however many
/// (an HDR TV's power-save blinks fire hundreds, #412).
#[test]
fn a_display_that_never_comes_is_given_up_on() {
    let (mut h, _) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.settle(); // panics if the timers never run out
    assert_eq!(
        h.world.signature_reads,
        2 + 3,
        "settled, then three re-reads"
    );

    for _ in 0..50 {
        h.send(Input::DisplayChanged);
        h.settle();
    }

    assert_eq!(
        h.world.signature_reads,
        2 + 3 + 50 * 2,
        "settled, no re-read"
    );
    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.starts(), 1);
    assert_eq!(h.repaints, 1);
}

/// Given up on, not forgotten: when it comes at last, with an event, it is built. And
/// going short again is a new case.
#[test]
fn a_display_given_up_on_is_built_when_it_comes() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.settle();

    now.set("three");
    h.send(Input::DisplayChanged);
    h.settle();
    assert_eq!(h.reconciler.last_built_signature(), "three");

    now.set("three-short");
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(50));
    now.set("three");
    h.settle();
    assert_eq!(h.reconciler.last_built_signature(), "three");
    assert_eq!(h.world.rebuilds, 4);
}

/// Devices that keep changing without ever being complete: the re-reads are counted
/// over all of them, not per state.
#[test]
fn devices_that_flap_while_incomplete_do_not_keep_it_going() {
    let mut h = Harness::enabled();
    let turn = Rc::new(Cell::new(0));
    let (read, adopt) = (turn.clone(), turn.clone());
    // Two reads agree, then the next two are another state: each re-read rebuilds.
    h.world.signature = Box::new(move || {
        turn.set(turn.get() + 1);
        format!("{}-short", (read.get() + 1) / 2)
    });
    h.world.adopts = Some(Box::new(move || format!("{}-short", (adopt.get() + 1) / 2)));

    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 1 + 3);
}

/// A display change while a re-read is waiting takes over: one chain of re-reads, with
/// all its checks.
#[test]
fn a_newer_change_takes_over_a_waiting_re_read() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(50));

    h.send(Input::DisplayChanged);
    h.settle();
    assert_eq!(h.world.signature_reads, 2 + 2 + 3);
    assert_eq!(h.world.rebuilds, 1);

    now.set("two");
    h.send(Input::DisplayChanged);
    h.settle();
    assert_eq!(h.reconciler.last_built_signature(), "two");
}

/// The display goes off: nothing is read any more. Its Resumed takes up where it was.
#[test]
fn the_display_going_off_drops_the_re_read_and_its_return_takes_it_up() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(50));
    let reads = h.world.signature_reads;

    h.send(Input::Hook(HookEvent::Suspended));
    h.settle();
    assert_eq!(h.world.signature_reads, reads);

    h.send(Input::Hook(HookEvent::Resumed));
    h.advance(Duration::from_millis(50));
    now.set("three");
    h.settle();
    assert_eq!(h.reconciler.last_built_signature(), "three");
    assert_eq!(h.world.rebuilds, 2);
}

/// Given up on at one wake, a display is looked for again at the next: a wake is when
/// the devices lag, and nothing else may say that they caught up (#878 review).
#[test]
fn a_wake_gives_a_display_given_up_on_another_chance() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.settle();
    let reads = h.world.signature_reads;

    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::Hook(HookEvent::Resumed));
    h.settle();
    assert_eq!(h.world.signature_reads, reads + 2 + 3, "capped again");
    assert_eq!(h.world.rebuilds, 1);

    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::Hook(HookEvent::Resumed));
    h.advance(Duration::from_millis(50));
    now.set("three");
    h.settle();
    assert_eq!(h.reconciler.last_built_signature(), "three");
    assert_eq!(h.world.rebuilds, 2);
}

/// After a wake the engine is watched over at once, not once the re-reads are done:
/// the layout is short, the mice still have to be hooked.
#[test]
fn the_resume_watchdog_does_not_wait_for_the_re_reads() {
    let (mut h, _) = Harness::over("three-short");
    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::Hook(HookEvent::Resumed));
    h.starts_before_it_sticks = 3;

    h.advance(Duration::from_millis(50));

    assert_eq!(h.world.signature_reads, 2, "no re-read yet");
    assert_eq!(h.starts(), 3);
    assert_eq!(h.reconciler.engine(), EngineState::Running);
}

/// Refresh checks its layout too, in place of the re-read already waiting, and gives a
/// display given up on another chance.
#[test]
fn a_refresh_starts_the_re_reads_over() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(50));
    let reads = h.world.signature_reads;

    h.send(Input::Refresh);
    h.settle();
    assert_eq!(h.world.signature_reads, reads + 3, "one chain, not two");
    assert_eq!(h.world.rebuilds, 2);

    h.send(Input::Refresh);
    now.set("three");
    h.settle();
    assert_eq!(h.reconciler.last_built_signature(), "three");
    assert_eq!(h.world.rebuilds, 4);
}

/// A Refresh in the middle of a display change leaves it its own timer: the change ends
/// with its check.
#[test]
fn a_refresh_during_a_display_change_adds_no_second_flow() {
    let (mut h, _) = Harness::over("three-short");
    h.send(Input::DisplayChanged);
    h.send(Input::Refresh);
    assert_eq!(h.display_timers(), 1);

    h.settle();
    assert_eq!(h.world.signature_reads, 2 + 3);
    assert_eq!(h.world.rebuilds, 1);
}

/// The first layout, at logon, can be short too.
#[test]
fn the_first_layout_is_checked_as_well() {
    let (mut h, now) = Harness::over("three-short");
    h.send(Input::Boot);
    now.set("three");
    h.settle();
    assert_eq!(h.world.rebuilds, 2);
    assert_eq!(h.reconciler.last_built_signature(), "three");
}

/// The tools that read the displays answer after the settle loop, which had the last
/// report twice: the engine is hooked at once on the layout of that one, but the layout
/// is not said up to date before what they say is in it, whether it is the same or not.
#[test]
fn a_layout_is_up_to_date_once_the_displays_are_read_since_their_change() {
    for (event, after) in [
        (HookEvent::DisplayChanged, "two"),
        (HookEvent::Resumed, "two"),
        (HookEvent::Resumed, "one"),
    ] {
        let (mut h, now) = Harness::over("one");
        h.send(Input::DisplayChanged);
        h.settle();
        assert!(h.reconciler.up_to_date());
        // The hook unhooks itself over it.
        h.send(Input::Hook(HookEvent::Stopped));
        let starts = h.starts();
        if event == HookEvent::Resumed {
            h.send(Input::Hook(HookEvent::Suspended));
        }
        h.send(Input::Hook(event.clone()));
        h.world.reading = true;
        h.advance(Duration::from_millis(50));
        assert!(!h.reconciler.up_to_date(), "{event:?}, {after}");
        assert!(h.starts() > starts, "hooked meanwhile");
        // A Refresh reads the same old report.
        h.send(Input::Refresh);
        h.advance(Duration::from_millis(50));
        assert!(!h.reconciler.up_to_date(), "{event:?}, {after}");
        assert_eq!(h.display_timers(), 1, "one chain");

        now.set(after);
        h.world.reading = false;
        h.settle();
        assert!(h.reconciler.up_to_date());
        assert_eq!(h.reconciler.last_built_signature(), after);
        assert_eq!(h.display_timers(), 0);
    }
}

/// Nothing missing, nothing waiting: no timer is left behind.
#[test]
fn a_complete_layout_is_not_read_again() {
    let (mut h, _) = Harness::over("three");
    h.send(Input::Boot);
    assert_eq!(h.display_timers(), 0);
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Refresh);
    assert_eq!(h.display_timers(), 0);
    assert_eq!(h.world.signature_reads, 2);
}

//==================//
// Engine           //
//==================//

/// C#: `EngineControllerTests.AUserStartRecordsItselfBeforeHooking` — and nothing more:
/// the tray has no editor behind it.
#[test]
fn a_user_start_records_itself_before_hooking() {
    let mut h = Harness::new(
        fast(),
        Some(LayoutState {
            saved: false,
            ..layout(false)
        }),
    );
    h.send(Input::UserStart { keep_layout: false });

    assert!(h.world.layout.unwrap().enabled);
    assert_eq!(h.enabled_writes, [true]);
    assert_eq!(h.commands, ["Start"]);
    assert_eq!(h.layout_writes, 0);
}

/// C#: `AStartFromTheEditorKeepsTheGeometryItStarts` — one full save, not two writes.
#[test]
fn a_start_from_the_editor_keeps_the_geometry_it_starts() {
    let mut h = Harness::new(
        fast(),
        Some(LayoutState {
            saved: false,
            ..layout(false)
        }),
    );
    h.send(Input::UserStart { keep_layout: true });

    assert!(h.world.layout.unwrap().enabled);
    assert_eq!(h.layout_writes, 1);
    assert!(h.enabled_writes.is_empty());
    assert_eq!(h.commands, ["Start"]);
}

/// C#: `AStartFromTheEditorWithNothingToKeepWritesOnlyEnabled`.
#[test]
fn a_start_from_the_editor_with_nothing_to_keep_writes_only_enabled() {
    let mut h = Harness::new(fast(), Some(layout(false)));
    h.send(Input::UserStart { keep_layout: true });

    assert_eq!(h.layout_writes, 0);
    assert_eq!(h.enabled_writes, [true]);
    assert_eq!(h.commands, ["Start"]);
}

/// C#: `StartingAForeignLayoutSimulatesItWithoutAdoptingIt`.
#[test]
fn starting_a_foreign_layout_simulates_it_without_adopting_it() {
    let foreign = LayoutState {
        is_virtual: true,
        ..layout(false)
    };
    let mut h = Harness::new(fast(), Some(foreign));
    h.send(Input::UserStart { keep_layout: true });

    assert!(!h.world.layout.unwrap().enabled);
    assert!(h.enabled_writes.is_empty());
    assert_eq!(h.layout_writes, 0);
    assert_eq!(h.commands, ["Start"]);
}

/// C#: `AUserStopRecordsItselfBeforeUnhooking`.
#[test]
fn a_user_stop_records_itself_before_unhooking() {
    let mut h = Harness::enabled();
    h.send(Input::UserStop);

    assert!(!h.world.layout.unwrap().enabled);
    assert_eq!(h.enabled_writes, [false]);
    assert_eq!(h.commands, ["Stop"]);
}

/// C#: `StartingWithNoLayoutYetIsANoOpRatherThanAThrow`.
#[test]
fn starting_with_no_layout_yet_is_a_no_op_rather_than_a_throw() {
    let mut h = Harness::new(fast(), None);
    h.send(Input::UserStart { keep_layout: false });
    // The hook asking for a layout right after connecting is the other Start path.
    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Stopped));

    assert!(h.commands.is_empty());
}

/// C#: `AFreshLayoutIsOnlyHandedOverWhenTheUserWantsTheEngine`, as #609 changed it: a
/// fresh layout the user turned off also takes down whatever the hook still runs —
/// the layout of the desktop that went away (#607). (Master's C# sends nothing then.)
#[test]
fn a_fresh_layout_is_only_handed_over_when_the_user_wants_the_engine() {
    let mut enabled = Harness::enabled();
    enabled.send(Input::DisplayChanged);
    enabled.settle();
    assert_eq!(enabled.commands, ["Start"]);

    let mut disabled = Harness::new(fast(), Some(layout(false)));
    disabled.send(Input::DisplayChanged);
    disabled.settle();
    assert_eq!(disabled.commands, ["Stop"]);
}

/// C#: `ReHookingSkipsAnEngineThatIsAlreadyHooked`.
#[test]
fn re_hooking_skips_an_engine_that_is_already_hooked() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.commands.clear();

    // Settles back to the built configuration while the hook stayed Running.
    h.send(Input::DisplayChanged);
    h.settle();

    assert!(h.commands.is_empty());
}

/// C#: `ReHookingPutsBackAHookTheDaemonDroppedOnItsOwn`.
#[test]
fn re_hooking_puts_back_a_hook_the_daemon_dropped_on_its_own() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.commands.clear();

    h.send(Input::Hook(HookEvent::Stopped));
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.commands, ["Start"]);
}

/// C#: `ReHookingStandsDownWhileTheDisplayIsOff` — the re-hook of a flow that
/// settled just as the display went off.
#[test]
fn re_hooking_stands_down_while_the_display_is_off() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.commands.clear();

    h.send(Input::Hook(HookEvent::Stopped));
    h.send(Input::DisplayChanged);
    h.send(Input::Hook(HookEvent::Suspended));
    h.settle();

    assert!(h.commands.is_empty());
}

/// C#: `ReHookingNeverOverridesAUserWhoTurnedTheEngineOff`.
#[test]
fn re_hooking_never_overrides_a_user_who_turned_the_engine_off() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::UserStop);
    h.commands.clear();

    h.send(Input::DisplayChanged);
    h.settle();

    assert!(h.commands.is_empty());
}

//==================//
// Resume watchdog  //
//==================//

/// The display comes back: the reconciler settles the display, then its watchdog runs.
fn resume(h: &mut Harness) {
    h.send(Input::Hook(HookEvent::Suspended));
    h.send(Input::Hook(HookEvent::Resumed));
}

/// C#: `AResumeThatTakesFirstTimeStartsOnce`.
#[test]
fn a_resume_that_takes_first_time_starts_once() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped)); // unhooked by the suspend
    h.commands.clear();

    resume(&mut h);
    h.settle();

    assert_eq!(h.starts(), 1);
    assert!(!h.reconciler.watchdog_active());
}

/// C#: `AResumeReAssertsStartUntilTheHookSticks` — the race the watchdog is for: a late
/// display change unhooks the hook again right after the wake.
#[test]
fn a_resume_re_asserts_start_until_the_hook_sticks() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.commands.clear();
    h.starts_before_it_sticks = 3;

    resume(&mut h);
    h.settle();

    assert_eq!(h.starts(), 3);
    assert_eq!(
        h.reconciler.engine(),
        lbm_agent::reconcile::EngineState::Running
    );
}

/// C#: `AResumeGivesUpOnAnEngineThatIsLegitimatelyPaused` — an excluded game focused
/// at wake; bounded.
#[test]
fn a_resume_gives_up_on_an_engine_that_is_legitimately_paused() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.commands.clear();
    h.starts_before_it_sticks = u32::MAX;

    resume(&mut h);
    h.settle();

    // The settled display's re-hook, then the watchdog's bounded restarts (the C# test
    // calls the watchdog alone, and counts only the latter).
    assert_eq!(h.starts(), 1 + fast().watchdog_max_restarts as usize);
    assert!(!h.reconciler.watchdog_active());
}

/// A display change that lands on the watchdog's last step gets no Start of its own: the
/// hook, paused by a game, is down with nothing to put it back. It says the displays
/// changed again once the game is left, and that brings it back.
#[test]
fn a_change_the_watchdog_swallowed_is_made_up_for_when_the_game_is_left() {
    let mut timings = fast();
    timings.watchdog_step = Duration::from_millis(500);
    let mut h = Harness::new(timings, Some(layout(true)));
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.starts_before_it_sticks = u32::MAX;
    resume(&mut h);
    // To the last Start the watchdog sends, and a change right behind it.
    h.commands.clear();
    let last = 1 + fast().watchdog_max_restarts as usize;
    while h.starts() < last {
        h.advance(Duration::from_millis(1));
    }
    h.send(Input::Hook(HookEvent::DisplayChanged));
    h.settle();
    assert_eq!(h.starts(), last, "swallowed");
    assert!(!h.reconciler.watchdog_active());

    h.send(Input::Hook(HookEvent::DisplayChanged));
    h.settle();
    assert_eq!(h.starts(), last + 1);
}

/// C#: `AResumeStopsTheMomentTheDisplayGoesBackToSleep`.
#[test]
fn a_resume_stops_the_moment_the_display_goes_back_to_sleep() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.commands.clear();
    h.starts_before_it_sticks = u32::MAX;

    resume(&mut h);
    h.advance(Duration::from_millis(3)); // the display settled, the watchdog started
    assert!(h.reconciler.watchdog_active());
    h.send(Input::Hook(HookEvent::Suspended));
    h.settle();

    assert!(h.starts() < fast().watchdog_max_restarts as usize);
    assert!(!h.reconciler.watchdog_active());
}

/// C#: `AResumeStopsTheMomentTheUserDisablesTheEngine`.
#[test]
fn a_resume_stops_the_moment_the_user_disables_the_engine() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.commands.clear();
    h.starts_before_it_sticks = u32::MAX;

    resume(&mut h);
    h.advance(Duration::from_millis(3));
    h.send(Input::UserStop);
    h.settle();

    assert!(h.starts() < fast().watchdog_max_restarts as usize);
    assert!(!h.reconciler.watchdog_active());
}

/// C#: `AResumeIsNotAttemptedAtAllWhenTheEngineIsDisabled`.
#[test]
fn a_resume_is_not_attempted_at_all_when_the_engine_is_disabled() {
    let mut h = Harness::new(fast(), Some(layout(false)));
    h.send(Input::DisplayChanged);
    h.settle();
    h.commands.clear();

    resume(&mut h);
    h.settle();

    assert!(!h.commands.contains(&"Start"));
    assert!(!h.reconciler.watchdog_active());
}

/// C#: `ANewerResumeSupersedesTheWatchdogStillRunningForTheOlderOne` — two wakes in
/// quick succession leave one watchdog driving.
#[test]
fn a_newer_resume_supersedes_the_watchdog_still_running_for_the_older_one() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.starts_before_it_sticks = u32::MAX;

    resume(&mut h);
    h.advance(Duration::from_millis(3));
    assert!(h.reconciler.watchdog_active());
    resume(&mut h);
    h.advance(Duration::from_millis(3));
    let starts = h.starts();
    h.starts_before_it_sticks = 0;
    h.settle();

    assert!(!h.reconciler.watchdog_active());
    assert_eq!(
        h.reconciler.engine(),
        lbm_agent::reconcile::EngineState::Running
    );
    assert_eq!(h.starts(), starts + 1, "one watchdog, one more Start");
}

/// C#: `WhileTheResumeWatchdogRunsTheWeakerReHookStandsAside` — a single-step watchdog
/// with a long pause gives a window where it is provably the driver.
#[test]
fn while_the_resume_watchdog_runs_the_weaker_re_hook_stands_aside() {
    let timings = Timings {
        watchdog_step: Duration::from_millis(300),
        watchdog_max_steps: 1,
        ..fast()
    };
    let mut h = Harness::new(timings, Some(layout(true)));
    h.send(Input::DisplayChanged);
    h.settle();
    h.send(Input::Hook(HookEvent::Stopped));
    h.commands.clear();
    h.starts_before_it_sticks = u32::MAX;

    resume(&mut h);
    h.advance(Duration::from_millis(3)); // settled: re-hooked once, the watchdog took over
    assert!(h.reconciler.watchdog_active());
    assert_eq!(h.starts(), 1);

    // A display change that settles back to the built configuration: the re-hook stands
    // aside while the watchdog drives.
    h.send(Input::DisplayChanged);
    h.advance(Duration::from_millis(5));
    assert_eq!(h.starts(), 1);

    // The watchdog's single step re-asserts the Start, then lets go.
    h.settle();
    assert!(!h.reconciler.watchdog_active());
    let before = h.starts();

    // Once the watchdog has let go, the re-hook is free to act again.
    h.send(Input::DisplayChanged);
    h.settle();
    assert_eq!(h.starts(), before + 1);
}

//==================//
// Hook events      //
//==================//

/// C#: `MainService.EventReceivedAsync` — a hook that reports Stopped right after
/// connecting has no layout yet: it is given one, if the user wants the engine.
#[test]
fn a_hook_stopped_right_after_connecting_is_given_the_layout() {
    let mut h = Harness::enabled();
    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Stopped));
    assert_eq!(h.commands, ["Start"]);

    // Not every Stopped: once Running was seen, a Stopped is the hook's own business.
    h.send(Input::Hook(HookEvent::Stopped));
    assert_eq!(h.commands, ["Start"]);

    let mut disabled = Harness::new(fast(), Some(layout(false)));
    disabled.send(Input::Hook(HookEvent::Connected));
    disabled.send(Input::Hook(HookEvent::Stopped));
    assert!(disabled.commands.is_empty());
}

/// The processes the hook sees in the foreground are collected for the exclusion editor.
#[test]
fn focused_processes_are_reported() {
    let mut r = Reconciler::new(fast());
    let mut world = FakeWorld {
        signature: Box::new(String::new),
        signature_reads: 0,
        rebuilds: 0,
        layout: None,
        preview: false,
        wanted: None,
        adopts: None,
        adopted: None,
        reading: false,
    };
    let effects = r.handle(
        Input::Hook(HookEvent::FocusChanged("/usr/bin/game".into())),
        &mut world,
    );
    assert_eq!(effects, [Effect::ProcessSeen("/usr/bin/game".into())]);
}

/// C#: the boot sequence builds a layout before anything reconciles, and the hook gets it
/// when it asks — while a hook that survived the previous agent (D5) is left alone.
#[test]
fn at_boot_the_first_layout_waits_for_the_hook_to_ask() {
    let mut h = Harness::enabled();
    h.send(Input::Boot);
    assert_eq!(h.world.rebuilds, 1);
    assert!(h.commands.is_empty());
    // The guard does not know it yet: the first display change always rebuilds.
    assert_eq!(h.reconciler.last_built_signature(), "");

    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Stopped));
    assert_eq!(h.commands, ["Start"]);

    // A hook still running from before: it says so, and nothing is sent.
    let mut survivor = Harness::enabled();
    survivor.send(Input::Boot);
    survivor.send(Input::Hook(HookEvent::Connected));
    survivor.send(Input::Hook(HookEvent::Running));
    assert!(survivor.commands.is_empty());
}

//==================//
// Reattachment     //
//==================//

/// A hook that outlived its agent (D5) keeps its layout and its grabs — as long as the
/// layout it holds is the one this agent wants. That is what the greeting says.
#[test]
fn a_hook_running_the_layout_this_agent_wants_is_left_alone() {
    let mut h = Harness::enabled();
    h.world.wanted = Some("6d6f6e69746f7273".to_owned());
    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Greeted(
        "6d6f6e69746f7273".to_owned(),
    )));
    h.send(Input::Hook(HookEvent::Running));

    assert!(h.commands.is_empty(), "{:?}", h.commands);
}

/// And is handed this agent's when it is not.
///
/// The case that makes this worth a round trip: the previous agent died while a
/// frontend was previewing. Without the comparison, an experiment nobody ever
/// committed to would keep routing the mice for the rest of the session, and nothing
/// anywhere would say so.
#[test]
fn a_hook_running_another_layout_is_handed_this_agent_s() {
    let mut h = Harness::enabled();
    h.world.wanted = Some("7468652073617665".to_owned());
    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Greeted(
        "616e206f6c642031".to_owned(),
    )));
    h.send(Input::Hook(HookEvent::Running));

    assert_eq!(h.commands, ["Start"]);
}

/// Not knowing is not a reason to act. A hook whose greeting names no layout is one
/// built before the greeting carried one: recapturing the mice on that guess is worse
/// than a layout that is probably right anyway.
#[test]
fn a_hook_that_names_no_layout_is_left_alone() {
    // It greeted, holding nothing it could name.
    let mut named_none = Harness::enabled();
    named_none.world.wanted = Some("7468652073617665".to_owned());
    named_none.send(Input::Hook(HookEvent::Connected));
    named_none.send(Input::Hook(HookEvent::Greeted(String::new())));
    named_none.send(Input::Hook(HookEvent::Running));
    assert!(named_none.commands.is_empty(), "{:?}", named_none.commands);

    // Or it never greeted at all.
    let mut silent = Harness::enabled();
    silent.world.wanted = Some("7468652073617665".to_owned());
    silent.send(Input::Hook(HookEvent::Connected));
    silent.send(Input::Hook(HookEvent::Running));
    assert!(silent.commands.is_empty(), "{:?}", silent.commands);
}

/// A hook running while the user asked for the engine to be off is wrong too — but
/// the answer to that is Stop, not Start, and this reattachment does not give it.
/// Pinned so that changing one's mind about it is a decision and not an accident.
#[test]
fn a_disabled_layout_does_not_make_this_hand_over_a_layout() {
    let mut h = Harness::new(fast(), Some(layout(false)));
    h.world.wanted = Some("7468652073617665".to_owned());
    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Greeted(
        "616e206f6c642031".to_owned(),
    )));
    h.send(Input::Hook(HookEvent::Running));

    assert!(h.commands.is_empty(), "{:?}", h.commands);
}

/// Only on reattachment. A hook that goes Running later — because this agent started
/// it — is not compared against anything: it is running what it was just given.
#[test]
fn a_running_that_is_not_a_reattachment_compares_nothing() {
    let mut h = Harness::enabled();
    h.world.wanted = Some("7468652073617665".to_owned());
    h.send(Input::Hook(HookEvent::Connected));
    h.send(Input::Hook(HookEvent::Greeted(
        "616e206f6c642031".to_owned(),
    )));
    h.send(Input::Hook(HookEvent::Running));
    assert_eq!(h.commands, ["Start"]);

    // The layout changed under it (a display change would rebuild): still nothing,
    // because this Running answers the Start above.
    h.world.wanted = Some("736f6d657468696e".to_owned());
    h.send(Input::Hook(HookEvent::Running));
    assert_eq!(h.commands, ["Start"]);
}

//==================//
// Live preview     //
//==================//

impl Harness {
    /// A frontend's preview tick: the runtime sets the preview in the world, then says so.
    fn preview(&mut self) {
        self.world.preview = true;
        self.send(Input::Preview);
    }
}

/// Every tick hands the edit over, Enabled neither read nor recorded; ending it puts the
/// hook back on the current layout. (C# left the daemon on the last previewed geometry.)
#[test]
fn a_preview_runs_the_edit_and_its_end_goes_back_to_the_layout() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.commands.clear();

    h.preview();
    h.preview();
    assert_eq!(h.commands, ["Preview", "Preview"]);
    assert!(h.reconciler.previewing());
    assert!(h.enabled_writes.is_empty() && h.layout_writes == 0);

    h.send(Input::EndPreview);
    assert_eq!(h.commands.last(), Some(&"Start"));
    assert!(!h.reconciler.previewing());
    assert!(!h.world.preview, "the world let the edit go");
}

/// Previewing over a stopped engine starts it for the preview; ending it takes it back
/// down, as the user left it.
#[test]
fn a_preview_over_a_stopped_engine_ends_with_the_engine_stopped() {
    let mut h = Harness::new(fast(), Some(layout(false)));
    h.preview();
    assert_eq!(h.commands, ["Preview"]);
    h.send(Input::EndPreview);
    assert_eq!(h.commands, ["Preview", "Stop"]);
    assert!(h.enabled_writes.is_empty());
}

/// A hook already down when the preview ends (it unhooked itself) is left down.
#[test]
fn ending_a_preview_leaves_a_hook_that_is_down_alone() {
    let mut h = Harness::enabled();
    h.preview();
    h.send(Input::Hook(HookEvent::Stopped));
    h.commands.clear();
    h.send(Input::EndPreview);
    assert!(h.commands.is_empty());
    assert!(!h.world.preview);
}

/// The user's Stop, the user's Start, a rebuild and the hook going away each end the
/// preview; the rescue ends it and puts the engine back on the current layout (C#:
/// `AbandonPreviewAsync`).
#[test]
fn a_preview_ends_with_whatever_outranks_it() {
    let mut stop = Harness::enabled();
    stop.preview();
    stop.send(Input::UserStop);
    assert!(!stop.reconciler.previewing() && !stop.world.preview);
    assert_eq!(stop.commands.last(), Some(&"Stop"));

    let mut start = Harness::enabled();
    start.preview();
    start.send(Input::UserStart { keep_layout: true });
    assert!(!start.reconciler.previewing() && !start.world.preview);
    assert_eq!(start.commands.last(), Some(&"Start"));

    let mut rebuild = Harness::enabled();
    rebuild.preview();
    rebuild.send(Input::DisplayChanged);
    rebuild.settle();
    assert_eq!(rebuild.world.rebuilds, 1);
    assert!(!rebuild.reconciler.previewing() && !rebuild.world.preview);

    let mut refresh = Harness::enabled();
    refresh.preview();
    refresh.send(Input::Refresh);
    assert!(!refresh.reconciler.previewing() && !refresh.world.preview);

    let mut gone = Harness::enabled();
    gone.preview();
    gone.send(Input::Hook(HookEvent::Dead));
    assert!(!gone.reconciler.previewing() && !gone.world.preview);

    let mut rescued = Harness::enabled();
    rescued.preview();
    rescued.commands.clear();
    rescued.send(Input::Hook(HookEvent::Rescued));
    rescued.send(Input::Hook(HookEvent::Stopped));
    assert!(!rescued.reconciler.previewing() && !rescued.world.preview);
    assert_eq!(rescued.commands, ["Start"]);
}

/// A re-hook while previewing (a display blink the configuration settles back from)
/// keeps previewing: the runtime hands over the preview's zones.
#[test]
fn a_re_hook_during_a_preview_keeps_the_preview() {
    let mut h = Harness::enabled();
    h.send(Input::DisplayChanged);
    h.settle();
    h.preview();
    h.send(Input::Hook(HookEvent::DisplayChanged));
    h.send(Input::Hook(HookEvent::Stopped));
    h.settle();
    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.commands.last(), Some(&"Start"));
    assert!(h.reconciler.previewing() && h.world.preview);
}

/// Nothing is previewed while the display is off, nor for a foreign layout.
#[test]
fn no_preview_while_the_display_is_off_or_of_a_foreign_layout() {
    let mut off = Harness::enabled();
    off.send(Input::Hook(HookEvent::Suspended));
    off.preview();
    assert!(off.commands.is_empty());
    assert!(!off.reconciler.previewing() && !off.world.preview);

    let mut foreign = Harness::new(
        fast(),
        Some(LayoutState {
            is_virtual: true,
            ..layout(true)
        }),
    );
    foreign.preview();
    assert!(foreign.commands.is_empty());
    assert!(!foreign.reconciler.previewing());
}

/// Stopped before the displays were read — no layout yet to record it in: the first
/// layout made records it, and its profile, enabled as it was saved, does not start
/// again what the user stopped (#849 review: the Stop went to the fallback output's
/// profile, and the real one started the hook).
#[test]
fn a_start_before_the_first_layout_is_recorded_in_it() {
    let mut h = Harness::new(fast(), None);
    h.send(Input::UserStart { keep_layout: false });
    assert!(h.enabled_writes.is_empty(), "no profile to write it to yet");

    // The first report makes the layout of a profile saved disabled: the user's Start
    // stands.
    h.world.layout = Some(layout(false));
    h.set_signature("first-report");
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.enabled_writes, vec![true]);
    assert_eq!(h.starts(), 1, "{:?}", h.commands);
}

#[test]
fn a_stop_before_the_first_layout_is_recorded_in_it() {
    let mut h = Harness::new(fast(), None);
    h.send(Input::UserStop);
    assert!(h.enabled_writes.is_empty(), "no profile to write it to yet");

    // The first report: a display change, which makes the layout of a profile saved
    // enabled.
    h.world.layout = Some(layout(true));
    h.set_signature("first-report");
    h.send(Input::DisplayChanged);
    h.settle();

    assert_eq!(h.world.rebuilds, 1);
    assert_eq!(h.enabled_writes, vec![false]);
    assert_eq!(h.starts(), 0, "{:?}", h.commands);
}
