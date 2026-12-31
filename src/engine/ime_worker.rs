use crate::config::{AppConfig, CapsAction, CnComposingAction, HudAnchor, InputMode, KeyAction};
use crate::engine::caret::CaretTracker;
use crate::engine::hooks::MODETAP_EXTRA_INFO;
use crate::engine::rules::RuleEngine;
use crate::engine::{CaretRect, EngineEvent};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_TIMEOUT, HWND, LPARAM, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::Ime::{
    ImmGetDefaultIMEWnd, IMC_SETCONVERSIONMODE, IMC_SETOPENSTATUS,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, GetKeyboardLayoutList, SendInput, HKL, INPUT,
    INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_CAPITAL, VK_RETURN, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
    GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PeekMessageW,
    PostMessageW, SendMessageTimeoutW, GUITHREADINFO, MSG, PM_NOREMOVE, SMTO_ABORTIFHUNG,
    WM_IME_CONTROL, WM_INPUTLANGCHANGEREQUEST,
};

const IMC_GETCONVERSIONMODE: u32 = 0x0001;
const IMC_GETOPENSTATUS: u32 = 0x0005;
const IME_CMODE_NATIVE: usize = 0x0001;
const IME_CMODE_FULLSHAPE: usize = 0x0008;
const IME_CMODE_SYMBOL: usize = 0x0400;
const PRESERVED_CN_FLAGS_MASK: usize = IME_CMODE_SYMBOL | IME_CMODE_FULLSHAPE;
const LANG_CHINESE: usize = 0x04;
const READ_TIMEOUT_MS: u32 = 30;
const WRITE_TIMEOUT_MS: u32 = 50;
const LAYOUT_POLL_STEP: Duration = Duration::from_millis(5);
const LAYOUT_POLL_MAX_STEPS: usize = 8; // 8 * 5ms = 40ms
const CIRCUIT_BREAKER_COOLDOWN: Duration = Duration::from_millis(1000);
const COMPOSING_FLUSH_SETTLE: Duration = Duration::from_millis(20);
const SHIFT_RELEASE_POLL_STEP: Duration = Duration::from_millis(1);
const SHIFT_RELEASE_MAX_POLLS: usize = 8;
const SHIFT_QUEUE_DRAIN_SETTLE: Duration = Duration::from_millis(2);
const CAPS_TOGGLE_SETTLE: Duration = Duration::from_millis(10);
const VERIFY_STAGE1_DELAY: Duration = Duration::from_millis(30);
const VERIFY_STAGE2_DELAY: Duration = Duration::from_millis(40);

const CLSID_MS_PINYIN: &str = "{81D4E9C9-1D3B-41BC-9E6C-4B40BF79E35E}";
const CLSID_WETYPE: &str = "{86598FB9-66A2-463E-B9C2-AEB906D477AD}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImeAdapter {
    MsPinyin,
    WeType,
    Generic,
}

#[derive(Debug, Clone)]
pub enum ImeErrorKind {
    NoImeWnd,
    UiPiDenied,
    Timeout,
    Win32(u32),
}

impl ImeErrorKind {
    pub fn is_uipi(&self) -> bool {
        matches!(self, Self::UiPiDenied)
    }

