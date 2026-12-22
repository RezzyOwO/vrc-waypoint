//! Auto-update, two ways (no GitHub Actions minutes are used by either at run time):
//!
//! * **Release** (the main launcher; no Git or Rust needed): the app asks GitHub for the newest
//!   signed build (`update::Updater`), checks the Ed25519 signature and the SHA-256, and stages
//!   the exe. A private repo needs a read-only token (Settings > About).
//! * **Source** (the dev launcher on a PC with `git` and `cargo`; a switch in Settings > About
//!   turns it off): builds the newest commit on this PC as described below. That code is not
//!   signed, so the main launcher never does this unless the user variable
//!   `WAYPOINT_UPDATE=source` asks for it.
//!
//! Source mode: every few minutes the app asks GitHub (`git ls-remote`) which commit `develop` is at. When
//! that isn't the commit this exe was built from, it updates its own copy of the source in
//! `%LOCALAPPDATA%\VRCWaypoint\source`, builds it with cargo, and shows an update window that stays
//! until the user restarts into the new version. A failed build keeps the running version.
//!
//! Both ways always go to the newest version: when another one comes out while one is being made
//! ready (or waits for the restart), that one takes its place. Getting an update can be cancelled,
//! and Settings > About turns automatic updates off. A copy older than the minimum version (from
//! the server, or a signed build published as forced) can cancel too, but stays locked until it
//! is updated: see [`locked`].
//!
//! Git uses the PC's normal GitHub login (Git Credential Manager); the app stores no token.
//! Every program is started with an argument list, never through a shell.

use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use dioxus::prelude::*;
use vrcwaypoint::update;

use crate::state::{bg, AppStore};

/// Where the source of this launcher's channel is.
fn repo_url() -> String {
    format!("https://github.com/{}.git", update::repo())
}
/// The dev launcher follows `develop`; the main launcher (every user's) only follows `main`.
fn branch() -> &'static str {
    if vrcwaypoint::sys::is_dev() {
        "develop"
    } else {
        "main"
    }
}
/// How this copy finds its updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Release,
    Source,
}

/// The dev launcher builds its updates on this PC (its switch, else whether it can).
static FROM_SOURCE: AtomicBool = AtomicBool::new(false);

/// Source mode builds and runs whatever was pushed last, without a signature check. That is what
/// the dev launcher is for; the main launcher gets signed releases.
pub fn mode() -> Mode {
    mode_from(
        env_mode().as_deref(),
        vrcwaypoint::sys::is_dev(),
        FROM_SOURCE.load(Ordering::SeqCst),
    )
}

fn env_mode() -> Option<String> {
    static VAR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    VAR.get_or_init(|| std::env::var("WAYPOINT_UPDATE").ok())
        .clone()
}

/// Git and cargo both work here.
fn can_build() -> bool {
    let works = |mut c: Command| c.arg("--version").status().is_ok_and(|s| s.success());
    works(quiet("git")) && works(quiet(cargo()))
}

fn mode_from(var: Option<&str>, dev: bool, switched_on: bool) -> Mode {
    match var {
        Some("source") => Mode::Source,
        Some("release") => Mode::Release,
        _ if dev && switched_on => Mode::Source,
        _ => Mode::Release,
    }
}

pub fn from_source() -> bool {
    FROM_SOURCE.load(Ordering::SeqCst)
}

/// Is the switch any use here? Only in the dev launcher, and not while the variable decides.
pub fn can_choose_source() -> bool {
    vrcwaypoint::sys::is_dev() && !matches!(env_mode().as_deref(), Some("source" | "release"))
}

/// The "Build updates on this PC" switch: start over with the other way of updating.
pub fn set_from_source(store: AppStore, on: bool) {
    if let Err(e) = store.update_cfg(|c| {
        c.updates.from_source = Some(on);
        Ok(())
    }) {
        return store.toast(e, true);
    }
    put_away(store);
    stop_job();
    FROM_SOURCE.store(on, Ordering::SeqCst);
    PAUSED.store(false, Ordering::SeqCst);
    let mut st = store.update;
    st.set(UpdateState::Idle);
    spawn(check(store));
}

/// The startup check has finished (the app waits for it before anything else loads).
static FIRST_DONE: AtomicBool = AtomicBool::new(false);
/// The main launcher asks less often than the dev launcher: a check costs three calls to GitHub's
/// API, which answers only 60 an hour per address without a login. Every 5 minutes, two people
/// behind one address would use that up, and then nobody there gets (security) updates.
fn every() -> Duration {
    let minutes = if vrcwaypoint::sys::is_dev() { 5 } else { 30 };
    Duration::from_secs(minutes * 60)
}

/// A commit on develop that is newer than the running build.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    pub id: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    /// commit date, like "Dec 17, 2026" (empty if unknown)
    pub date: String,
}

impl Commit {
    /// Only the id and a title are known.
    fn bare(id: &str, subject: &str) -> Self {
        Self {
            id: id.to_owned(),
            short: id.chars().take(7).collect(),
            subject: subject.to_owned(),
            author: String::new(),
            date: String::new(),
        }
    }
}

