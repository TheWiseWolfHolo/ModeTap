use crate::config::AppBehavior;
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};

/// Built-in remote desktop and VM console processes where local solo-tap Shift
/// switching would desynchronize host/guest IME state.
pub const BUILTIN_BYPASS_PROCESSES: &[&str] = &[
    "mstsc.exe",
    "msrdc.exe",
    "vmware-vmx.exe",
    "virtualboxvm.exe",
    "parsec.exe",
    "moonlight.exe",
];

pub fn is_builtin_bypass_process(process_name: &str) -> bool {
    let lower = process_name.trim().to_ascii_lowercase();
    BUILTIN_BYPASS_PROCESSES.iter().any(|&p| p == lower)
}

/// Zero-polling Shell32 query for exclusive D3D fullscreen games.
pub fn is_fullscreen_d3d_game() -> bool {
    unsafe {
        match SHQueryUserNotificationState() {
            Ok(state) => state == QUNS_RUNNING_D3D_FULL_SCREEN,
            Err(_) => false,
        }
    }
}

pub fn should_bypass(
    process_name: &str,
    behavior: AppBehavior,
    fullscreen_game_bypass: bool,
) -> bool {
    if behavior == AppBehavior::Pause {
        return true;
    }
    if is_builtin_bypass_process(process_name) {
        return true;
    }
    if fullscreen_game_bypass && is_fullscreen_d3d_game() {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_builtin_rdp_and_vm_processes_case_insensitively() {
        assert!(is_builtin_bypass_process("mstsc.exe"));
        assert!(is_builtin_bypass_process("MSTSC.EXE"));
        assert!(is_builtin_bypass_process("VMware-VMX.exe"));
        assert!(is_builtin_bypass_process("VirtualBoxVM.exe"));
        assert!(is_builtin_bypass_process("parsec.exe"));
        assert!(is_builtin_bypass_process("moonlight.exe"));
        assert!(!is_builtin_bypass_process("Weixin.exe"));
        assert!(!is_builtin_bypass_process("Code.exe"));
    }

    #[test]
    fn pause_behavior_always_bypasses() {
        assert!(should_bypass("notepad.exe", AppBehavior::Pause, false));
        assert!(!should_bypass("notepad.exe", AppBehavior::Normal, false));
    }
}
