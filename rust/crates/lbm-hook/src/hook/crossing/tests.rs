//! The crossing rules driven the way a master drives them, against a platform that
//! records what it is asked: no device, no engine, no input stream.
//!
//! Where the pointer goes is given, as the engine of a master would have located it:
//! these tests are about what follows from it. The same rules driven through the
//! evdev pipeline, engine included, are tested there.

use std::sync::atomic::Ordering;
use std::time::Instant;

use lbm_ipc::input::{by_host, decode, InputEvent as Wire};

use super::keys::{Letters, HOLD};
use super::*;

const START: (i32, i32) = (1900, 500);
/// Where the pointer lands on the other machine, in its own pixels.
const LANDING: (i32, i32) = (0, 500);
const BTN_LEFT: u16 = 0x110;
const KEY_A: u16 = 30;
const KEY_M: u16 = 50;
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTALT: u16 = 56;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_L: u16 = 38;

/// Heap allocations made by the current thread, for the checks of code the mouse hook
/// runs at every move: counted here, other threads' are not.
mod allocations {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static MADE: Cell<u64> = const { Cell::new(0) };
    }

    struct Counting;

    // SAFETY: every call is passed on to the system allocator unchanged.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = MADE.try_with(|n| n.set(n.get() + 1));
            unsafe { System.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let _ = MADE.try_with(|n| n.set(n.get() + 1));
            unsafe { System.alloc_zeroed(layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            let _ = MADE.try_with(|n| n.set(n.get() + 1));
            unsafe { System.realloc(ptr, layout, size) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// What `f` returns, and how many allocations this thread made running it.
    pub(super) fn counted<T>(f: impl FnOnce() -> T) -> (T, u64) {
        let before = MADE.with(Cell::get);
        let out = f();
        (out, MADE.with(Cell::get) - before)
    }
}

fn point((x, y): (i32, i32)) -> Point<i32> {
    Point::new(x, y)
}

/// What the rules asked of the platform. The frame being dispatched is a list of
/// buttons and keys, and its wheels.
struct Recording {
    /// The platform's pointer on this machine.
    here: Point<i32>,
    frame: Vec<Input>,
    wheels: (i32, i32),
    /// Each frame of this machine's pointer: where, and the buttons it carried.
    pointer: Vec<((i32, i32), Vec<Input>)>,
    keyboard: Vec<Vec<Input>>,
    /// Each time the pointer was put back.
    returned: Vec<(i32, i32)>,
    connected: bool,
    accepting: bool,
    client: u64,
    sent: Vec<Wire>,
    /// What was sent, each event with the machine the last `Host` marker named.
    routed: Vec<(Option<String>, Wire)>,
    /// The machine the last marker named, across batches as on the stream.
    marked: Option<String>,
    /// The keyboards are grabbed: asked for, and not let go since.
    grabbed: bool,
    releases: usize,
    /// Each hide: where from, and how many events had been sent by then.
    hides: Vec<((i32, i32), usize)>,
    shows: usize,
    /// What hides the cursor is in place, under this spot.
    spot: Option<Point<i32>>,
    /// This machine's lock keys.
    locks: Locks,
}

impl Platform for Recording {
    fn remote_client(&self) -> Option<u64> {
        self.connected.then_some(self.client)
    }

    fn send_remote(&mut self, batch: Vec<u8>) -> bool {
        if !(self.connected && self.accepting) {
            return false;
        }
        for (host, run) in by_host(&batch).expect("a batch that walks") {
            if let Some(host) = host {
                self.marked = Some(host.to_owned());
            }
            for event in decode(run).expect("a batch that decodes") {
                self.sent.push(event);
                self.routed.push((self.marked.clone(), event));
            }
        }
        true
    }

    fn locks(&self) -> Locks {
        self.locks
    }

    fn grab_keyboards(&mut self) {
        self.grabbed = true;
    }

    fn release_keyboards(&mut self) {
        self.grabbed = false;
        self.releases += 1;
    }

    fn hide_cursor(&mut self, from: Point<i32>) {
        self.hides.push(((from.x(), from.y()), self.sent.len()));
    }

    fn cursor_hiding_spot(&mut self) -> Option<Point<i32>> {
        self.spot
    }

    fn show_cursor(&mut self) {
        self.shows += 1;
    }

    fn pointer(&self) -> Point<i32> {
        self.here
    }

    fn return_pointer(&mut self, home: Point<i32>) {
        self.here = home;
        self.returned.push((home.x(), home.y()));
    }

    fn emit_pointer(&mut self, at: Point<i32>) {
        let buttons = self
            .frame
            .iter()
            .copied()
            .filter(|input| matches!(input, Input::Button(..)))
            .collect();
        self.frame
            .retain(|input| !matches!(input, Input::Button(..)));
        self.wheels = (0, 0);
        self.pointer.push(((at.x(), at.y()), buttons));
    }

    fn pointer_pending(&self) -> bool {
        self.wheels != (0, 0)
            || self
                .frame
                .iter()
                .any(|input| matches!(input, Input::Button(..)))
    }

    fn emit_keyboard(&mut self) {
        let keys: Vec<Input> = self
            .frame
            .iter()
            .copied()
            .filter(|input| matches!(input, Input::Key(..)))
            .collect();
        if !keys.is_empty() {
            self.frame.retain(|input| !matches!(input, Input::Key(..)));
            self.keyboard.push(keys);
        }
    }

    fn take_remote_events(&mut self, mut take: impl FnMut(Input) -> bool) -> (i32, i32) {
        self.frame.retain(|&input| !take(input));
        std::mem::take(&mut self.wheels)
    }
}

struct Rig {
    shared: &'static Shared,
    crossing: Crossing,
    m: Recording,
}

impl Rig {
    fn new(connected: bool) -> Rig {
        let shared: &'static Shared = Box::leak(Box::new(Shared::new()));
        shared.want_hook.store(true, Ordering::SeqCst);
        Rig {
            shared,
            crossing: Crossing::new(point(START)),
            m: Recording {
                here: point(START),
                frame: Vec::new(),
                wheels: (0, 0),
                pointer: Vec::new(),
                keyboard: Vec::new(),
                returned: Vec::new(),
                connected,
                accepting: true,
                client: 1,
                sent: Vec::new(),
                routed: Vec::new(),
                marked: None,
                grabbed: false,
                releases: 0,
                hides: Vec::new(),
                shows: 0,
                spot: None,
                locks: Locks::default(),
            },
        }
    }

    /// One cycle of a master: catch up, dispatch the frame — when there is one, that
    /// is when the pointer moved or something was pressed — and end the cycle.
    fn cycle(&mut self, place: Option<Place>, inputs: &[Input]) {
        self.crossing.begin_cycle(self.shared, &mut self.m);
        if place.is_some() || !inputs.is_empty() {
            self.m.frame = inputs.to_vec();
            self.crossing.dispatch(self.shared, place, &mut self.m);
        }
        self.crossing.end_cycle(self.shared, &mut self.m);
    }

    /// The pointer crossed to the other machine.
    fn go_over(&mut self) {
        self.cycle(
            Some(Place::Enter {
                pixel: point(LANDING),
                host: "abcd".to_owned(),
            }),
            &[],
        );
        assert!(self.crossing.is_remote(), "the pointer went over");
    }

    /// The agent names the machines it drives; read at the next cycle.
    fn set_drivable(&mut self, hosts: Option<&[&str]>) {
        *self.shared.drivable.lock().unwrap() =
            hosts.map(|hosts| hosts.iter().map(|h| (*h).to_owned()).collect());
        self.shared.drivable_revision.fetch_add(1, Ordering::SeqCst);
        self.cycle(None, &[]);
    }

    /// The pointer reached `host`'s screen at `pixel`, from wherever it was.
    fn enter(&mut self, host: &str, pixel: (i32, i32), inputs: &[Input]) {
        self.cycle(
            Some(Place::Enter {
                pixel: point(pixel),
                host: host.to_owned(),
            }),
            inputs,
        );
    }

    /// The pointer reached the other machine, whose `Enter` could not be queued.
    fn go_over_refused(&mut self) {
        self.cycle(
            Some(Place::Enter {
                pixel: point(LANDING),
                host: "abcd".to_owned(),
            }),
            &[],
        );
        assert!(!self.crossing.is_remote(), "an Enter nobody took is a wall");
    }

    /// The pointer moved to `pixel` of the machine it is on.
    fn move_to(&mut self, pixel: (i32, i32)) {
        self.cycle(Some(Place::Remote(point(pixel))), &[]);
    }

    /// The pointer crossed back, landing at `here` on this machine.
    fn come_back(&mut self, here: (i32, i32)) {
        self.m.here = point(here);
        self.cycle(Some(Place::Local), &[]);
        assert!(!self.crossing.is_remote(), "the pointer came back");
    }

    /// A key of a keyboard. These keyboards are grabbed whenever the rules ask, and
    /// only then; a key they do not grab is the compositor's.
    fn type_key(&mut self, code: u16, press: Press) {
        if self.m.grabbed {
            self.crossing.grabbed_key(code, press, Instant::now());
        } else {
            self.crossing.observed_key(code, press, Instant::now());
        }
        self.crossing.flush_keys(self.shared, &mut self.m);
    }

    /// The desktop's layout puts the letters where `letters` says; read at the next
    /// cycle.
    fn set_letters(&mut self, letters: Letters) {
        *self.shared.letters.lock().unwrap() = letters;
        self.shared
            .shortcuts_revision
            .fetch_add(1, Ordering::SeqCst);
        self.cycle(None, &[]);
    }

    /// The agent sets the pointer lock's shortcut; it is read at the next cycle.
    fn set_lock_shortcut(&mut self, text: &str) {
        *self.shared.pointer_lock_shortcut.lock().unwrap() = text.to_owned();
        self.shared
            .shortcuts_revision
            .fetch_add(1, Ordering::SeqCst);
        self.cycle(None, &[]);
    }

    /// Ctrl+Alt+L, pressed and released.
    fn press_lock(&mut self) {
        self.type_key(KEY_LEFTCTRL, Press::Down);
        self.type_key(KEY_LEFTALT, Press::Down);
        self.type_key(KEY_L, Press::Down);
        self.type_key(KEY_L, Press::Up);
        self.type_key(KEY_LEFTALT, Press::Up);
        self.type_key(KEY_LEFTCTRL, Press::Up);
    }

    /// Where the last frame of this machine's pointer put it.
    fn local_cursor(&self) -> (i32, i32) {
        self.m.pointer.last().expect("a pointer frame").0
    }
}

#[test]
fn keys_go_to_the_other_machine_only_while_the_pointer_is_there() {
    let mut rig = Rig::new(true);
    rig.type_key(KEY_A, Press::Down);
    rig.type_key(KEY_A, Press::Up);
    assert!(rig.m.sent.is_empty(), "typed here: {:?}", rig.m.sent);

    rig.go_over();
    rig.type_key(KEY_A, Press::Down);
    rig.type_key(KEY_A, Press::Repeat);
    rig.type_key(KEY_A, Press::Up);
    assert_eq!(
        rig.m.sent[1..],
        [
            Wire::Key {
                code: KEY_A,
                pressed: true
            },
            Wire::Key {
                code: KEY_A,
                pressed: true
            },
            Wire::Key {
                code: KEY_A,
                pressed: false
            },
        ]
    );
}

#[test]
fn a_stream_that_takes_no_more_brings_the_pointer_home() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.m.accepting = false;
    rig.move_to((10, 500));

    assert!(!rig.crossing.is_remote());
    assert_eq!(rig.m.releases, 1);
    assert_eq!(rig.m.shows, 1);
    assert_eq!(rig.m.returned, [START]);
    assert_eq!(rig.local_cursor(), START);
}

#[test]
fn a_client_replaced_while_the_pointer_is_over_there_brings_it_home_with_nothing_but_a_leave() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.type_key(KEY_A, Press::Down);
    // Between two cycles: the stream never looked unconnected.
    rig.m.client = 2;
    rig.m.sent.clear();
    rig.cycle(None, &[]);

    assert!(!rig.crossing.is_remote());
    assert!(!rig.m.grabbed, "the keyboards are let go");
    assert_eq!(rig.m.shows, 1, "the cursor is shown again");
    assert_eq!(rig.local_cursor(), START, "back where it left");
    assert!(
        rig.m.sent.iter().all(|event| matches!(event, Wire::Leave)),
        "the new client got {:?} without an Enter",
        rig.m.sent
    );
}

#[test]
fn going_away_brings_the_pointer_home_first() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.crossing.shut_down(&mut rig.m);
    assert!(!rig.crossing.is_remote());
    assert_eq!(rig.m.sent.last(), Some(&Wire::Leave));
    assert_eq!(rig.m.releases, 1);
    assert_eq!(rig.m.shows, 1);
    assert_eq!(rig.local_cursor(), START);
}

