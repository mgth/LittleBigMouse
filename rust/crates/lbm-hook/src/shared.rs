//! Process-global shared state.
//!
//! Replaces the C++ `Hooker::_instance` static. It must be reachable from the
//! IPC threads and the message-pump thread (and, from Phase 3, the low-level
//! mouse-hook callback), so it lives in a `static OnceLock` rather than a
//! `thread_local`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8};
use std::sync::{Mutex, OnceLock};

use crate::engine::MouseEngine;
use crate::geometry::Rect;
use crate::ipc::server::ServerHandle;
use crate::priority::Priority;

pub struct Shared {
    /// The low-level mouse hook is currently installed (C++ `Hooker::Hooked`).
    pub hooked: AtomicBool,
    /// Desired hooking state (C++ `Hooker::_hookMouse`); the pump reconciles the
    /// actual hook to this on each `WM_BREAK_LOOP`.
    pub want_hook: AtomicBool,
    /// Paused by an excluded foreground window
    /// (C++ `LittleBigMouseDaemon::_paused`).
    pub paused: AtomicBool,
    /// Leaving the excluded application that pauses the engine puts the hook back.
    /// Apart from `paused`, which says that such an application is in front and stays
    /// true while it is: what takes the hook down for good (a Stop, a display change, a
    /// refused layout) also withdraws the resume.
    pub resume: AtomicBool,
    /// The desktop is not being displayed (screen off: sleep / session standby / lock-idle).
    /// Set from the display-state power notification; deduplicates its repeated current-state
    /// pushes (the listener window — and its registration — is recreated every hook/unhook cycle).
    pub suspended: AtomicBool,
    /// Exit requested (`Quit`). The Linux event loops poll this; the Windows pump
    /// exits through WM_QUIT instead and never reads it.
    pub want_quit: AtomicBool,
    /// Thread id of the message pump, for `PostThreadMessageW`
    /// (C++ `Hooker::_currentThreadId`). Zero until the pump starts.
    pub pump_tid: AtomicU32,
    /// Thread id of the panic-shortcut listener, for `PostThreadMessageW`. Zero
    /// until it starts. Deliberately not the pump's: the rescue must not depend on
    /// the thread it exists to rescue you from.
    pub rescue_tid: AtomicU32,
    /// Whether the panic shortcut is currently registered with the OS. False when
    /// another application already owns the combination — the UI says so rather
    /// than leaving the user with a rescue that does not exist.
    pub rescue_registered: AtomicBool,
    /// The panic shortcut as the layout spells it (`Ctrl+Alt+Shift+M`). Read by the
    /// listener whenever it is asked to reconcile.
    pub rescue_shortcut: Mutex<String>,
    /// Opt-in Windows touchscreen/mouse separation.
    pub touch_mouse_independent: AtomicBool,
    pub restore_keyboard_focus: AtomicBool,
    pub touch_policy: Mutex<std::sync::Arc<crate::hook::touch_policy::TouchPolicy>>,
    /// Invalidates saved touch positions on every layout reload.
    pub touch_generation: AtomicU32,
    /// How many times a `Load` has asked for the hook to come down. Taking it down
    /// tears the mouse, focus, desktop and display hooks apart and destroys the
    /// display window, so a `Load` that is immediately followed by a `Run` skips it —
    /// see `daemon::load_layout`. Counted because that is the only way to observe,
    /// from a test, a teardown that did not happen.
    pub unhook_requests: AtomicU32,
    /// Process priority while hooking / idle (C++ `Hooker::_priority` /
    /// `_priorityUnhooked`), stored as `Priority as u8`. Set from the loaded
    /// layout; read by the pump when (re)installing the hook.
    pub priority: AtomicU8,
    pub priority_unhooked: AtomicU8,
    /// The traversal engine and its zone layout (C++ `MouseEngine`). Behind a
    /// `Mutex` the callback will `try_lock` (Phase 3); `Load` locks it blocking.
    pub engine: Mutex<MouseEngine>,
    /// Foreground-process path substrings that pause the hook (C++
    /// `LittleBigMouseDaemon::_excluded`), loaded from `Excluded.txt` on `Run`.
    pub excluded: Mutex<Vec<String>>,
    /// Serialized XML of the last successfully loaded layout. The edge prober
    /// re-parses it into a private engine so a `Probe` never disturbs the live
    /// one (tracking state, clip) nor blocks the hook thread on the engine lock.
    pub last_layout_xml: Mutex<String>,
    /// The IPC server handle, published once the listener is up.
    pub server: OnceLock<ServerHandle>,
    /// What the desktop is made of right now, asked at `Run` time so a layout drawn
    /// for monitors that have since been unplugged is never hooked (#607). `None`
    /// means the platform does not know, which leaves the layout unjudged. A plain
    /// function pointer so a test can answer with a desktop of its own.
    pub monitors_now: fn() -> Option<Vec<Rect<i32>>>,
}

