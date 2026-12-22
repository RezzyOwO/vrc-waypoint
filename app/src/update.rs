//! Self-updater: installs the newest signed build from GitHub.
//!
//! Trust chain: CI signs `manifest.json` with the Ed25519 key in the `UPDATE_SIGNING_KEY`
//! secret; the public half is compiled in below. The manifest names the exe's SHA-256, so a
//! downloaded exe is installed only if it matches a manifest signed by that key. A manifest
//! older than the running build is ignored (no downgrades).
//!
//! A public repo needs no token. A private repo needs a GitHub token (fine-grained, read-only,
//! this repo only). It lives in Windows Credential Manager and is sent only to api.github.com;
//! downloads that GitHub redirects to its file host go there without it.
//!
//! Each launcher has its own repo: the main launcher reads the public one, the dev launcher the
//! private one that holds `develop`.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The public GitHub repo: `main` and the builds for every user.
const PUBLIC_REPO: &str = "RezzyOwO/vrc-waypoint";
/// The private GitHub repo: `develop` and the builds for the dev launcher.
const DEV_REPO: &str = "RezzyOwO/vrc-waypoint-dev";

fn repo_for(dev: bool) -> &'static str {
    if dev {
        DEV_REPO
    } else {
        PUBLIC_REPO
    }
}

/// The GitHub repo this launcher's updates come from.
pub fn repo() -> &'static str {
    repo_for(crate::sys::is_dev())
}

/// The release tag CI keeps pointing at the newest develop build (the dev launcher's updates).
pub const DEV_TAG: &str = "dev";
/// The channel of the `main` builds (the main launcher's updates, for every user). Each one is a
/// release of its own, tagged `v<version>`.
pub const STABLE_CHANNEL: &str = "stable";

fn channel_for(dev: bool) -> &'static str {
    if dev {
        DEV_TAG
    } else {
        STABLE_CHANNEL
    }
}

/// Where GitHub's API has the release this launcher updates from: the one marked "Latest", or the
/// rolling `dev` one.
fn release_path(dev: bool) -> String {
    let repo = repo_for(dev);
    if dev {
        format!("/repos/{repo}/releases/tags/{DEV_TAG}")
    } else {
        format!("/repos/{repo}/releases/latest")
    }
}

/// Public halves of the update signing keys (Ed25519, base64 of the 32 raw bytes). An update counts
/// when any of them signed it. The first is the one in use; a second is the spare whose private half
/// stays offline, for when the first is lost or stolen (`vrcwaypoint release new-key`).
pub const PUBLIC_KEYS: &[&str] = &["D9l21mfhWnISa/zk7s86uE5PbS9iaJkz59up2hOmtaU="];
pub const EXE_NAME: &str = "vrc-waypoint.exe";
pub const MANIFEST_NAME: &str = "manifest.json";
pub const SIG_NAME: &str = "manifest.json.sig";