/// Where Download, Build (or Verify), Install and Restart begin on the 0..=100 progress scale.
pub fn stops() -> [f32; 4] {
    match mode() {
        Mode::Release => [0.0, 90.0, 95.0, 100.0],
        Mode::Source => [0.0, 14.0, 97.0, 100.0],
    }
}

/// What the build thread tells the UI.
enum Msg {
    Commit(Commit),
    /// 0.0..=100.0, real work done (the window eases between updates)
    Pct(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    /// Updates don't run here (with the reason).
    Off(String),
    Idle,
    Checking,
    UpToDate,
    /// There is a newer version, but nobody is getting it: cancelled, or automatic updates are off.
    Available {
        commit: Commit,
    },
    /// Getting the source and building.
    Building {
        commit: Commit,
        /// 0.0..=100.0; see [`stops`] for what happens where
        pct: f32,
    },
    /// Built; waiting for "Restart to update".
    Ready {
        commit: Commit,
        file: PathBuf,
    },
    Installing,
    Failed {
        commit: Option<Commit>,
        error: String,
    },
}

impl UpdateState {
    pub fn busy(&self) -> bool {
        matches!(
            self,
            UpdateState::Checking | UpdateState::Building { .. } | UpdateState::Installing
        )
    }
    /// A newer version is there, on its way, ready, or could not be installed: there is something
    /// to show.
    pub fn window(&self) -> bool {
        matches!(
            self,
            UpdateState::Available { .. }
                | UpdateState::Building { .. }
                | UpdateState::Ready { .. }
                | UpdateState::Installing
                | UpdateState::Failed {
                    commit: Some(_),
                    ..
                }
        )
    }
}

pub fn initial() -> UpdateState {
    update::cleanup();
    match off_reason() {
        Some(r) => UpdateState::Off(r),
        None => UpdateState::Idle,
    }
}

/// Running straight from someone's `cargo run` / `cargo build` folder: don't replace it.
fn off_reason() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let ours = source_dir().ok();
    let in_target = exe.components().any(|c| c.as_os_str() == "target");
    let in_ours = ours.is_some_and(|d| exe.starts_with(d));
    if in_target && !in_ours {
        return Some(
            "This copy runs from a cargo build folder, so it doesn't update itself. \
             The installed app does."
                .into(),
        );
    }
    if update::current().build == "local" {
        return Some("This build doesn't know its commit, so it can't compare versions.".into());
    }
    None
}

fn source_dir() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow!("LOCALAPPDATA not set"))?;
    Ok(PathBuf::from(base)
        .join(vrcwaypoint::sys::data_name())
        .join("source"))
}

fn log_path() -> Result<PathBuf> {
    Ok(source_dir()?.with_file_name("update-build.log"))
}

/// A command with no console window popping up.
fn quiet(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(program);
    c.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let mut c = quiet("git");
    if let Some(d) = dir {
        c.arg("-C").arg(d);
    }
    let out = c.args(args).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Git isn't installed (or not on PATH)")
        } else {
            anyhow!("running git: {e}")
        }
    })?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "git {} failed: {}",
            args.first().unwrap_or(&""),
            err.lines().last().unwrap_or("").trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// cargo from rustup's default place, else from PATH.
fn cargo() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(home)
            .join(".cargo")
            .join("bin")
            .join("cargo.exe");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("cargo")
}

fn is_commit(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Older copies cloned the source when both branches were in one repo.
fn point_at_repo(dir: &Path) -> Result<()> {
    git(Some(dir), &["remote", "set-url", "origin", &repo_url()]).map(drop)
}

/// The commit this launcher's branch is at on GitHub.
fn remote_head() -> Result<String> {
    let out = git(
        None,
        &[
            "ls-remote",
            &repo_url(),
            &format!("refs/heads/{}", branch()),
        ],
    )
    .context("asking GitHub for the newest version (is Git signed in to GitHub?)")?;
    let id = out.split_whitespace().next().unwrap_or("");
    if !is_commit(id) {
        bail!("GitHub didn't list the {} branch", branch());
    }
    Ok(id.to_owned())
}

/// Background loop: first check right at start, then every few minutes.
pub fn start(store: AppStore) {
    let chosen = store.cfg.peek().updates.from_source;
    FROM_SOURCE.store(chosen.unwrap_or(true), Ordering::SeqCst);
    spawn(async move {
        if chosen.is_none() && can_choose_source() {
            FROM_SOURCE.store(bg(can_build).await, Ordering::SeqCst);
        }
        // the first check runs right at startup, then every few minutes
        let mut first = true;
        loop {
            check(store).await;
            if first {
                first = false;
                // a new version that is ready before the app has opened goes in at once; later it
                // waits for the user's click
                if matches!(*store.update.peek(), UpdateState::Ready { .. })
                    && !*store.booted.peek()
                {
                    install(store);
                }
                startup_done(store);
            }
            tokio::time::sleep(every()).await;
        }
    });
}

/// The app no longer waits for the startup check.
fn startup_done(store: AppStore) {
    FIRST_DONE.store(true, Ordering::SeqCst);
    // wake the views that wait on it
    let mut st = store.update;
    let cur = st.peek().clone();
    st.set(cur);
}

/// The startup update check is over (found nothing, failed, cancelled, or is switched off).
pub fn startup_checked() -> bool {
    FIRST_DONE.load(Ordering::SeqCst)
}

// ---- one update job at a time ----

static LAST_JOB: AtomicU64 = AtomicU64::new(0);
/// Number of the job that may still change something; 0 = none. A job that finds another number
/// here was cancelled or replaced, and stops.
static JOB: AtomicU64 = AtomicU64::new(0);
/// The git or cargo process a source build is waiting for, so Cancel can stop it.
static CHILD: Mutex<Option<Child>> = Mutex::new(None);
/// The user cancelled: nothing is downloaded on its own until the next start or "Update now".
static PAUSED: AtomicBool = AtomicBool::new(false);
/// Seconds until the app restarts into the new version on its own; `None` = it waits for a click.
pub static RESTART_IN: GlobalSignal<Option<u32>> = Signal::global(|| None);
const RESTART_AFTER: u32 = 5;
/// The app's own source folder is used by one build (or changelog) at a time.
static FOLDER: Mutex<()> = Mutex::new(());
/// An update that overtakes itself (new versions keep coming) settles for the last one after this.
const MAX_ROUNDS: u32 = 3;

fn begin_job() -> u64 {
    let id = LAST_JOB.fetch_add(1, Ordering::SeqCst) + 1;
    JOB.store(id, Ordering::SeqCst);
    kill_child();
    id
}

fn stop_job() {
    JOB.store(0, Ordering::SeqCst);
    kill_child();
}

fn live(job: u64) -> bool {
    JOB.load(Ordering::SeqCst) == job
}

fn end_job(job: u64) {
    let _ = JOB.compare_exchange(job, 0, Ordering::SeqCst, Ordering::SeqCst);
}

fn child_slot() -> std::sync::MutexGuard<'static, Option<Child>> {
    CHILD.lock().unwrap_or_else(|e| e.into_inner())
}

