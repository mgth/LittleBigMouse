//! Low-level mouse hook callback — port of `Hooker::MouseCallback`.
//!
//! The one genuinely hot, genuinely `unsafe` function. It dedups by previous
//! location (C++ `static previousLocation`), then hands the position to the
//! engine under a **non-blocking** `try_lock`: if the lock isn't free (a `Load`
//! is swapping the layout), the event passes straight through — never blocking,
//! so the callback stays well under the `LowLevelHooksTimeout`. The whole body
//! is wrapped in `catch_unwind` so a panic can't unwind across the FFI boundary.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, KillTimer, SetTimer, HHOOK, MSLLHOOKSTRUCT, WM_MOUSEMOVE,
};

use crate::geometry::Point;
use crate::hook::hot_path::{count_event, holds_clip, release_held_clip, route_move, MoveDedup};
use crate::platform::cursor::Win32Cursor;
use crate::shared::SHARED;

thread_local! {
    /// C++ `static previousLocation`. Thread-local because the callback only ever
    /// runs on the pump thread. The dedup logic itself lives in the neutral
    /// `hot_path` core, so the branch below is exactly what the benchmark measures.
    static PREV: Cell<MoveDedup> = const { Cell::new(MoveDedup::new()) };
    /// Id of the pump-thread timer that lets go of a held clip; 0 when none.
    static IDLE_TIMER: Cell<usize> = const { Cell::new(0) };
}

/// How long the pointer must be still before LBM lets go of a clip it holds.
///
/// The engine keeps its clip while the cursor stays on an edge with no
/// neighbour, because each ClipCursor call made while the hook handles a
/// report drops that report's movement. Held at rest, though, the clip clamps
/// other apps' SetCursorPos and can be mistaken for a game's clip of the same
/// rect. Releasing it once no report has come for this long costs nothing (no
/// movement is in flight) and re-arming it on the next outward push costs one
/// report. Reports come every few ms while the hand moves at all, so 100 ms
/// only elapses when it is genuinely still.
const IDLE_RELEASE_MS: u32 = 100;

/// (Re)start the idle countdown: passing the running timer's id resets it.
fn arm_idle_release() {
    IDLE_TIMER.with(|t| {
        let id = unsafe {
            SetTimer(
                HWND::default(),
                t.get(),
                IDLE_RELEASE_MS,
                Some(idle_release),
            )
        };
        t.set(id);
    });
}

/// Pump-thread timer callback, dispatched by `pump_messages` like the hook.
unsafe extern "system" fn idle_release(_: HWND, _: u32, id: usize, _: u32) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        unsafe {
            let _ = KillTimer(HWND::default(), id);
        }
        IDLE_TIMER.with(|t| t.set(0));
        let Some(shared) = SHARED.get() else {
            return;
        };
        let mut env = Win32Cursor;
        let released = PREV.with(|prev| {
            let mut dedup = prev.get();
            let released = release_held_clip(&shared.engine, &mut env, &mut dedup);
            prev.set(dedup);
            released
        });
        if !released {
            // A layout reload owns the engine: try again shortly.
            arm_idle_release();
        }
    }));
}

pub fn reset() {
    super::touch_input::reset();
}

pub(super) fn reset_movement() {
    PREV.with(|prev| prev.set(MoveDedup::new()));
}

/// # Safety
/// Invoked by Windows as a `WH_MOUSE_LL` hook procedure; never call it directly.
/// When `code >= 0`, `lparam` points to a valid `MSLLHOOKSTRUCT`, as guaranteed
/// by the OS.
pub unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let handled = catch_unwind(AssertUnwindSafe(|| process(code, wparam, lparam))).unwrap_or(false);

    if handled {
        LRESULT(1) // the engine or touch-resume code has positioned the cursor
    } else {
        unsafe { CallNextHookEx(HHOOK::default(), code, wparam, lparam) }
    }
}

fn process(code: i32, wparam: WPARAM, lparam: LPARAM) -> bool {
    if code < 0 || lparam.0 == 0 {
        return false;
    }
    let ms = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if let Some(handled) = super::touch_input::process(wparam.0 as u32, ms) {
        return handled;
    }
    if !is_mouse_move_message(code, wparam, lparam) {
        return false;
    }

    let loc = (ms.pt.x, ms.pt.y);

    let changed = PREV.with(|prev| {
        let mut dedup = prev.get();
        let changed = dedup.accept(loc);
        prev.set(dedup);
        changed
    });
    if !changed {
        return false;
    }
    count_event();

    let Some(shared) = SHARED.get() else {
        return false;
    };

    // The whole non-blocking route — contended lock passes through, poisoned lock
    // is recovered, crossing counted — lives in the neutral `hot_path` core, so
    // the Windows callback and the benchmark exercise the same decision.
    let mut env = Win32Cursor;
    let handled = route_move(&shared.engine, &mut env, Point::new(loc.0, loc.1)).handled();
    if holds_clip(&shared.engine) {
        arm_idle_release();
    }
    super::touch_input::record_mouse_position(loc, handled);
    handled
}

// The C++ hook filtered with `(wParam & WM_MOUSEMOVE) != 0`, but every mouse
// message carries bit 0x200 (WM_LBUTTONDOWN = 0x201, WM_MOUSEWHEEL = 0x20A…):
// clicks and wheel events entered the engine as moves, and a click landing on
// a border mid-crossing could be swallowed by the LRESULT(1) return.
fn is_mouse_move_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> bool {
    code >= 0 && lparam.0 != 0 && wparam.0 == WM_MOUSEMOVE as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
        WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
    };

    #[test]
    fn only_mouse_move_can_enter_the_routing_engine() {
        let pointer = LPARAM(1);
        assert!(is_mouse_move_message(
            0,
            WPARAM(WM_MOUSEMOVE as usize),
            pointer
        ));

        for message in [
            WM_LBUTTONDOWN,
            WM_LBUTTONUP,
            WM_RBUTTONDOWN,
            WM_RBUTTONUP,
            WM_MBUTTONDOWN,
            WM_MBUTTONUP,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
            WM_XBUTTONDOWN,
            WM_XBUTTONUP,
        ] {
            assert!(!is_mouse_move_message(0, WPARAM(message as usize), pointer));
        }
    }
}
