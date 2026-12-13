//! The update check — what C#'s `ApplicationUpdaterViewModel` did, Windows only.
//!
//! The GitHub releases carry the Windows installer and nothing else; everywhere else a
//! package manager owns updates, so the Linux agent has no check at all (`windows` is the
//! only platform, and the tray offers the entry only there).
//!
//! **When.** At startup — a minute in, once the agent knows the options — then once a
//! day while it runs, if the user left "Check for updates automatically" on; and whenever
//! the tray's "Check for update" is chosen. Nothing else: no timer runs faster than a
//! day, a check the option forbids is not made, and none is made automatically while the
//! tray icon is hidden (there would be nowhere to say what it found).
//!
//! **What is asked.** `GET` [`FIRST_PAGE`], the public GitHub Releases API, with a
//! `LittleBigMouse` user agent (PRIVACY.md), a hundred releases a page and every page
//! GitHub links as `next` ([`releases`]): a stable release behind a page of betas is
//! still found. Drafts are skipped, pre-releases are offered only under "Include beta
//! versions", and a release needs a version, read from its name and else from its tag,
//! as C# did, and a page of this project.
//!
//! **What is offered.** The newest release of this build's own major that carries its
//! installer, the file named `LittleBigMouse_<version>.exe`, and nothing else
//! ([`choose`]). A release of a later major is a different line: it needs only its page,
//! is announced once the tray has displayed the notice, and is never the update a click
//! installs. Moving to it is the
//! user's choice. (It is the rule 5.7 follows towards 6.x; the versions before 5.7 could
//! not be taught it, which is why releases from 6.0 on are tagged `lbm-6.0.0` and named
//! `LittleBigMouse 6.0.0`, a form those do not read: docs/release-naming.md.)
//!
//! **What is done.** The tray says a newer version exists. Clicking that notice
//! downloads the installer, checks its Authenticode signature (valid, and signed by
//! [`PUBLISHER`], the identity SIGNING.md has the release workflow insist on) and runs
//! it elevated — the file held open from the check to the launch, so that what runs is
//! what was checked. A file that fails the check is deleted unrun and the notice offers the
//! release page instead.
//!
//! The loop is [`run`], over a [`Platform`] so that it can be tested without a network
//! or a Windows desktop; the pure decisions ([`choose`], [`parse_version`]) are tested
//! on every platform.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use semver::Version;
use serde_json::Value;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use crate::api::{self, Call, Request};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{verify, Windows};

/// The first page of the public list of releases, newest first: as many releases as GitHub gives at once.
pub const FIRST_PAGE: &str =
    "https://api.github.com/repos/mgth/LittleBigMouse/releases?per_page=100";
/// Where every page GitHub links to must be (it names the repository by number there).
const API: &str = "https://api.github.com/";
/// Pages followed at most: a thousand releases. A list longer than that is not believed
/// (it would only ever be a loop), and the check fails rather than say "up to date".
const MAX_PAGES: usize = 10;
/// Where a release's page and its files must be, compared without regard to case.
const RELEASE_PAGES: &str = "https://github.com/mgth/littlebigmouse/releases/";
/// The only publisher whose installer is run (SIGNING.md).
pub const PUBLISHER: &str = "SignPath Foundation";
/// From the agent's start to its first automatic check: the logon's network may not be
/// up yet, and the options are not known before the first state.
pub const FIRST_CHECK: Duration = Duration::from_secs(60);
/// Between two automatic checks.
pub const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The version this agent was released under (`LBM_VERSION`, else Directory.Build.props;
/// see build.rs). `None` would mean a version nobody can compare, and no check is made.
pub fn current() -> Option<Version> {
    parse_version(env!("LBM_RELEASE_VERSION"))
}

/// A release worth offering as an update: its version, its page, and its installer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release's page on GitHub.
    pub page: String,
    /// The installer's download address.
    pub installer: String,
    /// The installer's file name, as GitHub has it (a plain name, checked).
    pub file_name: String,
    /// Its size in bytes, as GitHub has it: what the download must come to.
    pub size: u64,
}

/// What a release's name or tag may put before its number (docs/release-naming.md).
const PREFIXES: [&str; 3] = ["LittleBigMouse", "Little Big Mouse", "lbm-"];