fn kill_child() {
    if let Some(c) = child_slot().as_mut() {
        let _ = c.kill();
    }
}

/// The newest version, as found by a check.
#[derive(Clone)]
struct Target {
    commit: Commit,
    /// the signed build to download; `None` = build the source
    release: Option<update::Release>,
}

/// Ask for the newest version (`None` = this is it) and refresh the minimum version.
async fn look(store: AppStore, job: u64) -> Result<Option<Target>, String> {
    let url = store.cfg.peek().server.url.clone();
    let min_version = bg(move || {
        vrcwaypoint::waypoint::min_app_version(&url)
            .ok()
            .filter(|v| update::is_version(v))
    });
    let newest = bg(|| -> Result<(Option<Target>, Option<u64>)> {
        let me = update::current();
        if mode() == Mode::Source {
            let head = remote_head()?;
            let t = (head != me.build).then(|| Target {
                commit: Commit::bare(&head, "Newest version of the source"),
                release: None,
            });
            return Ok((t, None));
        }
        match update::Updater::from_store()?.check(&me)? {
            update::Check::Available(rel) => {
                let m = &rel.manifest;
                let min = m.min_built_at;
                let commit = Commit::bare(&m.build, &format!("Version {}", m.version));
                let release = Some(rel);
                Ok((Some(Target { commit, release }), Some(min)))
            }
            update::Check::UpToDate(m) => Ok((None, Some(m.min_built_at))),
            update::Check::NoBuild => {
                bail!("No signed build has been published for this channel yet.")
            }
        }
    });
    let (min_version, newest) = futures_util::future::join(min_version, newest).await;
    if !live(job) {
        return Err("cancelled".into());
    }
    let (target, min_built_at) = match newest {
        Ok((t, m)) => (Ok(t), m),
        Err(e) => (Err(format!("{e:#}")), None),
    };
    let mut want = store.cfg.peek().updates.clone();
    want.min_version = min_version.unwrap_or(want.min_version);
    want.min_built_at = min_built_at.unwrap_or(want.min_built_at);
    if want != store.cfg.peek().updates {
        let _ = store.update_cfg(|c| {
            c.updates.min_version = want.min_version;
            c.updates.min_built_at = want.min_built_at;
            Ok(())
        });
    }
    target
}

/// This copy is older than the oldest version that may be used: the app stays closed until it is
/// updated. Copies that can't update themselves (run from a build folder) are never locked.
pub fn locked(store: AppStore) -> bool {
    if matches!(*store.update.read(), UpdateState::Off(_)) {
        return false;
    }
    let cfg = store.cfg.read();
    // a source build's time says when it was built here, not how old its code is
    let min_built_at = match mode() {
        Mode::Release => cfg.updates.min_built_at,
        Mode::Source => 0,
    };
    update::too_old(&update::current(), &cfg.updates.min_version, min_built_at)
}

/// Look for a newer version, and get it unless updates are off or the user cancelled.
pub async fn check(store: AppStore) {
    run(store, false).await;
}

/// The user asked for the update: get the newest version now, also when automatic updates are off.
pub fn update_now(store: AppStore) {
    PAUSED.store(false, Ordering::SeqCst);
    spawn(run(store, true));
}

