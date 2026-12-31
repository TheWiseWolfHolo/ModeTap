<p align="center">
  <img src="assets/icons/default-app.png" alt="ModeTap 图标" width="72" height="72" />
</p>

<h1 align="center">ModeTap 点切</h1>

<p align="center">
  面向 Windows 10 与 Windows 11 的原生 Rust + Win32 输入状态切换工具，提供高速、确定性的中英文与大写锁定切换。
</p>

<p align="center">
  <a href="README.md">English</a> | <strong>简体中文</strong>
</p>

<p align="center">
  <a href="https://github.com/TheWiseWolfHolo/ModeTap/actions/workflows/ci.yml"><img src="https://github.com/TheWiseWolfHolo/ModeTap/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0--only-blue.svg" alt="GPL-3.0-only" /></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D6.svg" alt="Windows 10 / 11 x64" />
  <img src="https://img.shields.io/badge/rust-stable-orange.svg" alt="Rust" />
</p>

---

ModeTap 将单点**左 Shift** 固定切换为**英文**、单点**右 Shift** 固定切换为**中文**（默认自动退出 Caps Lock），按住 Shift 配合字母、鼠标点击、拖拽或滚轮时自动取消，不误触发。后台常驻进程零空闲轮询、不加载 Direct2D/GPU 或 WebView2 运行时（私有内存约 2 MB），并将所有输入法控制隔离在非阻塞工作线程中。

<p align="center">
  <img src="docs/images/settings-dark.png" alt="ModeTap 设置界面（深色）" width="49%" />
  <img src="docs/images/settings-light.png" alt="ModeTap 设置界面（浅色）" width="49%" />
</p>

## 核心特性

| 模块 | 说明 |
| --- | --- |
| **独立单点状态机 (Solo-Tap FSM)** | 纯内存、零分配状态机，准确区分单点 `LShift`/`RShift`/`CapsLock` 与 `Shift+字母`、`Shift+点击/拖拽/滚轮`、`Ctrl+Shift`、`LShift+RShift`。支持高速盲打键位滚动（`字母按下 -> Shift 按下 -> 字母抬起 -> Shift 抬起`），可调单点超时（`120-500 ms`，默认 `230 ms`），并在检测到残留按键位时通过 `GetAsyncKeyState` 自动自愈（正常单点路径零系统调用）。 |
| **`vkE8` Shift 冲突屏蔽** | 对已绑定的 Shift 键裸抬起事件，在独立低延迟发射线程上原子发送 `[vkE8 down, vkE8 up, Shift up]`（带 `MODETAP_EXTRA_INFO` 标记避免重入），防止微信输入法或微软拼音自带的 Shift 切换在单点、键位滚动或 Shift+点击时发生二次翻转。 |
| **非阻塞 IME 工作线程与熔断器** | 低级钩子线程无锁无阻塞；所有 `WM_IME_CONTROL` 调用在 `modetap-ime-worker` 中执行，严格使用 `SendMessageTimeoutW(..., SMTO_ABORTIFHUNG)`（读 `30 ms` / 写 `50 ms`）与最新事件合并。按 PID 熔断（连续 2 次超时或 UIPI 拒绝后冷却 `1000 ms`），支持 UWP `ApplicationFrameWindow -> CoreWindow` 解析、异步中文布局切换与两阶段回弹校验（`30 ms` + `40 ms`）。 |
| **主流中文输入法适配** | 针对**微软拼音**（保留中英文标点与全半角位，切换英文进入干净的 `英` 状态而非禁用状态）、**微信输入法 WeType 3.x**（OPENCLOSE 状态位语义与候选框门控）及**通用中文输入法**（搜狗、小狼毫 Rime、百度、QQ 拼音）分别适配。支持配置中文组词时按中文键动作（`上屏原文` / `上屏候选词` / `不处理`），并严格检测可见候选框，空闲时绝不发送多余回车或空格。 |
| **按应用规则与自动绕过** | 按进程名匹配，可选叠加窗口标题关键词与窗口类名并按精确度排序。支持切入窗口自动切换（`保持` / `英文` / `中文`）、按键策略（`正常` / `暂停点切` / `忽略切换`）以及 `config.toml` 中的按应用自定义 Shift 绑定。内置远程桌面/虚拟机/串流客户端（`mstsc.exe`、`msrdc.exe`、`vmware-vmx.exe`、`virtualboxvm.exe`、`parsec.exe`、`moonlight.exe`）与 D3D 独占全屏游戏自动跳过。 |
| **纯 CPU 托盘状态标与 Micro-HUD** | 使用 4x4 SSAA 与 GDI DIB 在纯 CPU 上渲染高 DPI 衬线体托盘状态标（`中`、`A`、`⇪`、`‖`）及可选瞬时 Micro-HUD 胶囊（`屏幕下方`、`窗口顶部`、`光标旁`，光标位置仅通过安全零无障碍开销的 `GetGUIThreadInfo` 获取）。启动时经 `EnumFontFamiliesExW` 探测可用字体并自动回退，适配原生 Windows 10/11。 |
| **Win11 窗口细边框** | 可选按当前输入模式为 Windows 11 活动窗口细边框着色（`DWMWA_BORDER_COLOR`：中文赤陶红、英文石板蓝、大写黄铜色）。 |
| **按需拉起的 WebView2 设置窗口** | 通过独立短生命周期进程 `ModeTap.exe --settings` 运行并经本地命名管道与守护进程通信，关闭窗口即 100% 释放 WebView2 内存。内置实时按键测试条、运行中窗口选择器、微软拼音 Shift 冲突与 UIPI 诊断横幅、浅色/深色/自动主题、中英双语界面及 TOML 配置导入导出。 |