/// "5.6.0", "v5.3.0", "5.2.3.0", "6.0.0-beta.1", "lbm-6.0.0", "LittleBigMouse 6.0.0":
/// a version, the fourth number of the old four-part names dropped (it was always 0, and
/// semver has three).
pub fn parse_version(text: &str) -> Option<Version> {
    let text = text.trim();
    let text = PREFIXES
        .iter()
        .find_map(|prefix| {
            let start = text.get(..prefix.len())?;
            start
                .eq_ignore_ascii_case(prefix)
                .then(|| text[prefix.len()..].trim_start())
        })
        .unwrap_or(text);
    let text = text.strip_prefix(['v', 'V']).unwrap_or(text);
    let (numbers, rest) = match text.find(['-', '+']) {
        Some(at) => text.split_at(at),
        None => (text, ""),
    };
    let parts: Vec<u64> = numbers
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let [major, minor, patch] = match parts[..] {
        [major] => [major, 0, 0],
        [major, minor] => [major, minor, 0],
        [major, minor, patch] | [major, minor, patch, _] => [major, minor, patch],
        _ => return None,
    };
    Version::parse(&format!("{major}.{minor}.{patch}{rest}")).ok()
}

/// A release of a later major: named, with its page to read, never installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Major {
    pub version: Version,
    /// The release's page on GitHub.
    pub page: String,
}

/// The entries of the API's list that may be acted on, betas only when
/// `include_beta`: published, with a version and a page of ours.
fn listed(releases: &Value, include_beta: bool) -> impl Iterator<Item = (&Value, Major)> + '_ {
    releases
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["draft"] != true)
        .filter(move |r| include_beta || r["prerelease"] != true)
        .filter_map(|r| Some((r, major(r)?)))
        .filter(move |(_, m)| include_beta || m.version.pre.is_empty())
}

/// The newest release of the API's list that carries its installer, whatever its
/// major, betas only when `include_beta`. What is listed, not what is offered: that
/// is [`choose`].
pub fn newest(releases: &Value, include_beta: bool) -> Option<Release> {
    listed(releases, include_beta)
        .filter_map(|(entry, _)| release(entry))
        .max_by(|a, b| a.version.cmp(&b.version))
}

/// What the list holds for one installed version.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// The newest release of the installed version's own major that carries its
    /// installer, if it is newer: the update, the only thing a click installs.
    pub update: Option<Release>,
    /// The newest release of a later major, whatever files it carries: announced by
    /// its page, never installed as an update.
    pub next_major: Option<Major>,
}

/// What `current` may do with the API's list, betas only when `include_beta`.
pub fn choose(releases: &Value, include_beta: bool, current: &Version) -> Choice {
    Choice {
        update: listed(releases, include_beta)
            .filter(|(_, m)| m.version.major == current.major && m.version > *current)
            .filter_map(|(entry, _)| release(entry))
            .max_by(|a, b| a.version.cmp(&b.version)),
        next_major: listed(releases, include_beta)
            .map(|(_, m)| m)
            .filter(|m| m.version.major > current.major)
            .max_by(|a, b| a.version.cmp(&b.version)),
    }
}

/// The file the latest announced major is remembered in, in the data directory.
pub fn announced_file() -> PathBuf {
    lbm_store::lbm_paths::data_dir().join("announced-major.txt")
}

/// The latest major whose existence was announced unasked; 0 when none was, or when
/// the record cannot be read (which costs one more announcement, nothing else).
pub fn read_announced(file: &Path) -> u64 {
    std::fs::read_to_string(file)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

/// Remembers `major` as announced.
pub fn write_announced(file: &Path, major: u64) {
    write_record(file, &major.to_string());
}

/// The file the latest update offered is remembered in, in the data directory.
pub fn offered_file() -> PathBuf {
    lbm_store::lbm_paths::data_dir().join("offered-update.txt")
}

/// The latest update whose notice was shown unasked or asked; `None` when none was, or
/// when the record cannot be read (which costs that update one more notice).
pub fn read_offered(file: &Path) -> Option<Version> {
    parse_version(std::fs::read_to_string(file).ok()?.trim())
}

/// Remembers `version` as offered.
pub fn write_offered(file: &Path, version: &Version) {
    write_record(file, &version.to_string());
}

fn write_record(file: &Path, text: &str) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(error) = std::fs::write(file, text) {
        eprintln!("[lbm-agent] {} was not recorded: {error}", file.display());
    }
}