#[test]
fn the_rescue_held_over_there_brings_the_pointer_home_and_never_sends_its_key() {
    let mut rig = Rig::new(true);
    rig.go_over();
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT] {
        rig.type_key(code, Press::Down);
    }
    rig.type_key(KEY_M, Press::Down);
    rig.type_key(KEY_M, Press::Repeat);
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);

    assert!(!rig.crossing.is_remote());
    assert!(
        !rig.shared.want_hook.load(Ordering::SeqCst),
        "the rescue's unhook was asked for"
    );
    assert_eq!(rig.m.sent.last(), Some(&Wire::Leave));
    assert!(
        !rig.m
            .sent
            .iter()
            .any(|e| matches!(e, Wire::Key { code: KEY_M, .. })),
        "{:?}",
        rig.m.sent
    );
    assert_eq!(rig.m.releases, 1);
    assert_eq!(rig.m.shows, 1);
}

#[test]
fn a_button_pressed_over_there_is_released_there_by_the_leave() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.cycle(None, &[Input::Button(BTN_LEFT, Press::Down)]);
    rig.come_back((1919, 500));
    rig.cycle(None, &[Input::Button(BTN_LEFT, Press::Up)]);

    assert_eq!(
        rig.m.sent,
        [
            Wire::Enter { x: 0, y: 500 },
            Wire::Button {
                code: BTN_LEFT,
                pressed: true
            },
            Wire::Leave,
        ]
    );
    // The release nobody over there is waiting for any more is handed to this
    // machine's pointer, whose device drops what it never had pressed.
    assert_eq!(
        rig.m.pointer.last(),
        Some(&((1919, 500), vec![Input::Button(BTN_LEFT, Press::Up)]))
    );
}