const API: &str = "https://api.github.com";
const TOKEN_USER: &str = "github-update-token";
const MAX_EXE: u64 = 96 << 20;
/// Hosts GitHub redirects release downloads to.
const DOWNLOAD_HOSTS: [&str; 3] = [
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

/// What this exe is. CI sets `WAYPOINT_BUILD` (commit) and `WAYPOINT_BUILT_AT` (unix time).
#[derive(Clone, Debug)]
pub struct BuildInfo {
    pub version: &'static str,
    pub build: &'static str,
    pub built_at: u64,
}

impl BuildInfo {
    /// A build made on someone's PC, not by CI.
    pub fn is_local(&self) -> bool {
        self.build == "local"
    }
    pub fn short(&self) -> &str {
        &self.build[..self.build.len().min(7)]
    }
}

pub fn current() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        build: option_env!("WAYPOINT_BUILD").unwrap_or("local"),
        built_at: option_env!("WAYPOINT_BUILT_AT")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub channel: String,
    pub version: String,
    pub build: String,
    pub built_at: u64,
    /// Builds older than this (unix time) must update before they can be used again. 0 = none.
    /// Set by publishing with "Force everyone to update"; later builds carry it on.
    #[serde(default)]
    pub min_built_at: u64,
    pub exe: AssetInfo,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AssetInfo {
    pub name: String,
    pub sha256: String,
    pub size: u64,
}

impl Manifest {
    pub fn short(&self) -> &str {
        &self.build[..self.build.len().min(7)]
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn key_bytes(b64: &str) -> Result<[u8; 32]> {
    B64.decode(b64.trim())
        .ok()
        .and_then(|v| <[u8; 32]>::try_from(v).ok())
        .ok_or_else(|| anyhow!("key must be 32 bytes, base64"))
}

/// Check `sig_b64` over the exact manifest bytes against each of `public_b64`, then parse them.
pub fn verify_manifest(bytes: &[u8], sig_b64: &str, public_b64: &[&str]) -> Result<Manifest> {
    let keys = public_b64
        .iter()
        .map(|k| VerifyingKey::from_bytes(&key_bytes(k)?).context("bad public key"))
        .collect::<Result<Vec<_>>>()?;
    let sig = B64
        .decode(sig_b64.trim())
        .ok()
        .and_then(|v| <[u8; 64]>::try_from(v).ok())
        .map(|b| Signature::from_bytes(&b))
        .ok_or_else(|| anyhow!("update signature is malformed"))?;
    if !keys.iter().any(|k| k.verify_strict(bytes, &sig).is_ok()) {
        bail!("update signature does not match; not installing it");
    }
    let m: Manifest = serde_json::from_slice(bytes).context("update manifest is damaged")?;
    if m.exe.name != EXE_NAME || m.exe.sha256.len() != 64 || m.exe.size > MAX_EXE {
        bail!("update manifest is invalid");
    }
    Ok(m)
}

/// For CI: sign manifest bytes with the private key (base64 of the 32-byte seed).
pub fn sign_manifest(bytes: &[u8], secret_b64: &str) -> Result<String> {
    let key = SigningKey::from_bytes(&key_bytes(secret_b64)?);
    Ok(B64.encode(key.sign(bytes).to_bytes()))
}

/// A new private key (base64), made on this PC.
pub fn new_secret() -> Result<String> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| anyhow!("no random numbers available: {e}"))?;
    Ok(B64.encode(seed))
}

/// Public key (base64) for a private key, to check CI has the right secret.
pub fn public_of(secret_b64: &str) -> Result<String> {
    let key = SigningKey::from_bytes(&key_bytes(secret_b64)?);
    Ok(B64.encode(key.verifying_key().to_bytes()))
}

/// Does `m` replace the running build?
pub fn is_newer(m: &Manifest, me: &BuildInfo) -> bool {
    m.build != me.build && m.built_at >= me.built_at
}

/// The number of the test builds before the first release, 2026.0.1. It sorts above that release, so a
/// server that still asks for it as the minimum would lock everyone out.
const PRE_RELEASE_VERSION: &str = "2026.1.0-alpha.1";

/// `YYYY.R.P` with an optional `-alpha.1` style tail, in an order that sorts like SemVer: a
/// pre-release comes before its release, and numbers in the tail compare as numbers.
/// `None` when the text is not such a version.
#[allow(clippy::type_complexity)]
fn version_key(v: &str) -> Option<([u64; 3], bool, Vec<(bool, u64, &str)>)> {
    let v = v.trim();
    let v = v.split_once('+').map_or(v, |(a, _)| a);
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let nums = core
        .split('.')
        .map(|n| n.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    let nums = <[u64; 3]>::try_from(nums).ok()?;
    let tail = match pre {
        Some(p) if p.split('.').any(str::is_empty) => return None,
        Some(p) => p
            .split('.')
            .map(|x| match x.parse::<u64>() {
                Ok(n) => (false, n, ""),
                Err(_) => (true, 0, x),
            })
            .collect(),
        None => Vec::new(),
    };
    Some((nums, pre.is_none(), tail))
}

pub fn is_version(v: &str) -> bool {
    version_key(v).is_some()
}

/// Is the running copy too old to be used? `min_version` comes from the Waypoint server,
/// `min_built_at` from the signed manifest. A value that can't be read never locks anyone out.
pub fn too_old(me: &BuildInfo, min_version: &str, min_built_at: u64) -> bool {
    let by_version = match (version_key(me.version), version_key(min_version)) {
        (Some(mine), Some(min)) => min_version.trim() != PRE_RELEASE_VERSION && mine < min,
        _ => false,
    };
    by_version || me.built_at < min_built_at
}

/// A GitHub token is only letters, digits and `_` (classic `ghp_…` or fine-grained `github_pat_…`).
pub fn token_looks_valid(t: &str) -> bool {
    (t.starts_with("github_pat_") || t.starts_with("ghp_"))
        && (20..=255).contains(&t.len())
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub mod token {
    use super::*;
    use crate::vrcapi::store::entry_for;

    pub fn load() -> Result<Option<String>> {
        match entry_for(TOKEN_USER)?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("Credential Manager: {e}")),
        }
    }

    pub fn save(t: &str) -> Result<()> {
        let t = t.trim();
        if !token_looks_valid(t) {
            bail!("that doesn't look like a GitHub token (it starts with github_pat_)");
        }
        entry_for(TOKEN_USER)?
            .set_password(t)
            .map_err(|e| anyhow!("Credential Manager: {e}"))
    }

    pub fn is_set() -> bool {
        matches!(load(), Ok(Some(_)))
    }

    pub fn delete() -> Result<()> {
        match entry_for(TOKEN_USER)?.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow!("Credential Manager: {e}")),
        }
    }
}

