# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| 0.2.x | Yes |
| < 0.2.0 | No |

## Reporting a Vulnerability

Please do not open public GitHub issues for security vulnerabilities.

Report security issues privately through GitHub Security Advisories:
https://github.com/TheWiseWolfHolo/ModeTap/security/advisories/new

Include as much of the following as you can:

- ModeTap version and Windows build (`winver`)
- Clear reproduction steps or proof of concept
- Expected security boundary and observed behavior

You should receive an acknowledgement within 7 days.

## Security Model

ModeTap is designed as an offline, local-only Windows desktop utility:

- **No network access or telemetry**: ModeTap makes no outbound HTTP/TCP connections and does not collect usage data.
- **No DLL or shellcode injection**: Input switching relies strictly on documented Win32 APIs (`SetWindowsHookExW` for `WH_KEYBOARD_LL`/`WH_MOUSE_LL`, out-of-context `SetWinEventHook`, `WM_IME_CONTROL`, and `SendInput`).
- **No keylogging**: Low-level keyboard hooks inspect virtual-key state transitions in memory only to distinguish solo modifier taps from chords. Keystrokes are never stored or logged to disk.
- **Scoped local IPC**: Settings communication uses a local Named Pipe (`\\.\pipe\ModeTap-v2-<hash>`) derived from the active data directory path.
- **Least privilege by default**: The manifest requests `asInvoker`. Optional elevated startup via Windows Task Scheduler is disabled by default and only enabled when the user explicitly turns it on to work around Windows UIPI in elevated windows.
- **Reproducible releases**: Official release binaries are built directly from tagged commits on GitHub Actions and published with `SHA256SUMS.txt`.
