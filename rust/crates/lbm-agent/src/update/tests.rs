use std::sync::{Arc, Mutex};

use serde_json::json;

use super::*;

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// An entry of the API's list, as GitHub writes it.
fn entry(name: &str, tag: &str, prerelease: bool) -> Value {
    json!({
        "name": name,
        "tag_name": tag,
        "draft": false,
        "prerelease": prerelease,
        "html_url": format!("https://github.com/mgth/LittleBigMouse/releases/tag/{tag}"),
        "assets": [{
            "name": format!("LittleBigMouse_{}.exe", bare(tag)),
            "size": 12_345_678,
            "browser_download_url": format!(
                "https://github.com/mgth/LittleBigMouse/releases/download/{tag}/LittleBigMouse_{}.exe",
                bare(tag)
            ),
        }],
    })
}

/// The number a tag carries: "v5.6.0" and "lbm-6.0.0" alike.
fn bare(tag: &str) -> &str {
    tag.trim_start_matches("lbm-").trim_start_matches('v')
}

/// A release of the 5.x line, named as every installed version reads it.
fn five(version: &str) -> Value {
    entry(version, &format!("v{version}"), false)
}

/// A release from 6.0 on, named as docs/release-naming.md has it.
fn later(version: &str) -> Value {
    entry(
        &format!("LittleBigMouse {version}"),
        &format!("lbm-{version}"),
        version.contains('-'),
    )
}

#[test]
fn the_versions_the_releases_have_been_named_with_are_read() {
    assert_eq!(parse_version("5.6.0"), Some(v("5.6.0")));
    assert_eq!(parse_version("v5.3.0"), Some(v("5.3.0")));
    assert_eq!(
        parse_version("5.2.3.0"),
        Some(v("5.2.3")),
        "the old four-part names"
    );
    assert_eq!(parse_version(" 6.0.0-beta.1 "), Some(v("6.0.0-beta.1")));
    assert_eq!(parse_version("V6.1"), Some(v("6.1.0")));
    assert_eq!(
        parse_version("Little Big Mouse 5.3.0-beta.1"),
        Some(v("5.3.0-beta.1"))
    );
    assert_eq!(parse_version("The first beta of 5.3"), None);
    assert_eq!(parse_version(""), None);
    assert_eq!(parse_version("1.2.3.4.5"), None);
}

#[test]
fn the_naming_from_6_on_is_read() {
    assert_eq!(parse_version("lbm-6.0.0"), Some(v("6.0.0")));
    assert_eq!(parse_version("LBM-6.1.2"), Some(v("6.1.2")));
    assert_eq!(parse_version("lbm-6.0.0-beta.1"), Some(v("6.0.0-beta.1")));
    assert_eq!(parse_version("LittleBigMouse 6.0.0"), Some(v("6.0.0")));
    assert_eq!(parse_version("  littlebigmouse v6.0.0 "), Some(v("6.0.0")));
    assert_eq!(parse_version("lbm-"), None);
    assert_eq!(parse_version("LittleBigMouse"), None);

    let release = newest(&json!([later("6.0.1"), five("5.7.1")]), false).unwrap();
    assert_eq!(release.version, v("6.0.1"));
    assert_eq!(release.file_name, "LittleBigMouse_6.0.1.exe");
    assert_eq!(
        release.page,
        "https://github.com/mgth/LittleBigMouse/releases/tag/lbm-6.0.1"
    );
}

#[test]
fn the_update_stays_in_this_major_and_a_later_one_is_only_named() {
    // Both lines interleaved, and a 7.x on top: what the list looks like in time.
    let list = json!([
        later("7.0.0"),
        five("5.7.2"),
        later("6.1.0"),
        later("6.0.1"),
        five("5.7.1"),
        later("6.0.0"),
        five("5.7.0"),
    ]);

    let choice = choose(&list, false, &v("6.0.0"));
    assert_eq!(choice.update.unwrap().version, v("6.1.0"));
    assert_eq!(choice.next_major.unwrap().version, v("7.0.0"));

    // Up to date in its major: nothing to install, and 7.x is still only named.
    let choice = choose(&list, false, &v("6.1.0"));
    assert_eq!(choice.update, None);
    assert_eq!(choice.next_major.unwrap().version, v("7.0.0"));

    // The last major there is: a 5.x fix published since is never an update.
    let choice = choose(&list, false, &v("7.0.0"));
    assert_eq!(choice, Choice::default());
}