impl Shared {
    /// Whether touchscreen policy should participate in the current input path.
    pub fn touch_active(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.touch_mouse_independent.load(Ordering::SeqCst)
            && self.want_hook.load(Ordering::SeqCst)
            && !self.paused.load(Ordering::SeqCst)
            && !self.suspended.load(Ordering::SeqCst)
    }

    pub fn new() -> Self {
        Shared {
            hooked: AtomicBool::new(false),
            want_hook: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            resume: AtomicBool::new(false),
            suspended: AtomicBool::new(false),
            want_quit: AtomicBool::new(false),
            pump_tid: AtomicU32::new(0),
            rescue_tid: AtomicU32::new(0),
            rescue_registered: AtomicBool::new(false),
            touch_mouse_independent: AtomicBool::new(false),
            restore_keyboard_focus: AtomicBool::new(false),
            touch_policy: Mutex::new(std::sync::Arc::new(Default::default())),
            touch_generation: AtomicU32::new(0),
            rescue_shortcut: Mutex::new(crate::shortcut::DEFAULT.to_string()),
            unhook_requests: AtomicU32::new(0),
            // C++ Hooker defaults, until a layout overrides them.
            priority: AtomicU8::new(Priority::Normal.as_u8()),
            priority_unhooked: AtomicU8::new(Priority::Below.as_u8()),
            engine: Mutex::new(MouseEngine::new()),
            excluded: Mutex::new(Vec::new()),
            last_layout_xml: Mutex::new(String::new()),
            server: OnceLock::new(),
            monitors_now: crate::platform::display::monitors_now,
        }
    }

    /// Broadcast an event to all listening clients, if the server is up.
    pub fn broadcast(&self, msg: &str) {
        if let Some(server) = self.server.get() {
            server.broadcast(msg);
        }
    }

    /// C++ `LittleBigMouseDaemon::Excluded` — is `path` covered by an exclusion
    /// entry (substring match, entries longer than one char)?
    ///
    /// Two liberties over the C++ `find`, driven by the Linux port (#515):
    /// - separators are normalized (`\` == `/`), so the Windows-style defaults
    ///   (`\steamapps\`) match a Wine path (`Z:\...\steamapps\...`) as well as a
    ///   native one (`/home/.../steamapps/...`);
    /// - `*` splits an entry into ordered substrings (`*EscapeFrom*`,
    ///   `Escape*Tarkov`) — users write wildcards spontaneously (#515) and they
    ///   used to silently never match. Without `*` this degrades to the exact
    ///   C++ behavior.
    ///
    /// And on Windows the match ignores case: the file system does, and the path
    /// `QueryFullProcessImageNameW` reports often differs in casing from what the
    /// user typed (`d:\games\` vs `D:\Games\`), so the entry silently never
    /// matched (#741).
    pub fn is_excluded(&self, path: &str) -> bool {
        if path.is_empty() {
            return false;
        }
        let path = normalize_for_match(path);
        let excluded = self.excluded.lock().unwrap();
        excluded
            .iter()
            .any(|line| line.len() > 1 && matches(&path, &normalize_for_match(line)))
    }
}

/// Separators unified to `/`; case folded where the platform's paths ignore it.
fn normalize_for_match(s: &str) -> String {
    fold_case(&s.replace('\\', "/"))
}

/// Uppercase by the file system's rules, not Rust's Unicode ones: `LCMapStringEx`
/// with `LCMAP_UPPERCASE` and no `LCMAP_LINGUISTIC_CASING` uses "file system
/// rules (default)" — the OS uppercase table, which NTFS name comparison uses.
#[cfg(windows)]
fn fold_case(s: &str) -> String {
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::Globalization::{LCMapStringEx, LCMAP_UPPERCASE, LOCALE_NAME_INVARIANT};

    let src: Vec<u16> = s.encode_utf16().collect();
    if src.is_empty() {
        return String::new();
    }
    let map = |dst: Option<&mut [u16]>| unsafe {
        LCMapStringEx(
            LOCALE_NAME_INVARIANT,
            LCMAP_UPPERCASE,
            &src,
            dst,
            None,
            None,
            LPARAM(0),
        )
    };
    let mut dst = vec![0u16; map(None).max(0) as usize];
    let written = map(Some(&mut dst));
    if written <= 0 {
        // Not expected for a plain uppercase mapping; any fold works as long as
        // both sides of the match get the same one.
        return s.to_uppercase();
    }
    dst.truncate(written as usize);
    String::from_utf16_lossy(&dst)
}