/// One entry of the API's list, if it names a version and has a page of ours.
fn major(entry: &Value) -> Option<Major> {
    let version = entry["name"]
        .as_str()
        .and_then(parse_version)
        .or_else(|| entry["tag_name"].as_str().and_then(parse_version))?;
    let page = entry["html_url"].as_str().filter(|u| ours(u))?.to_owned();
    Some(Major { version, page })
}

/// One entry of the API's list, if it names a version and carries its installer:
/// the file named `LittleBigMouse_<its version>.exe` (docs/release-naming.md), not
/// whatever other executable it may also carry.
fn release(entry: &Value) -> Option<Release> {
    let Major { version, page } = major(entry)?;
    let asset = entry["assets"].as_array()?.iter().find(|a| {
        a["name"]
            .as_str()
            .is_some_and(|name| setup_name(name, &version))
            && a["browser_download_url"].as_str().is_some_and(ours)
    })?;
    Some(Release {
        version,
        page,
        installer: asset["browser_download_url"].as_str()?.to_owned(),
        file_name: asset["name"].as_str()?.to_owned(),
        size: asset["size"].as_u64()?,
    })
}

/// The release workflow's name for the installer of `version`:
/// `LittleBigMouse_6.0.0.exe`, `LittleBigMouse_6.0.0-beta.1.exe`.
fn setup_name(name: &str, version: &Version) -> bool {
    const PREFIX: &str = "LittleBigMouse_";
    installer_name(name)
        && name
            .get(..PREFIX.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(PREFIX))
        && parse_version(&name[PREFIX.len()..name.len() - ".exe".len()]).as_ref() == Some(version)
}

/// An address on this project's release pages (or files: they live below them).
fn ours(url: &str) -> bool {
    url.get(..RELEASE_PAGES.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(RELEASE_PAGES))
}

/// A name the installer can be saved under as it is: an `.exe`, no path, nothing a
/// shell would read twice.
fn installer_name(name: &str) -> bool {
    name.len() > 4
        && name.len() <= 100
        && name.to_ascii_lowercase().ends_with(".exe")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with('.')
}

/// One page of the API's list, and the address of the next one, from the `Link` header.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub releases: Value,
    pub next: Option<String>,
}

/// The address a `Link` header gives as `rel="next"`, if it is GitHub's API.
pub fn next_link(header: &str) -> Option<String> {
    header.split(',').find_map(|link| {
        let (target, params) = link.trim().strip_prefix('<')?.split_once('>')?;
        let next = params.split(';').any(|param| {
            param.trim().strip_prefix("rel=").is_some_and(|rel| {
                rel.trim_matches('"')
                    .split_ascii_whitespace()
                    .any(|r| r.eq_ignore_ascii_case("next"))
            })
        });
        (next && on_api(target)).then(|| target.to_owned())
    })
}

fn on_api(url: &str) -> bool {
    url.get(..API.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(API))
}

/// The whole list, every page followed. Any page that fails fails the list: an answer
/// from part of it could call a user up to date who is not.
pub async fn releases(platform: &impl Platform) -> Result<Value, String> {
    let mut all = Vec::new();
    let mut url = FIRST_PAGE.to_owned();
    for _ in 0..MAX_PAGES {
        let page = platform.page(&url).await?;
        let Value::Array(list) = page.releases else {
            return Err("GitHub's answer is not a list of releases".to_owned());
        };
        all.extend(list);
        match page.next.filter(|next| on_api(next)) {
            Some(next) => url = next,
            None => return Ok(Value::Array(all)),
        }
    }
    Err(format!(
        "GitHub lists more than {MAX_PAGES} pages of releases"
    ))
}

/// What the tray tells the check: an entry of its menu, a click on a notice, or that
/// a notice was shown.
///
/// A click acts on what its notice named, never on what a later check found: the
/// release a click installs or the page it opens travel in the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Look now and say what was found, "up to date" included.
    Check,
    /// Download, check and run the installer of this release, the one the clicked
    /// notice offered.
    Install(Release),
    /// Open this page. Opened only if it is one of this project's release pages.
    Open(String),
    /// The notice offering this update was shown: an automatic check does not offer
    /// it again, in this run or a later one.
    Offered(Version),
    /// The notice announcing this major was shown: it is not announced again.
    Announced(u64),
}