#[test]
fn a_beta_of_a_later_major_is_named_only_to_whoever_asked_for_betas() {
    let list = json!([later("7.0.0-beta.1"), later("6.0.1")]);
    assert_eq!(choose(&list, false, &v("6.0.1")), Choice::default());
    assert_eq!(
        choose(&list, true, &v("6.0.1")).next_major.unwrap().version,
        v("7.0.0-beta.1")
    );

    // A beta tester of 6.0 hears of 6.0.0 with betas off, as before.
    let list = json!([later("6.0.0"), later("6.0.0-beta.2")]);
    let choice = choose(&list, false, &v("6.0.0-beta.2"));
    assert_eq!(choice.update.unwrap().version, v("6.0.0"));
}

#[test]
fn the_announced_major_is_remembered_in_a_file() {
    // A directory of this test's own, created private: a predictable name in the
    // shared temporary directory could be someone else's, or a link.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("data").join("announced-major.txt");

    assert_eq!(read_announced(&file), 0, "no record yet");
    write_announced(&file, 7);
    assert_eq!(read_announced(&file), 7);
    std::fs::write(&file, "not a number").unwrap();
    assert_eq!(read_announced(&file), 0, "an unreadable record");

    let file = dir.path().join("data").join("offered-update.txt");
    assert_eq!(read_offered(&file), None, "no record yet");
    write_offered(&file, &v("6.0.1-beta.2"));
    assert_eq!(read_offered(&file), Some(v("6.0.1-beta.2")));
    std::fs::write(&file, "not a version").unwrap();
    assert_eq!(read_offered(&file), None, "an unreadable record");
}

#[test]
fn the_newest_stable_release_wins_whatever_the_order_of_the_list() {
    let list = json!([
        entry("5.5.1", "v5.5.1", false),
        entry("5.6.0", "v5.6.0", false),
        entry("5.2.3.0", "v5.2.3", false),
    ]);
    let release = newest(&list, false).unwrap();
    assert_eq!(release.version, v("5.6.0"));
    assert_eq!(release.file_name, "LittleBigMouse_5.6.0.exe");
    assert_eq!(release.size, 12_345_678);
    assert_eq!(
        release.page,
        "https://github.com/mgth/LittleBigMouse/releases/tag/v5.6.0"
    );
}

#[test]
fn betas_are_offered_only_to_whoever_asked_for_them() {
    let list = json!([
        entry("The second beta of 6.0", "v6.0.0-beta.2", true),
        entry("5.6.0", "v5.6.0", false),
    ]);
    assert_eq!(newest(&list, false).unwrap().version, v("5.6.0"));
    // The name does not parse: the tag gives the version, as in C#.
    assert_eq!(newest(&list, true).unwrap().version, v("6.0.0-beta.2"));

    // A release published as stable but named as a beta is a beta all the same.
    let mislabelled = json!([entry("6.0.0-rc.1", "v6.0.0-rc.1", false)]);
    assert_eq!(newest(&mislabelled, false), None);
}

#[test]
fn drafts_and_releases_without_an_installer_are_skipped() {
    let mut draft = entry("7.0.0", "v7.0.0", false);
    draft["draft"] = json!(true);
    let mut bare = entry("6.5.0", "v6.5.0", false);
    bare["assets"] = json!([]);
    let mut zip = entry("6.4.0", "v6.4.0", false);
    zip["assets"][0]["name"] = json!("LittleBigMouse_6.4.0.zip");
    let list = json!([draft, bare, zip, entry("6.0.0", "v6.0.0", false)]);
    assert_eq!(newest(&list, true).unwrap().version, v("6.0.0"));
}

#[test]
fn an_installer_from_elsewhere_or_with_a_strange_name_is_refused() {
    let mut elsewhere = entry("6.1.0", "v6.1.0", false);
    elsewhere["assets"][0]["browser_download_url"] =
        json!("https://example.com/mgth/LittleBigMouse/releases/download/v6.1.0/x.exe");
    let mut path = entry("6.2.0", "v6.2.0", false);
    path["assets"][0]["name"] = json!("..\\..\\Startup\\evil.exe");
    let mut page = entry("6.3.0", "v6.3.0", false);
    page["html_url"] = json!("https://example.com/");
    let list = json!([elsewhere, path, page, entry("6.0.0", "v6.0.0", false)]);
    assert_eq!(newest(&list, false).unwrap().version, v("6.0.0"));

    // GitHub's spelling of the owner is not the repository's: case does not matter.
    let mut upper = entry("6.4.0", "v6.4.0", false);
    upper["assets"][0]["browser_download_url"] = json!(
        "https://github.com/Mgth/LittleBigMouse/releases/download/v6.4.0/LittleBigMouse_6.4.0.exe"
    );
    assert_eq!(newest(&json!([upper]), false).unwrap().version, v("6.4.0"));
}

