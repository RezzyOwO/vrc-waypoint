//! Stamps the build with the git commit it was made from, so the app's updater knows whether
//! the `develop` branch has something newer. CI may set WAYPOINT_BUILD / WAYPOINT_BUILT_AT itself.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=WAYPOINT_BUILD");
    println!("cargo:rerun-if-env-changed=WAYPOINT_BUILT_AT");
    for p in ["../.git/HEAD", "../.git/refs/heads", "../.git/packed-refs"] {
        if std::path::Path::new(p).exists() {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    if std::env::var_os("WAYPOINT_BUILD").is_none() {
        let commit = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        if let Some(c) = commit {
            println!("cargo:rustc-env=WAYPOINT_BUILD={c}");
        }
    }
    if std::env::var_os("WAYPOINT_BUILT_AT").is_none() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        println!("cargo:rustc-env=WAYPOINT_BUILT_AT={now}");
    }
}