/// Linux paths are case-sensitive: matched as written.
#[cfg(not(windows))]
fn fold_case(s: &str) -> String {
    s.to_owned()
}

/// Unanchored ordered-substring match: every non-empty `*`-separated segment of
/// `pattern` must occur in `path`, in order, without overlap. A pattern with no
/// non-empty segment (`**`) matches nothing — never silently exclude everything.
fn matches(path: &str, pattern: &str) -> bool {
    let mut pos = 0;
    let mut has_segment = false;
    for segment in pattern.split('*') {
        if segment.is_empty() {
            continue;
        }
        has_segment = true;
        match path[pos..].find(segment) {
            Some(i) => pos += i + segment.len(),
            None => return false,
        }
    }
    has_segment
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

/// The single process-global instance, initialized in `main`.
pub static SHARED: OnceLock<Shared> = OnceLock::new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_excluded_matches_substrings() {
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = vec![
            r"\steamapps\".to_string(),
            r"\Epic Games\".to_string(),
            r"\Riot Games\".to_string(),
        ];
        assert!(shared.is_excluded(r"D:\SteamLibrary\steamapps\common\Game\game.exe"));
        assert!(shared.is_excluded(r"C:\Program Files\Epic Games\Launcher\x.exe"));
        assert!(!shared.is_excluded(r"C:\Windows\explorer.exe"));
        assert!(!shared.is_excluded(""));
    }

    #[test]
    fn single_char_entries_are_ignored() {
        // C++ requires entries longer than one char (guards against a stray line).
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = vec![r"\".to_string()];
        assert!(!shared.is_excluded(r"C:\anything\at\all.exe"));
    }

    #[test]
    fn separators_are_normalized() {
        // The Windows-style defaults must cover native and Wine paths (#515).
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = vec![r"\steamapps\".to_string()];
        assert!(shared.is_excluded("/home/u/.local/share/Steam/steamapps/common/G/g.x86_64"));
        assert!(shared.is_excluded(r"Z:\home\u\Steam\steamapps\common\G\g.exe"));

        // ...and the slash-style Linux defaults (ExcludedProcessDefaults.Linux)
        // must cover the Windows-style command lines Wine games expose.
        *shared.excluded.lock().unwrap() = vec!["/steamapps/".to_string(), "/Games/".to_string()];
        assert!(shared.is_excluded(r"Z:\home\u\Steam\steamapps\common\G\g.exe"));
        assert!(shared.is_excluded(r"Z:\home\u\Games\Heroic\G\g.exe"));
        assert!(!shared.is_excluded(r"C:\Riot Games\League of Legends\lol.exe"));
    }

    #[test]
    fn wildcard_entries_match_ordered_segments() {
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = vec![
            "*EscapeFrom*".to_string(), // the exact entry from #515
            "Riot*League".to_string(),
        ];
        assert!(shared.is_excluded(r"Z:\games\EFT\EscapeFromTarkov.exe"));
        assert!(shared.is_excluded(r"C:\Riot Games\League of Legends\lol.exe"));
        // segments must appear in order
        assert!(!shared.is_excluded(r"C:\League Games\Riot of Legends"));
    }

    #[test]
    #[cfg(windows)]
    fn windows_matching_ignores_case() {
        // #741: the process path's casing rarely matches what the user typed.
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = vec![
            r"D:\Games\Genshin Impact\".to_string(),
            "*escapefrom*".to_string(),
            r"\Éditeur Ünicode\".to_string(),
        ];
        assert!(shared.is_excluded(r"d:\games\genshin impact\GenshinImpact.exe"));
        assert!(shared.is_excluded(r"C:\jeux\éditeur ünicode\game.exe"));
        assert!(shared.is_excluded(r"D:\GAMES\Genshin Impact\GenshinImpact.exe"));
        assert!(shared.is_excluded(r"Z:\games\EFT\EscapeFromTarkov.exe"));
        assert!(!shared.is_excluded(r"C:\Windows\explorer.exe"));
    }

    #[test]
    fn wildcard_only_entries_match_nothing() {
        // "**" passes the len > 1 guard but must not exclude everything.
        let shared = Shared::new();
        *shared.excluded.lock().unwrap() = vec!["**".to_string()];
        assert!(!shared.is_excluded(r"C:\anything\at\all.exe"));
    }
}