#[test]
fn a_key_held_over_there_is_released_there_by_the_leave_and_not_again() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.type_key(KEY_LEFTCTRL, Press::Down);
    rig.come_back((1919, 500));
    rig.type_key(KEY_LEFTCTRL, Press::Up);

    assert_eq!(
        rig.m.sent,
        [
            Wire::Enter { x: 0, y: 500 },
            Wire::Key {
                code: KEY_LEFTCTRL,
                pressed: true
            },
            Wire::Leave,
        ]
    );
}

#[test]
fn a_button_pressed_here_is_released_here_where_the_pointer_froze() {
    let mut rig = Rig::new(true);
    rig.cycle(None, &[Input::Button(BTN_LEFT, Press::Down)]);
    rig.go_over();
    rig.cycle(None, &[Input::Button(BTN_LEFT, Press::Up)]);

    assert!(
        !rig.m.sent.iter().any(|e| matches!(e, Wire::Button { .. })),
        "{:?}",
        rig.m.sent
    );
    assert_eq!(
        rig.m.pointer.last(),
        Some(&(START, vec![Input::Button(BTN_LEFT, Press::Up)]))
    );
}

#[test]
fn the_cursor_is_hidden_once_on_crossing_out_after_the_enter_is_queued() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.move_to((10, 504));
    rig.move_to((20, 508));
    // From where the pointer last was here; the Enter was the first thing sent.
    assert_eq!(rig.m.hides, [(START, 1)]);
    assert_eq!(rig.m.shows, 0);
}