<p align="center">
  <img src="docs/images/rules-dark.png" alt="ModeTap 应用规则页面" width="68%" />
</p>

<p align="center">
  <img src="docs/images/tray-states.png" alt="ModeTap 深浅任务栏托盘状态标" width="68%" />
</p>

## 下载与安装

可在 [GitHub Releases](https://github.com/TheWiseWolfHolo/ModeTap/releases) 下载预编译的 Windows x64 压缩包：

### 标准安装版（推荐）

1. 下载 `ModeTap-v<version>-windows-x64.zip` 并解压。
2. 在 PowerShell 中运行安装脚本：

```powershell
.\scripts\Install-ModeTap.ps1
```

默认将程序安装到 `%LOCALAPPDATA%\Programs\ModeTap\ModeTap.exe`，配置与日志存放于 `%APPDATA%\ModeTap\`，写入 `installation.json` 安装回执并创建开始菜单快捷方式。若检测到该目录中仅有单个正在运行的 `ModeTap.exe` 且对应 IPC 管道返回的 PID 一致，脚本会自动备份旧文件到 `%APPDATA%\ModeTap\backups\`，并通过 `--wait-pid` 完成零点击原地热升级。

常用可选参数：`-InstallDir`、`-DataDir`（自定义目录需先配置一致的 `MODETAP_DATA_DIR`，且不可与 `-Portable` 同用）、`-BackupRoot`、`-Portable`（生成 `portable` 标记并使用 `<InstallDir>\data`，与 `MODETAP_DATA_DIR` 及 `-DataDir` 互斥）、`-CreateDesktopShortcut`、`-ColdInstall`、`-NoLaunch`、`-WhatIf`。

### 便携版

下载 `ModeTap-v<version>-windows-x64-portable.zip`，解压至任意目录直接运行 `ModeTap.exe`。压缩包内自带空文件 `portable`，`config.toml` 与 `logs\` 会保存在同级 `.\data\` 目录中。

### 数据目录解析优先级

1. 环境变量 `MODETAP_DATA_DIR`（显式指定）
2. 程序旁存在 `portable` 标记文件 -> `<exe_dir>\data`（便携模式）
3. 程序旁存在 `config.toml` -> `<exe_dir>`（便携模式）
4. `%APPDATA%\ModeTap`（默认标准安装目录）
5. `<exe_dir>\data`（当 `APPDATA` 不可用时的兜底目录）

## 系统要求

- **操作系统**：Windows 10 (1903+) 或 Windows 11 (x64)
- **设置窗口**：需要 Microsoft Edge WebView2 Runtime（Windows 11 与新版 Windows 10 已内置）。后台守护进程、托盘图标与 Micro-HUD 不依赖 WebView2；若系统缺少 WebView2 Runtime，打开 `--settings` 时会弹出明确提示并提供下载链接及 `config.toml` 路径，可直接编辑配置文件使用。
- **字体**：安装 `Noto Serif SC` 或 `Source Han Serif SC` 时优先使用衬线体显示中文标与品牌标；未安装时自动回退至 `STZhongsong` / `Microsoft YaHei UI`，拉丁界面字体在 `Segoe UI Variable Text` / `Segoe UI` / `Georgia` 间自动回退。

## Windows SmartScreen 提示说明

预编译发行包由 GitHub Actions 从对应版本标签直接构建，未附加商业代码签名证书。首次运行时 Windows Defender SmartScreen 可能弹出“未知发布者”提示。你可以通过发行页附带的 `SHA256SUMS.txt` 校验压缩包哈希，或直接从源码本地编译。

## 命令行参数

| 命令 | 说明 |
| --- | --- |
| `ModeTap.exe` | 启动后台守护进程（若当前数据目录已有实例在运行，则直接打开设置窗口）。 |
| `ModeTap.exe --open-settings` | 启动守护进程并立即打开设置窗口。 |
| `ModeTap.exe --settings [--theme light\|dark\|auto]` | 按需打开设置窗口（`--settings-theme` 是 `--theme` 的别名，需配合 `--settings` 使用）。 |
| `ModeTap.exe --preview-hud <cn\|en\|caps> [--theme light\|dark] [--hold-ms 1800]` | 独立预览 Micro-HUD 胶囊效果。 |
| `ModeTap.exe --smoke-test` | 执行无头自检（配置读写校验、环境诊断、窗口枚举）并向标准输出打印 JSON 报告。 |
| `ModeTap.exe --wait-pid <pid>` | 等待旧守护进程退出后再接管单实例锁并清理 `.old` 文件（供热升级使用）。 |
| `ModeTap.exe --version`（`-V`） | 输出版本号并退出。 |

## 配置文件示例 (`config.toml`)

所有配置以标准 TOML 格式保存于 `%APPDATA%\ModeTap\config.toml`（便携模式位于 `data\config.toml`）：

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

## 从源码构建

需要 Rust stable 工具链与 Visual Studio Build Tools（MSVC + Windows SDK）：

```powershell
git clone https://github.com/TheWiseWolfHolo/ModeTap.git
cd ModeTap

cargo test --locked
cargo build --release --locked
```

在隔离临时目录执行无头自检：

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

本地安装：

```powershell
.\scripts\Install-ModeTap.ps1
```

## 开源协议

Copyright (C) 2026 WolfHolo。本项目基于 [GNU General Public License v3.0](LICENSE)（`GPL-3.0-only`）开源。
