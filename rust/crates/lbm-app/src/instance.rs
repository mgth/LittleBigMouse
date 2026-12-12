//! One editor per session. A contender activates the owner, or asks it to hand over
//! its draft and close. Only the lock holder may remove or bind the control socket.
use lbm_ipc::{
    framing::{read_frame, write_frame},
    instance::{InstanceLock, EDITOR},
};
use serde_json::{json, Value};
use std::{
    io,
    path::PathBuf,
    sync::{mpsc, Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::oneshot,
};

const DEADLINE: Duration = Duration::from_secs(10);

pub enum Event {
    Activate(oneshot::Sender<Value>),
    /// The draft to hand over, or why this window cannot hand it over without losing
    /// edits: then it stays open and the replacement gives up.
    Replace(oneshot::Sender<Result<Value, String>>),
    Close,
}

pub struct Inbox {
    events: mpsc::Receiver<Event>,
    wake: Arc<Mutex<Option<egui::Context>>>,
}
impl Inbox {
    pub fn attach(&self, ctx: egui::Context) {
        *self.wake.lock().unwrap() = Some(ctx.clone());
        ctx.request_repaint();
    }
    pub fn pending(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

/// Drop the listener before releasing the lock, including on failed window creation.
pub struct Owner {
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
    _lock: InstanceLock,
}
impl Drop for Owner {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub enum Launch {
    Open {
        owner: Owner,
        inbox: Inbox,
        draft: Option<Value>,
        /// Drafts kept on disk: the handed one, and any a replacement that never
        /// opened left behind.
        drafts: Drafts,
    },
    Activated,
}

pub struct Address {
    #[cfg(unix)]
    lock: PathBuf,
    #[cfg(windows)]
    mutex: String,
    endpoint: PathBuf,
    drafts: PathBuf,
}
impl Address {
    /// Where the editors of this session keep handed-over drafts: the same directory
    /// for the open editor and a contender, since both name it from the session.
    pub fn drafts(&self) -> &std::path::Path {
        &self.drafts
    }
    pub fn session() -> io::Result<Self> {
        #[cfg(unix)]
        {
            let shared = InstanceLock::default_path(EDITOR);
            let stem = shared
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("lbm-editor");
            let display = std::env::var("WAYLAND_DISPLAY")
                .ok()
                .filter(|d| !d.is_empty())
                .or_else(|| std::env::var("DISPLAY").ok().map(|d| x_display(&d)));
            let session = graphical_session(
                std::env::var("XDG_SESSION_ID").ok().as_deref(),
                display.as_deref(),
            );
            let lock = shared.with_file_name(format!("{stem}{session}.lock"));
            Ok(Self {
                endpoint: lock.with_extension("sock"),
                drafts: lock.with_extension("drafts"),
                lock,
            })
        }
        #[cfg(windows)]
        {
            use windows::Win32::System::{
                RemoteDesktop::ProcessIdToSessionId, Threading::GetCurrentProcessId,
            };
            let mut session = 0;
            unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }
                .map_err(io::Error::other)?;
            let local = std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or_else(std::env::temp_dir);
            Ok(Self {
                mutex: EDITOR.mutex.into(),
                endpoint: format!(r"\\.\pipe\LittleBigMouse-Editor-session-{session}").into(),
                drafts: local
                    .join("LittleBigMouse")
                    .join(format!("editor-drafts-session-{session}")),
            })
        }
    }
    #[cfg(unix)]
    pub fn in_directory(dir: &std::path::Path) -> Self {
        Self {
            lock: dir.join(EDITOR.file),
            endpoint: dir.join("lbm-editor.sock"),
            drafts: dir.join("lbm-editor.drafts"),
        }
    }
    fn acquire(&self) -> io::Result<Option<InstanceLock>> {
        #[cfg(unix)]
        {
            InstanceLock::acquire(&self.lock)
        }
        #[cfg(windows)]
        {
            InstanceLock::acquire_named(&self.mutex)
        }
    }
}

/// One editor per desktop, not per user: two graphical sessions of the same user share
/// a runtime directory, and an editor activated on the other one would be invisible.
#[cfg(unix)]
fn graphical_session(login: Option<&str>, display: Option<&str>) -> String {
    [login, display]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .map(|part| {
            let clean: String = part
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .take(24)
                .collect();
            format!("-{clean}")
        })
        .collect()
}

/// An X display named the same way however it is spelled: `:0`, `:0.0` and `unix:0`
/// are one screen of one server.
#[cfg(unix)]
fn x_display(value: &str) -> String {
    let Some((host, rest)) = value.rsplit_once(':') else {
        return value.to_owned();
    };
    let host = if host == "unix" { "" } else { host };
    let (display, screen) = rest.split_once('.').unwrap_or((rest, "0"));
    if screen == "0" {
        format!("{host}:{display}")
    } else {
        format!("{host}:{display}.{screen}")
    }
}

/// Copies of handed-over layout drafts, kept until a window adopts them (#859 review).
/// The editor that hands its draft over closes before its successor has a window: a
/// successor that cannot open one would otherwise take the only copy with it. One file
/// per agent configuration and layout, so a draft made over another configuration
/// waits for a window that reads that one instead of being dropped.
#[derive(Clone, Debug)]
pub struct Drafts {
    dir: PathBuf,
}
impl Drafts {
    pub fn in_directory(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }
    /// The file of the draft made over `store` for `layout`: a stable hash, since the
    /// two may be long or hold any character, and the build reading it may be another.
    fn file(&self, store: &str, layout: &str) -> PathBuf {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in store.bytes().chain([0]).chain(layout.bytes()) {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        self.dir.join(format!("{hash:016x}.json"))
    }
    /// Whether the directory is this user's alone: without a runtime directory it sits
    /// at a predictable name in the shared temporary one, where another user may have
    /// made it first, or put a link there (#859 review). `DirBuilder`'s mode only
    /// applies to a directory it creates, so the one found is checked, not trusted:
    /// a real directory, not a link, owned by this user, closed to everyone else.
    /// Inside it, nobody else can create a file or a link.
    fn private(&self) -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let found = std::fs::symlink_metadata(&self.dir)?;
            // SAFETY: getuid has no preconditions and cannot fail.
            let me = unsafe { libc::getuid() };
            if !found.file_type().is_dir() || found.uid() != me || found.mode() & 0o077 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "{} is not a private directory of this user",
                        self.dir.display()
                    ),
                ));
            }
        }
        Ok(())
    }
    /// Writes `draft` beside the others, replacing an older one of the same profile.
    /// A draft that does not say what it was made over is never restored: not kept.
    pub fn keep(&self, draft: &Value) -> io::Result<()> {
        let (Some(store), Some(layout)) = (draft["Store"].as_str(), draft["LayoutId"].as_str())
        else {
            return Ok(());
        };
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir)?;
        self.private()?;
        let file = self.file(store, layout);
        let partial = file.with_extension(format!("{}.partial", std::process::id()));
        std::fs::write(&partial, draft.to_string())?;
        std::fs::rename(&partial, &file).inspect_err(|_| {
            let _ = std::fs::remove_file(&partial);
        })
    }
    /// Every draft kept, the most recent first.
    pub fn kept(&self) -> Vec<Value> {
        if let Err(error) = self.private() {
            if error.kind() != io::ErrorKind::NotFound {
                eprintln!("[lbm-app] drafts not read: {error}");
            }
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut kept: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|e| e == "json"))
            .filter_map(|path| {
                let when = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
                let draft = serde_json::from_slice::<Value>(&std::fs::read(&path).ok()?).ok()?;
                Some((when, draft))
            })
            .collect();
        kept.sort_by_key(|(when, _)| std::cmp::Reverse(*when));
        kept.into_iter().map(|(_, draft)| draft).collect()
    }
    /// The draft made over `store` for `layout` was adopted: its copy goes.
    pub fn forget(&self, store: &str, layout: &str) {
        if self.private().is_err() {
            return;
        }
        let _ = std::fs::remove_file(self.file(store, layout));
        let _ = std::fs::remove_dir(&self.dir); // Only once empty.
    }
}

