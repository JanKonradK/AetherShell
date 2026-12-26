# Security policy

## Reporting a vulnerability

Please report security issues privately through
[GitHub Private Vulnerability Reporting](https://github.com/JanKonradK/AetherShell/security/advisories/new)
on `JanKonradK/AetherShell`. Do not open a public issue for an unfixed vulnerability.

Include the AetherShell version (or commit), Windows build, reproduction steps and the impact you
observed. You should get a first response within 7 days.

## Supported versions

Only the latest release and `main` receive security fixes.

## Threat model in brief

`aether-shell.exe` runs as the signed-in user at **Medium integrity**. It never asks for
elevation, installs no driver or service, and loads no kernel or GPU-vendor component (rendering is
software Direct2D). It reads and writes only per-user locations (`%APPDATA%\AetherShell`,
`%LOCALAPPDATA%\AetherShell`, `%LOCALAPPDATA%\Programs\AetherShell`).

- **Wi-Fi passphrases** typed into Control Center are held in `aether_types::SecretString`: a UTF-16
  buffer allocated at its exact length, `Debug` prints `<redacted>`, there is no `Display` or serde, and
  every buffer is overwritten with volatile zero writes on drop. The WLAN profile XML built from it
  is wiped the same way. Passphrases are never written to config, logs or `usage.json`.
- **Group Policy is read, never written.** `aether-system/src/policy.rs` only reads
  `NoWinKeys` / `DisabledHotkeys` (when set, Full Shell leaves those keys to Windows) and the tray reads
  `HKCU\Control Panel\NotifyIconSettings` with `KEY_READ`. CI rejects any `RegSet*` /
  `RegDelete*` / `RegCreateKey*` in `policy.rs`.
- **Hiding the taskbar is journaled and reversible.** Full Shell records the original state in
  `%LOCALAPPDATA%\AetherShell\taskbar-journal.json`; `aether-shell.exe --restore-windows` (or the
  `--guard` watchdog after a crash) restores it. Changed window styles are recorded the same way in
  `styled-windows.json`. [Recovery without the UI](docs/recovery.md) needs no network and no valid config.
- **Credentials of AI tools** are read for accounts you add, and for local Claude Code and Codex logins when you press
  **Refresh** (**Find AI accounts** turns that off). A refreshed token goes back to the
  vendor tool's own file and nowhere else.

The one privileged component is the **optional** elevated helper described below. It is not
installed unless you explicitly pass `-IncludeElevated` / `-RegisterElevatedTask` to the installer
from an elevated PowerShell.

## The optional elevated helper (`aether-elevated.exe`)

RivaTuner Statistics Server (RTSS) keeps its profiles under `Program Files`, so changing a frame-rate
cap from a normal user process requires administrator rights. `aether-elevated.exe` exists only to
do that without a UAC prompt each time.

### What it can do

It serves a single named pipe, `\\.\pipe\AetherShellElevatedV1`, and accepts exactly these
newline-delimited JSON requests (at most 4096 bytes each):

| Op | Effect |
|---|---|
| `Ping` | Health check, no side effects |
| `SetRtssFpsCap` | Set the global RTSS frame-rate cap |
| `SetRtssProfile` | Write one per-game RTSS profile (FPS cap and stealth/detection flags) |
| `GetRtssState` | Read RTSS install / running state |
| `EnsureRtssRunning` | Start an installed RTSS if it is not running |

It also writes AetherShell's own RTSS "hooking off" profiles (`aether-shell.exe`,
`aether-lens.exe`) so RTSS never injects its overlay into the shell.

It cannot run arbitrary commands, write arbitrary files, or touch any path outside the RTSS
`Profiles` folder.

### How requests are validated

- **FPS cap:** `0` (uncapped) or `30..=500`; anything else is rejected.
- **Profile name:** must match `^[A-Za-z0-9 _.\-()]+\.exe$`, at most 64 characters, with no `..`,
  path separators or drive colons, so a request cannot escape the `Profiles` folder.