async fn run(store: AppStore, now: bool) {
    let mut st = store.update;
    let was = st.peek().clone();
    if matches!(
        was,
        UpdateState::Off(_) | UpdateState::Building { .. } | UpdateState::Installing
    ) || (!now && JOB.load(Ordering::SeqCst) != 0)
    {
        return;
    }
    let job = begin_job();
    let ready = match &was {
        UpdateState::Ready { commit, .. } => Some(commit.id.clone()),
        _ => None,
    };
    let failed_before = match &was {
        UpdateState::Failed {
            commit: Some(c), ..
        } if !now => Some(c.id.clone()),
        _ => None,
    };
    // something is on screen already: look again without disturbing it
    let quiet = !now && was.window();
    if let (
        true,
        UpdateState::Available { commit }
        | UpdateState::Failed {
            commit: Some(commit),
            ..
        },
    ) = (now, &was)
    {
        st.set(UpdateState::Building {
            commit: commit.clone(),
            pct: 0.0,
        });
    } else if !quiet {
        st.set(UpdateState::Checking);
    }
    let found = look(store, job).await;
    if !live(job) {
        return;
    }
    let mut target = match found {
        Ok(Some(t)) if ready.as_ref() == Some(&t.commit.id) => return end_job(job),
        // the same source won't build any better the second time; a download may
        Ok(Some(t)) if t.release.is_none() && failed_before.as_ref() == Some(&t.commit.id) => {
            return end_job(job)
        }
        Ok(Some(t)) => t,
        Ok(None) => {
            end_job(job);
            if ready.is_none() {
                st.set(UpdateState::UpToDate);
            }
            return;
        }
        // offline / not signed in: shown in Settings, no banner
        Err(error) => {
            end_job(job);
            if !quiet {
                st.set(UpdateState::Failed {
                    commit: None,
                    error,
                });
            }
            return;
        }
    };
    if !now && (!store.cfg.peek().updates.auto || PAUSED.load(Ordering::SeqCst)) {
        end_job(job);
        st.set(UpdateState::Available {
            commit: target.commit,
        });
        return;
    }
    // Getting a version takes a while. When a newer one came out meanwhile, go straight to that
    // one, so a restart always lands on the newest and never on a version in between.
    let in_background = ready.is_some() || failed_before.is_some();
    let mut got = None;
    let mut failed = None;
    for _ in 0..MAX_ROUNDS {
        let id = match prepare(store, job, &target, in_background).await {
            Ok((commit, file)) => {
                let id = commit.id.clone();
                got = Some((commit, file));
                id
            }
            Err(error) => {
                failed = Some((target.commit.clone(), error));
                target.commit.id.clone()
            }
        };
        if !live(job) {
            return;
        }
        match look(store, job).await {
            Ok(Some(t)) if t.commit.id != id => target = t,
            _ => break,
        }
    }
    if !live(job) {
        return;
    }
    end_job(job);
    match (got, failed) {
        (Some((commit, file)), _) => {
            st.set(UpdateState::Ready { commit, file });
            // one that was put off ("Later") stays put off
            if ready.is_none() {
                spawn(restart_soon(store));
            }
        }
        (None, Some((commit, error))) if !in_background => st.set(UpdateState::Failed {
            commit: Some(commit),
            error,
        }),
        _ => {}
    }
}

/// Download or build `target`. Shows progress unless an older version is ready already.
async fn prepare(
    store: AppStore,
    job: u64,
    target: &Target,
    quiet: bool,
) -> Result<(Commit, PathBuf), String> {
    let mut st = store.update;
    let mut commit = target.commit.clone();
    let mut show = move |commit: &Commit, pct: f32| {
        if !quiet && live(job) {
            st.set(UpdateState::Building {
                commit: commit.clone(),
                pct,
            });
        }
    };
    let (tx, mut rx) = futures_channel::mpsc::unbounded::<Msg>();
    let mut pct = 1.0;
    show(&commit, pct);
    let release = target.release.clone();
    let mut known = commit.clone();
    let task = bg(move || match release {
        Some(rel) => download_blocking(&rel, job, &tx).map(|f| (None, f)),
        None => build_blocking(job, &tx).map(|(c, f)| (Some(c), f)),
    });
    let progress = async {
        use futures_util::StreamExt;
        while let Some(msg) = rx.next().await {
            match msg {
                Msg::Commit(c) => known = c,
                Msg::Pct(p) => pct = p,
            }
            show(&known, pct);
        }
    };
    let (res, ()) = futures_util::future::join(task, progress).await;
    match res {
        Ok((built, file)) => {
            if let Some(c) = built {
                commit = c;
            }
            Ok((commit, file))
        }
        Err(e) => Err(format!("{e:#}")),
    }
}

fn download_blocking(
    rel: &update::Release,
    job: u64,
    tx: &futures_channel::mpsc::UnboundedSender<Msg>,
) -> Result<PathBuf> {
    update::Updater::from_store()?.download(rel, &mut |done, total| {
        #[allow(clippy::cast_precision_loss)]
        let part = done as f32 / total.max(1) as f32;
        let _ = tx.unbounded_send(Msg::Pct((part * 90.0).clamp(1.0, 90.0)));
        live(job)
    })
}

