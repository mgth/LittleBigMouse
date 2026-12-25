//! Input hooking, one implementation per OS behind a common facade.
//!
//! Every backend exposes the same control surface: `run(shared)` blocks on the
//! platform's event loop until a `Quit`, and `request_hook` / `request_unhook` /
//! `request_quit` ask that loop to reconcile. The event-action functions
//! (`on_display_changed`, `on_focus_changed`, ...) hold the platform-neutral
//! daemon semantics (unhook + broadcast) and are called by each backend's
//! callbacks.
//!
//! RULE: nothing potentially blocking on a routing thread — the pump loops and
//! the callbacks they invoke (including the `on_*` here, which broadcast to
//! sockets) run while the user's input is captured; any stall freezes the
//! pointer. Full rule and audit notes: hook/linux/evdev.rs module doc.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::shared::Shared;
use lbm_ipc::protocol::Event;

// The multi-PC master's crossing rules, shared by every backend that can be one.
pub(crate) mod crossing;
pub(crate) mod extent;
pub mod focus_restore;
/// Platform-neutral core of the per-report hot path (dedup, non-blocking route),
/// shared by the Windows callback and exercised by `benches/mouse_hook.rs`.
pub mod hot_path;
pub(crate) mod ll_master;
pub mod touch;
pub mod touch_policy;

#[cfg(windows)]
pub mod windows;
#[cfg(windows)]
pub use windows::{
    register_main_thread, request_hook, request_quit, request_unhook, run, spawn_watchdog,
};

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::{
    register_main_thread, request_hook, request_quit, request_unhook, run, spawn_watchdog,
};

/// A loaded layout may have changed the touchscreen options, which only Windows acts on.
pub fn touch_options_changed(shared: &Shared) {
    #[cfg(windows)]
    windows::touch_options_changed(shared);
    #[cfg(not(windows))]
    let _ = shared;
}

/// Start the panic-shortcut listener: a global hotkey that frees a cursor trapped
/// where no click can reach the UI. `on_fire` runs on the listener's own thread.
///
/// Windows registers the hotkey itself; Linux asks the desktop for it through the
/// global-shortcuts portal, so that neither platform has to read the keyboard
/// (#526). A desktop with no portal has no rescue, which is what Linux had until
/// now either way.
pub fn spawn_rescue_key(shared: &'static Shared, on_fire: fn(&'static Shared)) {
    #[cfg(windows)]
    windows::rescue_key::spawn(shared, on_fire);
    #[cfg(target_os = "linux")]
    linux::rescue::spawn(shared, on_fire);
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (shared, on_fire);
    }
}

/// Tell the listener the desired shortcut changed. Safe to call when it never
/// started — it is a post to a thread id that is still zero.
pub fn rescue_shortcut_changed(shared: &Shared) {
    // Whatever was said was about the registration being replaced. If this one fails
    // too, the listener says so again.
    *shared
        .rescue_unavailable
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = None;
    #[cfg(windows)]
    windows::post_rescue_reconfigure(shared);
    #[cfg(target_os = "linux")]
    linux::rescue::shortcut_changed();
}

/// The machines a multi-PC master may drive changed (`Command::Drivable`). The Windows
/// master looks at once; the evdev backend at the next report, which is when it routes.
pub fn drivable_changed(shared: &Shared) {
    #[cfg(windows)]
    windows::post_drivable_changed(shared);
    #[cfg(not(windows))]
    let _ = shared;
}

/// Count of deduped mouse-move events the active backend has processed.
/// Lightweight instrumentation (one relaxed increment) to observe the hook
/// staying alive; also feeds the Windows watchdog.
pub static MOUSE_EVENTS: AtomicU64 = AtomicU64::new(0);

/// Count of events the engine handled (i.e. repositioned the cursor across a
/// border). Non-zero means the engine is actively managing crossings.
pub static CROSSINGS: AtomicU64 = AtomicU64::new(0);

// --- Event actions, shared by the backend callbacks (C++ LittleBigMouseDaemon) --

