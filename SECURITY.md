<div align="center">

<img src="docs/images/security.webp" width="100%" alt="VRC Waypoint security policy. How to report a problem, and how we protect you." />

<br />
<br />

[Report a problem](#-report-a-problem) &nbsp;•&nbsp; [Versions](#-supported-versions) &nbsp;•&nbsp; [Scope](#-scope) &nbsp;•&nbsp; [How we protect you](#-how-we-protect-you) &nbsp;•&nbsp; [Check your download](#check-your-download)

</div>

<br />

## 📬 Report a problem

**Write to [support@rezzyowo.net](mailto:support@rezzyowo.net)** with "Security" in the subject.

Please don't open a public issue or post it on Discord, so nobody can use the problem before it is fixed.

| Please include | Please leave out |
|:--|:--|
| What an attacker could do | Real passwords |
| The steps to reproduce it | Session cookies and tokens |
| Your version, from Settings > About | Other people's data |
| Screenshots or a short example, if you have them | Anything private in screenshots |

### What happens next

1. **We answer.** We read every report and aim to reply within a few days.
2. **We check it.** We try to reproduce the problem and ask you if something is unclear.
3. **We fix it.** The fix goes out as an update, which Waypoint installs by itself.
4. **We thank you.** If you like, we credit you once the fix is out.

Please give us time to fix the problem before you write about it.

<br />

## 🔄 Supported versions

| Version | Gets security fixes |
|:--|:--|
| Newest release | ✅ Yes |
| Older releases | ❌ No, please update |

If an old version is no longer safe, we can require an update before it can be used again.

<br />

## 🎯 Scope

| ✅ Please report | ❌ Not for us |
|:--|:--|
| Reading or leaking a VRChat session, Waypoint key or token | Problems in VRChat, Steam, Discord or Cloudflare. Please tell those companies. |
| Seeing or changing a hub or account that isn't yours | Tests against other people's accounts or hubs |
| Running code on someone's PC through an invite, a hub or an update | Overloading the server |
| Getting around the update signature check | Tricking people into giving something away |

This covers the desktop app, the installer, the updater, the program behind Steam's Play button and the
Waypoint server.

<details>
<summary><b>Known limits</b></summary>
<br />

- VRChat names and IDs are reported by each person's app. The server can't verify them.
- *Change it while Steam is open* opens a local Steam port that other programs on the same PC can use. It is off by default, and the app explains this next to the switch.
- Development builds can be built from source without a signature check. The release version only does this if the user sets `WAYPOINT_UPDATE=source`.
</details>

<br />

## 🔒 How we protect you

| What | How |
|:--|:--|
| **VRChat password** | Goes from your PC straight to VRChat to sign you in. It is never saved, and our server never gets it. |
| **VRChat session** | Kept in Windows Credential Manager on your PC, and sent only to VRChat. |
| **Updates** | Installed only if the Ed25519 signature and the SHA-256 checksum match. Older builds are refused. |
| **Server logins and invites** | Session tokens and invite codes are stored as hashes, not as readable text. |
| **Your data** | Stored in the EU, and only what hubs need. See [Your data](README.md#-your-data) and the [privacy policy](https://waypoint.rezzyowo.net/privacy). |

<br />

## Check your download

Every release comes with a `SHA256SUMS.txt`. To compare it with your installer, open PowerShell in your
download folder and run:

```powershell
Get-FileHash .\VRC-Waypoint-Setup-stable.exe -Algorithm SHA256
```

The result must match the line for the installer in
[SHA256SUMS.txt](https://github.com/RezzyOwO/vrc-waypoint/releases/download/stable/SHA256SUMS.txt). Capital
letters don't matter. If it doesn't match, don't run the file, and write to us.