/// Count down, then restart into the new version. [`later`] stops it.
async fn restart_soon(store: AppStore) {
    for left in (1..=RESTART_AFTER).rev() {
        *RESTART_IN.write() = Some(left);
        tokio::time::sleep(Duration::from_secs(1)).await;
        // never in the middle of a launch
        while store.busy.peek().is_some() && RESTART_IN.peek().is_some() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if RESTART_IN.peek().is_none() {
            return;
        }
        if !matches!(*store.update.peek(), UpdateState::Ready { .. }) {
            break;
        }
    }
    *RESTART_IN.write() = None;
    install(store);
}

/// Don't restart now; the update stays ready.
pub fn later() {
    *RESTART_IN.write() = None;
}

/// Stop getting the update. It stays available: "Update now" or the next start gets it.
pub fn cancel(store: AppStore) {
    PAUSED.store(true, Ordering::SeqCst);
    put_away(store);
}

/// Stop the running job and drop what it made; the version is only offered from here on.
fn put_away(store: AppStore) {
    let mut st = store.update;
    let next = match st.peek().clone() {
        UpdateState::Building { commit, .. }
        | UpdateState::Ready { commit, .. }
        | UpdateState::Failed {
            commit: Some(commit),
            ..
        } => UpdateState::Available { commit },
        UpdateState::Checking => UpdateState::Idle,
        _ => return,
    };
    stop_job();
    later();
    if let Ok(p) = update::staged_path() {
        let _ = std::fs::remove_file(p);
    }
    st.set(next);
    startup_done(store);
}

/// The "Automatic updates" setting.
pub fn set_auto(store: AppStore, on: bool) {
    if let Err(e) = store.update_cfg(|c| {
        c.updates.auto = on;
        Ok(())
    }) {
        return store.toast(e, true);
    }
    if on {
        PAUSED.store(false, Ordering::SeqCst);
        spawn(check(store));
    } else {
        put_away(store);
    }
}

fn parse_commit(s: &str) -> Option<Commit> {
    let mut p = s.split('\u{1f}');
    let id = p.next()?.to_owned();
    let short = p.next()?.to_owned();
    let subject: String = p.next()?.chars().take(120).collect();
    let author: String = p.next()?.chars().take(60).collect();
    let date = p.next().unwrap_or("").to_owned();
    Some(Commit {
        id,
        short,
        subject,
        author,
        date,
    })
}

/// How far a transfer is (0.0..=1.0: counting, packing, downloading, unpacking), from a line of
/// git's `--progress` output like `Receiving objects:  42% (44/105), 1.20 MiB | 2.00 MiB/s`.
fn parse_git_progress(line: &str) -> Option<f32> {
    let line = line.trim().trim_start_matches("remote:").trim();
    let (name, rest) = line.split_once(':')?;
    let (lo, hi) = match name.trim() {
        "Counting objects" => (0.0, 0.08),
        "Compressing objects" => (0.08, 0.2),
        "Receiving objects" | "Unpacking objects" => (0.2, 0.85),
        "Resolving deltas" => (0.85, 1.0),
        "Updating files" => (0.0, 1.0),
        _ => return None,
    };
    let pct: f32 = rest.split('%').next()?.trim().parse().ok()?;
    Some(lo + (hi - lo) * (pct / 100.0).clamp(0.0, 1.0))
}

/// Call `f` for each line of a stream; git ends progress lines with `\r`, cargo with `\n`.
fn each_line(mut r: impl Read, mut f: impl FnMut(&str)) {
    let mut buf = [0u8; 4096];
    let mut cur: Vec<u8> = Vec::new();
    while let Ok(n) = r.read(&mut buf) {
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if b == b'\r' || b == b'\n' {
                if !cur.is_empty() {
                    f(&String::from_utf8_lossy(&cur));
                    cur.clear();
                }
            } else {
                cur.push(b);
            }
        }
    }
    if !cur.is_empty() {
        f(&String::from_utf8_lossy(&cur));
    }
}

/// Sends progress to the window, at most about 15 times a second.
struct Reporter<'a> {
    tx: &'a futures_channel::mpsc::UnboundedSender<Msg>,
    sent: Option<Instant>,
}

impl Reporter<'_> {
    fn set(&mut self, pct: f32) {
        if self
            .sent
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(70))
        {
            self.sent = Some(Instant::now());
            let _ = self.tx.unbounded_send(Msg::Pct(pct));
        }
    }
}

/// Feed a started program's stderr to `f` line by line, in a way [`cancel`] can interrupt.
/// Returns whether it ended well.
fn watch(mut child: Child, job: u64, f: impl FnMut(&str)) -> Result<bool> {
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("no output"))?;
    *child_slot() = Some(child);
    if !live(job) {
        kill_child();
    }
    each_line(stderr, f);
    let child = child_slot().take();
    let ok = match child {
        Some(mut c) => c.wait()?.success(),
        None => false,
    };
    if !live(job) {
        bail!("cancelled");
    }
    Ok(ok)
}

/// Run git with `--progress` and map its transfer progress onto `lo..hi` of the bar.
fn git_progress(
    dir: Option<&Path>,
    args: &[&str],
    rep: &mut Reporter,
    job: u64,
    lo: f32,
    hi: f32,
) -> Result<()> {
    let mut c = quiet("git");
    if let Some(d) = dir {
        c.arg("-C").arg(d);
    }
    let child = c.args(args).stdout(Stdio::null()).spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Git isn't installed (or not on PATH)")
        } else {
            anyhow!("running git: {e}")
        }
    })?;
    let mut last_err = String::new();
    let ok = watch(child, job, |line| {
        if let Some(done) = parse_git_progress(line) {
            rep.set(lo + (hi - lo) * done);
        } else if line.starts_with("fatal") || line.starts_with("error") {
            last_err = line.trim().to_owned();
        }
    })?;
    if !ok {
        bail!("git {} failed: {}", args.first().unwrap_or(&""), last_err);
    }
    rep.set(hi);
    Ok(())
}