/// Take the hook down until the next `Run`.
///
/// Asked for whatever `hooked` says: hooking is a request too, and one the loop has not
/// honoured yet would land after the event that condemns it. A paused engine is another
/// start in waiting, for the excluded application to be left: it is withdrawn as well,
/// and leaving the application asks for a new decision instead ([`reconsider`]).
/// `paused` itself stays, the application is still in front, and on Linux a `Run` has
/// no other way to know it.
pub(crate) fn stand_down(shared: &Shared) {
    shared.resume.store(false, Ordering::SeqCst);
    request_unhook(shared);
}

/// A display was added/removed/reconfigured: stop hooking and tell the UI to
/// recompute and reload the layout (C++ `LittleBigMouseDaemon::DisplayChanged`).
pub(crate) fn on_display_changed(shared: &Shared) {
    stand_down(shared);
    shared.broadcast(&Event::DisplayChanged);
}

/// The work area changed (C++ `SettingChanged`).
#[cfg_attr(not(windows), allow(dead_code))] // raised by the Windows display/WinEvent hooks only
pub(crate) fn on_setting_changed(shared: &Shared) {
    stand_down(shared);
    shared.broadcast(&Event::SettingsChanged);
}

/// The system switched to/from the secure (UAC) desktop (C++ `DesktopChanged`).
#[cfg_attr(not(windows), allow(dead_code))] // raised by the Windows display/WinEvent hooks only
pub(crate) fn on_desktop_changed(shared: &Shared) {
    shared.broadcast(&Event::DesktopChanged);
}

/// The desktop stopped being displayed (screen off: sleep, session standby, lock/idle). Like a
/// display change, stop hooking — so the cursor is never left confined when the UI is absent —
/// and tell the UI, which then gates its rebuilds until the display comes back. Deduplicated: the
/// display-state notification re-pushes the current state every time the listener window (and its
/// registration) is recreated, which happens on every hook/unhook cycle.
#[cfg_attr(not(windows), allow(dead_code))] // raised by the Windows display/WinEvent hooks only
pub(crate) fn on_suspend(shared: &Shared) {
    if shared.suspended.swap(true, Ordering::SeqCst) {
        return; // already suspended — ignore the repeated current-state push
    }
    stand_down(shared);
    shared.broadcast(&Event::Suspended);
}

/// The desktop is displayed again (wake / unlock / monitor on): tell the UI, which reconciles the
/// layout and re-hooks us once the configuration is stable. We do NOT re-hook ourselves — the UI
/// owns that (exactly like `on_display_changed`), so without a UI we stay safely unhooked.
#[cfg_attr(not(windows), allow(dead_code))] // raised by the Windows display/WinEvent hooks only
pub(crate) fn on_resume(shared: &Shared) {
    if !shared.suspended.swap(false, Ordering::SeqCst) {
        return; // was not suspended
    }
    // The suspend-side unhook already restores a clip LBM still owns. Do not call
    // ClipCursor(NULL) here: a game or remote-control app may legitimately have
    // installed a new confinement while the display/session was transitioning.
    shared.broadcast(&Event::Resumed);
}

/// The foreground window changed (C++ `FocusChanged`): pause the hook while an
/// excluded app (e.g. a game) is focused, resume when it loses focus.
///
/// Decided on `want_hook`, never on `hooked`: hooking and unhooking are requests the
/// loop honours later, and the focus can move again before it does. Reading `hooked`
/// in that window skipped the resume and left the engine stopped for good.
pub(crate) fn on_focus_changed(shared: &Shared, path: String) {
    if shared.is_excluded(&path) {
        if !shared.paused.load(Ordering::SeqCst) && shared.want_hook.load(Ordering::SeqCst) {
            request_unhook(shared);
            shared.resume.store(true, Ordering::SeqCst);
            shared.paused.store(true, Ordering::SeqCst);
        }
    } else if shared.paused.load(Ordering::SeqCst) {
        // First: a `Run` may be decided on it before this returns.
        shared.paused.store(false, Ordering::SeqCst);
        if shared.resume.swap(false, Ordering::SeqCst) {
            request_hook(shared);
        } else {
            reconsider(shared);
        }
    }
    shared.broadcast(&Event::FocusChanged {
        process: path.to_string(),
    });
}