/// A dev build that is ready to download.
#[derive(Clone, Debug)]
pub struct Release {
    pub manifest: Manifest,
    exe_asset: u64,
}

#[derive(Clone, Debug)]
pub enum Check {
    UpToDate(Manifest),
    Available(Release),
    /// No dev build is published right now.
    NoBuild,
}

pub struct Updater {
    agent: ureq::Agent,
    token: Option<String>,
}

impl Updater {
    pub fn new(token: Option<String>) -> Updater {
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .user_agent(concat!("VRCWaypoint-updater/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_body(Some(Duration::from_secs(300)))
            .max_redirects(0)
            .build()
            .into();
        Updater { agent, token }
    }

    /// With the token from Credential Manager, if there is one.
    pub fn from_store() -> Result<Updater> {
        Ok(Updater::new(token::load()?))
    }

    fn api(&self, path: &str, accept: &str) -> Result<ureq::http::Response<ureq::Body>> {
        let mut req = self
            .agent
            .get(format!("{API}{path}"))
            .header("Accept", accept)
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(t) = &self.token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        req.call().context("contacting GitHub")
    }

    /// Bytes of a release asset, following GitHub's redirect without the token.
    /// `progress(done, total)` is called as the bytes arrive (total is 0 if unknown); when it
    /// returns `false` the download stops.
    fn asset(
        &self,
        id: u64,
        limit: u64,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<Vec<u8>> {
        let resp = self.api(
            &format!("/repos/{}/releases/assets/{id}", repo()),
            "application/octet-stream",
        )?;
        let mut resp = if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get("location")
                .and_then(|h| h.to_str().ok())
                .filter(|l| allowed_download(l))
                .ok_or_else(|| anyhow!("GitHub sent an unexpected download address"))?
                .to_owned();
            self.agent
                .get(&loc)
                .call()
                .context("downloading the update")?
        } else {
            resp
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            bail!("download failed (HTTP {status})");
        }
        let total = resp
            .headers()
            .get("content-length")
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let mut reader = resp.body_mut().with_config().limit(limit).reader();
        let mut data = Vec::with_capacity(usize::try_from(total.min(limit)).unwrap_or(0));
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = std::io::Read::read(&mut reader, &mut buf).context("downloading the update")?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if !progress(data.len() as u64, total) {
                bail!("cancelled");
            }
        }
        Ok(data)
    }

    pub fn check(&self, me: &BuildInfo) -> Result<Check> {
        let mut resp = self.api(
            &release_path(crate::sys::is_dev()),
            "application/vnd.github+json",
        )?;
        match resp.status().as_u16() {
            200 => {}
            // a private repo answers 404 to callers it won't let in
            404 if self.token.is_none() => {
                bail!("{NOT_FOUND}")
            }
            404 => return Ok(Check::NoBuild),
            401 => bail!("GitHub rejected the token; it may have expired"),
            403 => bail!("the token can't read this repo, or GitHub is rate limiting"),
            s => bail!("GitHub answered HTTP {s}"),
        }
        let rel: Value = resp
            .body_mut()
            .read_json()
            .context("reading GitHub's reply")?;
        let id_of = |name: &str| {
            rel["assets"].as_array().and_then(|a| {
                a.iter()
                    .find(|x| x["name"].as_str() == Some(name))
                    .and_then(|x| x["id"].as_u64())
            })
        };
        let (Some(man), Some(sig), Some(exe)) =
            (id_of(MANIFEST_NAME), id_of(SIG_NAME), id_of(EXE_NAME))
        else {
            return Ok(Check::NoBuild); // CI is still uploading
        };
        let bytes = self.asset(man, 64 << 10, &mut |_, _| true)?;
        let sig = self.asset(sig, 1 << 10, &mut |_, _| true)?;
        let manifest = verify_manifest(&bytes, &String::from_utf8_lossy(&sig), PUBLIC_KEYS)?;
        if manifest.channel != channel_for(crate::sys::is_dev()) {
            bail!("update manifest is for another channel");
        }
        Ok(if is_newer(&manifest, me) {
            Check::Available(Release {
                manifest,
                exe_asset: exe,
            })
        } else {
            Check::UpToDate(manifest)
        })
    }

    /// Download and verify the exe next to the running one; returns the `.new` file. Stops, and
    /// leaves an earlier `.new` file alone, once `progress` returns `false`.
    pub fn download(
        &self,
        rel: &Release,
        progress: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<PathBuf> {
        let data = self.asset(rel.exe_asset, MAX_EXE, progress)?;
        let want = &rel.manifest.exe;
        if data.len() as u64 != want.size || sha256_hex(&data) != want.sha256 {
            bail!("the download is damaged (checksum mismatch); try again");
        }
        let part = part_path()?;
        let mut f = std::fs::File::create(&part)
            .with_context(|| format!("can't write {}", part.display()))?;
        f.write_all(&data)?;
        f.sync_all()?;
        drop(f);
        if !progress(want.size, want.size) {
            let _ = std::fs::remove_file(&part);
            bail!("cancelled");
        }
        stage(&part)
    }
}

/// One entry of the "What's new" window.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub title: String,
    /// The first few points of the description, as plain text.
    pub points: Vec<String>,
    /// ISO date, like `2026-12-21`
    pub date: String,
}

/// What came with an update, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Changes {
    pub list: Vec<Change>,
    /// How many there are in all (the list is cut at [`MAX_CHANGES`]).
    pub total: usize,
}