    pub fn message(&self) -> String {
        match self {
            Self::NoImeWnd => "no_ime_window".to_string(),
            Self::UiPiDenied => "uipi_access_denied".to_string(),
            Self::Timeout => "ime_timeout".to_string(),
            Self::Win32(code) => format!("win32_error_{code}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TargetWindow {
    pub fg_hwnd: HWND,
    pub target_hwnd: HWND,
    pub tid: u32,
    pub pid: u32,
    pub process: String,
    pub class_name: String,
    pub title: String,
}

pub enum WorkerCmd {
    KeyTrigger {
        action: KeyAction,
        /// When the trigger came from a `vkE8`-masked Shift release, wait briefly for
        /// `[vkE8 down, vkE8 up, Shift up]` to drain before injecting `VK_RETURN` or `WM_IME_CONTROL`.
        masked_shift_vk: Option<u16>,
    },
    CapsTrigger {
        action: CapsAction,
    },
    /// Guards against unintended WeType/IME Shift-toggle flips on fast typing rollover
    /// or Shift+Click/Wheel when ModeTap itself did not intend to switch mode.
    GuardUnintendedShiftFlip,
    FocusAutoSwitch {
        target_mode: InputMode,
        expected_fg: isize,
    },
    SyncForegroundMode,
    RefreshCapsState,
    ManualTrigger {
        mode: InputMode,
        reply: mpsc::SyncSender<Result<(InputMode, f64), String>>,
    },
    RefreshAdapter,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingVerify {
    pub target_fg: isize,
    pub desired: InputMode,
    pub stage: u8,
    pub due_at: Instant,
}

impl PendingVerify {
    pub fn start(target_fg: isize, desired: InputMode, now: Instant) -> Self {
        Self {
            target_fg,
            desired,
            stage: 0,
            due_at: now + VERIFY_STAGE1_DELAY,
        }
    }

    pub fn advance(self, now: Instant) -> Option<Self> {
        if self.stage == 0 {
            Some(Self {
                target_fg: self.target_fg,
                desired: self.desired,
                stage: 1,
                due_at: now + VERIFY_STAGE2_DELAY,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReboundAction {
    Matches,
    ReapplyStandard,
}

pub fn decide_rebound_action(
    desired: InputMode,
    actual: InputMode,
    _adapter: ImeAdapter,
    _stage: u8,
    _raw_open: usize,
    _raw_conv: usize,
) -> ReboundAction {
    if actual == desired {
        return ReboundAction::Matches;
    }
    ReboundAction::ReapplyStandard
}

pub fn encode_mode(m: InputMode) -> u8 {
    match m {
        InputMode::Cn => 0,
        InputMode::En => 1,
        InputMode::Caps => 2,
    }
}

pub fn decode_mode(v: u8) -> InputMode {
    match v {
        0 => InputMode::Cn,
        2 => InputMode::Caps,
        _ => InputMode::En,
    }
}

pub fn encode_key_action(a: KeyAction) -> u8 {
    match a {
        KeyAction::En => 0,
        KeyAction::Cn => 1,
        KeyAction::Toggle => 2,
        KeyAction::None => 3,
    }
}

pub fn decode_key_action(v: u8) -> KeyAction {
    match v {
        0 => KeyAction::En,
        1 => KeyAction::Cn,
        2 => KeyAction::Toggle,
        _ => KeyAction::None,
    }
}

pub fn encode_caps_action(a: CapsAction) -> u8 {
    match a {
        CapsAction::Native => 0,
        CapsAction::Toggle => 1,
        CapsAction::En => 2,
        CapsAction::Cn => 3,
    }
}

pub fn decode_caps_action(v: u8) -> CapsAction {
    match v {
        1 => CapsAction::Toggle,
        2 => CapsAction::En,
        3 => CapsAction::Cn,
        _ => CapsAction::Native,
    }
}

pub fn encode_cn_composing_action(a: CnComposingAction) -> u8 {
    match a {
        CnComposingAction::None => 0,
        CnComposingAction::CommitRaw => 1,
        CnComposingAction::CommitCandidate => 2,
    }
}

pub fn decode_cn_composing_action(v: u8) -> CnComposingAction {
    match v {
        0 => CnComposingAction::None,
        2 => CnComposingAction::CommitCandidate,
        _ => CnComposingAction::CommitRaw,
    }
}

/// Lock-free atomic mirrors for the Hook Thread plus structured state for Worker/WinEvents.
pub struct SharedEngineState {
    pub config: RwLock<AppConfig>,
    pub rules: RwLock<RuleEngine>,
    pub paused: AtomicBool,
    pub bypassed: AtomicBool,
    pub ignore_switch: AtomicBool,
    pub tap_timeout_ms: AtomicU32,
    pub left_shift_action: AtomicU8,
    pub right_shift_action: AtomicU8,
    pub caps_lock_action: AtomicU8,
    pub cn_composing_action: AtomicU8,
    pub current_mode: AtomicU8,
    pub last_uipi_denied_process: Mutex<Option<String>>,
    pub caret_tracker: CaretTracker,
    pub event_cb: Arc<dyn Fn(EngineEvent) + Send + Sync>,
}

impl SharedEngineState {
    pub fn new(config: AppConfig, event_cb: Arc<dyn Fn(EngineEvent) + Send + Sync>) -> Arc<Self> {
        let rules = RuleEngine::from_config(&config);
        let tap_timeout = config.keys.tap_timeout_ms;
        let ls = encode_key_action(config.keys.left_shift);
        let rs = encode_key_action(config.keys.right_shift);
        let caps = encode_caps_action(config.keys.caps_lock);
        let cn_composing = encode_cn_composing_action(config.keys.cn_composing_action);
        let initial_mode = if is_caps_lock_on() {
            InputMode::Caps
        } else {
            InputMode::En
        };

        Arc::new(Self {
            config: RwLock::new(config),
            rules: RwLock::new(rules),
            paused: AtomicBool::new(false),
            bypassed: AtomicBool::new(false),
            ignore_switch: AtomicBool::new(false),
            tap_timeout_ms: AtomicU32::new(tap_timeout),
            left_shift_action: AtomicU8::new(ls),
            right_shift_action: AtomicU8::new(rs),
            caps_lock_action: AtomicU8::new(caps),
            cn_composing_action: AtomicU8::new(cn_composing),
            current_mode: AtomicU8::new(encode_mode(initial_mode)),
            last_uipi_denied_process: Mutex::new(None),
            caret_tracker: CaretTracker::new(),
            event_cb,
        })
    }

    pub fn current_mode(&self) -> InputMode {
        decode_mode(self.current_mode.load(Ordering::Relaxed))
    }

    pub fn set_current_mode(&self, mode: InputMode) {
        self.current_mode
            .store(encode_mode(mode), Ordering::Relaxed);
    }

    pub fn record_uipi_denied(&self, process: String) {
        if let Ok(mut guard) = self.last_uipi_denied_process.lock() {
            *guard = Some(process);
        }
    }

    pub fn last_uipi_denied_process(&self) -> Option<String> {
        self.last_uipi_denied_process
            .lock()
            .ok()
            .and_then(|g| g.clone())
    }
}

#[derive(Debug, Default)]
struct BreakerEntry {
    consecutive_timeouts: u8,
    open_until: Option<Instant>,
    is_uipi: bool,
}

struct CircuitBreaker {
    by_pid: HashMap<u32, BreakerEntry>,
}

impl CircuitBreaker {
    fn new() -> Self {
        Self {
            by_pid: HashMap::new(),
        }
    }

    fn is_open(&mut self, pid: u32) -> Option<ImeErrorKind> {
        if let Some(entry) = self.by_pid.get(&pid) {
            if let Some(until) = entry.open_until {
                if Instant::now() < until {
                    return Some(if entry.is_uipi {
                        ImeErrorKind::UiPiDenied
                    } else {
                        ImeErrorKind::Timeout
                    });
                }
            }
        }
        None
    }

    fn record_success(&mut self, pid: u32) {
        self.by_pid.remove(&pid);
    }

    fn record_error(&mut self, pid: u32, err: &ImeErrorKind) {
        if self.by_pid.len() > 256 {
            let now = Instant::now();
            self.by_pid
                .retain(|_, e| e.open_until.map(|u| u > now).unwrap_or(false));
        }
        let entry = self.by_pid.entry(pid).or_default();
        match err {
            ImeErrorKind::UiPiDenied => {
                entry.is_uipi = true;
                entry.open_until = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
            }
            ImeErrorKind::Timeout => {
                entry.consecutive_timeouts = entry.consecutive_timeouts.saturating_add(1);
                if entry.consecutive_timeouts >= 2 {
                    entry.is_uipi = false;
                    entry.open_until = Some(Instant::now() + CIRCUIT_BREAKER_COOLDOWN);
                }
            }
            _ => {}
        }
    }
}

pub struct ImeWorkerHandle {
    tx: mpsc::SyncSender<WorkerCmd>,
    join: Option<JoinHandle<()>>,
}

impl ImeWorkerHandle {
    pub fn start(shared: Arc<SharedEngineState>) -> Result<Self, String> {
        let (tx, rx) = mpsc::sync_channel::<WorkerCmd>(64);
        let join = thread::Builder::new()
            .name("modetap-ime-worker".to_string())
            .spawn(move || worker_loop(shared, rx))
            .map_err(|e| format!("spawn ime worker thread failed: {e}"))?;
        Ok(Self {
            tx,
            join: Some(join),
        })
    }

    pub fn sender(&self) -> mpsc::SyncSender<WorkerCmd> {
        self.tx.clone()
    }

    pub fn send_nonblocking(&self, cmd: WorkerCmd) {
        let _ = self.tx.try_send(cmd);
    }

    pub fn shutdown(&mut self) {
        let _ = self.tx.try_send(WorkerCmd::Shutdown);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn worker_loop(shared: Arc<SharedEngineState>, rx: mpsc::Receiver<WorkerCmd>) {
    let mut breaker = CircuitBreaker::new();
    let mut adapter = detect_cn_ime_adapter();
    let mut last_cn_flags = IME_CMODE_SYMBOL;
    let mut pending_verify: Option<PendingVerify> = None;

    loop {
        let first_cmd = match pending_verify {
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
            Some(ref pv) => {
                let wait = pv.due_at.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(c) => c,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let current = pending_verify.take().unwrap();
                        pending_verify = handle_pending_verify(
                            &shared,
                            &mut breaker,
                            adapter,
                            &mut last_cn_flags,
                            current,
                        );
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        };

        // Latest-wins coalescing for bursty key/focus events while preserving Shutdown and ManualTrigger.
        let mut cmd = first_cmd;
        while let Ok(next) = rx.try_recv() {
            match (&cmd, &next) {
                (_, WorkerCmd::Shutdown) => {
                    cmd = next;
                    break;
                }
                (WorkerCmd::ManualTrigger { .. }, _) => {
                    // Process ManualTrigger first, then handle `next`.
                    let _ =
                        process_cmd(&shared, &mut breaker, &mut adapter, &mut last_cn_flags, cmd);
                    cmd = next;
                }
                (WorkerCmd::SyncForegroundMode, WorkerCmd::SyncForegroundMode)
                | (WorkerCmd::KeyTrigger { .. }, WorkerCmd::KeyTrigger { .. })
                | (WorkerCmd::GuardUnintendedShiftFlip, WorkerCmd::GuardUnintendedShiftFlip)
                | (WorkerCmd::GuardUnintendedShiftFlip, WorkerCmd::KeyTrigger { .. })
                | (WorkerCmd::FocusAutoSwitch { .. }, WorkerCmd::FocusAutoSwitch { .. }) => {
                    cmd = next;
                }
                _ => {
                    let _ =
                        process_cmd(&shared, &mut breaker, &mut adapter, &mut last_cn_flags, cmd);
                    cmd = next;
                }
            }
        }

        if matches!(cmd, WorkerCmd::Shutdown) {
            break;
        }
        pending_verify = process_cmd(&shared, &mut breaker, &mut adapter, &mut last_cn_flags, cmd);
    }
}

fn process_cmd(
    shared: &SharedEngineState,
    breaker: &mut CircuitBreaker,
    adapter: &mut ImeAdapter,
    last_cn_flags: &mut usize,
    cmd: WorkerCmd,
) -> Option<PendingVerify> {
    match cmd {
        WorkerCmd::Shutdown => None,

        WorkerCmd::RefreshAdapter => {
            *adapter = detect_cn_ime_adapter();
            None
        }

        WorkerCmd::KeyTrigger {
            action,
            masked_shift_vk,
        } => {
            if shared.paused.load(Ordering::Relaxed)
                || shared.bypassed.load(Ordering::Relaxed)
                || shared.ignore_switch.load(Ordering::Relaxed)
            {
                return None;
            }
            if let Some(vk) = masked_shift_vk {
                wait_for_shift_release(vk);
            }
            let target = resolve_target_window()?;
            let desired = match action {
                KeyAction::En => InputMode::En,
                KeyAction::Cn => InputMode::Cn,
                KeyAction::Toggle => {
                    let cur = read_ime_mode(&target, *adapter, breaker)
                        .unwrap_or_else(|_| shared.current_mode());
                    if cur == InputMode::Cn {
                        InputMode::En
                    } else {
                        InputMode::Cn
                    }
                }
                KeyAction::None => return None,
            };
            if let Ok((actual_mode, _)) = execute_switch(
                shared,
                breaker,
                *adapter,
                last_cn_flags,
                &target,
                desired,
                true,
                true,
            ) {
                if matches!(actual_mode, InputMode::En | InputMode::Cn) {
                    return Some(PendingVerify::start(
                        target.fg_hwnd.0 as isize,
                        actual_mode,
                        Instant::now(),
                    ));
                }
            }
            None
        }

        WorkerCmd::CapsTrigger { action } => {
            if shared.paused.load(Ordering::Relaxed)
                || shared.bypassed.load(Ordering::Relaxed)
                || shared.ignore_switch.load(Ordering::Relaxed)
            {
                return None;
            }
            let target = resolve_target_window()?;
            let desired = match action {
                CapsAction::Native => return None,
                CapsAction::En => InputMode::En,
                CapsAction::Cn => InputMode::Cn,
                CapsAction::Toggle => {
                    let cur = read_ime_mode(&target, *adapter, breaker)
                        .unwrap_or_else(|_| shared.current_mode());
                    if cur == InputMode::Cn {
                        InputMode::En
                    } else {
                        InputMode::Cn
                    }
                }
            };
            if let Ok((actual_mode, _)) = execute_switch(
                shared,
                breaker,
                *adapter,
                last_cn_flags,
                &target,
                desired,
                true,
                true,
            ) {
                if matches!(actual_mode, InputMode::En | InputMode::Cn) {
                    return Some(PendingVerify::start(
                        target.fg_hwnd.0 as isize,
                        actual_mode,
                        Instant::now(),
                    ));
                }
            }
            None
        }

        WorkerCmd::GuardUnintendedShiftFlip => {
            if shared.paused.load(Ordering::Relaxed)
                || shared.bypassed.load(Ordering::Relaxed)
                || shared.ignore_switch.load(Ordering::Relaxed)
            {
                return None;
            }
            let target = resolve_target_window()?;
            if breaker.is_open(target.pid).is_some() {
                return None;
            }
            if let Ok(pre_mode) = read_ime_mode(&target, *adapter, breaker) {
                if matches!(pre_mode, InputMode::En | InputMode::Cn) {
                    return Some(PendingVerify::start(
                        target.fg_hwnd.0 as isize,
                        pre_mode,
                        Instant::now(),
                    ));
                }
            }
            None
        }

        WorkerCmd::FocusAutoSwitch {
            target_mode,
            expected_fg,
        } => {
            if shared.paused.load(Ordering::Relaxed)
                || shared.bypassed.load(Ordering::Relaxed)
                || shared.ignore_switch.load(Ordering::Relaxed)
            {
                return None;
            }
            let target = resolve_target_window()?;
            if target.fg_hwnd.0 as isize != expected_fg {
                return None;
            }
            let _ = execute_switch(
                shared,
                breaker,
                *adapter,
                last_cn_flags,
                &target,
                target_mode,
                true,
                false,
            );
            None
        }

        WorkerCmd::SyncForegroundMode => {
            if shared.paused.load(Ordering::Relaxed) {
                return None;
            }
            let target = resolve_target_window()?;
            if breaker.is_open(target.pid).is_some() {
                return None;
            }
            if let Ok(mode) = read_ime_mode(&target, *adapter, breaker) {
                let prev = shared.current_mode();
                if mode != prev {
                    shared.set_current_mode(mode);
                    (shared.event_cb)(EngineEvent::ModeChanged {
                        mode,
                        latency_ms: None,
                        show_hud: false,
                        caret_rect: None,
                    });
                }
            }
            None
        }

        WorkerCmd::RefreshCapsState => {
            // Brief settle for OS CapsLock state toggle on key-up.
            thread::sleep(CAPS_TOGGLE_SETTLE);
            let mode = if is_caps_lock_on() {
                InputMode::Caps
            } else if let Some(target) = resolve_target_window() {
                read_ime_mode(&target, *adapter, breaker).unwrap_or(InputMode::En)
            } else {
                InputMode::En
            };
            let prev = shared.current_mode();
            if mode != prev {
                shared.set_current_mode(mode);
                let show_hud = shared
                    .config
                    .read()
                    .map(|c| c.feedback.hud.enabled)
                    .unwrap_or(false);
                (shared.event_cb)(EngineEvent::ModeChanged {
                    mode,
                    latency_ms: None,
                    show_hud,
                    caret_rect: None,
                });
            }
            None
        }

        WorkerCmd::ManualTrigger { mode, reply } => {
            let Some(target) = resolve_target_window() else {
                let _ = reply.send(Err("no_foreground_window".to_string()));
                return None;
            };
            let res = execute_switch(
                shared,
                breaker,
                *adapter,
                last_cn_flags,
                &target,
                mode,
                true,
                true,
            );
            let _ = reply.send(res);
            None
        }
    }
}

fn handle_pending_verify(
    shared: &SharedEngineState,
    breaker: &mut CircuitBreaker,
    adapter: ImeAdapter,
    last_cn_flags: &mut usize,
    pv: PendingVerify,
) -> Option<PendingVerify> {
    if shared.paused.load(Ordering::Relaxed)
        || shared.bypassed.load(Ordering::Relaxed)
        || shared.ignore_switch.load(Ordering::Relaxed)
    {
        return None;
    }

    let target = resolve_target_window()?;
    if target.fg_hwnd.0 as isize != pv.target_fg {
        return None;
    }

    let Ok((actual, raw_open, raw_conv)) = read_ime_snapshot(&target, adapter, breaker) else {
        return None;
    };

    match decide_rebound_action(pv.desired, actual, adapter, pv.stage, raw_open, raw_conv) {
        ReboundAction::Matches => pv.advance(Instant::now()),
        ReboundAction::ReapplyStandard => {
            crate::log_line(
                "WARN",
                &format!(
                    "IME rebound caught on {} (stage={}): desired={:?} actual={:?} raw_open={} raw_conv=0x{:X}; re-applying",
                    target.process, pv.stage, pv.desired, actual, raw_open, raw_conv
                ),
            );
            let _ = reapply_mode_direct(&target, pv.desired, adapter, last_cn_flags, breaker);
            shared.set_current_mode(pv.desired);
            pv.advance(Instant::now())
        }
    }
}

fn reapply_mode_direct(
    target: &TargetWindow,
    desired: InputMode,
    adapter: ImeAdapter,
    last_cn_flags: &mut usize,
    breaker: &mut CircuitBreaker,
) -> Result<(), ImeErrorKind> {
    match desired {
        InputMode::En => {
            let hkl = unsafe { GetKeyboardLayout(target.tid) };
            if primary_lang_id(hkl) != LANG_CHINESE {
                return Ok(());
            }
            let ime_hwnd = get_ime_hwnd(target)?;
            match adapter {
                ImeAdapter::MsPinyin => {
                    let cur_conv =
                        send_ime_control(ime_hwnd, IMC_GETCONVERSIONMODE, 0, READ_TIMEOUT_MS)
                            .unwrap_or(IME_CMODE_SYMBOL);
                    let new_conv = compute_en_conversion_mode(cur_conv);
                    if let Err(e) =
                        send_ime_control(ime_hwnd, IMC_SETOPENSTATUS, 1, WRITE_TIMEOUT_MS)
                    {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                    if let Err(e) = send_ime_control(
                        ime_hwnd,
                        IMC_SETCONVERSIONMODE,
                        new_conv,
                        WRITE_TIMEOUT_MS,
                    ) {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                }
                ImeAdapter::WeType | ImeAdapter::Generic => {
                    if let Err(e) =
                        send_ime_control(ime_hwnd, IMC_SETCONVERSIONMODE, 0, WRITE_TIMEOUT_MS)
                    {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                    if let Err(e) =
                        send_ime_control(ime_hwnd, IMC_SETOPENSTATUS, 0, WRITE_TIMEOUT_MS)
                    {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                }
            }
            breaker.record_success(target.pid);
            Ok(())
        }
        InputMode::Cn => {
            ensure_chinese_layout(target);
            let ime_hwnd = get_ime_hwnd(target)?;
            let cur_conv =
                send_ime_control(ime_hwnd, IMC_GETCONVERSIONMODE, 0, READ_TIMEOUT_MS).unwrap_or(0);
            let new_conv = compute_cn_conversion_mode(cur_conv, *last_cn_flags);
            if let Err(e) = send_ime_control(ime_hwnd, IMC_SETOPENSTATUS, 1, WRITE_TIMEOUT_MS) {
                breaker.record_error(target.pid, &e);
                return Err(e);
            }
            if let Err(e) =
                send_ime_control(ime_hwnd, IMC_SETCONVERSIONMODE, new_conv, WRITE_TIMEOUT_MS)
            {
                breaker.record_error(target.pid, &e);
                return Err(e);
            }
            breaker.record_success(target.pid);
            Ok(())
        }
        InputMode::Caps => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_switch(
    shared: &SharedEngineState,
    breaker: &mut CircuitBreaker,
    adapter: ImeAdapter,
    last_cn_flags: &mut usize,
    target: &TargetWindow,
    desired: InputMode,
    show_hud_if_enabled: bool,
    force_write: bool,
) -> Result<(InputMode, f64), String> {
    let (exit_caps, hud_enabled, hud_anchor) = shared
        .config
        .read()
        .map(|c| {
            (
                c.keys.exit_caps_on_switch,
                c.feedback.hud.enabled,
                c.feedback.hud.anchor,
            )
        })
        .unwrap_or((true, true, HudAnchor::BottomCenter));

    let cn_composing_action =
        decode_cn_composing_action(shared.cn_composing_action.load(Ordering::Relaxed));

    let start = Instant::now();
    match apply_ime_mode(
        target,
        desired,
        exit_caps,
        cn_composing_action,
        adapter,
        last_cn_flags,
        force_write,
        breaker,
    ) {
        Ok(actual_mode) => {
            let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
            shared.set_current_mode(actual_mode);
            let show_hud = show_hud_if_enabled && hud_enabled;
            let caret_rect: Option<CaretRect> =
                if show_hud && hud_anchor == HudAnchor::CaretOrBottom {
                    shared
                        .caret_tracker
                        .resolve_caret(target.target_hwnd, &target.process)
                } else {
                    None
                };
            (shared.event_cb)(EngineEvent::ModeChanged {
                mode: actual_mode,
                latency_ms: Some(elapsed_ms),
                show_hud,
                caret_rect,
            });
            Ok((actual_mode, elapsed_ms))
        }
        Err(err) => {
            if err.is_uipi() {
                shared.record_uipi_denied(target.process.clone());
            }
            let reason = err.message();
            (shared.event_cb)(EngineEvent::ImeError {
                process: target.process.clone(),
                reason: reason.clone(),
                is_uipi: err.is_uipi(),
            });
            Err(reason)
        }
    }
}

/// Resolves the true input target window, including UWP `ApplicationFrameWindow` ->
/// child `Windows.UI.Core.CoreWindow` resolution before `GetGUIThreadInfo(tid)`.
pub fn resolve_target_window() -> Option<TargetWindow> {
    unsafe {
        let fg_hwnd = GetForegroundWindow();
        if fg_hwnd.0.is_null() {
            return None;
        }
        resolve_window_info(fg_hwnd)
    }
}

pub fn resolve_window_info(fg_hwnd: HWND) -> Option<TargetWindow> {
    unsafe {
        if fg_hwnd.0.is_null() {
            return None;
        }
        let fg_class = get_window_class(fg_hwnd);
        let title = get_window_title(fg_hwnd);

        // UWP fix: resolve child CoreWindow first so tid/pid belong to the actual UWP app.
        let base_hwnd = if fg_class.eq_ignore_ascii_case("ApplicationFrameWindow") {
            find_uwp_core_window(fg_hwnd).unwrap_or(fg_hwnd)
        } else {
            fg_hwnd
        };

        let mut pid: u32 = 0;
        let mut tid = GetWindowThreadProcessId(base_hwnd, Some(&mut pid));
        if tid == 0 {
            return None;
        }

        let mut target_hwnd = base_hwnd;
        let mut gti = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndFocus.0.is_null() {
            target_hwnd = gti.hwndFocus;
            let mut focus_pid: u32 = 0;
            let focus_tid = GetWindowThreadProcessId(target_hwnd, Some(&mut focus_pid));
            if focus_tid != 0 {
                tid = focus_tid;
                if focus_pid != 0 {
                    pid = focus_pid;
                }
            }
        }

        let process = get_process_basename(pid).unwrap_or_default();
        Some(TargetWindow {
            fg_hwnd,
            target_hwnd,
            tid,
            pid,
            process,
            class_name: fg_class,
            title,
        })
    }
}

unsafe fn find_uwp_core_window(frame_hwnd: HWND) -> Option<HWND> {
    unsafe extern "system" fn enum_proc(child: HWND, lparam: LPARAM) -> BOOL {
        let cls = get_window_class(child);
        if cls.eq_ignore_ascii_case("Windows.UI.Core.CoreWindow") {
            let out = lparam.0 as *mut HWND;
            if !out.is_null() {
                *out = child;
            }
            return BOOL(0); // stop enumeration
        }
        BOOL(1)
    }

    let mut found = HWND::default();
    let _ = EnumChildWindows(
        Some(frame_hwnd),
        Some(enum_proc),
        LPARAM(&mut found as *mut HWND as isize),
    );
    if found.0.is_null() {
        None
    } else {
        Some(found)
    }
}

pub fn get_window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buf) as usize;
        if len == 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn get_window_title(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 512];
        let len = GetWindowTextW(hwnd, &mut buf) as usize;
        if len == 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .into_owned()
    }
}

pub fn get_process_basename(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || size == 0 {
            return None;
        }
        let full = OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .into_owned();
        let base = full.rsplit(['\\', '/']).next().unwrap_or(&full);
        Some(base.to_string())
    }
}

/// Synchronizes the calling thread's message queue before querying `VK_CAPITAL` so
/// `GetKeyState` never returns a stale toggle bit on the non-UI `modetap-ime-worker` thread.
pub fn is_caps_lock_on() -> bool {
    unsafe {
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        (GetKeyState(VK_CAPITAL.0 as i32) & 1) != 0
    }
}

fn send_caps_lock_toggle() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CAPITAL,
                        wScan: 0,
                        dwFlags: Default::default(),
                        time: 0,
                        dwExtraInfo: MODETAP_EXTRA_INFO,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CAPITAL,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: MODETAP_EXTRA_INFO,
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Ensures our synthetic `[vkE8 down, vkE8 up, Shift up]` has cleared the OS Shift state
/// and drained ahead of `VK_RETURN` / `WM_IME_CONTROL` (preventing `Shift+Enter` or out-of-order
/// `QS_SENDMESSAGE` preemption in WeType 3.0.3.11).
fn wait_for_shift_release(shift_vk: u16) {
    for _ in 0..SHIFT_RELEASE_MAX_POLLS {
        let down = unsafe { (GetAsyncKeyState(shift_vk as i32) as u16 & 0x8000) != 0 };
        if !down {
            break;
        }
        thread::sleep(SHIFT_RELEASE_POLL_STEP);
    }
    thread::sleep(SHIFT_QUEUE_DRAIN_SETTLE);
}

fn send_enter_commit() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_RETURN,
                        wScan: 0,
                        dwFlags: Default::default(),
                        time: 0,
                        dwExtraInfo: MODETAP_EXTRA_INFO,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_RETURN,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: MODETAP_EXTRA_INFO,
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_space_commit() {
    unsafe {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_SPACE,
                        wScan: 0,
                        dwFlags: Default::default(),
                        time: 0,
                        dwExtraInfo: MODETAP_EXTRA_INFO,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_SPACE,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: MODETAP_EXTRA_INFO,
                    },
                },
            },
        ];
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Strictly matches known IME candidate/composition popup window classes while excluding
/// IME settings windows, background helper windows, status bars, and generic UWP CoreWindows.
pub fn is_candidate_window_class(class_name: &str) -> bool {
    let lower = class_name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // WeType (微信输入法 3.0.2.44 / 3.0.3.11 verified from wetype_renderer.exe).
    // Intentionally matches ONLY the active Direct2D candidate / V-mode popup classes and
    // excludes Decoration/Shadow/Menu/LargeEmoji/Settings/Renderer windows.
    if lower.starts_with("wetype.nativecandidate.direct2d")
        || lower.starts_with("wetype.nativevmode.")
        || lower == "wetype_candidate"
    {
        return true;
    }
    // Microsoft Pinyin (Win10/Win11 candidate host; intentionally excludes generic CoreWindow)
    if lower.starts_with("microsoft.ime.uimanager.candidatewindow")
        || lower.starts_with("microsoft.ime.candidatewindow")
        || lower == "ime_candidate_window"
    {
        return true;
    }
    // Sogou / Rime (Weasel) / Baidu / QQ Pinyin candidate-only popup classes
    matches!(
        lower.as_str(),
        "sopy_comp" | "sogou_candidate_window" | "weasel" | "baidu_ime_comp" | "qqpinyin_compwnd"
    )
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
        {
            cloaked != 0
        } else {
            false
        }
    }
}

/// Returns `true` ONLY when a visible, non-cloaked, on-screen IME candidate/composition popup
/// window is positively confirmed. Used to strictly gate `VK_SPACE` in `CommitCandidate` mode.
fn is_candidate_window_visible(fg_hwnd: HWND) -> bool {
    struct SearchState {
        fg_hwnd: HWND,
        found: bool,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut SearchState);
        if hwnd == state.fg_hwnd || !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let cls = get_window_class(hwnd);
        if !is_candidate_window_class(&cls) {
            return BOOL(1);
        }
        if is_window_cloaked(hwnd) {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err() {
            return BOOL(1);
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w >= 12 && h >= 12 && rc.left > -10000 && rc.top > -10000 {
            state.found = true;
            return BOOL(0); // stop enumeration
        }
        BOOL(1)
    }

    let mut state = SearchState {
        fg_hwnd,
        found: false,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut state as *mut SearchState as isize),
        );
    }
    state.found
}

/// On-demand diagnostic helper (zero polling) to verify candidate popup detection state.
pub fn is_any_candidate_window_visible() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    is_candidate_window_visible(fg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedundantCnStep {
    NoOp,
    SendEnterIfCandidateVisible,
    SendSpaceIfCandidateVisible,
}

pub fn plan_redundant_cn_action(
    force_write: bool,
    already_in_cn: bool,
    action: CnComposingAction,
) -> RedundantCnStep {
    if !force_write || !already_in_cn {
        return RedundantCnStep::NoOp;
    }
    match action {
        CnComposingAction::None => RedundantCnStep::NoOp,
        CnComposingAction::CommitRaw => RedundantCnStep::SendEnterIfCandidateVisible,
        CnComposingAction::CommitCandidate => RedundantCnStep::SendSpaceIfCandidateVisible,
    }
}

fn primary_lang_id(hkl: HKL) -> usize {
    ((hkl.0 as usize) & 0xFFFF) & 0x3FF
}

fn find_chinese_hkl() -> HKL {
    unsafe {
        let count = GetKeyboardLayoutList(None);
        if count > 0 {
            let mut list = vec![HKL::default(); count as usize];
            let filled = GetKeyboardLayoutList(Some(&mut list));
            let slice = &list[..(filled.max(0) as usize).min(list.len())];
            // Prefer zh-CN (0x0804), otherwise any LANG_CHINESE (0x04).
            if let Some(&hkl) = slice.iter().find(|h| ((h.0 as usize) & 0xFFFF) == 0x0804) {
                return hkl;
            }
            if let Some(&hkl) = slice.iter().find(|h| primary_lang_id(**h) == LANG_CHINESE) {
                return hkl;
            }
        }
        HKL(0x0804_0804usize as *mut core::ffi::c_void)
    }
}

/// Async layout switch with bounded 5ms-step settle loop (max 40ms).
fn ensure_chinese_layout(target: &TargetWindow) {
    unsafe {
        let cur = GetKeyboardLayout(target.tid);
        if primary_lang_id(cur) == LANG_CHINESE {
            return;
        }
        let zh_hkl = find_chinese_hkl();
        let _ = PostMessageW(
            Some(target.target_hwnd),
            WM_INPUTLANGCHANGEREQUEST,
            WPARAM(0),
            LPARAM(zh_hkl.0 as isize),
        );
        if target.fg_hwnd != target.target_hwnd {
            let _ = PostMessageW(
                Some(target.fg_hwnd),
                WM_INPUTLANGCHANGEREQUEST,
                WPARAM(0),
                LPARAM(zh_hkl.0 as isize),
            );
        }
        for _ in 0..LAYOUT_POLL_MAX_STEPS {
            thread::sleep(LAYOUT_POLL_STEP);
            let now = GetKeyboardLayout(target.tid);
            if primary_lang_id(now) == LANG_CHINESE {
                return;
            }
        }
    }
}

fn send_ime_control(
    ime_hwnd: HWND,
    cmd: u32,
    arg: usize,
    timeout_ms: u32,
) -> Result<usize, ImeErrorKind> {
    if ime_hwnd.0.is_null() {
        return Err(ImeErrorKind::NoImeWnd);
    }
    unsafe {
        let mut out: usize = 0;
        // Strictly SMTO_ABORTIFHUNG (0x0002) ONLY, never SMTO_BLOCK.
        let ret = SendMessageTimeoutW(
            ime_hwnd,
            WM_IME_CONTROL,
            WPARAM(cmd as usize),
            LPARAM(arg as isize),
            SMTO_ABORTIFHUNG,
            timeout_ms,
            Some(&mut out),
        );
        if ret.0 == 0 {
            let err = GetLastError();
            return Err(if err == ERROR_ACCESS_DENIED {
                ImeErrorKind::UiPiDenied
            } else if err == ERROR_TIMEOUT {
                ImeErrorKind::Timeout
            } else {
                ImeErrorKind::Win32(err.0)
            });
        }
        Ok(out)
    }
}

fn get_ime_hwnd(target: &TargetWindow) -> Result<HWND, ImeErrorKind> {
    unsafe {
        let ime = ImmGetDefaultIMEWnd(target.target_hwnd);
        if !ime.0.is_null() {
            return Ok(ime);
        }
        if target.fg_hwnd != target.target_hwnd {
            let fg_ime = ImmGetDefaultIMEWnd(target.fg_hwnd);
            if !fg_ime.0.is_null() {
                return Ok(fg_ime);
            }
        }
        Err(ImeErrorKind::NoImeWnd)
    }
}

fn read_ime_mode(
    target: &TargetWindow,
    adapter: ImeAdapter,
    breaker: &mut CircuitBreaker,
) -> Result<InputMode, ImeErrorKind> {
    read_ime_snapshot(target, adapter, breaker).map(|(mode, _, _)| mode)
}

fn read_ime_snapshot(
    target: &TargetWindow,
    adapter: ImeAdapter,
    breaker: &mut CircuitBreaker,
) -> Result<(InputMode, usize, usize), ImeErrorKind> {
    if is_caps_lock_on() {
        return Ok((InputMode::Caps, 0, 0));
    }

    let hkl = unsafe { GetKeyboardLayout(target.tid) };
    if primary_lang_id(hkl) != LANG_CHINESE {
        return Ok((InputMode::En, 0, 0));
    }

    if let Some(open_err) = breaker.is_open(target.pid) {
        return Err(open_err);
    }

    let ime_hwnd = get_ime_hwnd(target)?;
    let open = match send_ime_control(ime_hwnd, IMC_GETOPENSTATUS, 0, READ_TIMEOUT_MS) {
        Ok(v) => v,
        Err(e) => {
            breaker.record_error(target.pid, &e);
            return Err(e);
        }
    };
    let conv = match send_ime_control(ime_hwnd, IMC_GETCONVERSIONMODE, 0, READ_TIMEOUT_MS) {
        Ok(v) => v,
        Err(e) => {
            breaker.record_error(target.pid, &e);
            return Err(e);
        }
    };

    breaker.record_success(target.pid);
    Ok((
        decode_cn_en_state_for_adapter(adapter, open, conv),
        open,
        conv,
    ))
}

pub fn decode_cn_en_state(open_status: usize, conversion_mode: usize) -> InputMode {
    if open_status == 0 {
        InputMode::En
    } else if (conversion_mode & IME_CMODE_NATIVE) != 0 {
        InputMode::Cn
    } else {
        InputMode::En
    }
}

/// Adapter-aware CN/EN state decoder.
/// Verified from `wetype_tip_core.dll` (WeType 3.0.3.11): WeType ONLY uses
/// `GUID_COMPARTMENT_KEYBOARD_OPENCLOSE` (`IMC_GETOPENSTATUS`) and never reads or writes
/// `GUID_COMPARTMENT_KEYBOARD_INPUTMODE_CONVERSION`, so `open_status != 0` is ALWAYS CN
/// on WeType even when `conversion_mode == 0`.
pub fn decode_cn_en_state_for_adapter(
    adapter: ImeAdapter,
    open_status: usize,
    conversion_mode: usize,
) -> InputMode {
    match adapter {
        ImeAdapter::WeType => {
            if open_status != 0 {
                InputMode::Cn
            } else {
                InputMode::En
            }
        }
        ImeAdapter::MsPinyin | ImeAdapter::Generic => {
            decode_cn_en_state(open_status, conversion_mode)
        }
    }
}

pub fn compute_cn_conversion_mode(current_conv: usize, fallback_flags: usize) -> usize {
    if current_conv == 0 {
        IME_CMODE_NATIVE | (fallback_flags & PRESERVED_CN_FLAGS_MASK)
    } else {
        current_conv | IME_CMODE_NATIVE
    }
}

pub fn compute_en_conversion_mode(current_conv: usize) -> usize {
    current_conv & !IME_CMODE_NATIVE
}

#[allow(clippy::too_many_arguments)]
fn apply_ime_mode(
    target: &TargetWindow,
    desired: InputMode,
    exit_caps_on_switch: bool,
    cn_composing_action: CnComposingAction,
    adapter: ImeAdapter,
    last_cn_flags: &mut usize,
    force_write: bool,
    breaker: &mut CircuitBreaker,
) -> Result<InputMode, ImeErrorKind> {
    if desired == InputMode::Caps {
        if !is_caps_lock_on() {
            send_caps_lock_toggle();
            thread::sleep(CAPS_TOGGLE_SETTLE);
        }
        return Ok(InputMode::Caps);
    }

    if is_caps_lock_on() {
        if exit_caps_on_switch {
            send_caps_lock_toggle();
            thread::sleep(CAPS_TOGGLE_SETTLE);
        } else {
            return Ok(InputMode::Caps);
        }
    }

    if let Some(open_err) = breaker.is_open(target.pid) {
        // For UIPI denied, short-circuit cleanly without spamming; timeouts on explicit tap can still retry.
        if open_err.is_uipi() {
            return Err(open_err);
        }
    }

    match desired {
        InputMode::En => {
            let hkl = unsafe { GetKeyboardLayout(target.tid) };
            if primary_lang_id(hkl) != LANG_CHINESE {
                return Ok(InputMode::En);
            }

            let ime_hwnd = get_ime_hwnd(target)?;
            let cur_open =
                send_ime_control(ime_hwnd, IMC_GETOPENSTATUS, 0, READ_TIMEOUT_MS).unwrap_or(1);
            let cur_conv = send_ime_control(ime_hwnd, IMC_GETCONVERSIONMODE, 0, READ_TIMEOUT_MS)
                .unwrap_or(IME_CMODE_SYMBOL);

            // Remember user's Chinese-mode punctuation/full-shape flags before switching to EN.
            if (cur_conv & IME_CMODE_NATIVE) != 0 {
                *last_cn_flags = cur_conv & PRESERVED_CN_FLAGS_MASK;
            }

            if !force_write
                && decode_cn_en_state_for_adapter(adapter, cur_open, cur_conv) == InputMode::En
            {
                breaker.record_success(target.pid);
                return Ok(InputMode::En);
            }

            // When switching to EN via an explicit Shift/key tap while an IME candidate popup
            // is actively visible (e.g. WeType 3.0.3.11 pinyin composition), commit raw preedit
            // letters via VK_RETURN first so they land cleanly in the input box and close
            // composition before switching IME mode to EN.
            if force_write && is_candidate_window_visible(target.fg_hwnd) {
                send_enter_commit();
                thread::sleep(COMPOSING_FLUSH_SETTLE);
            }

            match adapter {
                ImeAdapter::MsPinyin => {
                    let new_conv = compute_en_conversion_mode(cur_conv);
                    // Keep MS Pinyin open so it enters clean `英` mode instead of disabled `X` mode.
                    if cur_open == 0 {
                        if let Err(e) =
                            send_ime_control(ime_hwnd, IMC_SETOPENSTATUS, 1, WRITE_TIMEOUT_MS)
                        {
                            breaker.record_error(target.pid, &e);
                            return Err(e);
                        }
                    }
                    if let Err(e) = send_ime_control(
                        ime_hwnd,
                        IMC_SETCONVERSIONMODE,
                        new_conv,
                        WRITE_TIMEOUT_MS,
                    ) {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                }
                ImeAdapter::WeType | ImeAdapter::Generic => {
                    // WeType 3.0.3.11 switches EN purely via GUID_COMPARTMENT_KEYBOARD_OPENCLOSE=0
                    // (`IMC_SETOPENSTATUS(0)`); also clear convMode=0 for legacy/generic compatibility.
                    if let Err(e) =
                        send_ime_control(ime_hwnd, IMC_SETCONVERSIONMODE, 0, WRITE_TIMEOUT_MS)
                    {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                    if let Err(e) =
                        send_ime_control(ime_hwnd, IMC_SETOPENSTATUS, 0, WRITE_TIMEOUT_MS)
                    {
                        breaker.record_error(target.pid, &e);
                        return Err(e);
                    }
                }
            }
            breaker.record_success(target.pid);
            Ok(InputMode::En)
        }

        InputMode::Cn => {
            let was_chinese_layout =
                primary_lang_id(unsafe { GetKeyboardLayout(target.tid) }) == LANG_CHINESE;
            if !was_chinese_layout {
                ensure_chinese_layout(target);
            }
            let ime_hwnd = get_ime_hwnd(target)?;
            let cur_open =
                send_ime_control(ime_hwnd, IMC_GETOPENSTATUS, 0, READ_TIMEOUT_MS).unwrap_or(0);
            let cur_conv =
                send_ime_control(ime_hwnd, IMC_GETCONVERSIONMODE, 0, READ_TIMEOUT_MS).unwrap_or(0);

            let already_in_cn = was_chinese_layout
                && decode_cn_en_state_for_adapter(adapter, cur_open, cur_conv) == InputMode::Cn;
            if already_in_cn && (cur_conv & IME_CMODE_NATIVE) != 0 {
                *last_cn_flags = cur_conv & PRESERVED_CN_FLAGS_MASK;
            }

            let new_conv = compute_cn_conversion_mode(cur_conv, *last_cn_flags);

            match plan_redundant_cn_action(force_write, already_in_cn, cn_composing_action) {
                RedundantCnStep::SendEnterIfCandidateVisible => {
                    // Strictly gate VK_RETURN on positive candidate popup detection so raw pinyin
                    // letters commit reliably in WeType 3.0.3.11 while NEVER sending stray Enter
                    // when idle (safe in chat apps like WeChat).
                    if is_candidate_window_visible(target.fg_hwnd) {
                        send_enter_commit();
                        thread::sleep(COMPOSING_FLUSH_SETTLE);
                    }
                    breaker.record_success(target.pid);
                    return Ok(InputMode::Cn);
                }
                RedundantCnStep::SendSpaceIfCandidateVisible => {
                    // Strictly gate VK_SPACE on positive candidate popup detection so no stray space
                    // can ever be inserted when not composing.
                    if is_candidate_window_visible(target.fg_hwnd) {
                        send_space_commit();
                    }
                    breaker.record_success(target.pid);
                    return Ok(InputMode::Cn);
                }
                RedundantCnStep::NoOp => {
                    if !force_write && already_in_cn {
                        breaker.record_success(target.pid);
                        return Ok(InputMode::Cn);
                    }
                }
            }

            if let Err(e) = send_ime_control(ime_hwnd, IMC_SETOPENSTATUS, 1, WRITE_TIMEOUT_MS) {
                breaker.record_error(target.pid, &e);
                return Err(e);
            }
            if let Err(e) =
                send_ime_control(ime_hwnd, IMC_SETCONVERSIONMODE, new_conv, WRITE_TIMEOUT_MS)
            {
                breaker.record_error(target.pid, &e);
                return Err(e);
            }
            breaker.record_success(target.pid);
            Ok(InputMode::Cn)
        }

        InputMode::Caps => unreachable!(),
    }
}

pub fn detect_cn_ime_adapter() -> ImeAdapter {
    let subkey: Vec<u16> =
        "Software\\Microsoft\\CTF\\Assemblies\\0x00000804\\{34745C63-B2F0-4784-8B67-5E12C8701A31}\0"
            .encode_utf16()
            .collect();
    let value: Vec<u16> = "Default\0".encode_utf16().collect();
    let mut buf = [0u16; 128];
    let mut size = (buf.len() * 2) as u32;

    unsafe {
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        );
        if status.is_err() || size < 2 {
            return ImeAdapter::Generic;
        }
        let len = ((size as usize) / 2).saturating_sub(1);
        let clsid = OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .into_owned();
        if clsid.eq_ignore_ascii_case(CLSID_MS_PINYIN) {
            ImeAdapter::MsPinyin
        } else if clsid.eq_ignore_ascii_case(CLSID_WETYPE) {
            ImeAdapter::WeType
        } else {
            ImeAdapter::Generic
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_preserving_conversion_mode_math() {
        // Fresh 0 with default SYMBOL fallback -> 1025 (NATIVE | SYMBOL)
        assert_eq!(compute_cn_conversion_mode(0, IME_CMODE_SYMBOL), 0x0401);
        // Coming back from WeType EN (0) when user disabled Chinese punctuation -> 0x0001
        assert_eq!(compute_cn_conversion_mode(0, 0), 0x0001);
        // Preserves user's FULLSHAPE preference
        assert_eq!(compute_cn_conversion_mode(0x0008, IME_CMODE_SYMBOL), 0x0009);
        // CN -> EN preserves SYMBOL (0x400) and FULLSHAPE (0x8), clears only NATIVE (0x1)
        assert_eq!(compute_en_conversion_mode(0x0409), 0x0408);
        assert_eq!(compute_en_conversion_mode(0x0401), 0x0400);
        // Round-trip EN -> CN restores NATIVE while keeping SYMBOL & FULLSHAPE
        assert_eq!(compute_cn_conversion_mode(0x0408, IME_CMODE_SYMBOL), 0x0409);
    }

    #[test]
    fn detect_cn_ime_adapter_runs_safely() {
        // Verifies CTF registry probe never panics and returns a valid adapter variant.
        let adapter = detect_cn_ime_adapter();
        assert!(matches!(
            adapter,
            ImeAdapter::MsPinyin | ImeAdapter::WeType | ImeAdapter::Generic
        ));
    }

    #[test]
    fn cn_composing_action_encode_decode_roundtrip() {
        for action in [
            CnComposingAction::None,
            CnComposingAction::CommitRaw,
            CnComposingAction::CommitCandidate,
        ] {
            let encoded = encode_cn_composing_action(action);
            assert_eq!(decode_cn_composing_action(encoded), action);
        }
        // Unknown values safely default to CommitRaw.
        assert_eq!(decode_cn_composing_action(99), CnComposingAction::CommitRaw);
    }

    #[test]
    fn redundant_cn_action_planner_gates_strictly() {
        // FocusAutoSwitch (force_write=false) never flushes or sends Space.
        assert_eq!(
            plan_redundant_cn_action(false, true, CnComposingAction::CommitRaw),
            RedundantCnStep::NoOp
        );
        assert_eq!(
            plan_redundant_cn_action(false, true, CnComposingAction::CommitCandidate),
            RedundantCnStep::NoOp
        );

        // Switching from EN -> CN (already_in_cn=false) never flushes or sends Space.
        assert_eq!(
            plan_redundant_cn_action(true, false, CnComposingAction::CommitRaw),
            RedundantCnStep::NoOp
        );
        assert_eq!(
            plan_redundant_cn_action(true, false, CnComposingAction::CommitCandidate),
            RedundantCnStep::NoOp
        );

        // Explicit redundant CN tap while already in CN dispatches configured strategy.
        assert_eq!(
            plan_redundant_cn_action(true, true, CnComposingAction::None),
            RedundantCnStep::NoOp
        );
        assert_eq!(
            plan_redundant_cn_action(true, true, CnComposingAction::CommitRaw),
            RedundantCnStep::SendEnterIfCandidateVisible
        );
        assert_eq!(
            plan_redundant_cn_action(true, true, CnComposingAction::CommitCandidate),
            RedundantCnStep::SendSpaceIfCandidateVisible
        );
    }

    #[test]
    fn candidate_window_class_filter_matches_only_real_candidate_popups() {
        // Verified WeType 3.0.3.11 & standard IME candidate classes
        assert!(is_candidate_window_class(
            "WeType.NativeCandidate.Direct2D.v2"
        ));
        assert!(is_candidate_window_class("WeType.NativeVMode.Direct2D"));
        assert!(is_candidate_window_class("wetype_candidate"));
        assert!(is_candidate_window_class(
            "Microsoft.IME.UIManager.CandidateWindow.Host"
        ));
        assert!(is_candidate_window_class("SoPY_Comp"));
        assert!(is_candidate_window_class("Weasel"));

        // Must NOT match decoration/emoji/menu, settings, background helpers, status bars, or generic app windows
        assert!(!is_candidate_window_class(
            "WeType.NativeCandidate.Decoration.v2"
        ));
        assert!(!is_candidate_window_class(
            "WeType.NativeCandidateMenu.Direct2D.v1"
        ));
        assert!(!is_candidate_window_class(
            "WeType.NativeLargeEmoji.Direct2D.v1"
        ));
        assert!(!is_candidate_window_class("wetype.flutter.setting"));
        assert!(!is_candidate_window_class("wetype.server.window"));
        assert!(!is_candidate_window_class("wetype.update.util.window"));
        assert!(!is_candidate_window_class("WetypeRenderer"));
        assert!(!is_candidate_window_class("Windows.UI.Core.CoreWindow"));
        assert!(!is_candidate_window_class("SoPY_Status"));
        assert!(!is_candidate_window_class("Chrome_WidgetWin_1"));
        assert!(!is_candidate_window_class(""));
        assert!(!is_any_candidate_window_visible());
    }

    #[test]
    fn pending_verify_schedules_30ms_then_40ms_then_stops() {
        let t0 = Instant::now();
        let stage0 = PendingVerify::start(1234, InputMode::En, t0);
        assert_eq!(stage0.stage, 0);
        assert_eq!(stage0.desired, InputMode::En);
        assert_eq!(stage0.due_at.duration_since(t0), VERIFY_STAGE1_DELAY);

        let t1 = stage0.due_at;
        let stage1 = stage0
            .advance(t1)
            .expect("stage 0 should advance to stage 1");
        assert_eq!(stage1.stage, 1);
        assert_eq!(stage1.desired, InputMode::En);
        assert_eq!(stage1.due_at.duration_since(t1), VERIFY_STAGE2_DELAY);
        assert_eq!(
            stage1.due_at.duration_since(t0),
            VERIFY_STAGE1_DELAY + VERIFY_STAGE2_DELAY
        );

        let t2 = stage1.due_at;
        assert!(stage1.advance(t2).is_none());
    }

    #[test]
    fn rebound_action_reapplies_cleanly_without_open_one_for_wetype_en() {
        // Matching state -> no-op
        assert_eq!(
            decide_rebound_action(InputMode::En, InputMode::En, ImeAdapter::WeType, 0, 0, 0),
            ReboundAction::Matches
        );
        // Any mismatch on WeType or MsPinyin -> clean adapter-native re-apply (never open=1 for WeType EN)
        assert_eq!(
            decide_rebound_action(InputMode::En, InputMode::Cn, ImeAdapter::WeType, 0, 1, 1025),
            ReboundAction::ReapplyStandard
        );
        assert_eq!(
            decide_rebound_action(InputMode::En, InputMode::Cn, ImeAdapter::WeType, 1, 1, 0),
            ReboundAction::ReapplyStandard
        );
        assert_eq!(
            decide_rebound_action(InputMode::Cn, InputMode::En, ImeAdapter::WeType, 1, 0, 0),
            ReboundAction::ReapplyStandard
        );
        assert_eq!(
            decide_rebound_action(
                InputMode::En,
                InputMode::Cn,
                ImeAdapter::MsPinyin,
                1,
                1,
                1025
            ),
            ReboundAction::ReapplyStandard
        );
    }

    #[test]
    fn deterministic_cn_en_decode() {
        assert_eq!(decode_cn_en_state(0, 0), InputMode::En);
        assert_eq!(decode_cn_en_state(0, 1025), InputMode::En);
        assert_eq!(decode_cn_en_state(1, 0), InputMode::En);
        assert_eq!(decode_cn_en_state(1, 1024), InputMode::En);
        assert_eq!(decode_cn_en_state(1, 1), InputMode::Cn);
        assert_eq!(decode_cn_en_state(1, 1025), InputMode::Cn);

        // WeType 3.0.3.11 uses ONLY OPENCLOSE (no CONVERSION compartment): open=1 is ALWAYS CN.
        assert_eq!(
            decode_cn_en_state_for_adapter(ImeAdapter::WeType, 1, 0),
            InputMode::Cn
        );
        assert_eq!(
            decode_cn_en_state_for_adapter(ImeAdapter::WeType, 1, 1025),
            InputMode::Cn
        );
        assert_eq!(
            decode_cn_en_state_for_adapter(ImeAdapter::WeType, 0, 1025),
            InputMode::En
        );
        assert_eq!(
            decode_cn_en_state_for_adapter(ImeAdapter::MsPinyin, 1, 0),
            InputMode::En
        );
    }

    #[test]
    fn circuit_breaker_opens_on_uipi_and_repeated_timeouts() {
        let mut cb = CircuitBreaker::new();
        assert!(cb.is_open(42).is_none());

        // Single timeout does not open breaker yet.
        cb.record_error(42, &ImeErrorKind::Timeout);
        assert!(cb.is_open(42).is_none());

        // Second consecutive timeout opens breaker.
        cb.record_error(42, &ImeErrorKind::Timeout);
        assert!(matches!(cb.is_open(42), Some(ImeErrorKind::Timeout)));

        // Success clears breaker.
        cb.record_success(42);
        assert!(cb.is_open(42).is_none());

        // Single UIPI denial immediately opens breaker.
        cb.record_error(99, &ImeErrorKind::UiPiDenied);
        assert!(matches!(cb.is_open(99), Some(ImeErrorKind::UiPiDenied)));
    }
}
