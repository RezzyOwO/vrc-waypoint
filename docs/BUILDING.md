# Build it yourself

You need Windows 10 or 11, [Git](https://git-scm.com) and [Rust](https://rustup.rs) stable with the
MSVC toolchain.

```powershell
git clone https://github.com/RezzyOwO/vrc-waypoint
cd vrc-waypoint
```

## Keep your real settings safe

Give your test copy its own settings folder:

```powershell
$env:VRCWAYPOINT_CONFIG_DIR = "$env:LOCALAPPDATA\VRCWaypoint-test"
cargo run -p vrcwaypoint-desktop
```

This moves the settings file only. The picture cache, the logins in Credential Manager and VRChat's
launch options in Steam are still shared with an installed copy. If the main launcher is
running, quit it from its tray icon first, or the test copy only brings its window to the front.

## Run the checks

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The server is not part of this workspace. It has its own setup and tests in [server/README.md](../server/README.md).
