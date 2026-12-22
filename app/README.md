# Core library and command line

The `vrcwaypoint` crate holds everything the desktop app does without a window. It also builds a small
command line tool for testing.

| Module | What it does |
|---|---|
| `launch.rs` | Starts VRChat in an instance; refuses while VRChat runs |
| `play.rs` | Sets up the starter behind Steam's Play button |
| `steam.rs`, `steam_live.rs`, `vdf.rs` | Find Steam, and write and restore launch options without touching the rest of the file |
| `vrcapi.rs` | VRChat API client: login, friends, worlds, instances, self-invite |
| `waypoint.rs` | Waypoint server client: login, sync, hubs, invites |
| `update.rs` | Signed updates |
| `crash.rs` | Tells a crash from a normal quit using VRChat's log |
| `cleanup.rs` | What the uninstaller runs |
| `config.rs` | Settings in `%APPDATA%\VRCWaypoint\config.json` |
| `sys.rs` | Processes, links and other Windows details |

Instance links are built and checked in [`../shared`](../shared/src/instance.rs).

## Command line

```powershell
cargo run -p vrcwaypoint -- --help
```

| Command | What it does |
|---|---|
| `build` | Builds an instance location and launch link from its parts |
| `parse` | Checks a location or link and shows its parts |
| `launch` | Starts VRChat in an instance |
| `steam-info` | Shows the Steam accounts, VRChat folder and launch options it found |
| `apply-steam` | Puts a launch link into VRChat's Steam launch options |
| `restore` | Puts the original launch options back |
| `vrc` | Signs in to VRChat, shows an instance, invites yourself, signs out |

`launch` and `apply-steam` take `--dry-run`, which shows what would happen and changes nothing:

```powershell
cargo run -p vrcwaypoint -- launch "wrld_…:Home~hidden(usr_…)~region(eu)" --desktop --dry-run
```

Steam's launch options are written only while Steam is closed. `--close-steam` asks Steam to shut down
first; the desktop app never does that.