/// A notice for the tray to show, and what a click on it does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub text: String,
    /// A warning rather than news.
    pub warning: bool,
    pub click: Option<Command>,
    /// What the tray answers once the notice is on screen ([`Command::Offered`],
    /// [`Command::Announced`]): only then is it remembered as told. A notice the tray
    /// could not show is told again at a later check.
    pub shown: Option<Command>,
    /// Made by an automatic check, not asked for: the tray shows it at most once per
    /// [`Notice::shown`] (one offer per version, one announcement per major), however
    /// many checks repeat it while Windows holds the first balloon queued. A notice the
    /// user asked for is always shown.
    pub automatic: bool,
}

/// What a platform does for the loop: Windows' network, signature check and shell.
pub trait Platform: Send + Sync {
    /// One page of the API's list of releases (the JSON array, and the next page's
    /// address).
    fn page(&self, url: &str) -> impl Future<Output = Result<Page, String>> + Send;
    /// Downloads, checks and runs the installer of `release`. The error says why
    /// nothing was run, in words for the user.
    fn install(&self, release: &Release) -> impl Future<Output = Result<(), String>> + Send;
    /// Opens a page in the browser.
    fn open(&self, url: &str);
    /// The latest major announced unasked, across runs: a file of the data directory,
    /// the same on every platform.
    fn announced_major(&self) -> u64 {
        read_announced(&announced_file())
    }
    /// Remembers that `major` was announced.
    fn remember_major(&self, major: u64) {
        write_announced(&announced_file(), major);
    }
    /// The latest update offered, across runs: a file of the data directory, like
    /// the announced major.
    fn offered_update(&self) -> Option<Version> {
        read_offered(&offered_file())
    }
    /// Remembers that `version` was offered.
    fn remember_offered(&self, version: &Version) {
        write_offered(&offered_file(), version);
    }
}

/// The settings the check follows, from the agent's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Settings {
    auto: bool,
    beta: bool,
    /// No tray icon: an automatic check would have nowhere to say what it found.
    hidden: bool,
}

impl Settings {
    /// `None` while the state has no options to say (no layout loaded yet).
    fn of(state: &Value) -> Option<Settings> {
        Some(Settings {
            auto: state["AutoUpdate"].as_bool()?,
            beta: state["IncludeBetaUpdates"].as_bool().unwrap_or(false),
            hidden: state["HideTrayIcon"] == true,
        })
    }
}