#[test]
fn an_enter_nobody_takes_is_a_wall_and_hides_nothing() {
    let mut rig = Rig::new(true);
    rig.m.accepting = false;
    rig.go_over_refused();
    assert!(rig.m.hides.is_empty(), "{:?}", rig.m.hides);
    assert_eq!(rig.m.shows, 0);
    assert!(!rig.m.grabbed);
    assert_eq!(rig.m.returned, [START]);
}

#[test]
fn the_frozen_pointer_moves_onto_what_hides_it_once_it_is_in_place_and_comes_home_from_where_it_left(
) {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.move_to((5, 500));
    assert!(rig.m.pointer.is_empty(), "nothing in place yet");

    rig.m.spot = Some(Point::new(1915, 500));
    rig.cycle(None, &[]);
    assert_eq!(rig.local_cursor(), (1915, 500));
    rig.cycle(None, &[]);
    rig.move_to((10, 500));
    assert_eq!(rig.m.pointer.len(), 1, "moved there once");

    // Home is where it left, not where it hid.
    rig.crossing.shut_down(&mut rig.m);
    assert_eq!(rig.local_cursor(), START);
}

#[test]
fn the_lock_keys_of_here_follow_the_enter_and_nothing_is_said_of_those_unknown() {
    let mut rig = Rig::new(true);
    rig.m.locks = Locks {
        caps: Some(true),
        num: Some(false),
        scroll: None,
    };
    rig.go_over();
    assert_eq!(
        rig.m.sent,
        [Wire::Enter { x: 0, y: 500 }, Wire::Locks(rig.m.locks),]
    );

    // A platform that reads none says nothing: the other machine keeps its own.
    let mut rig = Rig::new(true);
    rig.go_over();
    assert_eq!(rig.m.sent, [Wire::Enter { x: 0, y: 500 }]);
}

#[test]
fn locked_over_there_the_pointer_stays_there_until_unlocked() {
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    // Where the routing has the pointer on the other machine.
    rig.m.here = Point::new(1950, 500);
    rig.go_over();
    rig.press_lock();
    assert!(rig.crossing.is_locked());
    assert!(
        !rig.m
            .sent
            .iter()
            .any(|e| matches!(e, Wire::Key { code: KEY_L, .. })),
        "the shortcut's key stays here: {:?}",
        rig.m.sent
    );

    // The engine takes it back here: it is put back where it was over there, and a
    // click of that report goes over there.
    rig.m.here = Point::new(1910, 500);
    rig.m.sent.clear();
    rig.cycle(Some(Place::Local), &[Input::Button(BTN_LEFT, Press::Down)]);
    assert!(rig.crossing.is_remote(), "the pointer did not come back");
    assert_eq!(rig.m.returned.last(), Some(&(1950, 500)));
    assert_eq!(rig.crossing.resume_at(), Point::new(1950, 500));
    assert_eq!(
        rig.m.sent,
        [Wire::Button {
            code: BTN_LEFT,
            pressed: true
        }]
    );
    // Nor does a third machine take it.
    rig.cycle(Some(Place::Away), &[]);
    assert!(rig.crossing.is_remote());

    rig.press_lock();
    assert!(!rig.crossing.is_locked());
    rig.come_back((1910, 500));
}

