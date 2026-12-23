# Snow desktop controls

The redesign reduces the space used by the always-visible Dock and groups less frequent actions under More tools. Keep existing pins, launch layouts, display identifiers, shortcuts and the Windows recovery action across upgrades.

- In Dock & desktop, drag the icon slider between 20 and 60 logical pixels. Lock the Dock to retain its monitor and edge. If the screen disconnects, Snow uses an available screen until the saved one returns.
- Open Background apps from the tray. Enter invokes an icon and Shift+F10 requests its menu. Each app controls the commands it provides.
- Open System for startup apps and display modes. An unconfirmed display mode reverts after 15 seconds. Advanced Windows controls remain available.
- Choose Hearth with OLED surfaces for black panels and cream text. The Today panel opens directly on the month.

## System settings and the side Dock

Win+I opens Snow's System page when the shortcut is enabled. The launcher and Dock use the same Snow destinations for supported settings. Search also reaches the controls inside the 11 categories. The 93 entries include 10 direct preference controls, 12 routes to Snow surfaces, 45 Windows links and 26 protected Windows entries. Links show their destination. Snow leaves system URI registration and account and security prompts under Windows control.

Use Bluetooth & devices for pointer speed, acceleration, primary button, wheel distance, pointer trails and key repeat. Personalization offers per-display pictures, picture fit and dark mode. Power & sleep edits the active plan's screen and sleep timers for AC and, on laptops, battery. Changes target the plan shown when the menu opened. About and Storage show device and drive information.

An always-visible side Dock now fills its edge from the work area's top through the bottom. It reserves the painted strip only. Bottom and auto-hidden Docks retain their floating layout. Keep the saved display, edge, pin order and keyboard controls. A click on a disabled owner follows its visible dialog. A denied activation reports the failure and leaves recent window order unchanged.

## Verification

### Background apps

The registry can identify a running tray app even if the notification button is inside Explorer's closed overflow. Open now prefers the app's visible, minimized or hidden main window. The menu button, right-click and keyboard menu shortcut request the live notification icon. Snow checks the taskbar's XAML bridge, expands the English Show hidden icons control if needed and checks that Explorer owns the point before a menu click. Keep the explicit Windows tray fallback, scroll position during keyboard navigation and keyboard focus rings. A tray-only program controls what invoking its icon does.

The workspace passed 1,343 tests with 23 ignored. The separate tray test run included a live Explorer probe and passed all 13 tests. Background apps passed eight tests including separate row and menu hit targets at 100%, 150% and 200% scaling. The overflow control name on non-English installations remains unverified.

Live checks through the popover restored LocalSend and ShareX and opened Windhawk and its native menu. The final installed build passed the repeated LocalSend test, release import checks and live desktop checks. The user profile was unchanged. Other apps may expose only a tray action.

### Continuous bar and Dock, device controls and dismissal

The bar and always-visible side Dock share the opaque bar color. The bar has no bottom rule. Keep the existing screen lock, work area, icon order and keyboard focus behavior. The launcher, Dock and tray share a snow crystal. The Start menu icon has seven native sizes from 16 to 256 px.

Sound lists each active endpoint with independent mute and volume. Selecting its name changes the default. Display offers individual sliders and All displays, which starts at the average and sets the same percentage on release. External monitors may expose luminance through DDC/CI VCP 0x10. The hardware census makes no writes. Only an explicit Control Center visit requests brightness data while gaming.

Click-away closes menus immediately without restoring focus to a previously active window. A pointer check runs only while a menu is open to cover non-activating surfaces. Escape retains keyboard dismissal. Without a configured RTSS helper, profile changes return unavailable instead of requesting elevation. Windows consent policy remains unchanged.

The locked workspace suite passed 1,342 tests with 23 ignored. The separate device census found both displays, three playback devices and no active recording endpoints. Sample scenes exercised two inputs, two outputs, session controls and two brightness sliders at 100%, 150% and 200%. Actual volume, mute and brightness changes and protected prompts have not been exercised. Regenerate the icon with the native_snow_icon render test using AETHER_DISPLAY_PROOFS, then copy Snow.ico into assets.