- **RTSS binaries:** the RTSS hooks DLL is Authenticode-verified (`WinVerifyTrust`) before it is
  loaded.

### Who can talk to it

- Pipe DACL `D:(A;;GRGW;;;SY)(A;;GRGW;;;BA)(A;;GRGW;;;IU)`: SYSTEM, Administrators and
  interactive users only.
- `PIPE_REJECT_REMOTE_CLIENTS`: no network clients.
- The client must be in the **same Windows session** as the helper (`ProcessIdToSessionId`).
- The client's image path must exactly match the expected
  `%LOCALAPPDATA%\Programs\AetherShell\aether-shell.exe` passed to the helper at registration.

### Known limitation (please read)

`%LOCALAPPDATA%\Programs\AetherShell\aether-shell.exe` lives in a **user-writable** folder. Any
process already running as you, at Medium integrity in the same session, could replace that file
or start a process from that path and then invoke the narrow RTSS operations above. The caller
path check is an integrity guard against accidents and other sessions, **not** a security boundary
against code already running as your user.

The practical impact is limited to what the op set allows: changing RTSS frame-rate caps and
per-game RTSS profiles, and starting an installed RTSS. If that is not acceptable for your machine,
do not install the helper. AetherShell works fully without it; RTSS caps then require RTSS's own UI.

### Installing and removing it

```powershell
# Elevated PowerShell, from the release folder
.\Install-AetherShell.ps1 -IncludeElevated            # copy to %ProgramFiles%\AetherShell (admin-only ACL)
.\Install-AetherShell.ps1 -RegisterElevatedTask       # also register \AetherShell\ElevatedHelper at logon

# Remove the scheduled task and %ProgramFiles%\AetherShell
.\Install-AetherShell.ps1 -UninstallElevated
.\Uninstall-AetherShell.ps1 -RemoveElevated
```

The helper binary is never placed in a user-writable folder; any stray copy under
`%LOCALAPPDATA%` is deleted on every install.

## Optional prompt-free game launches

Some games (kernel anti-cheat: ACE, mhyprot, EAC, ...) must run as administrator. By default
AetherShell starts the game executable itself and Windows shows its standard UAC prompt.
Games whose manifest asks for admin rights but ship no kernel anti-cheat are instead started
unelevated with `__COMPAT_LAYER=RunAsInvoker` set only in the child's environment
(`gaming.run_as_invoker`, default on); no prompt, no elevation.

Opting in to **Launch without admin prompt (one-time setup)** on a game row:

- Shows **one** UAC prompt for `schtasks.exe /create /xml` registering
  `\AetherShell\Games\<game>`: no triggers (on demand only), `HighestAvailable` for your user
  SID only, normal priority, and a task security descriptor
  `D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;GRGX;;;<your SID>)`: you can read and run it but not change it.
- Is **refused** unless the exact game executable exists and neither it nor its folder can be
  modified by your unelevated account (checked by opening write / delete / ACL handles; nothing is
  written). Games under `Program Files` pass; games in user-writable folders don't, since any
  program running as you could otherwise swap the file and gain admin rights silently.
- Runs the task only after reading its action back through the Task Scheduler API and checking it
  still names exactly the executable and arguments the game resolves to; if validation fails, Snow stops
  and reports the error without requesting elevation or opening a fallback launcher.
- Is listed in **Settings → Gaming → Games that start without an admin prompt**; removing one
  deletes the task (another UAC prompt, since only admins may delete it).

Known limitation: between AetherShell writing the task XML to `%LOCALAPPDATA%\AetherShell\tasks`
and the elevated `schtasks.exe` reading it, a process already running as you could swap it; the
UAC prompt names `schtasks.exe`. As with the RTSS helper, this is not a boundary against code
already running as your user. AetherShell never uses UAC bypasses (auto-elevating COM objects,
`fodhelper` / `eventvwr` / `sdclt` hijacks, token theft, or disabling UAC).

## Unsigned binaries

Release binaries are not code-signed. Windows SmartScreen may warn on first run. Verify the
SHA-256 shown on the GitHub release page, or build from source.
