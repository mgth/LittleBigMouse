//! The process-wide reader of this machine's outputs ([`lbm_display::linux::Reader`]):
//! the tools are never run on the reader's thread, a read takes the last report at once
//! or waits for a fresh one, and every report that changes is said, whoever read it
//! (#849 review: a `kscreen-doctor` or an xrandr that did not answer held the agent's
//! event loop; a second reader kept a late report from being said).

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver};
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
    /// While held, a question to xrandr does not return (having read the connector).
    xrandr_stall: Arc<Mutex<()>>,
    /// The connector xrandr reports.
    xrandr_output: Mutex<String>,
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
    /// Reads the connector, then stalls while held: a probe held there has read
    /// what it reports.
    fn xrandr(&self) -> Option<Vec<LinuxMonitor>> {
        let read = self.0.xrandr_output.lock().unwrap().clone();
        let _held = self.0.xrandr_stall.lock().unwrap();
        Some(vec![output(&read)])
    }
}

fn session(kde: bool) -> Arc<Session> {
    let session = Session {
        kde,
        ..Default::default()
    };
    *session.xrandr_output.lock().unwrap() = "DP-1".to_owned();
    Arc::new(session)
}

/// The reader, and what its callback says: one message per change of the report.
fn reader(session: &Arc<Session>) -> (Arc<Reader<Shared>>, Receiver<()>) {
    let reader = Arc::new(Reader::new(Shared(session.clone())));
    let (said, changes) = channel();
    let said = Mutex::new(said);
    reader.on_change(move |_| {
        let _ = said.lock().unwrap().send(());
    });
    (reader, changes)
}

/// The next change said, within a second.
fn said(changes: &Receiver<()>) {
    changes
        .recv_timeout(Duration::from_secs(1))
        .expect("a change of the report is said");
}

fn nothing_more(changes: &Receiver<()>) {
    assert!(
        changes.recv_timeout(Duration::from_millis(100)).is_err(),
        "no change, nothing said"
    );
}

/// `f` on a thread of its own: one that waited for a stalled tool would wait for the
/// test to let go, and must fail rather than hang.
fn within<T: Send + 'static>(limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (done, finished) = channel();
    std::thread::spawn(move || {
        let _ = done.send(f());
    });
    finished
        .recv_timeout(limit)
        .expect("a read waited for a stalled tool")
}

#[test]
fn a_read_never_waits_for_the_tools_and_every_change_is_said() {
    let session = session(true);
    let (reader, changes) = reader(&session);

    // Stalled from the first read: the reads have the outputs unknown, at once.
    let held = session.kscreen_stall.lock().unwrap();
    let reading = reader.clone();
    let reports = within(Duration::from_millis(500), move || {
        (0..3).map(|_| reading.latest().1).collect::<Vec<_>>()
    });
    assert_eq!(reports, vec![(None, None); 3]);
    drop(held);
    // KScreen silent, xrandr reports: a change, said though no read waits for it.
    said(&changes);
    assert_eq!(reader.latest().1 .0, Some(Backend::XRandR));
}

#[test]
fn a_silent_kscreen_holds_back_no_probe_and_its_return_is_said() {
    let session = session(true);
    let (reader, changes) = reader(&session);
    assert_eq!(
        reader.fresh(Duration::from_secs(1)).unwrap().1 .0,
        Some(Backend::XRandR)
    );
    said(&changes);

    // Asked again on its own thread, stalled there: a hotplug's fresh xrandr samples
    // come all the same (#849 review).
    let held = session.kscreen_stall.lock().unwrap();
    *session.xrandr_output.lock().unwrap() = "HDMI-9".to_owned();
    let reading = reader.clone();
    let fresh = within(Duration::from_secs(1), move || {
        reading.fresh(Duration::from_millis(500))
    });
    assert_eq!(fresh.unwrap().1 .1.unwrap()[0].connector_name, "HDMI-9");
    said(&changes);

    // It answers at last: a probe is started, whose report is KScreen's, and said.
    *session.kscreen_answers.lock().unwrap() = true;
    drop(held);
    said(&changes);
    let (backend, report) = reader.latest().1;
    assert_eq!(backend, Some(Backend::KScreen));
    assert_eq!(report.unwrap()[0].connector_name, "KDE-panel");
}