#[test]
fn locked_here_the_borders_are_walls() {
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.press_lock();
    assert!(rig.crossing.is_locked() && rig.crossing.walled_in());
    rig.go_over_refused();
    assert!(rig.m.sent.is_empty(), "{:?}", rig.m.sent);
    assert!(rig.m.hides.is_empty());

    rig.press_lock();
    assert!(!rig.crossing.walled_in());
    rig.go_over();
}

#[test]
fn without_a_client_or_a_shortcut_nothing_locks() {
    let mut rig = Rig::new(false);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.press_lock();
    assert!(!rig.crossing.is_locked(), "nothing to lock it away from");

    let mut rig = Rig::new(true);
    rig.press_lock();
    assert!(!rig.crossing.is_locked(), "no shortcut set");
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.set_lock_shortcut("");
    rig.press_lock();
    assert!(!rig.crossing.is_locked(), "the shortcut was taken away");
}

#[test]
fn the_rescue_the_end_of_the_stream_and_going_away_let_the_lock_go() {
    // The rescue.
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.go_over();
    rig.press_lock();
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT] {
        rig.type_key(code, Press::Down);
    }
    rig.type_key(KEY_M, Press::Down);
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(!rig.crossing.is_remote() && !rig.crossing.is_locked());

    // The stream's client going away, over there and here.
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.go_over();
    rig.press_lock();
    rig.m.connected = false;
    rig.cycle(None, &[]);
    assert!(!rig.crossing.is_remote() && !rig.crossing.is_locked());

    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.press_lock();
    rig.m.client = 2;
    rig.cycle(None, &[]);
    assert!(!rig.crossing.is_locked(), "a new client never saw the lock");

    // The master going away.
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.go_over();
    rig.press_lock();
    rig.crossing.shut_down(&mut rig.m);
    assert!(!rig.crossing.is_remote() && !rig.crossing.is_locked());
    assert_eq!(rig.m.sent.last(), Some(&Wire::Leave));
}

#[test]
fn a_lock_shortcut_that_is_the_rescues_leaves_the_rescue_working_over_there() {
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut(lbm_ipc::shortcut::DEFAULT);
    rig.go_over();
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT] {
        rig.type_key(code, Press::Down);
    }
    rig.type_key(KEY_M, Press::Down);
    assert!(!rig.crossing.is_locked(), "the rescue's keys lock nothing");
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(
        !rig.crossing.is_remote(),
        "the rescue brought the pointer home"
    );
}

#[test]
fn taking_the_shortcut_away_lets_a_lock_go() {
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.press_lock();
    assert!(rig.crossing.walled_in());
    rig.set_lock_shortcut("");
    assert!(
        !rig.crossing.walled_in(),
        "nothing could let it go any more"
    );
    rig.go_over();

    // Over there too, and for another shortcut.
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.press_lock();
    assert!(rig.crossing.is_locked());
    rig.set_lock_shortcut("Ctrl+Alt+K");
    assert!(!rig.crossing.is_locked());
    rig.come_back((1910, 500));
}

#[test]
fn a_rescue_changed_to_the_lock_shortcut_during_a_crossing_still_brings_the_pointer_home() {
    let mut rig = Rig::new(true);
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.go_over();
    // A layout reload moves the rescue onto the pointer lock's keys, as the daemon
    // adopts it, while the keyboards are grabbed over there.
    *rig.shared.rescue_shortcut.lock().unwrap() = "Ctrl+Alt+L".to_owned();
    rig.shared.shortcuts_revision.fetch_add(1, Ordering::SeqCst);
    rig.cycle(None, &[]);

    rig.type_key(KEY_LEFTCTRL, Press::Down);
    rig.type_key(KEY_LEFTALT, Press::Down);
    rig.type_key(KEY_L, Press::Down);
    assert!(!rig.crossing.is_locked(), "the rescue's keys lock nothing");
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(
        !rig.crossing.is_remote(),
        "the new rescue brought the pointer home"
    );
    assert!(
        !rig.m
            .sent
            .iter()
            .any(|e| matches!(e, Wire::Key { code: KEY_L, .. })),
        "{:?}",
        rig.m.sent
    );
}

#[test]
fn a_key_held_while_the_rescue_is_rebound_goes_over_as_itself() {
    let mut rig = Rig::new(true);
    rig.go_over();
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT] {
        rig.type_key(code, Press::Down);
    }
    // The old rescue's final key, kept back...
    rig.type_key(KEY_M, Press::Down);
    // ...while a reload moves the rescue elsewhere.
    *rig.shared.rescue_shortcut.lock().unwrap() = "Ctrl+Alt+L".to_owned();
    rig.shared.shortcuts_revision.fetch_add(1, Ordering::SeqCst);
    rig.cycle(None, &[]);
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(rig.crossing.is_remote(), "the old rescue no longer fires");
    rig.type_key(KEY_M, Press::Up);
    for code in [KEY_LEFTSHIFT, KEY_LEFTALT, KEY_LEFTCTRL] {
        rig.type_key(code, Press::Up);
    }

    let key = |code, pressed| Wire::Key { code, pressed };
    assert_eq!(
        rig.m.sent[1..],
        [
            key(KEY_LEFTCTRL, true),
            key(KEY_LEFTALT, true),
            key(KEY_LEFTSHIFT, true),
            key(KEY_M, true),
            key(KEY_M, false),
            key(KEY_LEFTSHIFT, false),
            key(KEY_LEFTALT, false),
            key(KEY_LEFTCTRL, false),
        ]
    );
}