pub const MAX_CHANGES: usize = 30;
const MAX_POINTS: usize = 3;
/// A release on main is one commit for everything in it, so it may list more.
const MAX_RELEASE_POINTS: usize = 20;

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let cut: String = s.chars().take(max).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
    format!("{}\u{2026}", cut.trim_end_matches([',', '.', ';', ':']))
}

/// Turn a commit message into a [`Change`]: the title without its pull request number, and the
/// first points of the text without Markdown, comments and trailers.
pub fn parse_change(message: &str, date: &str) -> Change {
    let mut lines = message.lines();
    let title = lines.next().unwrap_or("").trim();
    let title = match title.rsplit_once(" (#") {
        Some((t, n)) if n.trim_end_matches(')').bytes().all(|b| b.is_ascii_digit()) => t,
        _ => title,
    };
    let release = message.lines().any(|l| l.starts_with("Release-Of: "));
    let max_points = if release {
        MAX_RELEASE_POINTS
    } else {
        MAX_POINTS
    };
    let mut section = ""; // "New", "Fixed", ... in a release
    let mut points: Vec<String> = Vec::new();
    let mut open = false; // the last point goes on in the next line
    let mut quote = false;
    for raw in lines {
        let l = raw.trim();
        if l.starts_with("```") {
            quote = !quote;
        }
        if let Some(s) = l.strip_prefix("## ").filter(|_| release && !quote) {
            section = s.trim();
        }
        let trailer = l.split_once(": ").is_some_and(|(k, _)| {
            k.contains('-') && k.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
        });
        if quote
            || trailer
            || l.is_empty()
            || l.starts_with(['#', '<', '>', '|', '_', '`'])
            || l.starts_with("---")
            || l.starts_with("- [")
        {
            open = false;
            continue;
        }
        let item = l.strip_prefix("- ").or_else(|| l.strip_prefix("* "));
        let text = item.unwrap_or(l).replace("**", "").replace('`', "");
        match points.last_mut() {
            Some(p) if open && item.is_none() => {
                p.push(' ');
                p.push_str(&text);
            }
            _ => {
                if points.len() == max_points {
                    break;
                }
                points.push(if section.is_empty() {
                    text
                } else {
                    format!("{section}: {text}")
                });
            }
        }
        open = true;
    }
    Change {
        title: clip(title, 120),
        points: points.iter().map(|p| clip(p, 180)).collect(),
        date: date.chars().take(10).collect(),
    }
}

