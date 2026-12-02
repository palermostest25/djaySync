# Windows

djaySync on Windows is a single program, `djaySync.exe`, that lives in the notification area (system tray, bottom-right of the taskbar). There's no installer: unzip it anywhere you like (for example `%LOCALAPPDATA%\djaySync`) and run it.

- **Left-click** the tray icon: opens djaySync in your browser (a private page on `127.0.0.1`, protected by a one-time key).
- **Right-click**: status, *Open djaySync*, *Sync now*, *Join a shared playlist…*, *Pause syncing*, *Start when I sign in*, *Check for updates…*, *Quit*.
- First run opens Settings: enter your server address, sign in (or create the first admin with the setup code from the server's log), and check the djay library path (`%USERPROFILE%\Music\djay\djay Media Library\MediaLibrary.db` is found automatically).
- `djaysync://` invitation links open djaySync's Join page.
- Sign-in tokens are stored in Windows Credential Manager. Logs: `%LOCALAPPDATA%\djaySync\Logs\djaysync.log`.
- Updates: tray → *Check for updates…* → *Install and restart*. The new `djaySync.exe` replaces the old one in place.

The build isn't code-signed yet, so Windows SmartScreen may warn the first time ("More info → Run anyway").
