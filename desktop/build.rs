use std::path::PathBuf;
use std::process::Command;

fn main() {
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    // Explorer / taskbar icon for the exe. Checked at build time for the *target*, so a
    // cross-build from Linux (mingw windres) gets the icon too.
    if windows {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icons/icon.ico");
        res.set("ProductName", "VRC Waypoint");
        res.set("FileDescription", "VRC Waypoint");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed the icon: {e}");
        }
    }
    println!("cargo:rerun-if-changed=icons/icon.ico");
    notices();
    starter(windows);
    webview2_loader(windows);
}

/// Pack `THIRD-PARTY-NOTICES.txt` (500 KB of licence texts) to about 30 KB for
/// `src/notices.rs`, so the notices travel inside the exe.
fn notices() {
    use std::io::Write;
    const SRC: &str = "../THIRD-PARTY-NOTICES.txt";
    println!("cargo:rerun-if-changed={SRC}");
    let text = std::fs::read(SRC).expect("reading THIRD-PARTY-NOTICES.txt");
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(&text).expect("packing the notices");
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR");
    let out = PathBuf::from(out).join("notices.z");
    std::fs::write(out, z.finish().expect("packing the notices")).expect("writing the notices");
}

/// Build the program behind Steam's Play button (`starter/`) and leave it in OUT_DIR, where
/// `src/starter.rs` picks it up. It travels inside the app, so every way of installing or
/// updating the app brings the matching starter. Other systems get an empty file.
fn starter(windows: bool) {
    const SRC: &str = "../starter/src/main.rs";
    println!("cargo:rerun-if-changed={SRC}");
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("cargo sets {k}"));
    let out = PathBuf::from(var("OUT_DIR")).join("waypoint-play.exe");
    if !windows {
        std::fs::write(&out, b"").expect("writing the empty starter");
        return;
    }
    let mut cmd = Command::new(var("RUSTC"));
    cmd.args([
        "--edition=2021",
        "--crate-name=waypoint_play",
        "--crate-type=bin",
    ])
    .args(["--target", &var("TARGET")])
    .args(["-Copt-level=s", "-Clto=fat", "-Ccodegen-units=1"])
    .args(["-Cpanic=abort", "-Cstrip=symbols"])
    // nothing to install next to it: the C runtime is linked in
    .arg("-Ctarget-feature=+crt-static")
    .arg(SRC)
    .arg("-o")
    .arg(&out);
    if let Ok(linker) = std::env::var("RUSTC_LINKER") {
        cmd.arg(format!("-Clinker={linker}"));
    }
    let status = cmd.status().expect("running rustc for the starter");
    assert!(status.success(), "the starter did not compile");
}

/// GNU builds can't link Microsoft's WebView2 loader in (MSVC builds do), so the DLL travels inside
/// the exe: `src/webview2.rs` takes it from OUT_DIR. It comes from the `webview2-com-sys` crate in
/// Cargo.lock, so it always matches the bindings.
fn webview2_loader(windows: bool) {
    let var = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("cargo sets {k}"));
    if !windows || var("CARGO_CFG_TARGET_ENV") != "gnu" {
        return;
    }
    let out = Command::new(var("CARGO"))
        .args(["metadata", "--format-version=1", "--locked"])
        .args(["--filter-platform", &var("TARGET")])
        .output()
        .expect("running cargo metadata");
    assert!(
        out.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("reading cargo metadata");
    let manifest = meta["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["name"] == "webview2-com-sys")
        .and_then(|p| p["manifest_path"].as_str())
        .expect("webview2-com-sys is a dependency on Windows");
    let arch = match var("CARGO_CFG_TARGET_ARCH").as_str() {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "x86",
        a => panic!("WebView2 does not support {a}"),
    };
    let dll = PathBuf::from(manifest)
        .with_file_name(arch)
        .join("WebView2Loader.dll");
    let to = PathBuf::from(var("OUT_DIR")).join("WebView2Loader.dll");
    std::fs::copy(&dll, to).unwrap_or_else(|e| panic!("copying {}: {e}", dll.display()));
    println!("cargo:rerun-if-changed={}", dll.display());
    println!("cargo:rerun-if-changed=../Cargo.lock");
}
