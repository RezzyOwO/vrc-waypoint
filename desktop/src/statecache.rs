//! The last known state (you, friends, hub members, player counts), kept on disk so the
//! next start shows it at once and refreshes in the background instead of waiting for the
//! network behind a loading screen.
//!
//! Stored in `%LOCALAPPDATA%\VRCWaypoint\cache\state.json`. Only data VRChat already
//! showed this player; no cookie, no password. Everything read back is validated again,
//! like data from the network, and is used only while a saved VRChat session exists.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use vrcwaypoint::vrcapi::{self, UserInfo};

use crate::state::{Counts, People};

const VERSION: u32 = 1;
const MAX_USERS: usize = 2000;

/// The start-up screen was skipped because saved state was shown.
static SEEDED: AtomicBool = AtomicBool::new(false);

pub fn seeded() -> bool {
    SEEDED.load(Ordering::SeqCst)
}

pub fn set_seeded(v: bool) {
    SEEDED.store(v, Ordering::SeqCst);
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Snapshot {
    version: u32,
    me: UserInfo,
    friends: Vec<UserInfo>,
    others: Vec<UserInfo>,
    per: HashMap<String, u32>,
    total: u32,
    instances: u32,
}

fn path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(vrcwaypoint::sys::data_name())
        .join("cache")
        .join("state.json")
}

/// What the last run knew, ready to show. `None` without a saved session or a usable file.
#[derive(Clone)]
pub struct Saved {
    pub me: UserInfo,
    pub people: People,
    pub counts: Counts,
}

fn clean(mut u: UserInfo, offline: bool) -> Option<UserInfo> {
    if !u.id.starts_with("usr_") || u.id.len() > 64 {
        return None;
    }
    let cut = |s: &str, n: usize| {
        s.chars()
            .filter(|c| !c.is_control() && !('\u{202A}'..='\u{202E}').contains(c))
            .take(n)
            .collect::<String>()
    };
    u.display_name = cut(&u.display_name, 64);
    u.status_description = cut(&u.status_description, 64);
    u.status = cut(&u.status, 16);
    u.last_seen = cut(&u.last_seen, 40);
    u.icon_field = cut(&u.icon_field, 24);
    u.banner_field = cut(&u.banner_field, 24);
    for k in [&mut u.image, &mut u.icon, &mut u.banner, &mut u.avatar] {
        *k = k.take().filter(|k| vrcapi::image_url(k).is_some());
    }
    if offline {
        // a start-up picture of where people were is not true any more
        u.location = "offline".into();
        u.state = "offline".into();
    }
    Some(u)
}

pub fn load() -> Option<Saved> {
    // no saved login: nothing of someone else's may show
    if !matches!(vrcapi::store::load(), Ok(Some(_))) {
        return None;
    }
    let text = std::fs::read_to_string(path()).ok()?;
    let s: Snapshot = serde_json::from_str(&text).ok()?;
    if s.version != VERSION {
        return None;
    }
    let me = clean(s.me, false)?;
    let map = |v: Vec<UserInfo>| -> HashMap<String, UserInfo> {
        v.into_iter()
            .take(MAX_USERS)
            .filter_map(|u| clean(u, true))
            .map(|u| (u.id.clone(), u))
            .collect()
    };
    let per = s
        .per
        .into_iter()
        .take(MAX_USERS)
        .map(|(k, v)| (k, v.min(100_000)))
        .collect();
    let people = People {
        friends: map(s.friends),
        others: map(s.others),
        known: true,
        cached: true,
        ..Default::default()
    };
    let counts = Counts {
        per,
        total: s.total.min(1_000_000),
        instances: s.instances.min(1_000_000),
        known: true,
    };
    Some(Saved { me, people, counts })
}

/// Remember the current state (atomic replace, errors ignored). Call from a worker thread.
pub fn save(me: &UserInfo, people: &People, counts: &Counts) {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    if !people.known || !counts.known {
        return;
    }
    let snap = Snapshot {
        version: VERSION,
        me: me.clone(),
        friends: people.friends.values().cloned().collect(),
        others: people.others.values().cloned().collect(),
        per: counts.per.clone(),
        total: counts.total,
        instances: counts.instances,
    };
    let Ok(json) = serde_json::to_vec(&snap) else {
        return;
    };
    let p = path();
    if let Some(dir) = p.parent() {
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
    }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Forget it (logout).
pub fn clear() {
    let _ = std::fs::remove_file(path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_users_are_checked_and_shown_offline() {
        let u = UserInfo {
            id: "usr_c1644b5b-3ca4-45b4-97c6-a2a0de70d469".into(),
            display_name: "Alex\u{202E}".into(),
            location: "wrld_x:1".into(),
            state: "online".into(),
            image: Some("https://evil.example/x.png".into()),
            ..Default::default()
        };
        let c = clean(u.clone(), true).expect("valid id");
        assert_eq!(
            (c.location.as_str(), c.state.as_str()),
            ("offline", "offline")
        );
        assert!(c.image.is_none());
        assert!(clean(
            UserInfo {
                id: "bad".into(),
                ..u
            },
            true
        )
        .is_none());
    }
}