/// The open editor refused to be replaced, and said why: it stays open, and so must
/// what it needs (the agent).
#[derive(Debug)]
pub struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the existing editor refused the request: {}", self.0)
    }
}
impl std::error::Error for Refused {}

/// Why the open editor refused, when that is what `error` says.
pub fn refused(error: &io::Error) -> Option<&str> {
    error
        .get_ref()?
        .downcast_ref::<Refused>()
        .map(|r| r.0.as_str())
}

/// Keeps the first draft handed over: later editors only had time to load the profile.
fn adopt(draft: &mut Option<Value>, handed: Option<&Value>) {
    if draft.is_none() {
        *draft = handed.filter(|v| !v.is_null()).cloned();
    }
}

pub fn start(address: Address, replace: bool) -> io::Result<Launch> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let deadline = Instant::now() + DEADLINE;
    let drafts = Drafts::in_directory(&address.drafts);
    let mut draft = None;
    let replacing = replace;
    let mut asked_to_close = false;
    loop {
        if let Some(lock) = address.acquire()? {
            // Again, the draft this one adopted: an editor that opened in between kept
            // the layout it had just loaded over the same file when it handed over.
            if let Some(draft) = &draft {
                if let Err(error) = drafts.keep(draft) {
                    eprintln!("[lbm-app] could not keep the handed draft: {error}");
                }
            }
            let (owner, inbox) = listen(address.endpoint, lock, drafts.clone())?;
            return Ok(Launch::Open {
                owner,
                inbox,
                draft,
                drafts,
            });
        }
        {
            let request =
                json!({"Protocol":1, "Command": if replacing { "Replace" } else { "Activate" }})
                    .to_string();
            let result = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(3), async {
                    let mut stream = connect(&address.endpoint).await?;
                    write_frame(&mut stream, &request).await?;
                    let response: Value = serde_json::from_str(&read_frame(&mut stream).await?)
                        .map_err(io::Error::other)?;
                    if response["Protocol"] != 1 || response["Ok"] != true {
                        let why = response["Error"].as_str().unwrap_or("no reason given");
                        return Err(io::Error::other(Refused(why.to_owned())));
                    }
                    Ok::<_, io::Error>(response)
                })
                .await
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the existing editor did not respond",
                    )
                })?
            });
            match result {
                // The draft stays here until this launch opens with it: if another one
                // takes the lock first, it is asked to hand over and close in turn. Only
                // the first editor's draft counts: one that opened in between hands over
                // the layout it just loaded, which would erase the unsaved edits.
                Ok(response) if replacing => {
                    // An editor of an earlier build kept no copy, and this one may wait
                    // here a while for the lock: kept now, not only once it opens.
                    if draft.is_none() {
                        if let Some(handed) = response.get("Draft") {
                            if let Err(error) = drafts.keep(handed) {
                                eprintln!("[lbm-app] could not keep the handed draft: {error}");
                            }
                        }
                    }
                    adopt(&mut draft, response.get("Draft"));
                    asked_to_close = true;
                }
                Ok(_) => return Ok(Launch::Activated),
                // Holding a draft, every failure is a window closing or starting: retry.
                Err(_) if asked_to_close => {}
                Err(error)
                    if !matches!(
                        error.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::WouldBlock
                    ) && !(cfg!(windows) && error.raw_os_error() == Some(231)) =>
                {
                    return Err(error)
                }
                Err(_) => {} // The owner may still be creating its endpoint.
            }
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the existing LittleBigMouse window did not release its instance lock",
            ));
        }
        thread::sleep(Duration::from_millis(40));
    }
}

