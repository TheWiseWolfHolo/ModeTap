<p align="center">
  <img src="assets/icons/default-app.png" alt="ModeTap icon" width="72" height="72" />
</p>

<h1 align="center">ModeTap</h1>

<p align="center">
  Fast, deterministic CN/EN/Caps input mode switcher for Windows 10 &amp; 11, written in native Rust and Win32.
</p>

<p align="center">
  <strong>English</strong> | <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="https://github.com/TheWiseWolfHolo/ModeTap/actions/workflows/ci.yml"><img src="https://github.com/TheWiseWolfHolo/ModeTap/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--only-blue.svg" alt="GPL-3.0-only" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D6.svg" alt="Windows 10 / 11 x64" />
  <img src="https://img.shields.io/badge/rust-stable-orange.svg" alt="Rust" />
</p>

---

ModeTap turns a solo tap of **Left Shift** into **English** and **Right Shift** into **Chinese** (clearing Caps Lock automatically), without mis-firing on typing chords, Shift-clicks, drags, or scroll wheels. The resident daemon uses zero idle polling, loads no GPU/Direct2D or WebView2 runtime in the background (~2 MB private working set), and isolates all IME calls on a non-blocking worker thread.

<p align="center">
  <img src="docs/images/settings-dark.png" alt="ModeTap Settings (Dark)" width="49%" />
  <img src="docs/images/settings-light.png" alt="ModeTap Settings (Light)" width="49%" />
</p>

## Feature Matrix

| Area | Details |
| --- | --- |
| **Solo-Tap FSM** | Pure, allocation-free state machine distinguishes solo `LShift`/`RShift`/`CapsLock` taps from `Shift+Key`, `Shift+Click/Drag/Wheel`, `Ctrl+Shift`, and `LShift+RShift`. Handles rapid typing rollover (`letter down -> Shift down -> letter up -> Shift up`), configurable tap timeout (`120-500 ms`, default `230 ms`), and self-heals missed key/mouse release bits via `GetAsyncKeyState` only when stale bits exist. |
| **`vkE8` Shift Conflict Shield** | Masks naked Shift key-up events for bound Shift keys with an atomic `[vkE8 down, vkE8 up, Shift up]` sequence emitted off-hook on a dedicated emitter thread (`MODETAP_EXTRA_INFO` tagged to prevent re-entrancy). Stops WeType and Microsoft Pinyin from double-flipping state on solo taps, rollovers, or Shift-clicks. |
| **Non-Blocking IME Worker** | Dedicated worker thread handles all `WM_IME_CONTROL` calls using `SendMessageTimeoutW(..., SMTO_ABORTIFHUNG)` (`30 ms` read / `50 ms` write) with latest-wins coalescing, per-PID circuit breaker (`1000 ms` cooldown after 2 timeouts or immediate on UIPI denial), UWP `ApplicationFrameWindow -> CoreWindow` resolution, async Chinese layout switch, and two-stage rebound verification (`30 ms` + `40 ms`). |
| **IME Support** | Dedicated adapters for **Microsoft Pinyin** (preserves punctuation/full-shape bits and switches to clean `英` without disabling IME), **WeType 3.x** (OPENCLOSE compartment semantics + candidate popup gating), and **Generic** Chinese IMEs (Sogou, Rime/Weasel, Baidu, QQ Pinyin). Configurable `cn_composing_action` (`commit_raw`, `commit_candidate`, `none`) strictly gated on visible candidate popups. |
| **Per-App Rules & Bypass** | Match by process name with optional window title substring and window class filters ranked by specificity. Configure on-focus mode (`keep`, `en`, `cn`), behavior (`normal`, `pause`, `ignore_switch`), and optional per-app Shift bindings. Built-in automatic bypass for RDP/VM/streaming clients (`mstsc.exe`, `msrdc.exe`, `vmware-vmx.exe`, `virtualboxvm.exe`, `parsec.exe`, `moonlight.exe`) and exclusive D3D fullscreen games. |
| **Pure-CPU Tray & Micro-HUD** | 4x4 SSAA editorial tray state icons (`中`, `A`, `⇪`, `‖`) and optional transient Micro-HUD capsule (`Bottom`, `Window Top`, `Near Caret` via safe zero-AX `GetGUIThreadInfo`), rendered entirely on CPU into GDI DIB surfaces. Cached `EnumFontFamiliesExW` font fallback ensures clean rendering on stock Windows 10 and 11. |
| **Win11 Accent Border** | Optional active-window border tint (`DWMWA_BORDER_COLOR`) reflecting `CN` (terracotta), `EN` (slate blue), and `CAPS` (antique brass). |
| **On-Demand Settings UI** | Launches as a short-lived `ModeTap.exe --settings` WebView2 process talking to the daemon over a local Named Pipe, freeing 100% of WebView2 memory on close. Includes live test bar, running-window picker, Microsoft Pinyin Shift-conflict & UIPI diagnostics, Light/Dark/Auto theme, bilingual `en-US` / `zh-CN` / `Auto` UI, and TOML import/export. |

