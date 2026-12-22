# Desktop app

The VRC Waypoint window, tray icon and updater, written in Rust with [Dioxus](https://dioxuslabs.com/)
on WebView2. There is no npm and no JavaScript of our own.

```powershell
cargo run -p vrcwaypoint-desktop
```

See [Keep your real settings safe](../docs/BUILDING.md#keep-your-real-settings-safe) first.

| File | What is in it |
|---|---|
| `main.rs` | Start-up, window, and the loop that feeds background results into the UI |
| `state.rs` | App state, actions, and the thread that asks VRChat for friends and player counts |
| `views.rs`, `ui.rs`, `settings.rs`, `icons.rs` | Pages, dialogs and shared components |
| `online.rs` | Waypoint server sync, hubs, invites and joining |
| `updater.rs`, `update_ui.rs` | Updates and *What's new* |
| `tray.rs`, `quick.rs` | Tray icon, its menu and the quick window |
| `palette.rs`, `onboarding.rs`, `status.rs` | <kbd>Ctrl</kbd> <kbd>K</kbd>, first-run setup, service status |
| `discord.rs`, `glass.rs`, `vrwin.rs`, `starter.rs` | Discord Rich Presence, frosted glass, shrinking the game window in VR, Steam's Play button |
| `images.rs`, `statecache.rs`, `worldcache.rs` | Pictures and saved state in `%LOCALAPPDATA%\VRCWaypoint\cache` |
| `webview2.rs` | Start-up check for WebView2, and its loader DLL in builds made on Linux |
| `single.rs` | One running copy per launcher, and opening invite links |
| `assets/` | Styles and the Inter font, compiled into the app |

## Good to know

- Slow work runs on worker threads. The UI thread only updates signals.
- Pictures load through `/img/<key>`. The key is checked and the address rebuilt in the core crate.
- The window goes from 760x520 to 1360x820. Pages don't scroll as a whole, so check both sizes.
- The app also builds and runs on Linux with WebKitGTK, which is handy for checking layouts. Steam,
  launching and Credential Manager need Windows.