/// Put our source copy on the newest commit, build it, stage the exe next to the running one.
fn build_blocking(
    job: u64,
    tx: &futures_channel::mpsc::UnboundedSender<Msg>,
) -> Result<(Commit, PathBuf)> {
    // a cancelled build may still be letting go of the source folder
    let _one_at_a_time = FOLDER.lock().unwrap_or_else(|e| e.into_inner());
    if !live(job) {
        bail!("cancelled");
    }
    let mut rep = Reporter { tx, sent: None };
    let dir = source_dir()?;
    // only the newest version is downloaded (depth 1), not the commits that led to it
    let newest = if !dir.join(".git").is_dir() {
        std::fs::create_dir_all(dir.parent().unwrap_or(&dir))?;
        let d = dir.to_string_lossy().into_owned();
        git_progress(
            None,
            &[
                "clone",
                "--progress",
                "--depth",
                "1",
                "--branch",
                branch(),
                "--single-branch",
                &repo_url(),
                &d,
            ],
            &mut rep,
            job,
            2.0,
            12.0,
        )?;
        "HEAD"
    } else {
        point_at_repo(&dir)?;
        git_progress(
            Some(&dir),
            &["fetch", "--progress", "--depth", "1", "origin", branch()],
            &mut rep,
            job,
            2.0,
            12.0,
        )?;
        "FETCH_HEAD"
    };
    // what was just downloaded, which may be newer than what the check saw
    let head = git(Some(&dir), &["rev-parse", newest])?;
    if !is_commit(&head) {
        bail!("couldn't read the new commit");
    }
    let head = head.as_str();
    // this folder belongs to the app: put it exactly on the new commit
    git(Some(&dir), &["checkout", "--force", "--detach", head])?;
    git(Some(&dir), &["clean", "-fd", "--exclude=target"])?;
    let meta = git(
        Some(&dir),
        &[
            "log",
            "-1",
            "--date=format:%b %-d, %Y",
            "--format=%H%x1f%h%x1f%s%x1f%an",
            head,
        ],
    )?;
    let date = git(
        Some(&dir),
        &[
            "log",
            "-1",
            "--date=format:%b %-d, %Y",
            "--format=%cd",
            head,
        ],
    )
    .unwrap_or_default();
    let line = format!("{meta}\u{1f}{date}");
    let commit = parse_commit(&line).ok_or_else(|| anyhow!("couldn't read the new commit"))?;
    let _ = tx.unbounded_send(Msg::Commit(commit.clone()));

    rep.set(14.0);
    let total = expected_crates(&dir);
    let log = log_path()?;
    let mut logf =
        std::fs::File::create(&log).with_context(|| format!("can't write {}", log.display()))?;
    // -v makes cargo also list the crates that are already built ("Fresh"), so every unit counts
    // and an incremental build fills the bar as truthfully as a full one
    let child = quiet(cargo())
        .args([
            "build",
            "--release",
            "--locked",
            "-v",
            "-p",
            "vrcwaypoint-desktop",
            "--color",
            "never",
        ])
        .current_dir(&dir)
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env_remove("WAYPOINT_BUILD")
        .env_remove("WAYPOINT_BUILT_AT")
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("Rust (cargo) isn't installed; get it from rustup.rs")
            } else {
                anyhow!("starting cargo: {e}")
            }
        })?;
    let mut first_error = String::new();
    let mut done = 0u32;
    let ok = watch(child, job, |line| {
        let t = line.trim();
        // the long `Running rustc ...` lines stay out of the log
        if !t.starts_with("Running ") {
            let _ = writeln!(logf, "{line}");
        }
        if t.starts_with("Compiling ") || t.starts_with("Fresh ") {
            done += 1;
            // a build that has more to do than last time: stretch the goal, never run past it
            let goal = total.max(done + 2);
            let frac = (f64::from(done) / f64::from(goal)).min(0.985);
            #[allow(clippy::cast_possible_truncation)]
            rep.set(14.0 + (frac * 82.0) as f32);
        } else if t.starts_with("error") && first_error.is_empty() {
            first_error = t.chars().take(160).collect();
        }
    })?;
    if !ok {
        bail!(
            "the build failed{}",
            if first_error.is_empty() {
                String::new()
            } else {
                format!(": {first_error}")
            }
        );
    }

    remember_crates(done);
    rep.set(97.0);
    let built = dir.join("target").join("release").join("vrc-waypoint.exe");
    let part = update::part_path()?;
    std::fs::copy(&built, &part)
        .with_context(|| format!("copying the new version to {}", part.display()))?;
    if !live(job) {
        let _ = std::fs::remove_file(&part);
        bail!("cancelled");
    }
    Ok((commit, update::stage(&part)?))
}

