pub mod bypass;
pub mod caret;
pub mod fsm;
pub mod hooks;
pub mod ime_worker;
pub mod rules;
pub mod win_events;

use crate::config::{AppConfig, InputMode};
use crate::engine::hooks::HookThreadHandle;
use crate::engine::ime_worker::{
    encode_caps_action, encode_cn_composing_action, encode_key_action, ImeWorkerHandle,
    SharedEngineState, WorkerCmd,
};
use crate::engine::rules::RuleEngine;
use crate::engine::win_events::WinEventThreadHandle;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    ModeChanged {
        mode: InputMode,
        latency_ms: Option<f64>,
        show_hud: bool,
        caret_rect: Option<CaretRect>,
    },
    ImeError {
        process: String,
        reason: String,
        is_uipi: bool,
    },
    ActiveWindowChanged {
        process: String,
        bypassed: bool,
    },
}

struct EngineThreads {
    win_events: WinEventThreadHandle,
    hooks: HookThreadHandle,
    worker: ImeWorkerHandle,
}

pub struct EngineHandle {
    shared: Arc<SharedEngineState>,
    threads: Mutex<Option<EngineThreads>>,
}

impl EngineHandle {
    pub fn start(
        mut config: AppConfig,
        event_cb: Arc<dyn Fn(EngineEvent) + Send + Sync>,
    ) -> Result<Self, String> {
        config.normalize();
        let shared = SharedEngineState::new(config, event_cb);

        let mut worker = ImeWorkerHandle::start(Arc::clone(&shared))?;
        let mut hooks = match HookThreadHandle::start(Arc::clone(&shared), worker.sender()) {
            Ok(h) => h,
            Err(e) => {
                worker.shutdown();
                return Err(e);
            }
        };
        let win_events = match WinEventThreadHandle::start(
            Arc::clone(&shared),
            worker.sender(),
            hooks.thread_id(),
        ) {
            Ok(w) => w,
            Err(e) => {
                hooks.shutdown();
                worker.shutdown();
                return Err(e);
            }
        };

        Ok(Self {
            shared,
            threads: Mutex::new(Some(EngineThreads {
                win_events,
                hooks,
                worker,
            })),
        })
    }

    pub fn update_config(&self, mut config: AppConfig) {
        config.normalize();
        let new_rules = RuleEngine::from_config(&config);
        let tap_timeout = config.keys.tap_timeout_ms;
        let ls = encode_key_action(config.keys.left_shift);
        let rs = encode_key_action(config.keys.right_shift);
        let caps = encode_caps_action(config.keys.caps_lock);
        let cn_composing = encode_cn_composing_action(config.keys.cn_composing_action);

        if let Ok(mut cfg_guard) = self.shared.config.write() {
            *cfg_guard = config;
        }
        if let Ok(mut rules_guard) = self.shared.rules.write() {
            *rules_guard = new_rules;
        }
        self.shared
            .tap_timeout_ms
            .store(tap_timeout, Ordering::Relaxed);
        self.shared.left_shift_action.store(ls, Ordering::Relaxed);
        self.shared.right_shift_action.store(rs, Ordering::Relaxed);
        self.shared.caps_lock_action.store(caps, Ordering::Relaxed);
        self.shared
            .cn_composing_action
            .store(cn_composing, Ordering::Relaxed);

        if let Ok(guard) = self.threads.lock() {
            if let Some(threads) = guard.as_ref() {
                threads.hooks.notify_reset();
                threads.win_events.reconfigure();
                threads.worker.send_nonblocking(WorkerCmd::RefreshAdapter);
            }
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::Relaxed);
        if let Ok(guard) = self.threads.lock() {
            if let Some(threads) = guard.as_ref() {
                threads.hooks.notify_reset();
            }
        }
    }

    pub fn trigger_mode(&self, mode: InputMode) -> Result<(InputMode, f64), String> {
        let worker_tx = {
            let guard = self
                .threads
                .lock()
                .map_err(|_| "engine lock poisoned".to_string())?;
            let Some(threads) = guard.as_ref() else {
                return Err("engine already shut down".to_string());
            };
            threads.worker.sender()
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        worker_tx
            .try_send(WorkerCmd::ManualTrigger {
                mode,
                reply: reply_tx,
            })
            .map_err(|_| "ime worker queue full or closed".to_string())?;
        reply_rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .map_err(|_| "ime worker timed out".to_string())?
    }

    pub fn current_mode(&self) -> InputMode {
        self.shared.current_mode()
    }

    pub fn last_uipi_denied_process(&self) -> Option<String> {
        self.shared.last_uipi_denied_process()
    }

    pub fn shutdown(&self) {
        if let Ok(mut guard) = self.threads.lock() {
            if let Some(mut threads) = guard.take() {
                threads.win_events.shutdown();
                threads.hooks.shutdown();
                threads.worker.shutdown();
            }
        }
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}