#[test]
fn a_beta_is_older_than_its_release() {
    // What lets a beta tester with betas off still hear of the stable release.
    assert!(v("6.0.0") > v("6.0.0-beta.2"));
    assert!(v("6.0.0-beta.2") > v("6.0.0-beta.1"));
    assert!(v("6.0.0-beta.1") > v("5.6.0"));
}

#[test]
fn this_build_has_a_version_to_compare() {
    assert!(current().is_some(), "{}", env!("LBM_RELEASE_VERSION"));
}

#[test]
fn this_build_is_of_the_6x_line_tagged_or_not() {
    // A build off a tag takes Directory.Build.props: a 5.x number there made this
    // branch's untagged builds offer the C# 5.x installer as their update.
    let current = current().unwrap();
    assert!(
        current.major >= 6,
        "this build says {current}: the update check would stay in the 5.x line"
    );
    // Whatever this build is (a 7.0 beta is offered 7.0.0, rightly), 5.x never is.
    let list = json!([five("5.7.0"), five("5.9.9")]);
    assert_eq!(choose(&list, true, &current).update, None);
}

/// The tags LittleBigMouse.Setup/Resolve-ReleaseTag.ps1 accepts, as its self-test lists
/// them: each must be a version this updater reads, its installer a name it installs.
#[test]
fn every_tag_the_release_workflow_accepts_is_read() {
    for (tag, version) in [
        ("lbm-6.0.0", "6.0.0"),
        ("lbm-6.0.0-beta.1", "6.0.0-beta.1"),
        ("lbm-6.0.0-rc-2", "6.0.0-rc-2"),
        ("lbm-6.10.0", "6.10.0"),
        ("lbm-7.1.2", "7.1.2"),
        ("lbm-6.0.0-beta.0", "6.0.0-beta.0"),
    ] {
        assert_eq!(parse_version(tag), Some(v(version)), "{tag}");
        assert_eq!(
            parse_version(&format!("LittleBigMouse {version}")),
            Some(v(version))
        );
        assert!(
            setup_name(&format!("LittleBigMouse_{version}.exe"), &v(version)),
            "{tag}"
        );
    }
    // What the script refuses for being unreadable here.
    assert_eq!(parse_version("lbm-6.0.0-beta.01"), None);
    assert_eq!(parse_version("lbm-6.0.O"), None);
}

#[test]
fn the_installer_is_the_file_named_after_the_release() {
    let mut release = later("6.1.0");
    release["assets"] = json!([
        {
            "name": "lbm-tool.exe",
            "size": 1,
            "browser_download_url":
                "https://github.com/mgth/LittleBigMouse/releases/download/lbm-6.1.0/lbm-tool.exe",
        },
        {
            "name": "LittleBigMouse_6.0.9.exe",
            "size": 2,
            "browser_download_url":
                "https://github.com/mgth/LittleBigMouse/releases/download/lbm-6.1.0/LittleBigMouse_6.0.9.exe",
        },
        release["assets"][0].clone(),
    ]);
    let found = choose(&json!([release]), false, &v("6.0.0"))
        .update
        .unwrap();
    assert_eq!(found.file_name, "LittleBigMouse_6.1.0.exe");

    let mut beta = later("6.2.0-beta.1");
    assert_eq!(
        newest(&json!([beta.clone()]), true).unwrap().file_name,
        "LittleBigMouse_6.2.0-beta.1.exe"
    );
    // No file of that name: nothing to install, whatever else it carries.
    beta["assets"][0]["name"] = json!("setup.exe");
    assert_eq!(newest(&json!([beta]), true), None);
}

#[test]
fn a_later_major_is_announced_whatever_files_it_carries() {
    let mut portable = later("7.0.0");
    portable["assets"] = json!([]);
    let choice = choose(&json!([portable, later("6.0.0")]), false, &v("6.0.0"));
    assert_eq!(choice.update, None);
    assert_eq!(
        choice.next_major,
        Some(Major {
            version: v("7.0.0"),
            page: "https://github.com/mgth/LittleBigMouse/releases/tag/lbm-7.0.0".to_owned(),
        })
    );
}

/// A network and a shell that only remember what they were asked.
#[derive(Clone)]
struct Fake {
    /// The first page.
    releases: Arc<Mutex<Result<Value, String>>>,
    /// The pages after it, linked one to the next.
    more: Arc<Mutex<Vec<Result<Value, String>>>>,
    /// Every page asked, in order.
    asked: Arc<Mutex<Vec<String>>>,
    fetched: Arc<Mutex<u32>>,
    installed: Arc<Mutex<Vec<Version>>>,
    install_fails: Arc<Mutex<Option<String>>>,
    opened: Arc<Mutex<Vec<String>>>,
    /// The latest major announced, as the file would hold it.
    announced: Arc<Mutex<u64>>,
    /// The latest update offered, as the file would hold it.
    offered: Arc<Mutex<Option<Version>>>,
}