type Wake = Arc<Mutex<Option<egui::Context>>>;
fn emit(events: &mpsc::Sender<Event>, wake: &Wake, event: Event) -> io::Result<()> {
    events.send(event).map_err(io::Error::other)?;
    if let Some(ctx) = wake.lock().unwrap().as_ref() {
        ctx.request_repaint();
    }
    Ok(())
}
fn listen(endpoint: PathBuf, lock: InstanceLock, drafts: Drafts) -> io::Result<(Owner, Inbox)> {
    let (events, received) = mpsc::channel();
    let wake: Wake = Arc::default();
    let waker = wake.clone();
    let (stop, stopped) = oneshot::channel();
    let (ready, started) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(r) => r,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        runtime.block_on(async {
            let listener = match Listener::bind(&endpoint) {
                Ok(l) => l,
                Err(e) => {
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            tokio::select! {
                _ = stopped => {},
                _ = serve(listener, &endpoint, &drafts, &events, &waker) => {},
            }
        });
        #[cfg(unix)]
        let _ = std::fs::remove_file(endpoint);
    });
    let owner = Owner {
        stop: Some(stop),
        worker: Some(worker),
        _lock: lock,
    };
    started
        .recv_timeout(Duration::from_secs(3))
        .map_err(io::Error::other)??;
    Ok((
        owner,
        Inbox {
            events: received,
            wake,
        },
    ))
}