/// The excluded application was left, and what took the hook down meanwhile withdrew the
/// resume. The layout may no longer be the desktop's, so it is not hooked as it is: the
/// agent is told the displays are worth another look, and sends a `Run` for what it
/// finds if the user wants the engine. It normally has already, the application still in
/// front; this is for the one it did not send, which nothing else would make up for.
fn reconsider(shared: &Shared) {
    shared.broadcast(&Event::DisplayChanged);
}

/// Re-decide the pause against whoever is in the foreground *right now*, and
/// report whether an excluded app is in front.
///
/// [`on_focus_changed`] only ever fires on a *change*, so an excluded app already
/// in front was never announced and the pause never engaged: the engine hooked
/// straight over a game and stayed there until the user alt-tabbed out and back
/// (#541). Starting LBM after the game was always enough to reproduce it; live
/// update (#525) made it ordinary rather than rare, by re-Running on every edit.
///
/// This is the question asked at `Run` time, which is the one moment the daemon
/// decides to hook, and therefore the one place the answer changes anything.
pub(crate) fn adopt_foreground(shared: &Shared) -> bool {
    let path = crate::platform::process::foreground_path_now();
    adopt_foreground_path(shared, path.as_deref())
}

/// See [`adopt_foreground`]; split from the OS query so the decision can be
/// tested without a desktop.
pub(crate) fn adopt_foreground_path(shared: &Shared, path: Option<&str>) -> bool {
    // Unknown foreground (no window, unresolvable owner, a platform that does not
    // answer) leaves the flag exactly as it was: the last thing we actually knew
    // beats a guess, and guessing "not excluded" would unpause over a game.
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return shared.paused.load(Ordering::SeqCst);
    };

    let excluded = shared.is_excluded(path);
    shared.paused.store(excluded, Ordering::SeqCst);
    // Same announcement a real focus change makes: the UI keeps its own idea of
    // what is in front, and it must not diverge just because nothing moved.
    shared.broadcast(&Event::FocusChanged {
        process: path.to_string(),
    });
    excluded
}