fn count_file() -> Result<PathBuf> {
    Ok(source_dir()?.with_file_name("update-build.count"))
}

/// How many crates a build compiles: what the last full build did, else a guess from Cargo.lock.
fn expected_crates(dir: &Path) -> u32 {
    let last = count_file()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| t.trim().parse::<u32>().ok())
        .filter(|n| *n > 0);
    if let Some(n) = last {
        return n;
    }
    let locked = std::fs::read_to_string(dir.join("Cargo.lock"))
        .map(|t| t.matches("[[package]]").count())
        .unwrap_or(0);
    u32::try_from(locked).unwrap_or(0).max(50)
}

/// Remember the size of a build, but only a big one (an incremental build compiles few crates).
fn remember_crates(done: u32) {
    if done < 40 {
        return;
    }
    if let Ok(p) = count_file() {
        let _ = std::fs::write(p, done.to_string());
    }
}

/// Swap the exe and start the new one.
pub fn install(store: AppStore) {
    let UpdateState::Ready { file, .. } = store.update.peek().clone() else {
        return;
    };
    // a newer version that was still on its way is picked up after the restart
    stop_job();
    let mut st = store.update;
    st.set(UpdateState::Installing);
    let hidden = !dioxus::desktop::window().is_visible();
    match update::hand_over(&file, hidden) {
        Ok(()) => std::process::exit(0),
        Err(e) => {
            st.set(UpdateState::Failed {
                commit: None,
                error: format!("{e:#}"),
            });
            store.toast(format!("Couldn't install the update: {e:#}"), true);
        }
    }
}

/// What changed on GitHub since build `from` (`""` = unknown: only the running build's change).
pub fn changes_since(from: &str) -> Result<update::Changes> {
    let to = update::current().build;
    if mode() == Mode::Release {
        return update::Updater::from_store()?.changes(from, to);
    }
    // no token in source mode: ask Git, which is signed in. The folder holds only the newest
    // version, so the messages of the last hundred are fetched first.
    let _one_at_a_time = FOLDER.lock().unwrap_or_else(|e| e.into_inner());
    let dir = source_dir()?;
    point_at_repo(&dir)?;
    git(Some(&dir), &["fetch", "--depth", "100", "origin", branch()])?;
    let range = format!("{from}..{to}");
    let count = is_commit(from)
        .then(|| git(Some(&dir), &["rev-list", "--no-merges", "--count", &range]).ok())
        .flatten()
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|n| *n > 0);
    let (what, n) = match count {
        Some(n) => (range.as_str(), n.min(update::MAX_CHANGES)),
        None => (to, 1),
    };
    let log = git(
        Some(&dir),
        &[
            "log",
            "--no-merges", // releases reach main through a merge commit
            "-n",
            &n.to_string(),
            "--format=%cI%x1f%B%x1e",
            what,
        ],
    )?;
    Ok(update::Changes {
        list: parse_log(&log),
        total: count.unwrap_or(1),
    })
}

fn parse_log(log: &str) -> Vec<update::Change> {
    log.split('\u{1e}')
        .filter_map(|e| e.trim().split_once('\u{1f}'))
        .map(|(date, message)| update::parse_change(message, date))
        .collect()
}

/// Open one of our own fixed links in the default browser (never a link from VRChat data).
pub fn open_url(url: &'static str) {
    let _ = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
}

/// Like `open_url`, for a link built at run time from our own server address (the policy pages).
pub fn open_url_string(url: String) {
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1") {
        return;
    }
    let _ = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url.as_str()])
        .spawn();
}

/// Percent-encode for a URL query (everything but unreserved characters).
fn url_encode(s: &str) -> String {
    let mut o = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Take personal paths out of text that goes into a public-looking report.
fn scrub(s: &str) -> String {
    let mut out = s.to_owned();
    for var in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
        if let Some(v) = std::env::var_os(var) {
            let v = v.to_string_lossy().into_owned();
            if v.len() > 3 {
                out = out.replace(&v, &format!("%{var}%"));
                out = out.replace(&v.replace('\\', "/"), &format!("%{var}%"));
            }
        }
    }
    out
}

fn tool_version(program: &str) -> String {
    let mut c = if program == "cargo" {
        quiet(cargo())
    } else {
        quiet(program)
    };
    c.arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "not found".into())
}

/// The text of a pre-filled bug report for a failed update.
fn issue_body(commit: Option<&Commit>, error: &str) -> String {
    let me = update::current();
    let mut b = String::new();
    b.push_str("**What happened**\nThe automatic update failed to build.\n\n");
    b.push_str("**Error**\n```\n");
    b.push_str(&scrub(error));
    b.push_str("\n```\n\n**Versions**\n");
    b.push_str(&format!(
        "- App: {} (commit {})\n",
        me.version,
        if me.is_local() { "unknown" } else { &me.build }
    ));
    if let Some(c) = commit {
        b.push_str(&format!(
            "- Update target: {} {:?} by {}",
            c.id, c.subject, c.author
        ));
        if !c.date.is_empty() {
            b.push_str(&format!(", {}", c.date));
        }
        b.push('\n');
    }
    b.push_str(&format!(
        "- OS: {} {}\n- Git: {}\n- Rust: {}\n\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
        tool_version("git"),
        tool_version("cargo"),
    ));
    if let Some(tail) = log_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
    {
        let lines: Vec<&str> = tail.lines().collect();
        let from = lines.len().saturating_sub(25);
        let mut t = scrub(&lines[from..].join("\n"));
        if t.len() > 3000 {
            let mut cut = t.len() - 3000;
            while !t.is_char_boundary(cut) {
                cut += 1;
            }
            t = t[cut..].to_owned();
        }
        b.push_str("**End of the build log**\n```\n");
        b.push_str(&t);
        b.push_str("\n```\n");
    }
    b
}

