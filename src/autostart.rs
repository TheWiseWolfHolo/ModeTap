use crate::config::{GeneralConfig, APP_NAME};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const ELEVATED_TASK_NAME: &str = "ModeTap.Elevated";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn sync_autostart(general: &GeneralConfig) -> Result<(), String> {
    // Never mutate user startup registry/tasks during isolated test runs.
    if std::env::var_os("MODETAP_DATA_DIR").is_some() {
        return Ok(());
    }

    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_str = exe.to_string_lossy().to_string();

    if !general.autostart {
        let _ = delete_hkcu_run();
        let _ = delete_scheduled_task();
        return Ok(());
    }

    if general.run_elevated {
        let _ = delete_hkcu_run();
        create_elevated_scheduled_task(&exe_str, general.language.is_chinese())?;
    } else {
        let _ = delete_scheduled_task();
        write_hkcu_run(&exe_str)?;
    }
    Ok(())
}

fn write_hkcu_run(exe_path: &str) -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let value_name = to_wide(APP_NAME);
    let quoted = format!("\"{exe_path}\"");
    let data_wide = to_wide(&quoted);
    let data_bytes: Vec<u8> = data_wide.iter().flat_map(|w| w.to_le_bytes()).collect();

    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("open HKCU Run failed: {e}"))?;

        let res = RegSetValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            Some(0),
            REG_SZ,
            Some(&data_bytes),
        )
        .ok()
        .map_err(|e| format!("write HKCU Run failed: {e}"));
        let _ = RegCloseKey(hkey);
        res
    }
}

fn delete_hkcu_run() -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let value_name = to_wide(APP_NAME);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
    Ok(())
}

fn create_elevated_scheduled_task(exe_path: &str, zh: bool) -> Result<(), String> {
    let tr = format!("\"{exe_path}\"");
    let output = Command::new("schtasks.exe")
        .args([
            "/Create",
            "/TN",
            ELEVATED_TASK_NAME,
            "/TR",
            &tr,
            "/SC",
            "ONLOGON",
            "/RL",
            "HIGHEST",
            "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("launch schtasks failed: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if zh {
            Err(format!(
                "注册免 UAC 管理员自启动任务失败（请先以管理员身份运行 ModeTap）: {}",
                stderr.trim()
            ))
        } else {
            Err(format!(
                "Failed to register elevated startup task (run ModeTap as Administrator first): {}",
                stderr.trim()
            ))
        }
    }
}

fn delete_scheduled_task() -> Result<(), String> {
    let _ = Command::new("schtasks.exe")
        .args(["/Delete", "/TN", ELEVATED_TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    Ok(())
}

pub fn create_shortcuts(start_menu: bool, desktop: bool) -> Result<Vec<String>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_dir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let exe_str = exe.to_string_lossy().to_string();

    let mut targets: Vec<PathBuf> = Vec::new();
    if start_menu {
        if let Ok(appdata) = std::env::var("APPDATA") {
            targets.push(
                PathBuf::from(appdata)
                    .join(r"Microsoft\Windows\Start Menu\Programs")
                    .join(format!("{APP_NAME}.lnk")),
            );
        }
    }
    if desktop {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            targets.push(
                PathBuf::from(profile)
                    .join("Desktop")
                    .join(format!("{APP_NAME}.lnk")),
            );
        }
    }

    let mut created = Vec::new();
    for lnk in targets {
        let lnk_str = lnk.to_string_lossy().to_string();
        let script = r#"$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut($env:MODETAP_SC_LNK); $s.TargetPath = $env:MODETAP_SC_EXE; $s.WorkingDirectory = $env:MODETAP_SC_DIR; $s.IconLocation = "$env:MODETAP_SC_EXE,0"; $s.Description = 'ModeTap'; $s.Save()"#;
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("MODETAP_SC_LNK", &lnk_str)
            .env("MODETAP_SC_EXE", &exe_str)
            .env("MODETAP_SC_DIR", &exe_dir)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("create shortcut {lnk_str} failed: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("create shortcut {lnk_str} failed: {}", err.trim()));
        }
        created.push(lnk_str);
    }
    Ok(created)
}