<p align="center">
  <img src="docs/images/rules-dark.png" alt="ModeTap App Rules" width="68%" />
</p>

<p align="center">
  <img src="docs/images/tray-states.png" alt="ModeTap Editorial Tray Icons (Dark and Light Taskbars)" width="68%" />
</p>

## Download & Install

Pre-built x64 packages are published on [GitHub Releases](https://github.com/TheWiseWolfHolo/ModeTap/releases):

### Installed Mode (Recommended)

1. Download `ModeTap-v<version>-windows-x64.zip` and extract it.
2. Run the installer script from PowerShell:

```powershell
.\scripts\Install-ModeTap.ps1
```

By default, the installer places the binary in `%LOCALAPPDATA%\Programs\ModeTap\ModeTap.exe`, stores configuration and logs in `%APPDATA%\ModeTap\`, writes an `installation.json` receipt, and creates a Start Menu shortcut. If a single `ModeTap.exe` is already running from that directory and its IPC pipe answers with the matching PID, the script performs a zero-click hot-swap upgrade via IPC (`--wait-pid`) with an automatic timestamped backup in `%APPDATA%\ModeTap\backups\`.

Optional installer flags: `-InstallDir`, `-DataDir` (for custom paths, set matching `MODETAP_DATA_DIR` first; mutually exclusive with `-Portable`), `-BackupRoot`, `-Portable` (creates the `portable` marker for `<InstallDir>\data`; mutually exclusive with `MODETAP_DATA_DIR` and `-DataDir`), `-CreateDesktopShortcut`, `-ColdInstall`, `-NoLaunch`, `-WhatIf`.

### Portable Mode

Download `ModeTap-v<version>-windows-x64-portable.zip`, extract anywhere, and run `ModeTap.exe`. The archive includes an empty `portable` marker file so `config.toml` and `logs\` remain self-contained in `.\data\`.

### Data Directory Resolution Order

1. `MODETAP_DATA_DIR` environment variable (explicit override)
2. `<exe_dir>\portable` exists -> `<exe_dir>\data` (portable mode)
3. `<exe_dir>\config.toml` exists -> `<exe_dir>` (portable mode)
4. `%APPDATA%\ModeTap` (default installed mode)
5. `<exe_dir>\data` (last-resort fallback if `APPDATA` is unset)

## Requirements

- **OS**: Windows 10 (1903+) or Windows 11 (x64)
- **Settings UI**: Microsoft Edge WebView2 Runtime (pre-installed on Windows 11 and modern Windows 10). The background daemon, tray icon, and Micro-HUD have **zero** WebView2 dependency. If WebView2 Runtime is absent when opening `--settings`, ModeTap displays a clear error dialog with the download link and the path to `config.toml`.
- **Fonts**: Optional `Noto Serif SC` / `Source Han Serif SC` for editorial CJK serif styling; ModeTap probes installed faces once at startup and falls back cleanly (`STZhongsong` / `Microsoft YaHei UI` for CJK, `Segoe UI Variable Text` / `Segoe UI` / `Georgia` for Latin).

## Windows SmartScreen Notice

Release binaries are unsigned community builds produced directly by GitHub Actions from tagged commits. On first launch, Windows Defender SmartScreen may show an "Unknown publisher" warning. You can verify the downloaded archive against `SHA256SUMS.txt` attached to every release, or build locally from source.

## CLI Flags

| Command | Description |
| --- | --- |
| `ModeTap.exe` | Start the background daemon (if already running for the active data dir, opens Settings instead). |
| `ModeTap.exe --open-settings` | Start the daemon and immediately open the Settings window. |
| `ModeTap.exe --settings [--theme light\|dark\|auto]` | Open the on-demand Settings window (`--settings-theme` is an alias for `--theme`, used with `--settings`). |
| `ModeTap.exe --preview-hud <cn\|en\|caps> [--theme light\|dark] [--hold-ms 1800]` | Display a standalone Micro-HUD preview pill. |
| `ModeTap.exe --smoke-test` | Run a headless config round-trip, diagnostics, and window-enumeration check, printing JSON to stdout. |
| `ModeTap.exe --wait-pid <pid>` | Wait for a previous daemon PID to exit before acquiring the single-instance lock (used by hot-swap upgrades). |
| `ModeTap.exe --version` (`-V`) | Print version string and exit. |

## Configuration (`config.toml`)

All settings are stored in plain TOML (`%APPDATA%\ModeTap\config.toml` or portable `data\config.toml`):

```toml
schema_version = 1

[general]
autostart = false
run_elevated = false
language = "auto" # "auto" | "en-US" | "zh-CN"

[keys]
tap_timeout_ms = 230
exit_caps_on_switch = true
left_shift = "en"                  # "en" | "cn" | "toggle" | "none"
right_shift = "cn"                 # "en" | "cn" | "toggle" | "none"
caps_lock = "native"               # "native" | "toggle" | "en" | "cn"
fullscreen_game_bypass = true
cn_composing_action = "commit_raw" # "commit_raw" | "commit_candidate" | "none"

[feedback]
theme = "auto" # "auto" | "light" | "dark"
tray_badge = true
window_border = false

[feedback.hud]
enabled = false
anchor = "bottom_center" # "bottom_center" | "window_top" | "caret_or_bottom"
size = "compact"         # "compact" | "standard"
duration_ms = 750

[[apps]]
process = "WindowsTerminal.exe"
enabled = true
on_focus = "en"     # "keep" | "en" | "cn"
behavior = "normal" # "normal" | "pause" | "ignore_switch"
```

## Build from Source

Requires Rust stable and Visual Studio Build Tools (MSVC + Windows SDK):

```powershell
git clone https://github.com/TheWiseWolfHolo/ModeTap.git
cd ModeTap

cargo test --locked
cargo build --release --locked
```

Verify the compiled binary headlessly in an isolated temporary directory:

```powershell
$prevDataDir = $env:MODETAP_DATA_DIR
$smokeDir = Join-Path $env:TEMP ("modetap-smoke-" + [guid]::NewGuid().ToString('N'))
try {
    $env:MODETAP_DATA_DIR = $smokeDir
    .\target\release\ModeTap.exe --smoke-test
} finally {
    if ($null -eq $prevDataDir) { Remove-Item Env:MODETAP_DATA_DIR -ErrorAction SilentlyContinue } else { $env:MODETAP_DATA_DIR = $prevDataDir }
    Remove-Item -LiteralPath $smokeDir -Recurse -Force -ErrorAction SilentlyContinue
}
```

Install locally:

```powershell
.\scripts\Install-ModeTap.ps1
```

## License

Copyright (C) 2026 WolfHolo. Licensed under the [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).