/// A French keyboard, as far as letters go: `A` and `Q` swapped, `Z` and `W` swapped,
/// and `M` right of `L`, where a US keyboard has `;`.
fn azerty() -> Letters {
    const KEY_Q: u16 = 16;
    const KEY_W: u16 = 17;
    const KEY_Z: u16 = 44;
    let mut keys: Vec<(u16, Vec<u32>)> = vec![
        (KEY_Q, vec![u32::from(b'a'), u32::from(b'A')]),
        (KEY_A, vec![u32::from(b'q'), u32::from(b'Q')]),
        (KEY_W, vec![u32::from(b'z'), u32::from(b'Z')]),
        (KEY_Z, vec![u32::from(b'w'), u32::from(b'W')]),
        (KEY_SEMICOLON, vec![u32::from(b'm'), u32::from(b'M')]),
        // `,` and `?` where US has `M`.
        (KEY_M, vec![u32::from(b','), u32::from(b'?')]),
    ];
    keys.sort();
    Letters::from_keysyms(keys)
}

const KEY_SEMICOLON: u16 = 39;

#[test]
fn on_a_french_keyboard_the_lock_is_the_key_marked_m() {
    let mut rig = Rig::new(true);
    rig.set_letters(azerty());
    rig.set_lock_shortcut("Alt+Shift+M");
    rig.go_over();
    let alt_shift_and = |rig: &mut Rig, code: u16| {
        rig.type_key(KEY_LEFTALT, Press::Down);
        rig.type_key(KEY_LEFTSHIFT, Press::Down);
        rig.type_key(code, Press::Down);
        rig.type_key(code, Press::Up);
        rig.type_key(KEY_LEFTSHIFT, Press::Up);
        rig.type_key(KEY_LEFTALT, Press::Up);
    };
    alt_shift_and(&mut rig, KEY_M);
    assert!(
        !rig.crossing.is_locked(),
        "the key marked `,` locks nothing"
    );
    alt_shift_and(&mut rig, KEY_SEMICOLON);
    assert!(rig.crossing.is_locked(), "the key marked M locks");
    assert!(
        !rig.m.sent.iter().any(|e| matches!(
            e,
            Wire::Key {
                code: KEY_SEMICOLON,
                ..
            }
        )),
        "the lock's key is never forwarded: {:?}",
        rig.m.sent
    );
}

#[test]
fn a_layout_read_during_a_crossing_moves_the_rescue_at_once() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.set_letters(azerty());
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT] {
        rig.type_key(code, Press::Down);
    }
    rig.type_key(KEY_SEMICOLON, Press::Down);
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(
        !rig.crossing.is_remote(),
        "the key marked M is the rescue's"
    );
    assert!(!rig.shared.want_hook.load(Ordering::SeqCst));
}

#[test]
fn the_rescue_held_here_on_the_keys_read_fires_without_the_desktop() {
    let mut rig = Rig::new(true);
    // The shortcuts are read at the start of a cycle.
    rig.cycle(None, &[]);
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT, KEY_M] {
        rig.type_key(code, Press::Down);
    }
    rig.type_key(KEY_M, Press::Repeat);
    assert!(
        rig.shared.want_hook.load(Ordering::SeqCst),
        "not held long enough yet"
    );
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(
        !rig.shared.want_hook.load(Ordering::SeqCst),
        "the rescue's unhook was asked for"
    );
    assert!(
        rig.m.sent.is_empty(),
        "nothing goes anywhere: {:?}",
        rig.m.sent
    );
}

#[test]
fn the_rescue_held_here_is_left_to_the_desktop_that_bound_it() {
    let mut rig = Rig::new(true);
    // The shortcuts are read at the start of a cycle.
    rig.cycle(None, &[]);
    rig.shared
        .rescue_bound_by_desktop
        .store(true, Ordering::SeqCst);
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT, KEY_M] {
        rig.type_key(code, Press::Down);
    }
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(
        rig.shared.want_hook.load(Ordering::SeqCst),
        "the desktop's binding fires it, once"
    );
}

#[test]
fn the_rescue_let_go_early_here_fires_nothing() {
    let mut rig = Rig::new(true);
    // The shortcuts are read at the start of a cycle.
    rig.cycle(None, &[]);
    for code in [KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT, KEY_M] {
        rig.type_key(code, Press::Down);
    }
    rig.type_key(KEY_M, Press::Up);
    rig.crossing
        .check_rescue(rig.shared, Instant::now() + HOLD, &mut rig.m);
    assert!(rig.shared.want_hook.load(Ordering::SeqCst));
}