async fn serve(
    mut listener: Listener,
    endpoint: &std::path::Path,
    drafts: &Drafts,
    events: &mpsc::Sender<Event>,
    wake: &Wake,
) {
    while let Ok(mut stream) = listener.accept(endpoint).await {
        let result = tokio::time::timeout(Duration::from_secs(3), async {
            let request: Value =
                serde_json::from_str(&read_frame(&mut stream).await?).map_err(io::Error::other)?;
            if request["Protocol"] != 1 {
                return Err(io::Error::other("unsupported editor protocol"));
            }
            let replace = match request["Command"].as_str() {
                Some("Activate") => false,
                Some("Replace") => true,
                _ => return Err(io::Error::other("unknown editor command")),
            };
            let draft = if replace {
                let (answer, response) = oneshot::channel();
                emit(events, wake, Event::Replace(answer))?;
                // On disk before it leaves: this editor closes once it is handed over,
                // and the successor may never open a window. Without a copy, no
                // handover: refused like any other, so the successor gives up and a
                // launcher leaves this window its agent (#859 review).
                let kept = response.await.map_err(io::Error::other)?.and_then(|draft| {
                    drafts.keep(&draft).map(|()| draft).map_err(|error| {
                        format!("could not keep its draft for the handover: {error}")
                    })
                });
                match kept {
                    Ok(draft) => draft,
                    Err(why) => {
                        write_frame(
                            &mut stream,
                            &json!({"Protocol":1, "Ok":false, "Error":why}).to_string(),
                        )
                        .await?;
                        return Err(io::Error::other(format!("replacement refused: {why}")));
                    }
                }
            } else {
                let (answer, response) = oneshot::channel();
                emit(events, wake, Event::Activate(answer))?;
                response.await.map_err(io::Error::other)?
            };
            write_frame(
                &mut stream,
                &json!({"Protocol":1, "Ok":true, "Draft":draft}).to_string(),
            )
            .await?;
            // Only close once the successor has received the handover. It waits for
            // the actual lock release before constructing any native window.
            if replace {
                emit(events, wake, Event::Close)?;
            }
            Ok::<_, io::Error>(replace)
        })
        .await;
        match result {
            // Handed over: a closing editor takes no more requests, so the successor
            // finds the next owner rather than this one again.
            Ok(Ok(true)) => return,
            Ok(Err(error)) => eprintln!("[lbm-app] instance request: {error}"),
            _ => {}
        }
    }
}

trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}
type Stream = Box<dyn Duplex>;
#[cfg(unix)]
struct Listener(tokio::net::UnixListener);
#[cfg(unix)]
impl Listener {
    fn bind(path: &std::path::Path) -> io::Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let listener = tokio::net::UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(Self(listener))
    }
    async fn accept(&mut self, _: &std::path::Path) -> io::Result<Stream> {
        Ok(Box::new(self.0.accept().await?.0))
    }
}
#[cfg(unix)]
async fn connect(path: &std::path::Path) -> io::Result<Stream> {
    Ok(Box::new(tokio::net::UnixStream::connect(path).await?))
}
#[cfg(windows)]
struct Listener(tokio::net::windows::named_pipe::NamedPipeServer);
#[cfg(windows)]
impl Listener {
    fn bind(path: &std::path::Path) -> io::Result<Self> {
        Ok(Self(
            tokio::net::windows::named_pipe::ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(path)?,
        ))
    }
    async fn accept(&mut self, path: &std::path::Path) -> io::Result<Stream> {
        self.0.connect().await?;
        let next = tokio::net::windows::named_pipe::ServerOptions::new()
            .reject_remote_clients(true)
            .create(path)?;
        Ok(Box::new(std::mem::replace(&mut self.0, next)))
    }
}
#[cfg(windows)]
async fn connect(path: &std::path::Path) -> io::Result<Stream> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
        Foundation::HANDLE, System::Pipes::GetNamedPipeServerProcessId,
        UI::WindowsAndMessaging::AllowSetForegroundWindow,
    };
    let pipe = tokio::net::windows::named_pipe::ClientOptions::new().open(path)?;
    let mut pid = 0;
    // The newly launched process owns the foreground permission. Give it only to
    // the editor at the other end of this pipe before asking that editor to focus.
    unsafe {
        if GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid).is_ok() {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
    Ok(Box::new(pipe))
}

