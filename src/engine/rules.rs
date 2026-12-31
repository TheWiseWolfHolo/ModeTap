use crate::config::{AppBehavior, AppConfig, AppFocusAction, AppRule, CapsAction, KeyAction};

#[derive(Debug, Clone)]
pub struct WindowContext {
    pub process: String,
    pub class_name: String,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveAppPolicy {
    pub on_focus: AppFocusAction,
    pub behavior: AppBehavior,
    pub left_shift: KeyAction,
    pub right_shift: KeyAction,
    pub caps_lock: CapsAction,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    process_lower: String,
    process_stem_lower: String,
    window_class_lower: Option<String>,
    title_contains_lower: Option<String>,
    on_focus: AppFocusAction,
    behavior: AppBehavior,
    left_shift: Option<KeyAction>,
    right_shift: Option<KeyAction>,
    specificity: u32,
}

#[derive(Debug, Clone)]
pub struct RuleEngine {
    default_left_shift: KeyAction,
    default_right_shift: KeyAction,
    default_caps_lock: CapsAction,
    rules: Vec<CompiledRule>,
    needs_title: bool,
}

impl RuleEngine {
    pub fn from_config(config: &AppConfig) -> Self {
        let mut rules = Vec::new();
        let mut needs_title = false;

        for rule in &config.apps {
            if !rule.enabled {
                continue;
            }
            if let Some(compiled) = compile_rule(rule) {
                if compiled.title_contains_lower.is_some() {
                    needs_title = true;
                }
                rules.push(compiled);
            }
        }

        Self {
            default_left_shift: config.keys.left_shift,
            default_right_shift: config.keys.right_shift,
            default_caps_lock: config.keys.caps_lock,
            rules,
            needs_title,
        }
    }

    /// True only if at least one enabled rule filters on window title, allowing
    /// `win_events.rs` to skip subscribing to `EVENT_OBJECT_NAMECHANGE` otherwise.
    pub fn needs_title_events(&self) -> bool {
        self.needs_title
    }

    pub fn evaluate(&self, ctx: &WindowContext) -> EffectiveAppPolicy {
        let proc_lower = ctx.process.trim().to_ascii_lowercase();
        let proc_stem = proc_lower.strip_suffix(".exe").unwrap_or(&proc_lower);
        let class_lower = ctx.class_name.trim().to_ascii_lowercase();
        let title_lower = ctx.title.to_lowercase();

        let mut best: Option<&CompiledRule> = None;

        for rule in &self.rules {
            let proc_match =
                proc_lower == rule.process_lower || proc_stem == rule.process_stem_lower;
            if !proc_match {
                continue;
            }

            if let Some(ref expected_class) = rule.window_class_lower {
                if class_lower != *expected_class {
                    continue;
                }
            }

            if let Some(ref needle) = rule.title_contains_lower {
                if !title_lower.contains(needle.as_str()) {
                    continue;
                }
            }

            match best {
                Some(prev) if prev.specificity >= rule.specificity => {}
                _ => best = Some(rule),
            }
        }

        if let Some(matched) = best {
            EffectiveAppPolicy {
                on_focus: matched.on_focus,
                behavior: matched.behavior,
                left_shift: matched.left_shift.unwrap_or(self.default_left_shift),
                right_shift: matched.right_shift.unwrap_or(self.default_right_shift),
                caps_lock: self.default_caps_lock,
            }
        } else {
            EffectiveAppPolicy {
                on_focus: AppFocusAction::Keep,
                behavior: AppBehavior::Normal,
                left_shift: self.default_left_shift,
                right_shift: self.default_right_shift,
                caps_lock: self.default_caps_lock,
            }
        }
    }
}

fn compile_rule(rule: &AppRule) -> Option<CompiledRule> {
    let trimmed = rule.process.trim();
    if trimmed.is_empty() {
        return None;
    }
    let process_lower = trimmed.to_ascii_lowercase();
    let process_stem_lower = process_lower
        .strip_suffix(".exe")
        .unwrap_or(&process_lower)
        .to_string();

    let window_class_lower = rule
        .window_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    let title_contains_lower = rule
        .title_contains
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase());

