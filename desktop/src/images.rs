//! Pictures (profile pictures, world images) for `<img src="/img/<key>">`.
//!
//! The web view only ever asks for a key; the URL is rebuilt from the key by
//! the core crate's strict parser, so a page can't make the app fetch anything
//! else. Downloads run on worker threads, a few at a time over one shared
//! connection pool, and are cached on disk in `%LOCALAPPDATA%\VRCWaypoint\cache\img`.
//! Every picture logs its timing (`[pictures] ...`) so slow spots can be seen.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use dioxus::desktop::wry::http::{Response, StatusCode};
use dioxus::desktop::wry::RequestAsyncResponder;
use dioxus::desktop::AssetRequest;

use vrcwaypoint::vrcapi;

/// Cached files are refreshed after a week (pictures change rarely; a new
/// picture gets a new key anyway).
const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

fn cache_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(vrcwaypoint::sys::data_name())
        .join("cache")
        .join("img")
}

/// At most this many downloads run at once. Pictures live on VRChat's file
/// servers, which are happy with a handful of parallel requests.
const MAX_PARALLEL: usize = 6;
/// A key that failed is tried again after this long.
const RETRY_AFTER: Duration = Duration::from_secs(30);

#[derive(Default)]
struct GateState {
    active: usize,
    /// keys being downloaded right now (a second request for one waits for it)
    inflight: HashSet<String>,
    failed: HashMap<String, Instant>,
}

fn gate() -> &'static (Mutex<GateState>, Condvar) {
    static G: OnceLock<(Mutex<GateState>, Condvar)> = OnceLock::new();
    G.get_or_init(|| (Mutex::new(GateState::default()), Condvar::new()))
}

/// The shared downloader, rebuilt every minute so a new login is picked up.
fn downloader() -> Option<vrcapi::ImageFetcher> {
    static D: Mutex<Option<(Instant, vrcapi::ImageFetcher)>> = Mutex::new(None);
    let mut d = D.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, f)) = d.as_ref() {
        if t.elapsed() < Duration::from_secs(60) {
            return Some(f.clone());
        }
    }
    let f = vrcapi::ImageFetcher::from_store().ok()?;
    *d = Some((Instant::now(), f.clone()));
    Some(f)
}

/// Last picture problem, shown on the Account page so it can be checked without a console.
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn last_error() -> Option<String> {
    LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_error(e: Option<String>) {
    *LAST_ERROR.lock().unwrap_or_else(|e| e.into_inner()) = e;
}

/// Delete every cached picture and forget which ones failed, so the next view downloads them again.
pub fn clear_cache() -> usize {
    let mut n = 0;
    if let Ok(dir) = std::fs::read_dir(cache_dir()) {
        for e in dir.flatten() {
            if std::fs::remove_file(e.path()).is_ok() {
                n += 1;
            }
        }
    }
    gate()
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .failed
        .clear();
    if let Ok(mut m) = mem().lock() {
        *m = Mem::default();
    }
    set_error(None);
    n
}

/// Pictures already read this run, newest last. Capped so a long session
/// doesn't hold more than a few dozen megabytes.
const MEM_CAP: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct Mem {
    map: HashMap<String, Arc<Vec<u8>>>,
    order: VecDeque<String>,
    bytes: usize,
}

fn mem() -> &'static Mutex<Mem> {
    static M: OnceLock<Mutex<Mem>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(Mem::default()))
}

fn mem_get(key: &str) -> Option<Arc<Vec<u8>>> {
    mem().lock().ok()?.map.get(key).cloned()
}

fn mem_put(key: &str, b: Arc<Vec<u8>>) {
    let Ok(mut m) = mem().lock() else { return };
    if b.len() > MEM_CAP / 2 || m.map.contains_key(key) {
        return;
    }
    m.bytes += b.len();
    m.map.insert(key.to_owned(), b);
    m.order.push_back(key.to_owned());
    while m.bytes > MEM_CAP {
        let Some(old) = m.order.pop_front() else {
            break;
        };
        if let Some(v) = m.map.remove(&old) {
            m.bytes -= v.len();
        }
    }
}

fn mime(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        _ => None,
    }
}

fn load(key: &str) -> Option<Arc<Vec<u8>>> {
    if let Some(b) = mem_get(key) {
        return Some(b);
    }
    let start = Instant::now();
    let (b, how) = load_slow(key)?;
    mem_put(key, b.clone());
    eprintln!(
        "[pictures] {key} {how} {} ms, {} KB",
        start.elapsed().as_millis(),
        b.len() / 1024
    );
    Some(b)
}

fn from_disk(key: &str) -> Option<Arc<Vec<u8>>> {
    let path = cache_dir().join(key);
    let fresh = std::fs::metadata(&path)
        .ok()?
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < MAX_AGE);
    if !fresh {
        return None;
    }
    let b = std::fs::read(&path).ok()?;
    mime(&b).is_some().then(|| Arc::new(b))
}

/// The developer's GitHub picture on About. Not a VRChat key: it has its own fixed address.
pub const DEV_AVATAR_KEY: &str = "dev-avatar";