impl Updater {
    /// The commits on GitHub after `from` up to `to`; only `to` itself when `from` is unknown.
    pub fn changes(&self, from: &str, to: &str) -> Result<Changes> {
        let hex = |s: &str| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
        if !hex(to) {
            bail!("this build doesn't know its commit");
        }
        let get = |path: String| -> Result<Option<Value>> {
            let mut r = self.api(&path, "application/vnd.github+json")?;
            match r.status().as_u16() {
                200 => Ok(Some(
                    r.body_mut().read_json().context("reading GitHub's reply")?,
                )),
                404 => Ok(None),
                s => bail!("GitHub answered HTTP {s}"),
            }
        };
        let entry = |c: &Value| {
            parse_change(
                c["commit"]["message"].as_str().unwrap_or(""),
                c["commit"]["committer"]["date"].as_str().unwrap_or(""),
            )
        };
        // releases reach main through a merge commit, which says nothing to users
        let merge = |c: &Value| c["parents"].as_array().is_some_and(|p| p.len() > 1);
        if hex(from) {
            // `from` may be gone from the repo (history rewritten): then only the newest is shown.
            // A comparison lists the oldest first, 100 to a page, so the newest are on the last.
            let page = |n: usize| {
                get(format!(
                    "/repos/{}/compare/{from}...{to}?per_page=100&page={n}",
                    repo()
                ))
            };
            if let Some(v) = page(1)? {
                let total = v["total_commits"].as_u64().unwrap_or(0);
                let total = usize::try_from(total).unwrap_or(0);
                let last = total.div_ceil(100);
                let v = if last > 1 {
                    page(last)?.unwrap_or(v)
                } else {
                    v
                };
                let commits = v["commits"].as_array().map_or(&[][..], Vec::as_slice);
                let merges = commits.iter().filter(|c| merge(c)).count();
                let list: Vec<Change> = commits
                    .iter()
                    .rev()
                    .filter(|c| !merge(c))
                    .take(MAX_CHANGES)
                    .map(entry)
                    .collect();
                if !list.is_empty() {
                    return Ok(Changes {
                        list,
                        total: total.saturating_sub(merges),
                    });
                }
            }
        }
        let one = |id: &str| {
            get(format!("/repos/{}/commits/{id}", repo()))?
                .ok_or_else(|| anyhow!("GitHub doesn't show this version's changes"))
        };
        let mut c = one(to)?;
        if merge(&c) {
            // the release itself is the last parent
            let release = c["parents"]
                .as_array()
                .and_then(|p| p.last())
                .and_then(|p| p["sha"].as_str())
                .filter(|s| hex(s))
                .map(str::to_owned);
            if let Some(id) = release {
                c = one(&id)?;
            }
        }
        Ok(Changes {
            list: vec![entry(&c)],
            total: 1,
        })
    }
}

