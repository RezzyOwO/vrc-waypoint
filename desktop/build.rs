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