fn named(host: &str, event: Wire) -> (Option<String>, Wire) {
    (Some(host.to_owned()), event)
}

#[test]
fn once_the_agent_names_its_machines_every_enter_says_which_and_only_then() {
    let mut rig = Rig::new(true);
    rig.go_over();
    assert_eq!(rig.m.routed, [(None, Wire::Enter { x: 0, y: 500 })]);
    rig.come_back(START);

    rig.set_drivable(Some(&["abcd", "efgh"]));
    rig.m.routed.clear();
    rig.go_over();
    rig.move_to((5, 500));
    assert_eq!(
        rig.m.routed,
        [
            named("abcd", Wire::Enter { x: 0, y: 500 }),
            named("abcd", Wire::Motion { x: 5, y: 500 }),
        ]
    );
}

#[test]
fn from_one_remote_straight_to_another_is_a_leave_then_an_enter_with_its_machine() {
    let mut rig = Rig::new(true);
    rig.set_drivable(Some(&["abcd", "efgh"]));
    rig.m.locks = Locks {
        caps: Some(true),
        ..Locks::default()
    };
    rig.go_over();
    rig.type_key(KEY_LEFTSHIFT, Press::Down);
    rig.m.routed.clear();
    let hides = rig.m.hides.len();

    rig.enter("efgh", (1919, 300), &[Input::Button(BTN_LEFT, Press::Down)]);
    assert!(rig.crossing.is_remote());
    assert_eq!(rig.crossing.driving(), Some("efgh"));
    assert_eq!(
        rig.m.routed,
        [
            named("abcd", Wire::Leave),
            named("efgh", Wire::Enter { x: 1919, y: 300 }),
            named("efgh", Wire::Locks(rig.m.locks)),
            named(
                "efgh",
                Wire::Button {
                    code: BTN_LEFT,
                    pressed: true
                }
            ),
        ]
    );
    // Still over there: grabbed, hidden, nothing shown or released here.
    assert!(rig.m.grabbed);
    assert_eq!(rig.m.shows, 0);
    assert_eq!(rig.m.releases, 0);
    assert_eq!(rig.m.hides.len(), hides);

    // The Shift pressed on the first machine was released there by its Leave: its
    // release is not the second's to see. The button pressed on the second is.
    rig.m.routed.clear();
    rig.type_key(KEY_LEFTSHIFT, Press::Up);
    rig.cycle(None, &[Input::Button(BTN_LEFT, Press::Up)]);
    assert_eq!(
        rig.m.routed,
        [named(
            "efgh",
            Wire::Button {
                code: BTN_LEFT,
                pressed: false
            }
        )]
    );

    // And home from the second: its Leave, nothing for the first.
    rig.m.routed.clear();
    rig.come_back(START);
    assert_eq!(rig.m.routed, [named("efgh", Wire::Leave)]);
    assert_eq!(rig.m.shows, 1);
}

#[test]
fn without_names_from_one_remote_to_another_still_comes_home() {
    let mut rig = Rig::new(true);
    rig.go_over();
    rig.m.sent.clear();
    rig.enter("efgh", (1919, 300), &[]);
    assert!(!rig.crossing.is_remote());
    assert_eq!(rig.m.sent, [Wire::Leave]);
    assert_eq!(rig.m.returned.last(), Some(&START));
}

#[test]
fn a_machine_the_agent_no_longer_drives_sends_the_pointer_home() {
    let mut rig = Rig::new(true);
    rig.set_drivable(Some(&["abcd", "efgh"]));
    rig.go_over();
    // Another machine leaving the set changes nothing here.
    rig.set_drivable(Some(&["abcd"]));
    assert!(rig.crossing.is_remote());
    rig.m.routed.clear();
    rig.set_drivable(Some(&["efgh"]));
    assert!(!rig.crossing.is_remote());
    assert_eq!(rig.m.routed, [named("abcd", Wire::Leave)]);
    assert!(!rig.m.grabbed);
    assert_eq!(rig.m.shows, 1);
}

#[test]
fn locked_on_one_remote_another_one_does_not_take_the_pointer() {
    let mut rig = Rig::new(true);
    rig.set_drivable(Some(&["abcd", "efgh"]));
    rig.set_lock_shortcut("Ctrl+Alt+L");
    rig.go_over();
    rig.press_lock();
    assert!(rig.crossing.is_locked());
    rig.m.routed.clear();
    rig.enter("efgh", (1919, 300), &[]);
    assert_eq!(rig.crossing.driving(), Some("abcd"));
    assert!(rig.m.routed.is_empty(), "{:?}", rig.m.routed);
}