impl Default for Fake {
    fn default() -> Self {
        Fake {
            releases: Arc::new(Mutex::new(Ok(json!([])))),
            more: Default::default(),
            asked: Default::default(),
            fetched: Default::default(),
            installed: Default::default(),
            install_fails: Default::default(),
            opened: Default::default(),
            announced: Default::default(),
            offered: Default::default(),
        }
    }
}

impl Platform for Fake {
    fn page(&self, url: &str) -> impl Future<Output = Result<Page, String>> + Send {
        self.asked.lock().unwrap().push(url.to_owned());
        let more = self.more.lock().unwrap().clone();
        // Page n (1 the first) links to n + 1 while there is one, as GitHub does.
        let link = |n: usize| {
            (n <= more.len()).then(|| {
                format!(
                    "https://api.github.com/repositories/30456575/releases?page={}",
                    n + 1
                )
            })
        };
        let answer = if url == FIRST_PAGE {
            *self.fetched.lock().unwrap() += 1;
            self.releases.lock().unwrap().clone().map(|releases| Page {
                releases,
                next: link(1),
            })
        } else {
            let n: usize = url.rsplit("page=").next().unwrap().parse().unwrap();
            more[n - 2].clone().map(|releases| Page {
                releases,
                next: link(n),
            })
        };
        async move { answer }
    }

    fn install(&self, release: &Release) -> impl Future<Output = Result<(), String>> + Send {
        self.installed.lock().unwrap().push(release.version.clone());
        let answer = match self.install_fails.lock().unwrap().clone() {
            Some(why) => Err(why),
            None => Ok(()),
        };
        async move { answer }
    }

    fn open(&self, url: &str) {
        self.opened.lock().unwrap().push(url.to_owned());
    }

    fn announced_major(&self) -> u64 {
        *self.announced.lock().unwrap()
    }

    fn remember_major(&self, major: u64) {
        *self.announced.lock().unwrap() = major;
    }

    fn offered_update(&self) -> Option<Version> {
        self.offered.lock().unwrap().clone()
    }

    fn remember_offered(&self, version: &Version) {
        *self.offered.lock().unwrap() = Some(version.clone());
    }
}

struct Harness {
    fake: Fake,
    commands: UnboundedSender<Command>,
    notices: UnboundedReceiver<Notice>,
    /// The agent's side: where the check subscribed, to send it states.
    agent: api::Client,
    _calls: UnboundedReceiver<Call>,
}

impl Harness {
    async fn start(current: &str, releases: Value) -> Harness {
        let fake = Fake::default();
        *fake.releases.lock().unwrap() = Ok(releases);
        Harness::resume(current, fake).await
    }

    /// A new agent (the next logon) on what the earlier ones left: the same network,
    /// the same files.
    async fn resume(current: &str, fake: Fake) -> Harness {
        let (calls, mut calls_rx) = tokio::sync::mpsc::unbounded_channel();
        let (commands, commands_rx) = tokio::sync::mpsc::unbounded_channel();
        let (notices_tx, notices) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(run(
            fake.clone(),
            v(current),
            calls,
            commands_rx,
            notices_tx,
        ));
        let Some(Call::Asked {
            id: 0,
            request: Request::Subscribe,
            client,
        }) = calls_rx.recv().await
        else {
            panic!("the check subscribes to the state first");
        };
        Harness {
            fake,
            commands,
            notices,
            agent: client,
            _calls: calls_rx,
        }
    }

    fn state(&self, state: Value) {
        self.agent
            .send(json!({ "Event": "State", "State": state }).to_string());
    }

