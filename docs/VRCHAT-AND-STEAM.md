# How VRChat and Steam behave

Results of hands-on tests on 17 December 2026 that the app is built on. Neither VRChat nor Valve
documents this, so it can change. Comments in the code point here by number (`spike S5`).

| # | Question | Result |
|---|---|---|
| S1 | Can a member open a Friends+ instance while its owner is offline? | Yes. The instance shows the owner as host, and the owner joins the same one later. |
| S5 | What does a launch link do while VRChat runs? | It starts a **second** game on the same account. The running one does not move. |
| S6 | What does VRChat write to its log? | See [Log file](#log-file-s6). |
| S7 | Can Steam's launch options be changed from outside? | Only while Steam is closed. Steam overwrites the file when it exits. |
| S9 | What does *Go Home* do? | It creates a new Invite instance with a random number. It never reuses one. |
| S13 | Is it better to launch through Steam or `launch.exe`? | Both work without a warning. `launch.exe` passes the link on unchanged. |

Not tested in that round: other private types opened by a non-owner (S2), group instances (S3), public
instances with the same name (S4) and the same name in two regions (S8). VRChat login (S10),
self-invite (S11) and instance info (S12) were left for the app's own API client.

## Launching (S5, S13)

- Never open a launch link while `VRChat.exe` runs. Use a self-invite to move the running game.
- Prefer `launch.exe "vrchat://launch?id=…"`. The Steam form is `steam://run/438100//vrchat://launch?id=…`.
- **No trailing slash.** Many guides end the Steam link with `/`. It becomes part of the instance ID and
  leads to an error world.
- Windows may turn the link into `vrchat://launch/?id=…`. VRChat accepts that too.
- Some PCs have no handler for `vrchat://`, so the app starts `launch.exe` itself.

## Steam's launch options (S7)

- They are in `Steam\userdata\<account>\config\localconfig.vdf`, under app `438100`.
- The file uses LF line endings and tabs. Change only the `LaunchOptions` value and keep every other byte.
- `HKCU\Software\Valve\Steam\ActiveProcess\ActiveUser` names the active account, but is `0` while Steam
  is closed. Remember the last account seen while Steam ran.
- `loginusers.vdf` no longer has a `MostRecent` field.
- Steam puts its own VR or Desktop choice (`--no-vr`) in front of the user's options.

## Log file (S6)

The log is the newest `%LOCALAPPDATA%Low\VRChat\VRChat\output_log_*.txt`. Lines look like
`YYYY.MM.DD HH:MM:SS <Level> - [<Tag>] <message>`.

| Event | Message |
|---|---|
| Joining | `[Behaviour] Joining wrld_…:<name>~…`, then `[Behaviour] Successfully joined room` |
| Leaving | `[Behaviour] OnLeftRoom` |
| Someone joined or left | `[Behaviour] OnPlayerJoined <name> (usr_…)` / `OnPlayerLeft` |
| Go Home | `[Behaviour] Going to Home Location: wrld_…` |
| Normal quit | `VRCApplication: HandleApplicationQuit at <seconds>` |

- A quit line anywhere after the last join means a normal quit. A few lines can follow it. If it is
  missing, VRChat crashed.
- The app follows the log while VRChat runs to know at once where the player is. VRChat's API, asked once a
  minute, has the last word.
- Worlds write to the same log with similar prefixes, so a world can fake a line. Never trust one alone.
- `Failed creating world instance …: Bad response data` before a successful join is harmless.
- Region codes are short: `us` (US West), `use` (US East), `eu`, `jp`.
