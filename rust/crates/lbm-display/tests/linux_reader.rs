//! The process-wide reader of this machine's outputs ([`lbm_display::linux::Reader`]): a
//! `kscreen-doctor` that did not answer is not waited for again on the reader's thread
//! (#849 review: five seconds at every settle sample held the agent's event loop).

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

/// A KDE session whose `kscreen-doctor` answers or not as the test says, and takes as
/// long to say nothing as the test holds it.
#[derive(Default)]
struct Session {
    answers: Mutex<bool>,
    /// While held, a question to `kscreen-doctor` does not return.
    stall: Arc<Mutex<()>>,
    asked: AtomicUsize,
}

struct Shared(Arc<Session>);

impl Sources for Shared {
    fn kde(&self) -> bool {
        true
    }
    fn kscreen(&self) -> Option<Option<Vec<LinuxMonitor>>> {
        self.0.asked.fetch_add(1, SeqCst);
        let _held = self.0.stall.lock().unwrap();
        (*self.0.answers.lock().unwrap()).then(|| Some(vec![output("KDE-panel")]))
    }
    fn xrandr(&self) -> Option<Vec<LinuxMonitor>> {
        Some(vec![output("DP-1")])
    }
}

fn wait_settled(reader: &Reader<Shared>) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !reader.settled() {
        assert!(
            Instant::now() < deadline,
            "the question to kscreen never ended"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_silent_kscreen_is_asked_again_off_the_readers_thread() {
    let session = Arc::new(Session::default());
    let reader = Arc::new(Reader::new(Shared(session.clone())));

    // Silent: this read waited for it, and fell back on xrandr.
    let (backend, report) = reader.report();
    assert_eq!(backend, Some(Backend::XRandR));
    assert_eq!(report.unwrap()[0].connector_name, "DP-1");
    assert_eq!(session.asked.load(SeqCst), 1);

    // Stalled now: the next reads answer at once, through xrandr, while one question
    // (and one only) waits on its own thread.
    // The reads run on a thread of their own: one that waited for kscreen would wait
    // for this test to let go, and must fail rather than hang.
    let held = session.stall.lock().unwrap();
    let (done, finished) = std::sync::mpsc::channel();
    let reading = Arc::clone(&reader);
    std::thread::spawn(move || {
        let backends: Vec<_> = (0..3).map(|_| reading.report().0).collect();
        let _ = done.send(backends);
    });
    let backends = finished
        .recv_timeout(Duration::from_secs(1))
        .expect("a read waited for kscreen");
    assert_eq!(backends, [Some(Backend::XRandR); 3]);
    // It answers at last.
    *session.answers.lock().unwrap() = true;
    drop(held);
    wait_settled(&reader);
    assert_eq!(session.asked.load(SeqCst), 2, "one question at a time");

    // The first read after it answered is KScreen's.
    let (backend, report) = reader.report();
    assert_eq!(backend, Some(Backend::KScreen));
    assert_eq!(report.unwrap()[0].connector_name, "KDE-panel");
}

#[test]
fn a_kscreen_that_answers_is_asked_at_every_read() {
    let session = Arc::new(Session::default());
    *session.answers.lock().unwrap() = true;
    let reader = Reader::new(Shared(session.clone()));
    for _ in 0..3 {
        assert_eq!(reader.report().0, Some(Backend::KScreen));
    }
    assert_eq!(session.asked.load(SeqCst), 3);
    assert!(reader.settled());
}