    /// Lets the loop run until it waits again.
    async fn settle(&self) {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    fn fetched(&self) -> u32 {
        *self.fake.fetched.lock().unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn the_automatic_check_runs_a_minute_in_then_daily_and_tells_once() {
    let mut h = Harness::start("6.0.0", json!([later("6.0.1")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    assert_eq!(h.fetched(), 0, "not before the first minute");

    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    assert_eq!(h.fetched(), 1);
    let notice = h.notices.try_recv().expect("a newer version is told");
    assert_eq!(notice.title, "Little Big Mouse 6.0.1 is available");
    assert_eq!(install_of(&notice), v("6.0.1"));
    assert!(notice.automatic, "made by the daily check");
    shown(&h, &notice);

    tokio::time::advance(DAY / 2).await;
    h.settle().await;
    assert_eq!(h.fetched(), 1, "nothing in between");

    tokio::time::advance(DAY / 2).await;
    h.settle().await;
    assert_eq!(h.fetched(), 2, "a day later");
    assert!(
        h.notices.try_recv().is_err(),
        "the same version is not told twice"
    );

    // A newer one is.
    assert_eq!(*h.fake.offered.lock().unwrap(), Some(v("6.0.1")));
    *h.fake.releases.lock().unwrap() = Ok(json!([later("6.0.2")]));
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse 6.0.2 is available"
    );
}

#[tokio::test(start_paused = true)]
async fn no_automatic_check_is_made_when_the_option_is_off() {
    let h = Harness::start("6.0.0", json!([later("6.0.1")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": false }));
    for _ in 0..3 {
        tokio::time::advance(DAY).await;
        h.settle().await;
    }
    assert_eq!(h.fetched(), 0);
}

#[tokio::test(start_paused = true)]
async fn no_automatic_check_is_made_without_a_tray_icon_to_tell() {
    let h = Harness::start("6.0.0", json!([later("6.0.1")])).await;
    h.state(json!({ "AutoUpdate": true, "HideTrayIcon": true }));
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(h.fetched(), 0);

    // The icon back: the next day's check is made.
    h.state(json!({ "AutoUpdate": true, "HideTrayIcon": false }));
    h.settle().await;
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(h.fetched(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_first_check_waits_for_the_options() {
    let mut h = Harness::start("6.0.0", json!([later("6.0.1")])).await;
    // An agent with no layout yet says nothing of the options.
    h.state(json!({ "Engine": "Dead" }));
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    assert_eq!(h.fetched(), 0);

    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    assert_eq!(h.fetched(), 1, "a minute after the retry, not a day");
    assert!(h.notices.try_recv().is_ok());
}

#[tokio::test(start_paused = true)]
async fn the_tray_entry_checks_even_with_the_option_off_and_says_up_to_date() {
    let mut h = Harness::start("6.0.0", json!([entry("6.0.0", "v6.0.0", false)])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": false }));
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    assert_eq!(h.fetched(), 1);
    let notice = h.notices.try_recv().unwrap();
    assert_eq!(notice.title, "Little Big Mouse is up to date");
    assert_eq!(notice.text, "Version 6.0.0");
    assert_eq!(notice.click, None);
}

#[tokio::test(start_paused = true)]
async fn the_beta_option_reaches_the_check() {
    let list = json!([
        entry("6.1.0-beta.1", "v6.1.0-beta.1", true),
        entry("6.0.0", "v6.0.0", false)
    ]);
    let mut h = Harness::start("6.0.0", list).await;
    h.state(json!({ "AutoUpdate": false, "IncludeBetaUpdates": false }));
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse is up to date"
    );

    h.state(json!({ "AutoUpdate": false, "IncludeBetaUpdates": true }));
    // The loop takes what is ready in no set order: the state first, as in use, where
    // the option is set long before the menu is opened.
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse 6.1.0-beta.1 is available"
    );
}

#[tokio::test(start_paused = true)]
async fn a_click_installs_what_was_found_and_a_refused_installer_offers_the_page() {
    let mut h = Harness::start("6.0.0", json!([later("6.0.1")])).await;
    h.state(json!({ "AutoUpdate": false }));
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let offer = h.notices.try_recv().unwrap();
    *h.fake.install_fails.lock().unwrap() =
        Some("The installer is not signed by SignPath Foundation".to_owned());
    h.commands.send(offer.click.unwrap()).unwrap();
    h.settle().await;
    assert_eq!(*h.fake.installed.lock().unwrap(), [v("6.0.1")]);
    let notice = h.notices.try_recv().unwrap();
    assert!(notice.warning);
    assert_eq!(
        notice.text,
        "The installer is not signed by SignPath Foundation. Click to open the release page."
    );
    let page = "https://github.com/mgth/LittleBigMouse/releases/tag/lbm-6.0.1";
    assert_eq!(notice.click, Some(Command::Open(page.to_owned())));

    h.commands.send(notice.click.unwrap()).unwrap();
    // Only this project's release pages are opened.
    h.commands
        .send(Command::Open("https://example.com/".to_owned()))
        .unwrap();
    h.settle().await;
    assert_eq!(
        *h.fake.opened.lock().unwrap(),
        ["https://github.com/mgth/LittleBigMouse/releases/tag/lbm-6.0.1"]
    );
}

/// What the tray does with a notice once the shell has taken it: says so.
fn shown(h: &Harness, notice: &Notice) {
    if let Some(shown) = notice.shown.clone() {
        h.commands.send(shown).unwrap();
    }
}

/// The release a notice's click would install.
fn install_of(notice: &Notice) -> Version {
    match &notice.click {
        Some(Command::Install(release)) => release.version.clone(),
        other => panic!("not an install: {other:?}"),
    }
}

fn page(version: &str) -> String {
    format!("https://github.com/mgth/LittleBigMouse/releases/tag/lbm-{version}")
}

#[tokio::test(start_paused = true)]
async fn a_later_major_is_announced_once_ever_and_never_installed() {
    let mut h = Harness::start("6.1.0", json!([later("7.0.0"), later("6.1.0")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;

    let notice = h.notices.try_recv().expect("the later major is announced");
    assert_eq!(notice.title, "Little Big Mouse 7.0.0 exists");
    assert_eq!(notice.click, Some(Command::Open(page("7.0.0"))));
    assert_eq!(notice.shown, Some(Command::Announced(7)));
    assert_eq!(
        *h.fake.announced.lock().unwrap(),
        0,
        "not remembered before the tray has shown it"
    );
    shown(&h, &notice);
    h.settle().await;
    assert_eq!(
        *h.fake.announced.lock().unwrap(),
        7,
        "remembered once shown"
    );

    // A click reads about it; nothing installs it.
    h.commands.send(notice.click.unwrap()).unwrap();
    h.settle().await;
    assert_eq!(*h.fake.opened.lock().unwrap(), [page("7.0.0")]);
    assert!(h.fake.installed.lock().unwrap().is_empty());

    // Not the next day, nor for a later 7.x.
    *h.fake.releases.lock().unwrap() = Ok(json!([later("7.0.1"), later("6.1.0")]));
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(h.fetched(), 2);
    assert!(h.notices.try_recv().is_err(), "a major is announced once");

    // An 8.x is another major.
    *h.fake.releases.lock().unwrap() = Ok(json!([later("8.0.0"), later("6.1.0")]));
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse 8.0.0 exists"
    );
}

#[tokio::test(start_paused = true)]
async fn an_announcement_the_tray_could_not_show_is_made_again() {
    let mut h = Harness::start("6.1.0", json!([later("7.0.0"), later("6.1.0")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    // Hidden icon, a refused balloon: the tray says nothing back.
    let _ = h.notices.try_recv().unwrap();
    assert_eq!(*h.fake.announced.lock().unwrap(), 0);

    tokio::time::advance(DAY).await;
    h.settle().await;
    let notice = h.notices.try_recv().expect("announced again");
    assert_eq!(notice.title, "Little Big Mouse 7.0.0 exists");
    shown(&h, &notice);
    h.settle().await;
    assert_eq!(*h.fake.announced.lock().unwrap(), 7);
}

#[tokio::test(start_paused = true)]
async fn a_click_opens_the_release_its_notice_named() {
    let mut h = Harness::start("6.1.0", json!([later("7.0.0"), later("6.1.0")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": false }));
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let notice = h.notices.try_recv().unwrap();

    // A later check finds 7.0.1, then 7.x leaves the list: the click still opens 7.0.0.
    *h.fake.releases.lock().unwrap() = Ok(json!([later("7.0.1"), later("6.1.0")]));
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    *h.fake.releases.lock().unwrap() = Ok(json!([later("6.1.0")]));
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    h.commands.send(notice.click.unwrap()).unwrap();
    h.settle().await;
    assert_eq!(*h.fake.opened.lock().unwrap(), [page("7.0.0")]);
}

#[tokio::test(start_paused = true)]
async fn a_major_announced_in_an_earlier_run_is_not_announced_again() {
    let mut h = Harness::start("6.1.0", json!([later("7.0.0"), later("6.1.0")])).await;
    *h.fake.announced.lock().unwrap() = 7;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    assert_eq!(h.fetched(), 1);
    assert!(h.notices.try_recv().is_err());

    // Asked, the user is told all the same, with the page a click away.
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let notice = h.notices.try_recv().unwrap();
    assert_eq!(notice.title, "Little Big Mouse is up to date");
    assert_eq!(
        notice.text,
        "Version 6.1.0. 7.0.0 is a new major version: click to read about it."
    );
    assert!(!notice.automatic, "asked for: always shown");
    assert_eq!(notice.click, Some(Command::Open(page("7.0.0"))));
}

#[tokio::test(start_paused = true)]
async fn an_update_in_this_major_is_told_before_a_later_major() {
    let mut h = Harness::start("6.0.0", json!([later("7.0.0"), later("6.0.1")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;

    let notice = h.notices.try_recv().unwrap();
    assert_eq!(notice.title, "Little Big Mouse 6.0.1 is available");
    assert_eq!(install_of(&notice), v("6.0.1"));
    assert_eq!(notice.shown, Some(Command::Offered(v("6.0.1"))));
    assert!(h.notices.try_recv().is_err(), "one notice at a time");

    h.commands.send(notice.click.unwrap()).unwrap();
    h.settle().await;
    assert_eq!(*h.fake.installed.lock().unwrap(), [v("6.0.1")]);
}

#[tokio::test(start_paused = true)]
async fn a_user_who_leaves_the_update_aside_still_hears_of_the_later_major() {
    let mut h = Harness::start("6.0.0", json!([later("7.0.0"), later("6.0.1")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    let first = h.notices.try_recv().unwrap();
    assert_eq!(first.title, "Little Big Mouse 6.0.1 is available");
    shown(&h, &first);

    // 6.0.1 dismissed, not installed: the next day's check announces 7.x instead.
    tokio::time::advance(DAY).await;
    h.settle().await;
    let second = h
        .notices
        .try_recv()
        .expect("the later major, after the update");
    assert_eq!(second.title, "Little Big Mouse 7.0.0 exists");
    shown(&h, &second);
    h.settle().await;

    // And then nothing more: the update was told, the major announced.
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert!(h.notices.try_recv().is_err());
    assert_eq!(h.fetched(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_later_major_gets_its_turn_across_logons() {
    let list = json!([later("7.0.0"), later("6.0.1")]);
    let mut h = Harness::start("6.0.0", list).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    let first = h.notices.try_recv().unwrap();
    assert_eq!(first.title, "Little Big Mouse 6.0.1 is available");
    shown(&h, &first);
    h.settle().await;
    let fake = h.fake.clone();
    drop(h);

    // Logged out that evening, back the next morning: a new agent, the same files.
    for (logon, expected) in [
        (1, Some("Little Big Mouse 7.0.0 exists")),
        (2, None),
        (3, None),
    ] {
        let mut h = Harness::resume("6.0.0", fake.clone()).await;
        h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
        h.settle().await;
        tokio::time::advance(FIRST_CHECK).await;
        h.settle().await;
        let notice = h.notices.try_recv().ok();
        assert_eq!(
            notice.as_ref().map(|n| n.title.as_str()),
            expected,
            "logon {logon}"
        );
        if let Some(notice) = &notice {
            shown(&h, notice);
            h.settle().await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_update_notice_the_tray_could_not_show_is_made_again() {
    let mut h = Harness::start("6.0.0", json!([later("7.0.0"), later("6.0.1")])).await;
    h.state(json!({ "Engine": "Running", "AutoUpdate": true }));
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    // Refused by the shell: the tray says nothing back.
    let _ = h.notices.try_recv().unwrap();

    tokio::time::advance(DAY).await;
    h.settle().await;
    let again = h.notices.try_recv().expect("the update, not the major");
    assert_eq!(again.title, "Little Big Mouse 6.0.1 is available");
    shown(&h, &again);

    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse 7.0.0 exists"
    );
}

#[tokio::test(start_paused = true)]
async fn a_click_installs_the_release_its_notice_offered() {
    let list = json!([entry("6.1.0-beta.1", "v6.1.0-beta.1", true), later("6.0.1")]);
    let mut h = Harness::start("6.0.0", list).await;
    h.state(json!({ "AutoUpdate": false, "IncludeBetaUpdates": false }));
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let offer = h.notices.try_recv().unwrap();
    assert_eq!(offer.title, "Little Big Mouse 6.0.1 is available");

    // Betas switched on and checked before the click: the click still installs 6.0.1.
    h.state(json!({ "AutoUpdate": false, "IncludeBetaUpdates": true }));
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let beta = h.notices.try_recv().unwrap();
    assert_eq!(beta.title, "Little Big Mouse 6.1.0-beta.1 is available");
    h.commands.send(offer.click.unwrap()).unwrap();
    h.settle().await;
    assert_eq!(*h.fake.installed.lock().unwrap(), [v("6.0.1")]);
}

#[tokio::test(start_paused = true)]
async fn an_update_offered_earlier_in_the_run_still_gives_the_major_its_turn() {
    let list = json!([
        later("7.0.0"),
        entry("6.1.0-beta.1", "v6.1.0-beta.1", true),
        later("6.0.1")
    ]);
    let mut h = Harness::start("6.0.0", list).await;
    let daily = |h: &Harness, beta: bool| {
        h.state(json!({ "Engine": "Running", "AutoUpdate": true, "IncludeBetaUpdates": beta }));
    };
    daily(&h, false);
    h.settle().await;
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    let first = h.notices.try_recv().unwrap();
    assert_eq!(first.title, "Little Big Mouse 6.0.1 is available");
    shown(&h, &first);

    // Betas on: the beta is offered, and the file now remembers it, not 6.0.1.
    daily(&h, true);
    h.settle().await;
    tokio::time::advance(DAY).await;
    h.settle().await;
    let beta = h.notices.try_recv().unwrap();
    assert_eq!(beta.title, "Little Big Mouse 6.1.0-beta.1 is available");
    shown(&h, &beta);
    h.settle().await;
    assert_eq!(*h.fake.offered.lock().unwrap(), Some(v("6.1.0-beta.1")));

    // Betas off again: 6.0.1 was displayed in this run, so 7.x has its turn.
    daily(&h, false);
    h.settle().await;
    tokio::time::advance(DAY).await;
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse 7.0.0 exists"
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_check_is_said_only_when_asked_for() {
    let mut h = Harness::start("5.6.0", json!([])).await;
    *h.fake.releases.lock().unwrap() = Err("HTTP 403".to_owned());
    h.state(json!({ "AutoUpdate": true }));
    tokio::time::advance(FIRST_CHECK).await;
    h.settle().await;
    assert_eq!(h.fetched(), 1);
    assert!(
        h.notices.try_recv().is_err(),
        "an automatic check fails quietly"
    );

    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let notice = h.notices.try_recv().unwrap();
    assert_eq!(
        (notice.title.as_str(), notice.text.as_str()),
        ("Could not check for updates", "HTTP 403")
    );
}

#[tokio::test(start_paused = true)]
async fn the_check_ends_when_the_tray_goes() {
    let fake = Fake::default();
    let (calls, mut calls_rx) = tokio::sync::mpsc::unbounded_channel();
    let (commands, commands_rx) = tokio::sync::mpsc::unbounded_channel();
    let (notices_tx, _notices) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(run(fake, v("5.6.0"), calls, commands_rx, notices_tx));
    let _subscription = calls_rx.recv().await;
    drop(commands);
    task.await.unwrap();
}

#[test]
fn the_next_page_is_read_from_the_link_header() {
    // What GitHub answered for this repository's releases.
    let header = "<https://api.github.com/repositories/30456575/releases?page=2>; rel=\"next\", \
                  <https://api.github.com/repositories/30456575/releases?page=2>; rel=\"last\"";
    assert_eq!(
        next_link(header).as_deref(),
        Some("https://api.github.com/repositories/30456575/releases?page=2")
    );
    let last = "<https://api.github.com/repositories/30456575/releases?page=1>; rel=\"prev\", \
                <https://api.github.com/repositories/30456575/releases?page=1>; rel=\"first\"";
    assert_eq!(next_link(last), None, "the last page links to no next one");
    assert_eq!(next_link(""), None);
    assert_eq!(
        next_link("<https://example.com/releases?page=2>; rel=\"next\""),
        None,
        "a next page anywhere but GitHub's API is not followed"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stable_release_behind_a_page_of_betas_is_found() {
    let betas: Vec<Value> = (1..=30)
        .rev()
        .map(|n| {
            entry(
                &format!("6.1.0-beta.{n}"),
                &format!("v6.1.0-beta.{n}"),
                true,
            )
        })
        .collect();
    let mut h = Harness::start("6.0.0-beta.3", json!(betas)).await;
    *h.fake.more.lock().unwrap() = vec![Ok(json!([
        entry("6.0.0", "v6.0.0", false),
        entry("5.6.0", "v5.6.0", false)
    ]))];
    h.state(json!({ "Engine": "Running", "AutoUpdate": false }));
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    assert_eq!(
        h.notices.try_recv().unwrap().title,
        "Little Big Mouse 6.0.0 is available",
        "the stable release of the second page, not \"up to date\""
    );
    assert_eq!(
        *h.fake.asked.lock().unwrap(),
        [
            FIRST_PAGE,
            "https://api.github.com/repositories/30456575/releases?page=2"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_page_that_fails_fails_the_check() {
    let mut h = Harness::start(
        "5.6.0",
        json!([entry("6.1.0-beta.1", "v6.1.0-beta.1", true)]),
    )
    .await;
    *h.fake.more.lock().unwrap() = vec![Err("HTTP 502".to_owned())];
    h.state(json!({ "Engine": "Running", "AutoUpdate": false }));
    h.settle().await;
    h.commands.send(Command::Check).unwrap();
    h.settle().await;
    let notice = h.notices.try_recv().unwrap();
    assert_eq!(
        (notice.title.as_str(), notice.text.as_str()),
        ("Could not check for updates", "HTTP 502"),
        "never \"up to date\" on half a list"
    );
}