#[cfg(test)]
mod draft_tests {
    use serde_json::json;
    #[test]
    fn the_first_editor_s_draft_survives_an_editor_opened_in_between() {
        let edited = json!({"Document":{"X":123}});
        let reloaded = json!({"Document":{"X":0}});
        let mut draft = None;
        super::adopt(&mut draft, Some(&serde_json::Value::Null));
        assert_eq!(draft, None, "nothing to keep yet");
        super::adopt(&mut draft, Some(&edited));
        super::adopt(&mut draft, Some(&reloaded));
        super::adopt(&mut draft, None);
        assert_eq!(draft, Some(edited));
    }

    #[test]
    fn a_kept_draft_waits_per_configuration_and_layout_until_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let drafts = super::Drafts::in_directory(dir.path().join("drafts"));
        assert!(drafts.kept().is_empty(), "nothing yet, no directory");
        let here = json!({"Store":"here","LayoutId":"a","Document":{"X":1}});
        let newer = json!({"Store":"here","LayoutId":"a","Document":{"X":2}});
        let elsewhere = json!({"Store":"elsewhere","LayoutId":"a","Document":{"X":3}});
        drafts.keep(&here).unwrap();
        drafts.keep(&newer).unwrap();
        drafts.keep(&elsewhere).unwrap();
        drafts.keep(&json!({"LayoutId":"a"})).unwrap();
        drafts.keep(&serde_json::Value::Null).unwrap();
        let kept = drafts.kept();
        assert_eq!(
            kept.len(),
            2,
            "one per profile, none without a store: {kept:?}"
        );
        assert!(kept.contains(&newer) && kept.contains(&elsewhere));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("drafts"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        drafts.forget("here", "a");
        assert_eq!(drafts.kept(), vec![elsewhere]);
        drafts.forget("elsewhere", "a");
        assert!(!dir.path().join("drafts").exists(), "emptied, then removed");
    }

    /// Found rather than made: another user's, open to others, or a link — neither
    /// read, written nor emptied (#859 review).
    #[cfg(unix)]
    #[test]
    fn a_drafts_directory_that_is_not_private_is_not_trusted() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let draft = json!({"Store":"here","LayoutId":"a","Document":{"X":1}});

        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let planted = super::Drafts::in_directory(&open);
        std::fs::write(open.join("planted.json"), draft.to_string()).unwrap();
        assert!(planted.kept().is_empty(), "a planted draft is not read");
        assert!(planted.keep(&draft).is_err(), "nor written there");
        planted.forget("here", "a");
        assert!(open.join("planted.json").exists());

        let private = dir.path().join("private");
        let linked = dir.path().join("linked");
        super::Drafts::in_directory(&private).keep(&draft).unwrap();
        std::os::unix::fs::symlink(&private, &linked).unwrap();
        let through = super::Drafts::in_directory(&linked);
        assert!(through.kept().is_empty(), "not through a link");
        assert!(through.keep(&draft).is_err());
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn each_graphical_session_has_its_own_editor() {
        let one = super::graphical_session(Some("2"), Some("wayland-0"));
        let other = super::graphical_session(Some("5"), Some("wayland-0"));
        let nested = super::graphical_session(Some("2"), Some("wayland-1"));
        assert_eq!(one, "-2-wayland_0");
        assert_ne!(one, other);
        assert_ne!(one, nested);
        assert_eq!(super::graphical_session(None, Some("")), "");
        assert_eq!(super::graphical_session(Some("../x"), None), "-___x");
    }
    #[test]
    fn one_x_screen_is_one_editor_however_it_is_spelled() {
        for same in [":1", ":1.0", "unix:1", "unix:1.0"] {
            assert_eq!(super::x_display(same), ":1", "{same}");
        }
        assert_eq!(super::x_display(":1.1"), ":1.1");
        assert_eq!(super::x_display("remote:1.0"), "remote:1");
        assert_ne!(super::x_display(":1"), super::x_display(":2"));
    }
}
