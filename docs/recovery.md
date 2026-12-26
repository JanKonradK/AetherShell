# Get Windows back

Every change Snow (AetherShell) makes to the desktop can be undone. None of this needs a network
connection, an account or a working settings file.

## Snow still opens

Right-click the snowflake in the tray and choose **Restore Windows desktop**, or open **Settings → Quick
setup** and press **Restore Windows**. Or use the Start menu entry **AetherShell - Restore Windows**.

## The taskbar is gone and nothing answers

1. Press `Ctrl+Shift+Esc`. Task Manager opens without the taskbar.
2. Choose **Run new task** and enter:

   ```
   powershell -NoExit -Command "& \"$env:LOCALAPPDATA\Programs\AetherShell\aether-shell.exe\" --restore-windows; $LASTEXITCODE"
   ```

| Exit code | Meaning | Do this |
|---|---|---|
| 0 | Windows is back and the settings are saved. | Nothing. |
| 1 | Something could not be restored. | Restart Explorer (below), then run the command again. |
| 3 | The running shell did not finish in time. The restore is noted and runs at its next start. | End `aether-shell.exe` in Task Manager, then run the command again. |
| 4 | The settings file is damaged or was just edited by another program. The desktop is restored; the settings are untouched. | Rename `config.v3.toml` (below), then run the command again. |

To restart Explorer: in Task Manager, end **Windows Explorer**, then **Run new task** → `explorer.exe`.
The taskbar is a part of Explorer, so a new Explorer always starts with one. Signing out and in does
the same.

## The program file is missing or does not start

1. End every `aether-shell.exe` in Task Manager.
2. Restart Explorer as above.
3. Stop the automatic start: **Run new task** → `powershell -NoExit`, then:

   ```powershell
   Remove-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name AetherShell
   ```

Snow installs no driver, no service and no policy, and never replaces `explorer.exe` as the Windows shell.

## Start with default settings

Rename `%APPDATA%\AetherShell\config.v3.toml`. The next start uses defaults, in which Snow replaces
nothing of Windows. Rename it back to return.

## Go back to the previous version

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\Install-AetherShell.ps1 -Rollback
```

Add `-RestoreConfig` to bring back the settings of that time too. The newer ones stay beside them as
`config.v3.toml.before-rollback`.

## Remove Snow

```powershell
powershell -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\Programs\AetherShell\scripts\Uninstall-AetherShell.ps1"
```

It restores Windows first and removes nothing when that fails. `-Force` removes it anyway.
Settings and notes stay in `%APPDATA%\AetherShell` unless you add `-PurgeConfig`.
