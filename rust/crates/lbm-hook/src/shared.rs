//! Process-global shared state.
//!
//! Replaces the C++ `Hooker::_instance` static. It must be reachable from the
//! IPC threads and the message-pump thread (and, from Phase 3, the low-level
//! mouse-hook callback), so it lives in a `static OnceLock` rather than a
//! `thread_local`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::engine::MouseEngine;
use crate::ipc::server::ServerHandle;
use crate::priority::Priority;
use lbm_ipc::protocol::Event;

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
    /// Exit requested (`Quit`). The Linux event loops read this; the Windows pump
    /// exits through WM_QUIT instead and never reads it.
    pub want_quit: AtomicBool,
    /// Signalled after `want_hook` or `want_quit` is requested, for a Linux backend
    /// with nothing else to wait on (the Windows pump has `WM_BREAK_LOOP`).
    #[cfg(target_os = "linux")]
    pub wake: crate::hook::linux::wake::Wake,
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
    /// The desktop has bound the rescue to a key (Linux, the global-shortcuts portal):
    /// it fires it, and the keys this daemon reads leave it to the desktop.
    pub rescue_bound_by_desktop: AtomicBool,
    /// This daemon reads keyboards now and watches them for the rescue (the evdev
    /// backend, armed, with at least one keyboard): it holds without the desktop's
    /// binding.
    pub rescue_read_from_keys: AtomicBool,
    /// The shortcut the desktop last refused or left unbound; `None` once it bound it.
    /// What the rescue is said to be when the keyboards come and go.
    rescue_refused_by_desktop: Mutex<Option<String>>,
    /// The panic shortcut as the layout spells it (`Ctrl+Alt+Shift+M`). Read by the
    /// listener whenever it is asked to reconcile.
    pub rescue_shortcut: Mutex<String>,
    /// The shortcut that locks the pointer on the machine it is on
    /// (`Command::PointerLock`); empty, the default, when there is none.
    pub pointer_lock_shortcut: Mutex<String>,
    /// Bumped each time [`Self::pointer_lock_shortcut`] or [`Self::rescue_shortcut`]
    /// changes: the routing thread reads them again only then, and reads both, because
    /// the pointer lock's may never be the rescue's.
    pub shortcuts_revision: AtomicU32,
    /// Multi-PC master: the machines the agent relays the input stream to
    /// (`Command::Drivable`); `None` until an agent names them, and again at every
    /// agent's `Hello`. Named, the batches say their machine and only those machines'
    /// zones are in play (`hook::crossing`, "Several remotes").
    pub drivable: Mutex<Option<Vec<String>>>,
    /// Bumped each time [`Self::drivable`] changes: the routing thread reads it again
    /// only then.
    pub drivable_revision: AtomicU32,
    /// Where the desktop's keyboard layout puts the letters a shortcut names, for the
    /// keys a master reads below any layout (`hook::linux::keymap`). Changing it bumps
    /// [`Self::shortcuts_revision`].
    pub(crate) letters: Mutex<crate::hook::crossing::keys::Letters>,
    /// Opt-in Windows touchscreen/mouse separation.
    pub touch_mouse_independent: AtomicBool,
    pub restore_keyboard_focus: AtomicBool,
    pub touch_policy: Mutex<std::sync::Arc<crate::hook::touch_policy::TouchPolicy>>,
    /// Invalidates saved touch positions on every layout reload.
    pub touch_generation: AtomicU32,
    /// The shortcut the hook last could not arm, until the wanted one is reconsidered.
    /// Kept because the answer can come before anybody listens: the portal's arrives
    /// while the hook is starting, and it is not asked again.
    pub rescue_unavailable: Mutex<Option<String>>,
    /// The backend this hook routes with, once one is up (Linux). Kept for the same
    /// reason: it comes up while the hook is starting, before anybody listens.
    pub backend: Mutex<Option<lbm_ipc::protocol::Backend>>,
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
    /// The client asked for this hook to be its own: when its connection ends, the
    /// hook lets go of the mice and leaves. False until a client says otherwise —
    /// D5 is that a hook outlives its agent, and being bound is the option.
    pub bound_to_agent: AtomicBool,
    /// The desktop the agent named with the layout it last handed over, in pixels.
    /// `None` until one says so: an agent older than the field, or a hook driven by
    /// something else, and then the layout's own extent stands in. Only the agent
    /// enumerates the outputs, so only the agent can know this.
    pub desktop: Mutex<Option<crate::geometry::Rect<i32>>>,
    /// [`lbm_ipc::protocol::fingerprint`] of the layout last accepted by a `Load`;
    /// empty until one is. Announced in the greeting, so an agent that finds this
    /// hook already running (D5) can tell whether it is applying the layout it wants.
    pub applied: Mutex<String>,
    /// The IPC server handle, published once the listener is up.
    pub server: OnceLock<ServerHandle>,
    /// The input endpoint's current client, for a master's routing thread to write the
    /// pointer and keys to while they are on another machine (docs/multi-pc.md).
    pub outlet: std::sync::Arc<crate::ipc::input::Outlet>,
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
            #[cfg(target_os = "linux")]
            wake: crate::hook::linux::wake::Wake::new(),
            pump_tid: AtomicU32::new(0),
            rescue_tid: AtomicU32::new(0),
            rescue_registered: AtomicBool::new(false),
            touch_mouse_independent: AtomicBool::new(false),
            restore_keyboard_focus: AtomicBool::new(false),
            touch_policy: Mutex::new(std::sync::Arc::new(Default::default())),
            touch_generation: AtomicU32::new(0),
            rescue_shortcut: Mutex::new(crate::shortcut::DEFAULT.to_string()),
            pointer_lock_shortcut: Mutex::new(String::new()),
            shortcuts_revision: AtomicU32::new(0),
            drivable: Mutex::new(None),
            drivable_revision: AtomicU32::new(0),
            rescue_bound_by_desktop: AtomicBool::new(false),
            rescue_read_from_keys: AtomicBool::new(false),
            rescue_refused_by_desktop: Mutex::new(None),
            letters: Mutex::new(Default::default()),
            rescue_unavailable: Mutex::new(None),
            backend: Mutex::new(None),
            unhook_requests: AtomicU32::new(0),
            // C++ Hooker defaults, until a layout overrides them.
            priority: AtomicU8::new(Priority::Normal.as_u8()),
            priority_unhooked: AtomicU8::new(Priority::Below.as_u8()),
            engine: Mutex::new(MouseEngine::new()),
            excluded: Mutex::new(Vec::new()),
            bound_to_agent: AtomicBool::new(false),
            applied: Mutex::new(String::new()),
            desktop: Mutex::new(None),
            server: OnceLock::new(),
            outlet: Default::default(),
        }
    }

    /// Broadcast an event to all listening clients, if the server is up.
    pub fn broadcast(&self, event: &Event) {
        if let Some(server) = self.server.get() {
            server.broadcast(event);
        }
    }

    /// The desktop could not arm `shortcut`. Armed all the same while this daemon
    /// reads the keyboards for it; otherwise [`Self::report_rescue_unavailable`].
    /// Remembered, so that keyboards coming or going say it again.
    pub fn report_rescue_refused(&self, shortcut: &str) {
        *self
            .rescue_refused_by_desktop
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(shortcut.to_owned());
        self.say_refused(shortcut);
    }

    /// The desktop bound `shortcut`: it holds whatever the keyboards do.
    pub fn report_rescue_bound(&self, shortcut: &str) {
        *self
            .rescue_refused_by_desktop
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.report_rescue_available(shortcut);
    }

    fn say_refused(&self, shortcut: &str) {
        if self.rescue_read_from_keys.load(Ordering::SeqCst) {
            eprintln!(
                "[LittleBigMouse.Hook] rescue: the desktop has no binding for {shortcut}; it is read from the keyboards instead"
            );
            self.report_rescue_available(shortcut);
        } else {
            self.report_rescue_unavailable(shortcut);
        }
    }

    /// Whether keyboards are read and watched for the rescue now. Cheap when nothing
    /// changed, so said as often as it may have; when it did, a rescue the desktop
    /// refused is said available or unavailable again.
    pub fn set_keyboards_read(&self, read: bool) {
        if self.rescue_read_from_keys.swap(read, Ordering::SeqCst) == read {
            return;
        }
        let refused = self
            .rescue_refused_by_desktop
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(shortcut) = refused {
            self.say_refused(&shortcut);
        }
    }

    /// `backend` is up and is what routes from now on: remembered for whoever connects
    /// later, and said to whoever is listening now.
    pub fn report_backend(&self, backend: lbm_ipc::protocol::Backend) {
        *self.backend.lock().unwrap_or_else(|p| p.into_inner()) = Some(backend);
        self.broadcast(&Event::InputBackend { backend });
    }

    /// `shortcut` could not be armed: remembered for whoever connects later, and said
    /// to whoever is listening now.
    pub fn report_rescue_unavailable(&self, shortcut: &str) {
        *self
            .rescue_unavailable
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(shortcut.to_owned());
        self.broadcast(&Event::ShortcutUnavailable {
            shortcut: shortcut.to_owned(),
        });
    }

    /// `shortcut` is armed: nothing is left to repeat, and whoever kept the warning hears
    /// that it no longer holds. Said on every success and not only after a failure here:
    /// the agent may still hold a verdict this hook has already forgotten.
    pub fn report_rescue_available(&self, shortcut: &str) {
        *self
            .rescue_unavailable
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.broadcast(&Event::ShortcutAvailable {
            shortcut: shortcut.to_owned(),
        });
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