/// A probe asked for is over once one started after the asking is, not the one that was
/// running, whose report may be of the outputs as they were.
#[test]
fn a_probe_asked_for_is_not_the_one_running() {
    let session = session(false);
    let (reader, _changes) = reader(&session);
    assert_eq!(reader.last_probe(), 0);
    let held = session.xrandr_stall.lock().unwrap();
    reader.latest();
    // It has read DP-1 by then.
    std::thread::sleep(Duration::from_millis(100));
    *session.xrandr_output.lock().unwrap() = "HDMI-9".to_owned();
    let asked = reader.ask();
    assert_eq!(reader.ask(), asked, "one probe for both");
    assert!(reader.last_probe() < asked);
    drop(held);
    let started = Instant::now();
    while reader.last_probe() < asked {
        assert!(started.elapsed() < Duration::from_secs(5), "never over");
        std::thread::sleep(Duration::from_millis(1));
    }
    let report = reader.latest().1 .1.unwrap();
    assert_eq!(report[0].connector_name, "HDMI-9");
}

#[test]
fn a_fresh_read_waits_for_a_probe_started_after_it_and_no_longer_than_asked() {
    let session = session(false);
    let (reader, changes) = reader(&session);
    reader.fresh(Duration::from_secs(1)).unwrap();
    said(&changes);

    let held = session.xrandr_stall.lock().unwrap();
    let started = Instant::now();
    assert_eq!(
        reader.fresh(Duration::from_millis(100)),
        None,
        "none in time"
    );
    assert!(started.elapsed() < Duration::from_millis(500));
    // The last report stands meanwhile, at once.
    assert_eq!(reader.latest().1 .1.unwrap()[0].connector_name, "DP-1");
    *session.xrandr_output.lock().unwrap() = "HDMI-9".to_owned();
    // Asked while that probe, which read DP-1, still runs: the fresh read is the one
    // started after it, which has the change.
    let reading = reader.clone();
    let fresh = std::thread::spawn(move || reading.fresh(Duration::from_secs(2)));
    std::thread::sleep(Duration::from_millis(50));
    drop(held);
    let fresh = fresh.join().unwrap().unwrap().1;
    assert_eq!(fresh.1.unwrap()[0].connector_name, "HDMI-9");
}

#[test]
fn a_report_read_by_another_reader_first_is_said_all_the_same() {
    let session = session(false);
    let (reader, changes) = reader(&session);
    reader.fresh(Duration::from_secs(1)).unwrap();
    said(&changes);
    nothing_more(&changes);

    // A change, read by one reader before anything else: said all the same (#849
    // review: a second reader consumed it, and the layout kept the old one).
    *session.xrandr_output.lock().unwrap() = "HDMI-9".to_owned();
    let fresh = reader.fresh(Duration::from_secs(1)).unwrap().1;
    assert_eq!(fresh.1.unwrap()[0].connector_name, "HDMI-9");
    said(&changes);
    // The same report again: nothing to say.
    reader.fresh(Duration::from_secs(1)).unwrap();
    nothing_more(&changes);
}

#[test]
fn a_kscreen_that_answers_is_asked_at_every_probe() {
    let session = session(true);
    *session.kscreen_answers.lock().unwrap() = true;
    let (reader, changes) = reader(&session);
    for _ in 0..3 {
        assert_eq!(
            reader.fresh(Duration::from_secs(1)).unwrap().1 .0,
            Some(Backend::KScreen)
        );
    }
    assert_eq!(session.kscreen_asked.load(SeqCst), 3);
    said(&changes);
    nothing_more(&changes);
}
