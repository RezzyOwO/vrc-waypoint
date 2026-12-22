//! World names and picture keys, kept on disk between runs so the Home hero
//! can show the world at once on startup, before VRChat has answered.
//!
//! Stored in `%LOCALAPPDATA%\VRCWaypoint\cache\worlds.json`. Nothing secret:
//! public world data only. Everything read back is validated again, like data
//! from the network.

use std::collections::HashMap;
use std::path::PathBuf;

use vrcwaypoint::vrcapi::{self, WorldInfo};

fn path() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(vrcwaypoint::sys::data_name())
        .join("cache")
        .join("worlds.json")
}

/// Worlds saved by an earlier run. Missing or broken file = nothing.
pub fn load() -> HashMap<String, WorldInfo> {
    let Ok(text) = std::fs::read_to_string(path()) else {
        return HashMap::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<WorldInfo>>(&text) else {
        return HashMap::new();
    };
    list.into_iter()
        .take(200)
        .filter(|w| w.id.starts_with("wrld_") && w.id.len() <= 64)
        .map(|mut w| {
            w.name = w.name.chars().take(80).collect();
            w.author = w.author.chars().take(64).collect();
            w.capacity = w.capacity.min(1000);
            // only keys the core crate accepts
            w.image = w.image.filter(|k| vrcapi::image_url(k).is_some());
            (w.id.clone(), w)
        })
        .collect()
}

/// Remember the worlds we know now (atomic replace, errors ignored).
pub fn save(worlds: &HashMap<String, WorldInfo>) {
    let mut list: Vec<&WorldInfo> = worlds.values().collect();
    list.sort_by(|a, b| a.id.cmp(&b.id));
    let Ok(json) = serde_json::to_vec(&list) else {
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