#[test]
fn a_switch_the_stream_refuses_brings_the_pointer_home() {
    let mut rig = Rig::new(true);
    rig.set_drivable(Some(&["abcd", "efgh"]));
    rig.go_over();
    rig.m.accepting = false;
    rig.enter("efgh", (1919, 300), &[]);
    assert!(!rig.crossing.is_remote());
    assert!(!rig.m.grabbed);
    assert_eq!(rig.m.shows, 1);
    assert_eq!(rig.m.returned.last(), Some(&START));
}

#[test]
fn only_the_drivable_machines_zones_are_put_in_play() {
    let xml = concat!(
        r#"<ZonesLayout><MainZones>"#,
        r#"<Zone Id="0" Name="Here"><PixelsBounds><Rect Left="0" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="527" Height="296"></Rect></PhysicalBounds></Zone>"#,
        r#"<Zone Id="1" Name="A" Host="abcd" HostX="3000" HostY="0"><PixelsBounds><Rect Left="3000" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="527" Top="0" Width="527" Height="296"></Rect></PhysicalBounds></Zone>"#,
        r#"<Zone Id="2" Name="B" Host="efgh" HostX="6000" HostY="0"><PixelsBounds><Rect Left="6000" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="1054" Top="0" Width="527" Height="296"></Rect></PhysicalBounds></Zone>"#,
        r#"</MainZones></ZonesLayout>"#,
    );
    let mut layout = ZonesLayout::from_xml(xml).unwrap();
    let mut rig = Rig::new(true);
    rig.crossing.put_in_play(&mut layout, true);
    assert_eq!(layout.main_zones.len(), 3, "named by nobody: all of them");
    rig.set_drivable(Some(&["efgh"]));
    rig.crossing.put_in_play(&mut layout, true);
    assert_eq!(layout.main_zones.len(), 2);
    assert!(layout.host_point(Point::new(3010, 0)).is_none());
    // From the machine being driven, another's zone is an Enter of it.
    assert_eq!(
        locate(&layout, Point::new(6010, 0), false, Some("abcd")),
        Place::Enter {
            pixel: Point::new(10, 0),
            host: "efgh".to_owned()
        }
    );
    rig.crossing.put_in_play(&mut layout, false);
    assert_eq!(layout.main_zones.len(), 1);
}

/// No zone of this machine's in play: a position on its desktop enters the nearest zone
/// of another machine, at the same place within it; with a zone of its own, or no other
/// machine's in play, the routing is the engine's (#849 review).
#[test]
fn with_no_zone_here_the_nearest_other_machines_zone_is_entered() {
    let zone = |id: u8, host: &str, left: i32| {
        format!(
            r#"<Zone Id="{id}" Name="{host}" Host="{host}" HostX="{left}" HostY="0"><PixelsBounds><Rect Left="{left}" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="527" Height="296"></Rect></PhysicalBounds></Zone>"#
        )
    };
    let xml = format!(
        r#"<ZonesLayout><MainZones>{}{}</MainZones></ZonesLayout>"#,
        zone(0, "far", 6000),
        zone(1, "near", 2920),
    );
    let mut layout = ZonesLayout::from_xml(&xml).unwrap();
    let desktop = crate::geometry::Rect::new(0, 0, 1920, 1080);
    // Out of play, they are not entered.
    assert_eq!(
        enter_from_nowhere(&layout, Point::new(960, 540), desktop),
        None
    );
    layout.set_remote_enterable(true);
    assert_eq!(
        enter_from_nowhere(&layout, Point::new(960, 540), desktop),
        Some((
            // Where the pointer is now, in the engine's space: within the zone.
            Point::new(2920 + 960, 540),
            Place::Enter {
                pixel: Point::new(960, 540),
                host: "near".to_owned()
            }
        ))
    );
    // Inside a zone, the engine's.
    assert_eq!(
        enter_from_nowhere(&layout, Point::new(3000, 10), desktop),
        None
    );

    let here = concat!(
        r#"<ZonesLayout><MainZones>"#,
        r#"<Zone Id="0" Name="Here"><PixelsBounds><Rect Left="0" Top="0" Width="100" Height="100"></Rect></PixelsBounds><PhysicalBounds><Rect Left="0" Top="0" Width="27" Height="27"></Rect></PhysicalBounds></Zone>"#,
        r#"<Zone Id="1" Name="A" Host="abcd" HostX="2920" HostY="0"><PixelsBounds><Rect Left="2920" Top="0" Width="1920" Height="1080"></Rect></PixelsBounds><PhysicalBounds><Rect Left="527" Top="0" Width="527" Height="296"></Rect></PhysicalBounds></Zone>"#,
        r#"</MainZones></ZonesLayout>"#,
    );
    let mut layout = ZonesLayout::from_xml(here).unwrap();
    layout.set_remote_enterable(true);
    // Off every zone, on a monitor left out of the layout: the hook asks at every move
    // there, which allocates nothing (#849 review).
    let (place, made) =
        allocations::counted(|| enter_from_nowhere(&layout, Point::new(960, 540), desktop));
    assert_eq!(place, None);
    assert_eq!(made, 0, "a move off every zone allocated");
}
