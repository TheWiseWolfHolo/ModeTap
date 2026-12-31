# Contributing to ModeTap

Contributions are welcome, including bug reports, IME compatibility fixes, localization improvements, and focused code changes.

## Development Prerequisites

- Windows 10 (1903+) or Windows 11 (x64)
- Rust stable toolchain (`rustup`) with `rustfmt` and `clippy`
- Visual Studio Build Tools (MSVC C++ toolchain + Windows SDK, required by `embed-resource` for `assets/app.rc`)
- Microsoft Edge WebView2 Runtime (pre-installed on Windows 11; required only when testing the `--settings` window)

## Local Workflow

Run the standard checks before opening a pull request:

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
```

Run the headless smoke test against an isolated temporary directory (never touches your real `%APPDATA%\ModeTap` configuration):

```powershell
$prevDataDir = $env:MODETAP_DATA_DIR
$smokeDir = Join-Path $env:TEMP ("modetap-dev-smoke-" + [guid]::NewGuid().ToString('N'))
try {
    $env:MODETAP_DATA_DIR = $smokeDir
    .\target\release\ModeTap.exe --smoke-test
} finally {
    if ($null -eq $prevDataDir) { Remove-Item Env:MODETAP_DATA_DIR -ErrorAction SilentlyContinue } else { $env:MODETAP_DATA_DIR = $prevDataDir }
    Remove-Item -LiteralPath $smokeDir -Recurse -Force -ErrorAction SilentlyContinue
}
```

## Architecture Overview

- `src/engine/fsm.rs`: Pure, allocation-free solo-tap finite state machine and `vkE8` Shift-release masking decisions. Keep new input edge cases covered by unit tests here.
- `src/engine/hooks.rs`: Dedicated `WH_KEYBOARD_LL` / `WH_MOUSE_LL` thread and low-latency emitter thread. Hook callbacks must remain lock-free, allocation-free, and free of blocking Win32 calls (`SendMessageTimeoutW`, file I/O, or UI calls).
- `src/engine/ime_worker.rs`: Non-blocking IME worker thread with per-PID circuit breaker (`SMTO_ABORTIFHUNG` only), adapter support (`MsPinyin`, `WeType`, `Generic`), candidate-window gating, and rebound verification.
- `src/engine/win_events.rs`: Out-of-context `SetWinEventHook` listener for foreground changes, per-app rule evaluation, and optional title/caret tracking.
- `src/engine/rules.rs` & `src/engine/bypass.rs`: Per-app policy specificity ranking and automatic RDP/VM/D3D fullscreen bypass.
- `src/ui/`: Pure-CPU SDF/GDI tray icon renderer (`tray.rs`), Micro-HUD capsule (`hud.rs`), runtime font fallback (`fonts.rs`), theme detection (`theme.rs`), and on-demand WebView2 Settings host (`settings_window.rs`).
- `ui/settings.html`: Self-contained Settings UI embedded via `include_str!`.

## Pull Request Guidelines

- Keep pull requests focused on one change or fix.
- Preserve core invariants: zero idle polling, zero blocking calls in hook callbacks, zero Direct2D/WebView2 memory retained by the background daemon.
- Add or update unit tests for FSM transitions, app rule matching, config serialization, and IME state decoding.
- If you modify `ui/settings.html`, verify both light and dark themes and both English and Simplified Chinese labels.
- Keep `Cargo.toml`, `assets/app.rc`, and `assets/app.manifest` versions aligned when bumping a release version.

## License

ModeTap is licensed under **GPL-3.0-only**. By submitting a pull request, you agree that your contributions will be licensed under the same license.
