# Windows (not shipped)

There is no Windows app. What exists today:

- The core crates (`djaysync-core`, `-protocol`, `-djay-adapter`, `-media`) build and their tests pass on Windows in CI.
- `djay-adapter` knows the Windows library location (`%USERPROFILE%\Music\djay\djay Media Library\MediaLibrary.db`), detects `djay Pro.exe` via `tasklist`, and converts `file:///D:/…` URIs.
- `djaysync-platform` has the Windows paths (`%APPDATA%`, `%LOCALAPPDATA%`).

Missing before Windows can be offered: a credential store backed by Windows Credential Manager (`CredentialStore` trait), a named-pipe or AF_UNIX IPC transport restricted to the user, a tray UI and per-user startup registration, an installer, and real djay for Windows validation (see docs/COMPATIBILITY.md). Windows must not be advertised until those are done and tested.
