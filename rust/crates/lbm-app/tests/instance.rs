#![cfg(unix)]
use lbm_app::instance::{self, Address, Event, Inbox, Launch};
use serde_json::{json, Value};
use std::{
    thread,
    time::{Duration, Instant},
};

fn next(inbox: &Inbox) -> Event {
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        let mut events = inbox.pending();
        if !events.is_empty() {
            assert_eq!(events.len(), 1);
            return events.remove(0);
        }
        assert!(Instant::now() < until, "editor command not received");
        thread::sleep(Duration::from_millis(5));
    }
}
fn open(dir: &std::path::Path) -> (instance::Owner, Inbox) {
    match instance::start(Address::in_directory(dir), false).unwrap() {
        Launch::Open {
            owner,
            inbox,
            draft,
            ..
        } => {
            assert!(draft.is_none());
            (owner, inbox)
        }
        Launch::Activated => panic!("first editor must open"),
    }
}
#[test]
fn a_second_launch_activates_the_owner_and_leaves_its_lock_held() {
    let dir = tempfile::tempdir().unwrap();
    let (owner, inbox) = open(dir.path());
    let path = dir.path().to_owned();
    let second =
        thread::spawn(move || instance::start(Address::in_directory(&path), false).unwrap());
    let Event::Activate(answer) = next(&inbox) else {
        panic!("must activate")
    };
    answer.send(Value::Null).unwrap();
    assert!(matches!(second.join().unwrap(), Launch::Activated));
    assert!(
        lbm_ipc::instance::InstanceLock::acquire(&dir.path().join("lbm-editor.lock"))
            .unwrap()
            .is_none()
    );
    drop(owner);
    assert!(!dir.path().join("lbm-editor.sock").exists());
    let _ = open(dir.path());
}
#[test]
fn replacement_carries_the_draft_and_waits_for_the_old_window_to_release_its_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (owner, inbox) = open(dir.path());
    let path = dir.path().to_owned();
    let (done, result) = std::sync::mpsc::channel();
    let second = thread::spawn(move || {
        let launch = instance::start(Address::in_directory(&path), true).unwrap();
        done.send(launch).unwrap();
    });
    let Event::Replace(answer) = next(&inbox) else {
        panic!("must replace")
    };
    let draft = json!({"LayoutId":"test","Document":{"Layout":{"Options":{"LoopX":true}}}});
    answer.send(Ok(draft.clone())).unwrap();
    assert!(matches!(next(&inbox), Event::Close));
    assert!(
        result.recv_timeout(Duration::from_millis(100)).is_err(),
        "a second window opened before the first closed"
    );
    drop(owner);
    let Launch::Open {
        owner,
        inbox: _,
        draft: restored,
        ..
    } = result.recv_timeout(Duration::from_secs(2)).unwrap()
    else {
        panic!("replacement must open")
    };
    assert_eq!(restored, Some(draft));
    second.join().unwrap();
    drop(owner);
}
#[test]
fn simultaneous_launches_all_activate_one_owner() {
    let dir = tempfile::tempdir().unwrap();
    let (_owner, inbox) = open(dir.path());
    let children: Vec<_> = (0..8)
        .map(|_| {
            let path = dir.path().to_owned();
            thread::spawn(move || instance::start(Address::in_directory(&path), false).unwrap())
        })
        .collect();
    for _ in 0..children.len() {
        let Event::Activate(answer) = next(&inbox) else {
            panic!("must activate")
        };
        answer.send(Value::Null).unwrap();
    }
    for child in children {
        assert!(matches!(child.join().unwrap(), Launch::Activated));
    }
}
#[test]
fn a_crashed_owner_releases_the_lock_and_the_stale_socket_is_replaced() {
    const CHILD_DIR: &str = "LBM_INSTANCE_CRASH_TEST_DIR";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let (_owner, _inbox) = open(std::path::Path::new(&dir));
        std::fs::write(std::path::Path::new(&dir).join("ready"), b"ready").unwrap();
        loop {
            thread::sleep(Duration::from_secs(1));
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_crashed_owner_releases_the_lock_and_the_stale_socket_is_replaced",
        ])
        .env(CHILD_DIR, dir.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(4);
    while !dir.path().join("ready").exists() {
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not start")
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(dir.path().join("lbm-editor.sock").exists());
    let (_owner, _inbox) = open(dir.path());
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(dir.path().join("lbm-editor.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

/// A plain launch can take the lock between the old window closing and the replacement
/// trying again. The draft must still end up in the window that opens last.
#[test]
fn a_replacement_keeps_its_draft_when_another_launch_takes_the_lock_first() {
    let dir = tempfile::tempdir().unwrap();
    let (first, inbox) = open(dir.path());
    let draft = json!({"LayoutId":"test","Document":{"Layout":{"Options":{"LoopX":true}}}});
    let (b_done, b_result) = std::sync::mpsc::channel();
    let path = dir.path().to_owned();
    let replacing = thread::spawn(move || {
        b_done
            .send(instance::start(Address::in_directory(&path), true).unwrap())
            .unwrap();
    });
    let Event::Replace(answer) = next(&inbox) else {
        panic!("must replace")
    };
    answer.send(Ok(draft.clone())).unwrap();
    assert!(matches!(next(&inbox), Event::Close));
    // A plain launch waits on the lock too: whichever opens first, the other one meets it.
    let (c_done, c_result) = std::sync::mpsc::channel();
    let path = dir.path().to_owned();
    let plain = thread::spawn(move || {
        c_done
            .send(instance::start(Address::in_directory(&path), false).unwrap())
            .unwrap();
    });
    thread::sleep(Duration::from_millis(100));
    drop(first);
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let restored = loop {
        assert!(std::time::Instant::now() < deadline, "nobody opened");
        if let Ok(Launch::Open {
            owner,
            inbox,
            draft: none,
            ..
        }) = c_result.recv_timeout(Duration::from_millis(50))
        {
            // The plain launch won: the replacement asks it to hand over in turn. It
            // has a layout of its own, freshly loaded, which must not replace the edits.
            assert_eq!(none, None);
            let Event::Replace(answer) = next(&inbox) else {
                panic!("the replacement must ask the new owner too")
            };
            answer
                .send(Ok(
                    json!({"LayoutId":"test","Document":{"Layout":{"Options":{"LoopX":false}}}}),
                ))
                .unwrap();
            assert!(matches!(next(&inbox), Event::Close));
            drop(owner);
            let Launch::Open { owner, draft, .. } =
                b_result.recv_timeout(Duration::from_secs(5)).unwrap()
            else {
                panic!("the replacement must open")
            };
            drop(owner);
            break draft;
        }
        if let Ok(Launch::Open {
            owner,
            inbox,
            draft,
            ..
        }) = b_result.recv_timeout(Duration::from_millis(50))
        {
            // The replacement won: the plain launch only activates it.
            let Event::Activate(answer) = next(&inbox) else {
                panic!("the plain launch must activate the replacement")
            };
            answer.send(serde_json::Value::Null).unwrap();
            assert!(matches!(
                c_result.recv_timeout(Duration::from_secs(5)).unwrap(),
                Launch::Activated
            ));
            drop(owner);
            break draft;
        }
    };
    assert_eq!(restored, Some(draft));
    replacing.join().unwrap();
    plain.join().unwrap();
}

/// The old editor closes once it has handed over; the replacement may then fail to
/// open its window (#859 review). The draft is on disk before it leaves, and stays
/// there for the next window until one adopts it.
#[test]
fn a_handed_draft_outlives_a_replacement_that_never_opens() {
    let dir = tempfile::tempdir().unwrap();
    let (owner, inbox) = open(dir.path());
    let path = dir.path().to_owned();
    let second = thread::spawn(move || instance::start(Address::in_directory(&path), true));
    let Event::Replace(answer) = next(&inbox) else {
        panic!("must replace")
    };
    let draft = json!({"Store":"here","LayoutId":"test","Document":{"X":1}});
    answer.send(Ok(draft.clone())).unwrap();
    assert!(matches!(next(&inbox), Event::Close));
    drop(owner);
    // The replacement got the lock, then died before any window: nothing adopted.
    let Launch::Open { owner, drafts, .. } = second.join().unwrap().unwrap() else {
        panic!("replacement must get the lock")
    };
    assert_eq!(drafts.kept(), vec![draft.clone()]);
    drop(owner);
    let Launch::Open {
        owner,
        drafts,
        draft: handed,
        ..
    } = instance::start(Address::in_directory(dir.path()), false).unwrap()
    else {
        panic!("the next launch must open")
    };
    assert_eq!(handed, None, "nobody handed anything over");
    assert_eq!(drafts.kept(), vec![draft], "the next window finds it");
    drafts.forget("here", "test");
    assert!(drafts.kept().is_empty());
    drop(owner);
}

/// A window that cannot hand over without losing edits refuses: it stays the owner,
/// it is not told to close, and the replacement gives up with the reason.
#[test]
fn a_refused_replacement_leaves_the_open_window_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let (owner, inbox) = open(dir.path());
    let path = dir.path().to_owned();
    let second = thread::spawn(move || instance::start(Address::in_directory(&path), true));
    let Event::Replace(answer) = next(&inbox) else {
        panic!("must replace")
    };
    answer.send(Err("edits on both sides".into())).unwrap();
    let error = match second.join().unwrap() {
        Err(error) => error,
        Ok(_) => panic!("the replacement must give up"),
    };
    assert_eq!(
        instance::refused(&error),
        Some("edits on both sides"),
        "{error}"
    );
    thread::sleep(Duration::from_millis(100));
    assert!(inbox.pending().is_empty(), "not told to close");
    assert!(
        lbm_ipc::instance::InstanceLock::acquire(&dir.path().join("lbm-editor.lock"))
            .unwrap()
            .is_none(),
        "still the owner"
    );
    drop(owner);
}

/// A draft that cannot be kept on disk (here, a drafts directory open to others) is a
/// refusal like any other: answered as such, so the replacement reports it rather than
/// failing, and the open window stays (#859 review).
#[test]
fn a_draft_that_cannot_be_kept_refuses_the_replacement() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let open_to_all = dir.path().join("lbm-editor.drafts");
    std::fs::create_dir(&open_to_all).unwrap();
    std::fs::set_permissions(&open_to_all, std::fs::Permissions::from_mode(0o777)).unwrap();
    let (owner, inbox) = open(dir.path());
    let path = dir.path().to_owned();
    let second = thread::spawn(move || instance::start(Address::in_directory(&path), true));
    let Event::Replace(answer) = next(&inbox) else {
        panic!("must replace")
    };
    answer
        .send(Ok(
            json!({"Store":"here","LayoutId":"test","Document":{"X":1}}),
        ))
        .unwrap();
    let error = match second.join().unwrap() {
        Err(error) => error,
        Ok(_) => panic!("the replacement must give up"),
    };
    let why = instance::refused(&error).expect("a refusal, not a failure");
    assert!(why.contains("could not keep its draft"), "{why}");
    thread::sleep(Duration::from_millis(100));
    assert!(inbox.pending().is_empty(), "not told to close");
    drop(owner);
}