Live pixel samples across the bar and Dock joint were all #000000, including the former hairline. The 48 px reservation and second monitor work area were unchanged. The tray menu closed on simulated deactivation and Escape. Physical click-through to another application was not exercised. The installed binary matched the release hash, passed both release import tests and passed the live desktop checks.

### System settings verification

The System update passed 1,342 workspace tests with 22 ignored. Both additional dual-display checks passed. The native window test creates an offscreen disabled owner and visible owned dialog and checks the target without activating either. Settings proofs include keyboard focus at 880 × 640, personalization at 720 × 560 and 150% scaling, and accessibility at 1080 × 800. Dock geometry checks cover both edges. Live UAC activation, actual power and wallpaper writes, and every third-party or protected Windows page have not been tested.

The live 100% layout reserved 48 pixels for 32-pixel icons below the 32-pixel bar. Hit tests on the first and last rows and the middle returned client within the strip and transparent one pixel outside. The second monitor retained its full work area. Launching the shell with a hidden startup hint hid the first Settings window. With normal startup, the Settings chord handler opened it on the first request. The installed binary matched the release hash and passed the integrity, driver, memory and handle checks.

### Earlier floating Dock baseline

The locked workspace suite passed with 1,325 tests and 22 ignored. Both release import checks and two additional native dual-display tests passed. Native renders covered narrow, standard, desktop and large Settings, 100%, 150% and 200% controls, pointer hover and keyboard focus. The live 100% right-edge Dock reserved 52 pixels at icon size 32. Hit testing returned transparent outside the body and client inside. The live integrity, driver, memory and handle checks passed.

Physical hot-plug, individual third-party tray commands, changes to sign-in apps and live resolution rollback remain unverified.

## 20 December 2026 · Quiet launches and Dock previews

Open an approved game from search, the Dock or a layout without a second admin dialog. Preserve the selected monitor, explicit launcher overrides, shortcut arguments, Windows security checks and error feedback. Normal Windows shortcuts opened outside Snow remain unchanged.

| Input | Expected result |
| --- | --- |
| Click a pin or press Enter on a search result | An approved game uses its checked action. A validation error stops the launch and explains why. |
| Open a group before searching | Resolve the game on the worker, then place the game's window on the saved display. |
| Pass across a Dock tile | The highlight responds immediately. A list requires multiple windows and 850 ms of dwell. Hover cannot replace a list opened by click. |
| Play a game or turn on Quiet mode | Passive Dock hints and bar tips stay hidden. Explicit commands remain available. |

The read-only live check validated both saved tasks, the Wuthering Waves Start menu shortcut and the Neverness to Everness desktop and Start menu shortcuts. The two Neverness shortcuts use different paths. The test checks both against the same approved client and arguments. No game was started. Actual game startup, publisher dialogs and placement of elevated game windows remain unverified.

Native Dock tests cover pointer hover and keyboard focus at 100% and 150% scaling with 20, 48 and 60 DIP icons. No layout or color change. The interaction tests cover dwell, cancellation and single-window suppression. Live pointer timing during gameplay remains unverified.

The final shell suite passed 544 tests with four ignored. Both release import checks passed. The workspace run had one timing failure at 0.357 ms during compilation. The 880 × 640 transform test passed separately at 0.114 ms p99 against the unchanged 0.3 ms gate. The installed binary matches the release hash. The existing session was left running during gameplay.

### Live session update

Restarted the tested build after confirmation and disabled automatic screenshot and download cards through the shared media.capture_popups preference. Preserve the Captures panel, bottom-right corner shortcut and saved files. Verified the parsed profile changed only that preference, the shell owns the bar, and the watchdog is running. Live integrity, driver, memory and handle checks passed. No screenshot was taken and third-party notifications were not tested.