fn load_dev_avatar() -> Option<(Arc<Vec<u8>>, &'static str)> {
    if let Some(b) = from_disk(DEV_AVATAR_KEY) {
        return Some((b, "disk"));
    }
    let b = vrcwaypoint::update::fetch_dev_avatar().ok()?;
    mime(&b)?;
    let dir = cache_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let tmp = dir.join(format!("{DEV_AVATAR_KEY}.tmp"));
        if std::fs::write(&tmp, &b).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(DEV_AVATAR_KEY));
        }
    }
    Some((Arc::new(b), "network"))
}

fn load_slow(key: &str) -> Option<(Arc<Vec<u8>>, &'static str)> {
    if key == DEV_AVATAR_KEY {
        return load_dev_avatar();
    }
    // the key must be one the core crate accepts (also makes it a safe file name)
    vrcapi::image_url(key)?;
    if let Some(b) = from_disk(key) {
        return Some((b, "disk"));
    }
    // wait for a free slot, and for any other thread already fetching this key
    let (lock, cv) = gate();
    let queued = Instant::now();
    {
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.failed.get(key).is_some_and(|t| t.elapsed() < RETRY_AFTER) {
            return None;
        }
        while g.active >= MAX_PARALLEL || g.inflight.contains(key) {
            g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.active += 1;
        g.inflight.insert(key.to_owned());
    }
    let waited = queued.elapsed().as_millis();
    let release = |failed: bool| {
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.active -= 1;
        g.inflight.remove(key);
        if failed {
            g.failed.insert(key.to_owned(), Instant::now());
        } else {
            g.failed.remove(key);
        }
        cv.notify_all();
    };
    // another thread may have fetched it while we waited
    if let Some(b) = from_disk(key) {
        release(false);
        return Some((b, "disk"));
    }
    let t = Instant::now();
    let got = downloader()
        .ok_or_else(|| anyhow::anyhow!("not logged in to VRChat"))
        .and_then(|d| d.fetch(key));
    let bytes = match got {
        Ok(b) if mime(&b).is_some() => Some(b),
        Ok(_) => {
            let msg = format!("{key}: VRChat sent something that is not an image");
            eprintln!("[pictures] {msg}");
            set_error(Some(msg));
            None
        }
        Err(e) => {
            let msg = format!("{key}: {e:#}");
            eprintln!("[pictures] {msg}");
            set_error(Some(msg));
            None
        }
    };
    let Some(b) = bytes else {
        release(true);
        return None;
    };
    let dir = cache_dir();
    if std::fs::create_dir_all(&dir).is_ok() {
        let tmp = dir.join(format!("{key}.tmp"));
        if std::fs::write(&tmp, &b).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(key));
        }
    }
    release(false);
    eprintln!(
        "[pictures] {key} queued {waited} ms, downloaded in {} ms",
        t.elapsed().as_millis()
    );
    Some((Arc::new(b), "network"))
}

/// Asset handler for `/img/<key>`.
pub fn handle(req: AssetRequest, responder: RequestAsyncResponder) {
    let key = req
        .uri()
        .path()
        .strip_prefix("/img/")
        .unwrap_or_default()
        .to_owned();
    std::thread::spawn(move || {
        let resp = match load(&key) {
            Some(b) => Response::builder()
                .status(StatusCode::OK)
                .header(
                    "Content-Type",
                    mime(&b).unwrap_or("application/octet-stream"),
                )
                // a key names one exact version of a picture, so it never changes
                .header("Cache-Control", "public, max-age=31536000, immutable")
                .body(b.to_vec()),
            None => Response::builder()
                .status(StatusCode::NOT_FOUND)
                .body(Vec::new()),
        };
        if let Ok(r) = resp {
            responder.respond(r);
        }
    });
}

/// Warm the disk and memory caches for pictures we expect to show soon. Runs
/// on a few background threads that share the download slots with the page's
/// own requests; keys already in memory are skipped.
pub fn prefetch(keys: Vec<String>) {
    let keys: Vec<String> = keys.into_iter().filter(|k| mem_get(k).is_none()).collect();
    if keys.is_empty() {
        return;
    }
    let queue = Arc::new(Mutex::new(VecDeque::from(keys)));
    for _ in 0..3 {
        let queue = queue.clone();
        std::thread::spawn(move || loop {
            let next = queue.lock().ok().and_then(|mut q| q.pop_front());
            let Some(k) = next else { break };
            let _ = load(&k);
        });
    }
}

/// Small version of a world picture for list rows (44 px, so 256 px is sharp
/// even at 2x). Loads a lot faster than the 768 px hero.
pub fn thumb(key: &str) -> String {
    vrcapi::resize_key(key, 256).unwrap_or_else(|| key.to_owned())
}

/// Keys to warm for these world pictures: the small versions first.
pub fn world_keys(full: impl IntoIterator<Item = String>) -> Vec<String> {
    let full: Vec<String> = full.into_iter().collect();
    full.iter()
        .map(|k| thumb(k))
        .chain(full.iter().cloned())
        .collect()
}
