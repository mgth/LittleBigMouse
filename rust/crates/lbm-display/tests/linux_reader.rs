//! The process-wide reader of this machine's outputs ([`lbm_display::linux::Reader`]):
//! the tools are never run on the reader's thread, a read waits its budget at most, and a
//! report that came too late for it, and differs, is said (#849 review: five seconds of
//! a `kscreen-doctor` or an xrandr that did not answer held the agent's event loop at
//! every read).

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lbm_display::linux::{Backend, Reader, Sources};
use lbm_layout::linux::LinuxMonitor;

fn output(connector: &str) -> LinuxMonitor {
    LinuxMonitor {
        connector_name: connector.to_owned(),
        logical_x: 0.0,
        logical_y: 0.0,
        logical_width: 1920.0,
        logical_height: 1080.0,
        pixel_width: 1920,
        pixel_height: 1080,
        scale: 1.0,
        width_mm: 600.0,
        height_mm: 340.0,
        primary: true,
        enabled: true,
        orientation: 0,
        frequency: 60,
        edid: None,
    }
}

/// A session whose tools answer or not as the test says, and take as long to say
/// anything as the test holds them.
#[derive(Default)]
struct Session {
    kde: bool,
    kscreen_answers: Mutex<bool>,
    /// While held, a question to `kscreen-doctor` does not return.
    kscreen_stall: Arc<Mutex<()>>,
    /// While held, a question to xrandr does not return.
    xrandr_stall: Arc<Mutex<()>>,
    kscreen_asked: AtomicUsize,
}

struct Shared(Arc<Session>);

impl Sources for Shared {
    fn kde(&self) -> bool {
        self.0.kde
    }
    fn kscreen(&self) -> Option<Option<Vec<LinuxMonitor>>> {
        self.0.kscreen_asked.fetch_add(1, SeqCst);
        let _held = self.0.kscreen_stall.lock().unwrap();
        (*self.0.kscreen_answers.lock().unwrap()).then(|| Some(vec![output("KDE-panel")]))
    }
    fn xrandr(&self) -> Option<Vec<LinuxMonitor>> {
        let _held = self.0.xrandr_stall.lock().unwrap();
        Some(vec![output("DP-1")])
    }
}

const BUDGET: Duration = Duration::from_millis(100);

fn wait_settled(reader: &Reader<Shared>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !reader.settled() {
        assert!(Instant::now() < deadline, "the probe never ended");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `n` reads, on a thread of their own: one that waited for a stalled tool would wait
/// for the test to let go, and must fail rather than hang. How long they took.
fn reads(reader: &Arc<Reader<Shared>>, n: usize) -> (Vec<Option<Backend>>, Duration) {
    let (done, finished) = std::sync::mpsc::channel();
    let reading = Arc::clone(reader);
    std::thread::spawn(move || {
        let started = Instant::now();
        let backends: Vec<_> = (0..n).map(|_| reading.report().0).collect();
        let _ = done.send((backends, started.elapsed()));
    });
    finished
        .recv_timeout(Duration::from_secs(2))
        .expect("a read waited for a stalled tool")
}

fn kde() -> Arc<Session> {
    Arc::new(Session {
        kde: true,
        ..Default::default()
    })
}

#[test]
fn a_stalled_kscreen_is_never_waited_for_past_the_budget_and_its_return_is_said() {
    let session = kde();
    let reader = Arc::new(Reader::new(Shared(session.clone()), BUDGET));
    let changes = Arc::new(AtomicUsize::new(0));
    let counted = changes.clone();
    reader.on_change(move || {
        counted.fetch_add(1, SeqCst);
    });

    // Stalled from the first read: the read gives up after its budget, the outputs
    // unknown; xrandr's report, made after, is said.
    let held = session.kscreen_stall.lock().unwrap();
    let (backends, took) = reads(&reader, 2);
    assert!(took < BUDGET * 4, "two reads took {took:?}");
    assert_eq!(backends, [None, None], "nothing was reported yet");
    drop(held);
    wait_settled(&reader);
    assert_eq!(changes.load(SeqCst), 1, "xrandr's late report is said");
    assert_eq!(reader.report().0, Some(Backend::XRandR));

    // Silent now: xrandr first, at once; kscreen asked again after it, one question at
    // a time.
    let held = session.kscreen_stall.lock().unwrap();
    let asked = session.kscreen_asked.load(SeqCst);
    let (backends, took) = reads(&reader, 3);
    assert_eq!(backends, [Some(Backend::XRandR); 3]);
    assert!(took < BUDGET * 4, "three reads took {took:?}");
    // It answers at last: the reader says so, and the next read is KScreen's.
    *session.kscreen_answers.lock().unwrap() = true;
    drop(held);
    wait_settled(&reader);
    assert_eq!(
        session.kscreen_asked.load(SeqCst),
        asked + 1,
        "one question at a time"
    );
    assert_eq!(changes.load(SeqCst), 2, "KScreen answering again is said");
    let (backend, report) = reader.report();
    assert_eq!(backend, Some(Backend::KScreen));
    assert_eq!(report.unwrap()[0].connector_name, "KDE-panel");
    wait_settled(&reader);
    assert_eq!(
        changes.load(SeqCst),
        2,
        "a report the read was given is not said"
    );
}

#[test]
fn a_stalled_xrandr_is_never_waited_for_past_the_budget() {
    let session = Arc::new(Session::default());
    let reader = Arc::new(Reader::new(Shared(session.clone()), BUDGET));
    assert_eq!(reader.report().0, Some(Backend::XRandR));
    let held = session.xrandr_stall.lock().unwrap();
    let (backends, took) = reads(&reader, 2);
    // The last report there is, at once.
    assert_eq!(backends, [Some(Backend::XRandR); 2]);
    assert!(took < BUDGET * 4, "two reads took {took:?}");
    drop(held);
    wait_settled(&reader);
}

#[test]
fn a_kscreen_that_answers_is_asked_at_every_read() {
    let session = kde();
    *session.kscreen_answers.lock().unwrap() = true;
    let reader = Reader::new(Shared(session.clone()), BUDGET);
    let changes = Arc::new(AtomicUsize::new(0));
    let counted = changes.clone();
    reader.on_change(move || {
        counted.fetch_add(1, SeqCst);
    });
    for _ in 0..3 {
        assert_eq!(reader.report().0, Some(Backend::KScreen));
        wait_settled(&reader);
    }
    assert_eq!(session.kscreen_asked.load(SeqCst), 3);
    assert_eq!(changes.load(SeqCst), 0, "every report was the read's");
}