fn allowed_download(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|r| r.split(['/', '?']).next())
        .is_some_and(|host| DOWNLOAD_HOSTS.contains(&host))
}

/// Where a new exe waits next to the running one until it is swapped in.
pub fn staged_path() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_extension("exe.new"))
}

/// GitHub shows us no release: none is published, or the repo is private and wants a token.
pub const NOT_FOUND: &str = "no update found on GitHub; please try again later";

/// Where a new exe is written before it is complete.
pub fn part_path() -> Result<PathBuf> {
    Ok(std::env::current_exe()?.with_extension("exe.part"))
}

/// Make a complete [`part_path`] file the one that gets installed, replacing an older one.
pub fn stage(part: &Path) -> Result<PathBuf> {
    let new = staged_path()?;
    std::fs::rename(part, &new).with_context(|| format!("can't write {}", new.display()))?;
    Ok(new)
}

fn old_path(exe: &Path) -> PathBuf {
    exe.with_extension("exe.old")
}

/// Argument that tells a freshly built exe to install itself over the old one.
pub const APPLY_ARG: &str = "--apply-update";
/// Argument that starts the app in the tray, without its window.
pub const TRAY_ARG: &str = "--tray";

/// Hand over to the staged exe: it waits until this process has exited, copies itself over
/// the running exe and starts it. Windows won't let a running exe be replaced directly, so
/// the caller must exit right after this returns Ok.
///
/// `hidden`: the window is closed to the tray, and the new version starts there too.
pub fn hand_over(new: &Path, hidden: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(new)
        .arg(APPLY_ARG)
        .arg(&exe)
        .args(hidden.then_some(TRAY_ARG))
        .spawn()
        .with_context(|| format!("starting {}", new.display()))?;
    Ok(())
}

/// Run first thing in `main`. When started with [`APPLY_ARG`], replace the old exe with this
/// one, start it and return `true` (the caller then exits). Only an exe with our name in our
/// own folder is ever replaced.
pub fn apply_if_asked() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(APPLY_ARG)) {
        return false;
    }
    let (Some(target), Ok(me)) = (args.next().map(PathBuf::from), std::env::current_exe()) else {
        return true;
    };
    let hidden = args.next().as_deref() == Some(std::ffi::OsStr::new(TRAY_ARG));
    if target.file_name() != Some(std::ffi::OsStr::new(EXE_NAME)) || target.parent() != me.parent()
    {
        return true;
    }
    // the old app is closing; its exe stays locked until it is gone (wait up to a minute)
    for _ in 0..120 {
        if std::fs::copy(&me, &target).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let _ = std::process::Command::new(&target)
        .arg("--updated")
        .args(hidden.then_some(TRAY_ARG))
        .spawn();
    true
}