/// Open a new GitHub issue in the browser with the failure details filled in. Nothing is sent
/// until the user presses "Submit" on GitHub. Paths from this PC are replaced by variables.
pub fn report_issue(commit: Option<Commit>, error: String) {
    std::thread::spawn(move || {
        let short = commit.as_ref().map_or("unknown", |c| c.short.as_str());
        let title = format!("Update build failed ({short})");
        let url = format!(
            "https://github.com/RezzyOwO/vrc-waypoint/issues/new?title={}&body={}",
            url_encode(&title),
            url_encode(&issue_body(commit.as_ref(), &error)),
        );
        let _ = Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", &url])
            .spawn();
    });
}

/// Open the build log in Notepad.
pub fn open_log() {
    if let Ok(p) = log_path() {
        let _ = Command::new("notepad.exe").arg(p).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_main_launcher_only_takes_signed_builds() {
        for (dev, on) in [(false, false), (false, true), (true, false), (true, true)] {
            assert_eq!(mode_from(Some("source"), dev, on), Mode::Source);
            assert_eq!(mode_from(Some("release"), dev, on), Mode::Release);
            for v in [None, Some(""), Some("1"), Some("SOURCE ")] {
                // the switch counts in the dev launcher only: users always get signed builds
                let want = if dev && on {
                    Mode::Source
                } else {
                    Mode::Release
                };
                assert_eq!(mode_from(v, dev, on), want);
            }
        }
    }

    #[test]
    fn a_cancelled_or_replaced_job_stops() {
        let a = begin_job();
        assert!(live(a));
        let b = begin_job();
        assert!(!live(a) && live(b));
        // the old job ending must not end the new one
        end_job(a);
        assert!(live(b));

        // cancelling ends a program that would run for a long time
        #[cfg(unix)]
        {
            let started = Instant::now();
            let child = quiet("sleep").arg("30").spawn().unwrap();
            let t = std::thread::spawn(move || watch(child, b, |_| {}));
            std::thread::sleep(Duration::from_millis(200));
            stop_job();
            assert!(t.join().unwrap().is_err());
            assert!(started.elapsed() < Duration::from_secs(10));
        }
        stop_job();
        assert!(!live(b));
    }

    #[test]
    fn git_log_becomes_changes() {
        let l = parse_log(
            "2026-12-21T10:00:00Z\u{1f}One (#2)\n\n- a\n\u{1e}\n2026-12-20T10:00:00Z\u{1f}Two\n\u{1e}",
        );
        assert_eq!(l.len(), 2);
        assert_eq!(
            (l[0].title.as_str(), l[0].date.as_str()),
            ("One", "2026-12-21")
        );
        assert_eq!(l[0].points, ["a"]);
        assert_eq!(l[1].title, "Two");
    }

    #[test]
    fn commit_line_parses() {
        let c = parse_commit("aaaa\u{1f}aaa\u{1f}Fix toast\u{1f}Rezzy\u{1f}Dec 17, 2026").unwrap();
        assert_eq!(c.subject, "Fix toast");
        assert_eq!(c.date, "Dec 17, 2026");
        assert!(parse_commit("broken").is_none());
    }

    #[test]
    fn git_progress_lines_parse() {
        let at = |line| parse_git_progress(line).unwrap();
        let receiving = at("Receiving objects:  50% (50/100), 1.20 MiB | 2.00 MiB/s");
        assert!((receiving - 0.525).abs() < 1e-4);
        assert!((at("remote: Counting objects: 100% (7/7), done.") - 0.08).abs() < 1e-4);
        let deltas = at("Resolving deltas: 100% (3/3), completed with 2 local objects.");
        assert!((deltas - 1.0).abs() < 1e-4);
        assert!(parse_git_progress("From https://github.com/x/y").is_none());
        assert!(parse_git_progress("remote: Enumerating objects: 7, done.").is_none());
    }

    #[test]
    fn lines_split_on_cr_and_lf() {
        let mut got = Vec::new();
        each_line("a\rb\r\nc\n\nd".as_bytes(), |l| got.push(l.to_owned()));
        assert_eq!(got, ["a", "b", "c", "d"]);
    }

    #[test]
    fn url_encoding_is_strict() {
        assert_eq!(url_encode("a b&c\n"), "a%20b%26c%0A");
        assert_eq!(url_encode("é"), "%C3%A9");
        assert_eq!(url_encode("A-z_0.9~"), "A-z_0.9~");
    }

    #[test]
    fn commit_ids_are_strict() {
        assert!(is_commit(&"a".repeat(40)));
        assert!(!is_commit("abc"));
        assert!(!is_commit(&"g".repeat(40)));
    }
}