    let mut specificity = 100u32;
    if window_class_lower.is_some() {
        specificity += 20;
    }
    if let Some(ref title) = title_contains_lower {
        specificity += 10 + (title.chars().count().min(50) as u32);
    }

    Some(CompiledRule {
        process_lower,
        process_stem_lower,
        window_class_lower,
        title_contains_lower,
        on_focus: rule.on_focus,
        behavior: rule.behavior,
        left_shift: rule.left_shift,
        right_shift: rule.right_shift,
        specificity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ctx(process: &str, class_name: &str, title: &str) -> WindowContext {
        WindowContext {
            process: process.to_string(),
            class_name: class_name.to_string(),
            title: title.to_string(),
        }
    }

    #[test]
    fn defaults_apply_when_no_rule_matches() {
        let cfg = AppConfig::default();
        let engine = RuleEngine::from_config(&cfg);
        assert!(!engine.needs_title_events());

        let policy = engine.evaluate(&make_ctx("notepad.exe", "Notepad", "Untitled"));
        assert_eq!(policy.on_focus, AppFocusAction::Keep);
        assert_eq!(policy.behavior, AppBehavior::Normal);
        assert_eq!(policy.left_shift, KeyAction::En);
        assert_eq!(policy.right_shift, KeyAction::Cn);
    }

    #[test]
    fn non_empty_class_and_title_auto_activate_and_rank_by_specificity() {
        let mut cfg = AppConfig::default();
        cfg.apps.push(AppRule {
            process: "Code.exe".into(),
            enabled: true,
            on_focus: AppFocusAction::En,
            behavior: AppBehavior::Normal,
            ..Default::default()
        });
        cfg.apps.push(AppRule {
            process: "Code.exe".into(),
            enabled: true,
            on_focus: AppFocusAction::Cn,
            behavior: AppBehavior::Pause,
            window_class: Some("Chrome_WidgetWin_1".into()),
            title_contains: Some("Notes".into()),
            left_shift: Some(KeyAction::None),
            right_shift: None,
        });

        let engine = RuleEngine::from_config(&cfg);
        assert!(engine.needs_title_events());

        // Specific match wins over broad process match.
        let p1 = engine.evaluate(&make_ctx(
            "CODE.EXE",
            "Chrome_WidgetWin_1",
            "Notes - Visual Studio Code",
        ));
        assert_eq!(p1.on_focus, AppFocusAction::Cn);
        assert_eq!(p1.behavior, AppBehavior::Pause);
        assert_eq!(p1.left_shift, KeyAction::None);
        assert_eq!(p1.right_shift, KeyAction::Cn);

        // Wrong title falls back to process-only rule (no silent ignore of title!).
        let p2 = engine.evaluate(&make_ctx("Code.exe", "Chrome_WidgetWin_1", "Settings"));
        assert_eq!(p2.on_focus, AppFocusAction::En);
        assert_eq!(p2.behavior, AppBehavior::Normal);
        assert_eq!(p2.left_shift, KeyAction::En);
    }

    #[test]
    fn disabled_rule_is_ignored() {
        let mut cfg = AppConfig::default();
        cfg.apps.push(AppRule {
            process: "WindowsTerminal.exe".into(),
            enabled: false,
            on_focus: AppFocusAction::En,
            behavior: AppBehavior::Pause,
            ..Default::default()
        });

        let engine = RuleEngine::from_config(&cfg);
        let p = engine.evaluate(&make_ctx(
            "WindowsTerminal.exe",
            "CASCADIA_HOSTING_WINDOW_CLASS",
            "",
        ));
        assert_eq!(p.on_focus, AppFocusAction::Keep);
        assert_eq!(p.behavior, AppBehavior::Normal);
    }
}
