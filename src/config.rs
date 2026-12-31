use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "ModeTap";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    Cn,
    En,
    Caps,
}

impl InputMode {
    pub fn label(self) -> &'static str {
        match self {
            InputMode::Cn => "中",
            InputMode::En => "EN",
            InputMode::Caps => "CAPS",
        }
    }

    pub fn tray_glyph(self) -> &'static str {
        match self {
            InputMode::Cn => "中",
            InputMode::En => "A",
            InputMode::Caps => "⇪",
        }
    }

    pub fn parse_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cn" | "zh" | "zh-cn" | "chinese" | "中" => Some(InputMode::Cn),
            "en" | "us" | "english" | "英" => Some(InputMode::En),
            "caps" | "capslock" | "caps_lock" | "大" => Some(InputMode::Caps),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyAction {
    En,
    Cn,
    Toggle,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapsAction {
    Native,
    Toggle,
    En,
    Cn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CnComposingAction {
    None,
    #[default]
    CommitRaw,
    CommitCandidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Language {
    #[serde(rename = "auto")]
    #[default]
    Auto,
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en-US")]
    EnUs,
}

impl Language {
    pub fn is_chinese(self) -> bool {
        match self {
            Language::ZhCn => true,
            Language::EnUs => false,
            Language::Auto => system_ui_is_chinese(),
        }
    }
}

/// Queries the Windows user UI language and returns `true` when the primary
/// language identifier is `LANG_CHINESE` (`0x04`).
pub fn system_ui_is_chinese() -> bool {
    let lang_id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    (lang_id & 0x03FF) == 0x04
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    Auto,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudAnchor {
    CaretOrBottom,
    #[default]
    BottomCenter,
    WindowTop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudSize {
    #[default]
    Compact,
    Standard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppFocusAction {
    #[default]
    Keep,
    En,
    Cn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppBehavior {
    #[default]
    Normal,
    Pause,
    IgnoreSwitch,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}
fn default_true() -> bool {
    true
}
fn default_tap_timeout_ms() -> u32 {
    230
}
fn default_left_shift() -> KeyAction {
    KeyAction::En
}
fn default_right_shift() -> KeyAction {
    KeyAction::Cn
}
fn default_caps_lock() -> CapsAction {
    CapsAction::Native
}
fn default_hud_duration_ms() -> u32 {
    750
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub autostart: bool,
    pub run_elevated: bool,
    pub language: Language,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            autostart: false,
            run_elevated: false,
            language: Language::Auto,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeysConfig {
    #[serde(default = "default_tap_timeout_ms")]
    pub tap_timeout_ms: u32,
    #[serde(default = "default_true")]
    pub exit_caps_on_switch: bool,
    #[serde(default = "default_left_shift")]
    pub left_shift: KeyAction,
    #[serde(default = "default_right_shift")]
    pub right_shift: KeyAction,
    #[serde(default = "default_caps_lock")]
    pub caps_lock: CapsAction,
    #[serde(default = "default_true")]
    pub fullscreen_game_bypass: bool,
    #[serde(default)]
    pub cn_composing_action: CnComposingAction,
}

impl Default for KeysConfig {
    fn default() -> Self {
        Self {
            tap_timeout_ms: default_tap_timeout_ms(),
            exit_caps_on_switch: true,
            left_shift: KeyAction::En,
            right_shift: KeyAction::Cn,
            caps_lock: CapsAction::Native,
            fullscreen_game_bypass: true,
            cn_composing_action: CnComposingAction::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HudConfig {
    pub enabled: bool,
    pub anchor: HudAnchor,
    pub size: HudSize,
    #[serde(default = "default_hud_duration_ms")]
    pub duration_ms: u32,
}

impl Default for HudConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            anchor: HudAnchor::BottomCenter,
            size: HudSize::Compact,
            duration_ms: default_hud_duration_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedbackConfig {
    pub theme: ThemePreference,
    #[serde(default = "default_true")]
    pub tray_badge: bool,
    pub window_border: bool,
    pub hud: HudConfig,
}

impl Default for FeedbackConfig {
    fn default() -> Self {
        Self {
            theme: ThemePreference::Auto,
            tray_badge: true,
            window_border: false,
            hud: HudConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRule {
    pub process: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub on_focus: AppFocusAction,
    pub behavior: AppBehavior,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_contains: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_class: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_shift: Option<KeyAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_shift: Option<KeyAction>,
}

impl Default for AppRule {
    fn default() -> Self {
        Self {
            process: String::new(),
            enabled: true,
            on_focus: AppFocusAction::Keep,
            behavior: AppBehavior::Normal,
            title_contains: None,
            window_class: None,
            left_shift: None,
            right_shift: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub general: GeneralConfig,
    pub keys: KeysConfig,
    pub feedback: FeedbackConfig,
    #[serde(default)]
    pub apps: Vec<AppRule>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            general: GeneralConfig::default(),
            keys: KeysConfig::default(),
            feedback: FeedbackConfig::default(),
            apps: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn normalize(&mut self) {
        self.schema_version = SCHEMA_VERSION;
        self.keys.tap_timeout_ms = self.keys.tap_timeout_ms.clamp(120, 500);
        self.feedback.hud.duration_ms = self.feedback.hud.duration_ms.clamp(400, 1500);
        for rule in &mut self.apps {
            rule.process = rule.process.trim().to_string();
            rule.title_contains = rule
                .title_contains
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            rule.window_class = rule
                .window_class
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
        self.apps.retain(|r| !r.process.is_empty());
    }
}

#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub logs_dir: PathBuf,
    pub is_portable: bool,
}

impl DataPaths {
    pub fn from_root(root: PathBuf, is_portable: bool) -> Self {
        let config_file = root.join("config.toml");
        let logs_dir = root.join("logs");
        Self {
            root,
            config_file,
            logs_dir,
            is_portable,
        }
    }

    pub fn ensure_dirs(&self) -> Result<(), String> {
        fs::create_dir_all(&self.root)
            .map_err(|e| format!("create data dir {:?} failed: {e}", self.root))?;
        fs::create_dir_all(&self.logs_dir)
            .map_err(|e| format!("create logs dir {:?} failed: {e}", self.logs_dir))?;
        Ok(())
    }
}

pub fn resolve_data_paths() -> DataPaths {
    let override_dir = std::env::var("MODETAP_DATA_DIR").ok();
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(Path::parent);
    let appdata = std::env::var("APPDATA").ok();
    resolve_data_paths_inner(override_dir.as_deref(), exe_dir, appdata.as_deref())
}

fn resolve_data_paths_inner(
    override_dir: Option<&str>,
    exe_dir: Option<&Path>,
    appdata: Option<&str>,
) -> DataPaths {
    if let Some(trimmed) = override_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return DataPaths::from_root(PathBuf::from(trimmed), false);
    }

    if let Some(dir) = exe_dir {
        if dir.join("portable").exists() {
            return DataPaths::from_root(dir.join("data"), true);
        }
        if dir.join("config.toml").exists() {
            return DataPaths::from_root(dir.to_path_buf(), true);
        }
    }

    if let Some(trimmed) = appdata.map(str::trim).filter(|s| !s.is_empty()) {
        return DataPaths::from_root(PathBuf::from(trimmed).join(APP_NAME), false);
    }

    let fallback = exe_dir
        .map(|d| d.join("data"))
        .unwrap_or_else(|| PathBuf::from("data"));
    DataPaths::from_root(fallback, false)
}

pub fn load_config_file(path: &Path) -> Result<AppConfig, String> {
    let raw =
        fs::read_to_string(path).map_err(|e| format!("read config {:?} failed: {e}", path))?;
    let mut cfg: AppConfig =
        toml::from_str(&raw).map_err(|e| format!("parse config {:?} failed: {e}", path))?;
    cfg.normalize();
    Ok(cfg)
}

pub fn serialize_config(cfg: &AppConfig) -> Result<String, String> {
    toml::to_string_pretty(cfg).map_err(|e| format!("serialize config failed: {e}"))
}

pub fn save_config(paths: &DataPaths, cfg: &AppConfig) -> Result<(), String> {
    paths.ensure_dirs()?;
    let mut normalized = cfg.clone();
    normalized.normalize();
    let content = serialize_config(&normalized)?;
    let tmp = paths.config_file.with_extension("toml.tmp");
    fs::write(&tmp, content.as_bytes())
        .map_err(|e| format!("write temp config {:?} failed: {e}", tmp))?;
    if paths.config_file.exists() {
        let _ = fs::remove_file(&paths.config_file);
    }
    fs::rename(&tmp, &paths.config_file)
        .map_err(|e| format!("replace config {:?} failed: {e}", paths.config_file))?;
    Ok(())
}

pub fn load_or_init_config(paths: &DataPaths) -> Result<AppConfig, String> {
    paths.ensure_dirs()?;
    if paths.config_file.exists() {
        return load_config_file(&paths.config_file);
    }

    let cfg = AppConfig::default();
    save_config(paths, &cfg)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_normalize_and_toml_roundtrip() {
        let mut cfg = AppConfig::default();
        assert!(!cfg.feedback.hud.enabled);
        cfg.keys.tap_timeout_ms = 9999;
        cfg.feedback.hud.duration_ms = 10;
        cfg.apps.push(AppRule {
            process: "  Code.exe  ".to_string(),
            title_contains: Some("   ".to_string()),
            window_class: Some("  Chrome_WidgetWin_1  ".to_string()),
            ..Default::default()
        });
        cfg.apps.push(AppRule {
            process: "   ".to_string(),
            ..Default::default()
        });

        cfg.normalize();
        assert_eq!(cfg.keys.tap_timeout_ms, 500);
        assert_eq!(cfg.feedback.hud.duration_ms, 400);
        assert_eq!(cfg.apps.len(), 1);
        assert_eq!(cfg.apps[0].process, "Code.exe");
        assert_eq!(cfg.apps[0].title_contains, None);
        assert_eq!(
            cfg.apps[0].window_class.as_deref(),
            Some("Chrome_WidgetWin_1")
        );

        let text = serialize_config(&cfg).expect("serialize");
        let parsed: AppConfig = toml::from_str(&text).expect("parse");
        assert_eq!(parsed, cfg);
    }

    #[test]
    fn resolve_data_paths_precedence_and_appdata_default() {
        let base = std::env::temp_dir().join(format!("modetap-paths-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let appdata = base.join("roaming");
        let exe_dir = base.join("bin");
        fs::create_dir_all(&exe_dir).unwrap();

        // 1. Default non-portable uses %APPDATA%\ModeTap.
        let p_default =
            resolve_data_paths_inner(None, Some(&exe_dir), Some(&appdata.to_string_lossy()));
        assert_eq!(p_default.root, appdata.join("ModeTap"));
        assert!(!p_default.is_portable);

        // 2. Last-resort fallback without APPDATA uses <exe_dir>\data.
        let p_fallback = resolve_data_paths_inner(None, Some(&exe_dir), None);
        assert_eq!(p_fallback.root, exe_dir.join("data"));
        assert!(!p_fallback.is_portable);

        // 3. Sibling config.toml enables portable mode in <exe_dir>.
        fs::write(exe_dir.join("config.toml"), b"").unwrap();
        let p_cfg =
            resolve_data_paths_inner(None, Some(&exe_dir), Some(&appdata.to_string_lossy()));
        assert_eq!(p_cfg.root, exe_dir);
        assert!(p_cfg.is_portable);

        // 4. Sibling portable marker takes precedence over sibling config.toml.
        fs::write(exe_dir.join("portable"), b"").unwrap();
        let p_marker =
            resolve_data_paths_inner(None, Some(&exe_dir), Some(&appdata.to_string_lossy()));
        assert_eq!(p_marker.root, exe_dir.join("data"));
        assert!(p_marker.is_portable);

        // 5. MODETAP_DATA_DIR overrides everything.
        let custom = base.join("custom");
        let p_override = resolve_data_paths_inner(
            Some(&custom.to_string_lossy()),
            Some(&exe_dir),
            Some(&appdata.to_string_lossy()),
        );
        assert_eq!(p_override.root, custom);
        assert!(!p_override.is_portable);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cn_composing_action_defaults_and_roundtrips() {
        let def = AppConfig::default();
        assert_eq!(def.keys.cn_composing_action, CnComposingAction::CommitRaw);

        // Existing config.toml without cn_composing_action must seamlessly default to CommitRaw.
        let minimal_toml = r#"
schema_version = 1

[keys]
left_shift = "en"
right_shift = "cn"
"#;
        let parsed_default: AppConfig = toml::from_str(minimal_toml).expect("parse minimal toml");
        assert_eq!(
            parsed_default.keys.cn_composing_action,
            CnComposingAction::CommitRaw
        );

        for (variant, expected_token) in [
            (CnComposingAction::None, r#"cn_composing_action = "none""#),
            (
                CnComposingAction::CommitRaw,
                r#"cn_composing_action = "commit_raw""#,
            ),
            (
                CnComposingAction::CommitCandidate,
                r#"cn_composing_action = "commit_candidate""#,
            ),
        ] {
            let mut cfg = AppConfig::default();
            cfg.keys.cn_composing_action = variant;
            let text = serialize_config(&cfg).expect("serialize");
            assert!(
                text.contains(expected_token),
                "expected `{expected_token}` in:\n{text}"
            );
            let roundtrip: AppConfig = toml::from_str(&text).expect("parse roundtrip");
            assert_eq!(roundtrip.keys.cn_composing_action, variant);
        }
    }
}