/// Checks for updates while the agent runs: follows its state for the settings, takes
/// `commands` from the tray, sends it `notices`. Ends with the agent, or when the tray
/// is gone (nothing would be left to say what was found).
pub async fn run(
    platform: impl Platform,
    current: Version,
    calls: UnboundedSender<Call>,
    mut commands: UnboundedReceiver<Command>,
    notices: UnboundedSender<Notice>,
) {
    let (client, mut frames) = api::in_process();
    let subscribed = calls.send(Call::Asked {
        id: 0,
        request: Request::Subscribe,
        client,
    });
    if subscribed.is_err() {
        return;
    }
    let mut checker = Checker {
        platform,
        current,
        settings: None,
        offered: Vec::new(),
        notices,
    };
    let mut next = Instant::now() + FIRST_CHECK;
    loop {
        tokio::select! {
            frame = frames.recv() => {
                let Some(frame) = frame else { return };
                if let Some(settings) = state_of(&frame).as_ref().and_then(Settings::of) {
                    checker.settings = Some(settings);
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { return };
                checker.command(command).await;
            }
            () = tokio::time::sleep_until(next) => {
                next = match checker.settings {
                    // Not known yet: ask again soon rather than a day late.
                    None => Instant::now() + FIRST_CHECK,
                    Some(settings) => {
                        if settings.auto && !settings.hidden {
                            checker.check(false).await;
                        }
                        Instant::now() + DAY
                    }
                };
            }
        }
    }
}

/// The state a frame carries, as `tray::follow` reads it.
fn state_of(frame: &str) -> Option<Value> {
    let mut frame: Value = serde_json::from_str(frame).ok()?;
    if frame["Event"] == "State" {
        Some(frame["State"].take())
    } else if frame["Id"] == 0 {
        Some(frame["Result"].take())
    } else {
        None
    }
}

struct Checker<P> {
    platform: P,
    current: Version,
    settings: Option<Settings>,
    /// Every update whose notice was displayed in this run, not only the latest the
    /// file keeps: a user who saw 6.0.1, then 6.1.0-beta.1, then turned betas off is
    /// not offered 6.0.1 again in place of the later major.
    offered: Vec<Version>,
    notices: UnboundedSender<Notice>,
}

impl<P: Platform> Checker<P> {
    async fn command(&mut self, command: Command) {
        match command {
            Command::Check => self.check(true).await,
            Command::Install(release) => {
                if let Err(why) = self.platform.install(&release).await {
                    eprintln!(
                        "[lbm-agent] update {} not installed: {why}",
                        release.version
                    );
                    self.tell(Notice {
                        title: "The update was not installed".to_owned(),
                        text: format!("{why}. Click to open the release page."),
                        warning: true,
                        click: Some(Command::Open(release.page.clone())),
                        shown: None,
                        automatic: false,
                    });
                }
            }
            Command::Open(page) => {
                if ours(&page) {
                    self.platform.open(&page);
                }
            }
            Command::Offered(version) => {
                self.platform.remember_offered(&version);
                if !self.offered.contains(&version) {
                    self.offered.push(version);
                }
            }
            Command::Announced(major) => {
                if major > self.platform.announced_major() {
                    self.platform.remember_major(major);
                }
            }
        }
    }

    /// One check; `manual` when the user asked for it, who is then told everything.
    async fn check(&mut self, manual: bool) {
        let beta = self.settings.unwrap_or_default().beta;
        let releases = match releases(&self.platform).await {
            Ok(releases) => releases,
            Err(why) => {
                eprintln!("[lbm-agent] update check failed: {why}");
                if manual {
                    self.tell(Notice {
                        title: "Could not check for updates".to_owned(),
                        text: why,
                        warning: true,
                        click: None,
                        shown: None,
                        automatic: false,
                    });
                }
                return;
            }
        };
        let choice = choose(&releases, beta, &self.current);
        let next = choice.next_major;
        if let Some(next) = &next {
            eprintln!(
                "[lbm-agent] update check: {} exists, a later major",
                next.version
            );
        }
        let Some(release) = choice.update else {
            eprintln!(
                "[lbm-agent] update check: {} is the newest of its major",
                self.current
            );
            if manual {
                self.tell_up_to_date(beta, next);
            } else {
                self.announce(next);
            }
            return;
        };
        eprintln!("[lbm-agent] update check: {} is available", release.version);
        // The update comes first, one notice at a time. Once its notice has been
        // shown, in this run or an earlier one, an automatic check may announce a
        // later major in its place: a user who leaves the update aside still hears of
        // it, logging out every evening or not.
        let told = self.offered.contains(&release.version)
            || self.platform.offered_update().as_ref() == Some(&release.version);
        if !manual && told {
            self.announce(next);
            return;
        }
        self.tell(Notice {
            title: format!("Little Big Mouse {} is available", release.version),
            text: "Click to download and install it.".to_owned(),
            warning: false,
            shown: Some(Command::Offered(release.version.clone())),
            automatic: !manual,
            click: Some(Command::Install(release)),
        });
    }

    /// Asked, with nothing to update to: the user is told so, and of a later major if
    /// there is one.
    fn tell_up_to_date(&mut self, beta: bool, next: Option<Major>) {
        let version = format!(
            "Version {}{}",
            self.current,
            if beta { ", betas included" } else { "" }
        );
        self.tell(match next {
            None => Notice {
                title: "Little Big Mouse is up to date".to_owned(),
                text: version,
                warning: false,
                click: None,
                shown: None,
                automatic: false,
            },
            Some(next) => Notice {
                title: "Little Big Mouse is up to date".to_owned(),
                text: format!(
                    "{version}. {} is a new major version: click to read about it.",
                    next.version
                ),
                warning: false,
                shown: Some(Command::Announced(next.version.major)),
                automatic: false,
                click: Some(Command::Open(next.page)),
            },
        });
    }

    /// Unasked: a later major is announced until a notice of it has been shown, then
    /// never again ([`Platform::announced_major`], [`Command::Announced`]).
    fn announce(&mut self, next: Option<Major>) {
        let Some(next) = next else { return };
        if next.version.major <= self.platform.announced_major() {
            return;
        }
        self.tell(Notice {
            title: format!("Little Big Mouse {} exists", next.version),
            text: "A new major version. It is not installed as an update: click to read about it."
                .to_owned(),
            warning: false,
            shown: Some(Command::Announced(next.version.major)),
            automatic: true,
            click: Some(Command::Open(next.page)),
        });
    }

    fn tell(&self, notice: Notice) {
        let _ = self.notices.send(notice);
    }
}

#[cfg(test)]
mod tests;