/// Remove what an earlier update left behind (`.old`, `.part`, unused `.new`).
pub fn cleanup() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old_path(&exe));
        let _ = std::fs::remove_file(exe.with_extension("exe.part"));
        let new = exe.with_extension("exe.new");
        // the hand-over process may still be closing: try again a little later
        std::thread::spawn(move || {
            for _ in 0..10 {
                if std::fs::remove_file(&new).is_ok() || !new.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }
}

/// The developer's public GitHub picture: a fixed address, no login and no cookie. It is shown
/// on About > Support the developer.
pub const DEV_AVATAR_URL: &str = "https://github.com/RezzyOwO.png?size=160";

/// Download [`DEV_AVATAR_URL`] (at most 1 MB). The caller checks that it really is an image.
pub fn fetch_dev_avatar() -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent(concat!("VRCWaypoint/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_body(Some(Duration::from_secs(20)))
        .max_redirects(3)
        .https_only(true)
        .build()
        .into();
    let mut r = agent.get(DEV_AVATAR_URL).call()?;
    Ok(r.body_mut().with_config().limit(1 << 20).read_to_vec()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    fn manifest() -> Manifest {
        Manifest {
            channel: "dev".into(),
            version: "2026.1.0-alpha.1".into(),
            build: "abcdef1234".into(),
            built_at: 100,
            min_built_at: 0,
            exe: AssetInfo {
                name: EXE_NAME.into(),
                sha256: "0".repeat(64),
                size: 10,
            },
        }
    }

    #[test]
    fn signed_manifest_round_trips_and_tamper_fails() {
        let public = public_of(SECRET).unwrap();
        let bytes = serde_json::to_vec(&manifest()).unwrap();
        let sig = sign_manifest(&bytes, SECRET).unwrap();
        assert_eq!(
            verify_manifest(&bytes, &sig, &[&public]).unwrap(),
            manifest()
        );
        let mut bad = bytes.clone();
        bad[5] ^= 1;
        assert!(verify_manifest(&bad, &sig, &[&public]).is_err());
        assert!(verify_manifest(&bytes, &sig, PUBLIC_KEYS).is_err());
        assert!(verify_manifest(&bytes, "nope", &[&public]).is_err());
    }

    #[test]
    fn compiled_in_keys_are_valid() {
        assert!(!PUBLIC_KEYS.is_empty());
        for k in PUBLIC_KEYS {
            assert!(VerifyingKey::from_bytes(&key_bytes(k).unwrap()).is_ok());
        }
    }

    #[test]
    fn a_spare_key_can_sign_too() {
        let spare = new_secret().unwrap();
        assert_ne!(spare, new_secret().unwrap());
        let (main, spare_public) = (public_of(SECRET).unwrap(), public_of(&spare).unwrap());
        let bytes = serde_json::to_vec(&manifest()).unwrap();
        for secret in [SECRET, spare.as_str()] {
            let sig = sign_manifest(&bytes, secret).unwrap();
            assert!(verify_manifest(&bytes, &sig, &[&main, &spare_public]).is_ok());
        }
        let sig = sign_manifest(&bytes, &spare).unwrap();
        assert!(verify_manifest(&bytes, &sig, &[&main]).is_err());
        assert!(verify_manifest(&bytes, &sig, &[]).is_err());
    }

    #[test]
    fn newer_means_other_build_not_older() {
        let me = BuildInfo {
            version: "x",
            build: "1111111",
            built_at: 100,
        };
        let mut m = manifest();
        assert!(is_newer(&m, &me));
        m.built_at = 99;
        assert!(!is_newer(&m, &me));
        m.built_at = 200;
        m.build = "1111111".into();
        assert!(!is_newer(&m, &me));
    }

    #[test]
    fn versions_sort_like_semver() {
        let k = |v| version_key(v).unwrap();
        for (a, b) in [
            ("2026.1.0-alpha.1", "2026.1.0-alpha.2"),
            ("2026.1.0-alpha.2", "2026.1.0-alpha.10"),
            ("2026.1.0-alpha.10", "2026.1.0-beta.1"),
            ("2026.1.0-beta.1", "2026.1.0"),
            ("2026.1.0", "2026.1.1-alpha.1"),
            ("2026.9.0", "2026.10.0"),
            ("2026.12.3", "2027.1.0"),
        ] {
            assert!(k(a) < k(b), "{a} < {b}");
        }
        for bad in ["", "1.2", "1.2.3.4", "a.b.c", "1.2.3-", "1.2.3-a..b"] {
            assert!(!is_version(bad), "{bad}");
        }
    }

    #[test]
    fn too_old_by_version_or_build_time() {
        let me = BuildInfo {
            version: "2026.1.0-alpha.1",
            build: "1111111",
            built_at: 100,
        };
        assert!(!too_old(&me, "2026.1.0-alpha.1", 0));
        assert!(!too_old(&me, "", 100));
        assert!(too_old(&me, "2026.1.0", 0));
        assert!(too_old(&me, "", 101));
        // nonsense from the server never locks the app
        assert!(!too_old(&me, "latest", 0));
    }

    #[test]
    fn the_old_test_number_never_locks_a_release() {
        let me = BuildInfo {
            version: "2026.0.1",
            build: "1111111",
            built_at: 100,
        };
        assert!(!too_old(&me, PRE_RELEASE_VERSION, 0));
        assert!(!too_old(&me, "2026.0.1", 0));
        assert!(too_old(&me, "2026.0.2", 0));
    }

    #[test]
    fn each_launcher_has_its_own_release() {
        assert_eq!(
            release_path(false),
            "/repos/RezzyOwO/vrc-waypoint/releases/latest"
        );
        assert_eq!(
            release_path(true),
            "/repos/RezzyOwO/vrc-waypoint-dev/releases/tags/dev"
        );
    }

    #[test]
    fn each_launcher_has_its_own_repo() {
        assert_eq!(repo_for(false), "RezzyOwO/vrc-waypoint");
        assert_eq!(repo_for(true), "RezzyOwO/vrc-waypoint-dev");
    }

    #[test]
    fn manifests_without_a_minimum_still_parse() {
        let mut v = serde_json::to_value(manifest()).unwrap();
        v.as_object_mut().unwrap().remove("min_built_at");
        assert_eq!(serde_json::from_value::<Manifest>(v).unwrap(), manifest());
    }

    #[test]
    fn commit_messages_become_changes() {
        let c = parse_change(
            "Fix the updater (#19)\n\n## What\n<!-- note -->\n- **Cancel**: stops\n  the download.\n\
             - Uses `depth 1`\n\n- [x] tested\nMore text\n\nand a fourth\n\n\
             Co-Authored-By: Someone <a@b.c>\n",
            "2026-12-21T10:00:00Z",
        );
        assert_eq!(c.title, "Fix the updater");
        assert_eq!(c.date, "2026-12-21");
        assert_eq!(
            c.points,
            ["Cancel: stops the download.", "Uses depth 1", "More text"]
        );
        let plain = parse_change("Say (#hello) twice", "");
        assert_eq!(plain.title, "Say (#hello) twice");
        assert!(plain.points.is_empty());
        let r = parse_change(
            "VRC Waypoint 1\n\nHello\n\n## New\n- A thing\n\n## Fixed\n- A bug\n\nRelease-Of: 9269b56\n",
            "",
        );
        assert_eq!(r.points, ["Hello", "New: A thing", "Fixed: A bug"]);
        let points = "- a point\n".repeat(30);
        let r = parse_change(&format!("One\n\n{points}\nRelease-Of: 9269b56\n"), "");
        assert_eq!(r.points.len(), MAX_RELEASE_POINTS);
        assert_eq!(
            parse_change(&format!("One\n\n{points}"), "").points.len(),
            MAX_POINTS
        );
        let t = parse_change("Title\n\nReviewed-by: X <a@b.c>\nNote: a real sentence", "");
        assert_eq!(t.points, ["Note: a real sentence"]);
        assert!(clip(&"word ".repeat(50), 20).chars().count() <= 21);
    }

    #[test]
    fn download_hosts_are_strict() {
        assert!(allowed_download(
            "https://objects.githubusercontent.com/github-production-release-asset/x?y=1"
        ));
        assert!(!allowed_download("http://objects.githubusercontent.com/x"));
        assert!(!allowed_download(
            "https://objects.githubusercontent.com.evil.example/x"
        ));
        assert!(!allowed_download(
            "https://evil.example/objects.githubusercontent.com"
        ));
    }

    #[test]
    fn token_shape() {
        assert!(token_looks_valid(
            "github_pat_11ABCDEFG0123456789_abcdefXYZ"
        ));
        assert!(!token_looks_valid("github_pat_short"));
        assert!(!token_looks_valid("github_pat_11ABCDEFG01234567 89abcdef"));
        assert!(!token_looks_valid("hello_this_is_not_a_token_at_all"));
    }
}