/// Run a callback body catching any panic, so it can never unwind across an
/// `extern "system"` FFI boundary (which would be UB).
#[cfg_attr(not(windows), allow(dead_code))] // only the Win32 callbacks cross an FFI boundary
pub(crate) fn guard<F: FnOnce()>(body: F) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared_excluding(entries: &[&str]) -> Shared {
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = entries.iter().map(|e| e.to_string()).collect();
        shared
    }

    /// The #541 case: the game is already in front when `Run` arrives, so no
    /// focus change ever announced it.
    #[test]
    fn a_foreground_already_excluded_engages_the_pause() {
        let shared = shared_excluding(&[r"\Genshin Impact\"]);
        let excluded = adopt_foreground_path(
            &shared,
            Some(r"C:\Games\Genshin Impact\Genshin Impact game\GenshinImpact.exe"),
        );

        assert!(excluded, "an excluded foreground must stop Run hooking");
        assert!(shared.paused.load(Ordering::SeqCst));
    }

    #[test]
    fn a_foreground_that_is_not_excluded_lifts_a_stale_pause() {
        let shared = shared_excluding(&[r"\Genshin Impact\"]);
        shared.paused.store(true, Ordering::SeqCst);

        let explorer = Some(r"C:\Windows\explorer.exe");
        assert!(!adopt_foreground_path(&shared, explorer));
        assert!(!shared.paused.load(Ordering::SeqCst));
    }

    /// "Unknown" is not "nobody": a locked session, an unresolvable owner, or a
    /// platform that does not answer must not unpause over a game.
    #[test]
    fn an_unknown_foreground_leaves_the_pause_untouched() {
        for path in [None, Some("")] {
            let shared = shared_excluding(&[r"\Genshin Impact\"]);

            shared.paused.store(true, Ordering::SeqCst);
            assert!(adopt_foreground_path(&shared, path), "{path:?} unpaused");
            assert!(shared.paused.load(Ordering::SeqCst));

            shared.paused.store(false, Ordering::SeqCst);
            assert!(!adopt_foreground_path(&shared, path), "{path:?} paused");
            assert!(!shared.paused.load(Ordering::SeqCst));
        }
    }

    //==================//
    // What it says     //
    //==================//
    //
    // These run on every platform although only the Windows backends call them: the
    // decisions are the same everywhere, and the maintainer's Windows pass is by hand.

    /// A display changed: let go of the mice first, then say so. Letting go is not
    /// optional — the zones describe a desktop that is on its way out.
    #[tokio::test]
    async fn a_display_change_lets_go_and_says_so() {
        let shared: &'static Shared = Box::leak(Box::new(Shared::new()));
        let mut agent = crate::testing::Listening::to(shared).await;
        shared.hooked.store(true, Ordering::SeqCst);
        shared.want_hook.store(true, Ordering::SeqCst);

        on_display_changed(shared);

        assert_eq!(
            agent.next("the display change").await,
            Event::DisplayChanged
        );
        assert!(!shared.want_hook.load(Ordering::SeqCst));
    }

    /// The screen going off is announced once, however many times it is reported.
    ///
    /// Windows re-pushes the current display state every time the listener window is
    /// recreated — which is every hook/unhook cycle, so a suspend that announced
    /// itself each time would announce itself on its own unhook, and again on the
    /// next. The silence is the behaviour; nothing could observe it until now.
    #[tokio::test]
    async fn the_screen_going_off_is_announced_once() {
        let shared: &'static Shared = Box::leak(Box::new(Shared::new()));
        let mut agent = crate::testing::Listening::to(shared).await;

        on_suspend(shared);
        assert_eq!(agent.next("the suspend").await, Event::Suspended);

        on_suspend(shared);
        agent.stays_quiet().await;
    }

    /// And coming back is announced only if it went away: the same re-push arrives
    /// on the other side too.
    #[tokio::test]
    async fn coming_back_from_a_screen_that_never_went_off_says_nothing() {
        let shared: &'static Shared = Box::leak(Box::new(Shared::new()));
        let mut agent = crate::testing::Listening::to(shared).await;

        on_resume(shared);
        agent.stays_quiet().await;

        on_suspend(shared);
        assert_eq!(agent.next("the suspend").await, Event::Suspended);
        on_resume(shared);
        assert_eq!(agent.next("the resume").await, Event::Resumed);
    }

    const GAME: &str = r"C:\Riot Games\League of Legends\Game\League of Legends.exe";
    const DESKTOP: &str = r"C:\Windows\explorer.exe";

    /// An engine up and running, with games excluded. No pump runs in a test, so
    /// `hooked` only moves when [`settle`] says the requests have landed.
    fn running_engine() -> Shared {
        let shared = shared_excluding(&[r"\Riot Games\"]);
        shared.want_hook.store(true, Ordering::SeqCst);
        settle(&shared);
        shared
    }

    /// An engine asked to start whose hook the loop has not installed yet.
    fn starting_engine() -> Shared {
        let shared = shared_excluding(&[r"\Riot Games\"]);
        request_hook(&shared);
        shared
    }

    /// What the hook loop does once it gets to a request.
    fn settle(shared: &Shared) {
        let want = shared.want_hook.load(Ordering::SeqCst);
        shared.hooked.store(want, Ordering::SeqCst);
    }

    fn wanted_and_paused(shared: &Shared) -> (bool, bool) {
        (
            shared.want_hook.load(Ordering::SeqCst),
            shared.paused.load(Ordering::SeqCst),
        )
    }

    #[test]
    fn a_game_pauses_the_engine_and_leaving_it_resumes() {
        let shared = running_engine();

        on_focus_changed(&shared, GAME.to_string());
        settle(&shared);
        assert_eq!(wanted_and_paused(&shared), (false, true));

        on_focus_changed(&shared, DESKTOP.to_string());
        settle(&shared);
        assert_eq!(wanted_and_paused(&shared), (true, false));
    }

    /// The unhook is asynchronous: focus can leave the game while `hooked` is still
    /// true. The resume was skipped then, the pause cleared, and the unhook landed
    /// with nothing left to undo it.
    #[test]
    fn leaving_a_game_before_the_unhook_lands_still_resumes() {
        let shared = running_engine();

        on_focus_changed(&shared, GAME.to_string());
        on_focus_changed(&shared, DESKTOP.to_string());
        settle(&shared);

        assert_eq!(wanted_and_paused(&shared), (true, false));
    }

    /// The mirror image: back into the game while the rehook is still pending.
    #[test]
    fn entering_a_game_before_the_rehook_lands_still_pauses() {
        let shared = running_engine();
        on_focus_changed(&shared, GAME.to_string());
        settle(&shared);

        on_focus_changed(&shared, DESKTOP.to_string());
        on_focus_changed(&shared, GAME.to_string());
        settle(&shared);

        assert_eq!(wanted_and_paused(&shared), (false, true));
    }

    /// Only a pause is resumed: an engine asked to stop stays stopped, even when
    /// the focus moves before the stop has landed.
    #[test]
    fn focus_changes_never_restart_a_stopped_engine() {
        for landed in [true, false] {
            let shared = running_engine();
            request_unhook(&shared);
            if landed {
                settle(&shared);
            }

            on_focus_changed(&shared, GAME.to_string());
            on_focus_changed(&shared, DESKTOP.to_string());
            settle(&shared);

            assert_eq!(wanted_and_paused(&shared), (false, false), "{landed}");
        }
    }

    /// The displays move while a start is pending: the hook must not land on the
    /// desktop that just went away.
    #[test]
    fn a_display_change_takes_back_a_hook_not_installed_yet() {
        let shared = starting_engine();
        on_display_changed(&shared);
        settle(&shared);
        assert_eq!(wanted_and_paused(&shared), (false, false));
    }

    #[test]
    fn a_work_area_change_takes_back_a_hook_not_installed_yet() {
        let shared = starting_engine();
        on_setting_changed(&shared);
        settle(&shared);
        assert_eq!(wanted_and_paused(&shared), (false, false));
    }

    /// The one with no second chance: a suspend is only acted on once.
    #[test]
    fn the_screen_going_off_takes_back_a_hook_not_installed_yet() {
        let shared = starting_engine();
        on_suspend(&shared);
        settle(&shared);
        assert_eq!(wanted_and_paused(&shared), (false, false));
    }

    /// A paused engine is a start in waiting too: the application left, it must not come
    /// back on a desktop that changed meanwhile, nor on a screen that is off. The agent is
    /// asked to look again, so that the engine is not left stopped either.
    #[tokio::test]
    async fn display_events_make_the_resume_of_a_paused_engine_the_agent_s_to_decide() {
        let events: [fn(&Shared); 3] = [on_display_changed, on_setting_changed, on_suspend];
        for (n, event) in events.into_iter().enumerate() {
            let shared: &'static Shared = Box::leak(Box::new(running_engine()));
            on_focus_changed(shared, GAME.to_string());
            settle(shared);
            event(shared);
            assert_eq!(wanted_and_paused(shared), (false, true), "event {n}");

            let mut agent = crate::testing::Listening::to(shared).await;
            on_focus_changed(shared, DESKTOP.to_string());
            assert_eq!(wanted_and_paused(shared), (false, false), "event {n}");
            assert_eq!(agent.next("the new decision").await, Event::DisplayChanged);
        }
    }

    /// None of them starts anything: an engine the user stopped stays stopped, landed
    /// or not, through every event and the screen coming back.
    #[test]
    fn display_events_never_restart_a_stopped_engine() {
        let events: [fn(&Shared); 4] = [
            on_display_changed,
            on_setting_changed,
            on_suspend,
            on_resume,
        ];
        for landed in [true, false] {
            let shared = running_engine();
            request_unhook(&shared);
            if landed {
                settle(&shared);
            }
            for event in events {
                event(&shared);
                on_focus_changed(&shared, GAME.to_string());
                on_focus_changed(&shared, DESKTOP.to_string());
                settle(&shared);
                assert_eq!(wanted_and_paused(&shared), (false, false), "{landed}");
            }
        }
    }
}
