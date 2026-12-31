use std::time::Instant;

pub const VK_LBUTTON: u16 = 0x01;
pub const VK_RBUTTON: u16 = 0x02;
pub const VK_MBUTTON: u16 = 0x04;
pub const VK_XBUTTON1: u16 = 0x05;
pub const VK_XBUTTON2: u16 = 0x06;
pub const VK_LSHIFT: u16 = 0xA0;
pub const VK_RSHIFT: u16 = 0xA1;
pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_CAPITAL: u16 = 0x14;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RWIN: u16 = 0x5C;
pub const VK_LCONTROL: u16 = 0xA2;
pub const VK_RCONTROL: u16 = 0xA3;
pub const VK_LMENU: u16 = 0xA4;
pub const VK_RMENU: u16 = 0xA5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrackedKey {
    LeftShift,
    RightShift,
    CapsLock,
}

impl TrackedKey {
    pub fn from_vk(vk: u16) -> Option<Self> {
        match vk {
            VK_LSHIFT => Some(Self::LeftShift),
            VK_RSHIFT => Some(Self::RightShift),
            VK_CAPITAL => Some(Self::CapsLock),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierState {
    Idle,
    Candidate { press_ms: u64 },
    Tainted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
    X1 = 3,
    X2 = 4,
}

impl MouseButton {
    fn mask(self) -> u8 {
        1u8 << (self as u8)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    KeyDown {
        vk: u16,
        injected: bool,
        now_ms: u64,
    },
    KeyUp {
        vk: u16,
        injected: bool,
        now_ms: u64,
    },
    MouseButtonDown(MouseButton),
    MouseButtonUp(MouseButton),
    MouseWheel,
    ForegroundChanged,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FsmDecision {
    /// ModeTap solo-tap action to execute, if any.
    pub trigger: Option<TrackedKey>,
    /// When `Some(vk)`, this `LShift`/`RShift` released without any intervening
    /// non-self `KeyDown`, meaning native IMEs (WeType / MS Pinyin) would see a
    /// naked solo Shift tap and toggle CN/EN unless masked with `vkE8`.
    pub mask_shift_up: Option<u16>,
}

impl FsmDecision {
    pub const NONE: Self = Self {
        trigger: None,
        mask_shift_up: None,
    };
}

/// Pure, allocation-free, unit-testable finite state machine for solo-tap modifier detection
/// and native-IME Shift-toggle conflict shielding.
#[derive(Debug, Clone)]
pub struct SoloTapFsm {
    tap_timeout_ms: u64,
    left_shift: ModifierState,
    right_shift: ModifierState,
    caps_lock: ModifierState,
    left_shift_intervening_keydown: bool,
    right_shift_intervening_keydown: bool,
    /// Bitset for all 256 virtual key codes currently physically pressed.
    keys_down: [u64; 4],
    /// Bitmask of currently pressed mouse buttons.
    mouse_buttons_down: u8,
}

impl SoloTapFsm {
    pub fn new(tap_timeout_ms: u64) -> Self {
        Self {
            tap_timeout_ms: tap_timeout_ms.clamp(120, 500),
            left_shift: ModifierState::Idle,
            right_shift: ModifierState::Idle,
            caps_lock: ModifierState::Idle,
            left_shift_intervening_keydown: false,
            right_shift_intervening_keydown: false,
            keys_down: [0; 4],
            mouse_buttons_down: 0,
        }
    }

    pub fn set_tap_timeout_ms(&mut self, timeout_ms: u64) {
        self.tap_timeout_ms = timeout_ms.clamp(120, 500);
    }

    pub fn tap_timeout_ms(&self) -> u64 {
        self.tap_timeout_ms
    }

    pub fn state_of(&self, key: TrackedKey) -> ModifierState {
        match key {
            TrackedKey::LeftShift => self.left_shift,
            TrackedKey::RightShift => self.right_shift,
            TrackedKey::CapsLock => self.caps_lock,
        }
    }

    fn state_mut(&mut self, key: TrackedKey) -> &mut ModifierState {
        match key {
            TrackedKey::LeftShift => &mut self.left_shift,
            TrackedKey::RightShift => &mut self.right_shift,
            TrackedKey::CapsLock => &mut self.caps_lock,
        }
    }

    fn set_key_down(&mut self, vk: u16, down: bool) {
        let idx = (vk as usize) & 0xFF;
        let word = idx >> 6;
        let bit = 1u64 << (idx & 63);
        if down {
            self.keys_down[word] |= bit;
        } else {
            self.keys_down[word] &= !bit;
        }
    }

    fn is_key_down(&self, vk: u16) -> bool {
        let idx = (vk as usize) & 0xFF;
        let word = idx >> 6;
        let bit = 1u64 << (idx & 63);
        (self.keys_down[word] & bit) != 0
    }

    fn any_other_modifier_down(&self, exclude_vk: u16) -> bool {
        let is_shift = exclude_vk == VK_LSHIFT || exclude_vk == VK_RSHIFT;
        const MODIFIERS: [u16; 11] = [
            VK_SHIFT,
            VK_CONTROL,
            VK_MENU,
            VK_LWIN,
            VK_RWIN,
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LCONTROL,
            VK_RCONTROL,
            VK_LMENU,
            VK_RMENU,
        ];
        MODIFIERS.iter().any(|&m| {
            if m == exclude_vk || (is_shift && m == VK_SHIFT) {
                false
            } else {
                self.is_key_down(m)
            }
        })
    }

    fn any_other_key_down(&self, exclude_vk: u16) -> bool {
        let idx = (exclude_vk as usize) & 0xFF;
        let ex_word = idx >> 6;
        let ex_bit = 1u64 << (idx & 63);

        // Also exclude generic VK_SHIFT when checking LShift/RShift, if OS ever reports it.
        let shift_idx = VK_SHIFT as usize;
        let sh_word = shift_idx >> 6;
        let sh_bit = 1u64 << (shift_idx & 63);
        let is_shift = exclude_vk == VK_LSHIFT || exclude_vk == VK_RSHIFT;

        for (w, &bits) in self.keys_down.iter().enumerate() {
            let mut masked = bits;
            if w == ex_word {
                masked &= !ex_bit;
            }
            if is_shift && w == sh_word {
                masked &= !sh_bit;
            }
            if masked != 0 {
                return true;
            }
        }
        false
    }

    /// Fast O(1) bit check for the hook hot path: returns `true` only when another key
    /// or any mouse button is currently recorded as down. Normal solo taps incur zero syscalls.
    pub fn has_any_other_down(&self, exclude_vk: u16) -> bool {
        self.mouse_buttons_down != 0 || self.any_other_key_down(exclude_vk)
    }

    /// Reconciles currently-set `keys_down` and `mouse_buttons_down` bits (plus any active
    /// tracked modifier states) against real OS key state (`GetAsyncKeyState`).
    /// Visits ONLY currently-set bits so the common empty case performs zero probes.
    pub fn prune_stale_keys<F>(&mut self, mut is_physically_down: F)
    where
        F: FnMut(u16) -> bool,
    {
        for word_idx in 0..4 {
            let mut bits = self.keys_down[word_idx];
            while bits != 0 {
                let tz = bits.trailing_zeros();
                bits &= bits - 1;
                let vk = ((word_idx << 6) as u16) + (tz as u16);
                if !is_physically_down(vk) {
                    self.set_key_down(vk, false);
                    match TrackedKey::from_vk(vk) {
                        Some(TrackedKey::LeftShift) => {
                            self.left_shift = ModifierState::Idle;
                            self.left_shift_intervening_keydown = false;
                        }
                        Some(TrackedKey::RightShift) => {
                            self.right_shift = ModifierState::Idle;
                            self.right_shift_intervening_keydown = false;
                        }
                        Some(TrackedKey::CapsLock) => {
                            self.caps_lock = ModifierState::Idle;
                        }
                        None => {}
                    }
                }
            }
        }

        // Also heal tracked modifier state if `keys_down` was cleared (e.g. across
        // ForegroundChanged) while a missed KeyUp left the tracked key non-Idle.
        if self.left_shift != ModifierState::Idle
            && !self.is_key_down(VK_LSHIFT)
            && !is_physically_down(VK_LSHIFT)
        {
            self.left_shift = ModifierState::Idle;
            self.left_shift_intervening_keydown = false;
        }
        if self.right_shift != ModifierState::Idle
            && !self.is_key_down(VK_RSHIFT)
            && !is_physically_down(VK_RSHIFT)
        {
            self.right_shift = ModifierState::Idle;
            self.right_shift_intervening_keydown = false;
        }
        if self.caps_lock != ModifierState::Idle
            && !self.is_key_down(VK_CAPITAL)
            && !is_physically_down(VK_CAPITAL)
        {
            self.caps_lock = ModifierState::Idle;
        }

        if self.mouse_buttons_down != 0 {
            const BUTTONS: [(MouseButton, u16); 5] = [
                (MouseButton::Left, VK_LBUTTON),
                (MouseButton::Right, VK_RBUTTON),
                (MouseButton::Middle, VK_MBUTTON),
                (MouseButton::X1, VK_XBUTTON1),
                (MouseButton::X2, VK_XBUTTON2),
            ];
            for (btn, vk) in BUTTONS {
                let mask = btn.mask();
                if (self.mouse_buttons_down & mask) != 0 && !is_physically_down(vk) {
                    self.mouse_buttons_down &= !mask;
                }
            }
        }
    }

    fn taint_all_candidates(&mut self) {
        if matches!(self.left_shift, ModifierState::Candidate { .. }) {
            self.left_shift = ModifierState::Tainted;
        }
        if matches!(self.right_shift, ModifierState::Candidate { .. }) {
            self.right_shift = ModifierState::Tainted;
        }
        if matches!(self.caps_lock, ModifierState::Candidate { .. }) {
            self.caps_lock = ModifierState::Tainted;
        }
    }

    fn taint_other_candidates(&mut self, except: TrackedKey) {
        if except != TrackedKey::LeftShift
            && matches!(self.left_shift, ModifierState::Candidate { .. })
        {
            self.left_shift = ModifierState::Tainted;
        }
        if except != TrackedKey::RightShift
            && matches!(self.right_shift, ModifierState::Candidate { .. })
        {
            self.right_shift = ModifierState::Tainted;
        }
        if except != TrackedKey::CapsLock
            && matches!(self.caps_lock, ModifierState::Candidate { .. })
        {
            self.caps_lock = ModifierState::Tainted;
        }
    }

    pub fn handle(&mut self, event: InputEvent) -> FsmDecision {
        match event {
            InputEvent::KeyDown {
                vk,
                injected,
                now_ms,
            } => {
                if injected {
                    return FsmDecision::NONE;
                }

                // Mark intervening KeyDown for any Shift key that is already held down.
                if vk != VK_LSHIFT && self.left_shift != ModifierState::Idle {
                    self.left_shift_intervening_keydown = true;
                }
                if vk != VK_RSHIFT && self.right_shift != ModifierState::Idle {
                    self.right_shift_intervening_keydown = true;
                }

                if let Some(tracked) = TrackedKey::from_vk(vk) {
                    // Key auto-repeat guard: if already Candidate or Tainted, never reset press_ms,
                    // never re-arm, and never clear intervening_keydown.
                    let cur = self.state_of(tracked);
                    if cur != ModifierState::Idle {
                        self.set_key_down(vk, true);
                        return FsmDecision::NONE;
                    }

                    // Fresh press from Idle resets intervening KeyDown tracker for this Shift.
                    match tracked {
                        TrackedKey::LeftShift => self.left_shift_intervening_keydown = false,
                        TrackedKey::RightShift => self.right_shift_intervening_keydown = false,
                        TrackedKey::CapsLock => {}
                    }

                    // Any other tracked modifier currently in Candidate gets tainted (e.g. LShift + RShift).
                    self.taint_other_candidates(tracked);

                    // For Shift keys, only held modifiers (Ctrl/Alt/Win/other Shift) or mouse buttons
                    // taint on press. A non-modifier letter still lifting from fast typing rollover
                    // (`o Down -> LShift Down -> o Up -> LShift Up`) stays Candidate so solo Shift works
                    // seamlessly during rapid typing; holding a non-modifier across Shift Up is still
                    // rejected on KeyUp.
                    let has_chord = match tracked {
                        TrackedKey::LeftShift | TrackedKey::RightShift => {
                            self.mouse_buttons_down != 0 || self.any_other_modifier_down(vk)
                        }
                        TrackedKey::CapsLock => {
                            self.mouse_buttons_down != 0 || self.any_other_key_down(vk)
                        }
                    };
                    self.set_key_down(vk, true);

                    *self.state_mut(tracked) = if has_chord {
                        ModifierState::Tainted
                    } else {
                        ModifierState::Candidate { press_ms: now_ms }
                    };
                } else {
                    self.set_key_down(vk, true);
                    self.taint_all_candidates();
                }

                FsmDecision::NONE
            }

            InputEvent::KeyUp {
                vk,
                injected,
                now_ms,
            } => {
                if injected {
                    return FsmDecision::NONE;
                }

                self.set_key_down(vk, false);

                if let Some(tracked) = TrackedKey::from_vk(vk) {
                    let prev = self.state_of(tracked);
                    *self.state_mut(tracked) = ModifierState::Idle;

                    let trigger = if let ModifierState::Candidate { press_ms } = prev {
                        let elapsed = now_ms.saturating_sub(press_ms);
                        let clean_release =
                            self.mouse_buttons_down == 0 && !self.any_other_key_down(vk);
                        if elapsed <= self.tap_timeout_ms && clean_release {
                            Some(tracked)
                        } else {
                            None
                        }
                    } else {
                        None
                    };

                    let mask_shift_up = match tracked {
                        TrackedKey::LeftShift => {
                            let had_keydown = self.left_shift_intervening_keydown;
                            self.left_shift_intervening_keydown = false;
                            if prev != ModifierState::Idle && !had_keydown {
                                Some(VK_LSHIFT)
                            } else {
                                None
                            }
                        }
                        TrackedKey::RightShift => {
                            let had_keydown = self.right_shift_intervening_keydown;
                            self.right_shift_intervening_keydown = false;
                            if prev != ModifierState::Idle && !had_keydown {
                                Some(VK_RSHIFT)
                            } else {
                                None
                            }
                        }
                        TrackedKey::CapsLock => None,
                    };

                    return FsmDecision {
                        trigger,
                        mask_shift_up,
                    };
                }

                FsmDecision::NONE
            }

            InputEvent::MouseButtonDown(btn) => {
                self.mouse_buttons_down |= btn.mask();
                self.taint_all_candidates();
                FsmDecision::NONE
            }

            InputEvent::MouseButtonUp(btn) => {
                self.mouse_buttons_down &= !btn.mask();
                FsmDecision::NONE
            }

            InputEvent::MouseWheel => {
                self.taint_all_candidates();
                FsmDecision::NONE
            }

            InputEvent::ForegroundChanged => {
                self.taint_all_candidates();
                // Clear stale physical key state across focus boundaries (e.g., UAC/elevated apps
                // where KeyUp may not be delivered to a medium-IL hook).
                self.keys_down = [0; 4];
                self.mouse_buttons_down = 0;
                FsmDecision::NONE
            }

            InputEvent::Reset => {
                self.left_shift = ModifierState::Idle;
                self.right_shift = ModifierState::Idle;
                self.caps_lock = ModifierState::Idle;
                self.left_shift_intervening_keydown = false;
                self.right_shift_intervening_keydown = false;
                self.keys_down = [0; 4];
                self.mouse_buttons_down = 0;
                FsmDecision::NONE
            }
        }
    }
}

/// Monotonic millisecond clock anchored at startup for the hook thread.
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VK_A: u16 = 0x41;
    const VK_O: u16 = 0x4F;
    const VK_LCONTROL: u16 = 0xA2;

    fn kd(vk: u16, now_ms: u64) -> InputEvent {
        InputEvent::KeyDown {
            vk,
            injected: false,
            now_ms,
        }
    }

    fn ku(vk: u16, now_ms: u64) -> InputEvent {
        InputEvent::KeyUp {
            vk,
            injected: false,
            now_ms,
        }
    }

    #[test]
    fn normal_lshift_and_rshift_tap() {
        let mut fsm = SoloTapFsm::new(230);
        assert_eq!(fsm.handle(kd(VK_LSHIFT, 100)), FsmDecision::NONE);
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 180)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );

        assert_eq!(fsm.handle(kd(VK_RSHIFT, 300)), FsmDecision::NONE);
        assert_eq!(
            fsm.handle(ku(VK_RSHIFT, 360)),
            FsmDecision {
                trigger: Some(TrackedKey::RightShift),
                mask_shift_up: Some(VK_RSHIFT),
            }
        );
    }

    #[test]
    fn hold_timeout_boundary() {
        let mut fsm = SoloTapFsm::new(230);
        // Exact boundary (230ms) fires and masks.
        fsm.handle(kd(VK_LSHIFT, 1000));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 1230)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );

        // 231ms exceeds threshold -> must not trigger, but still masks naked Shift Up.
        fsm.handle(kd(VK_LSHIFT, 2000));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 2231)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
    }

    #[test]
    fn key_repeat_does_not_reset_timestamp_or_untaint() {
        let mut fsm = SoloTapFsm::new(230);
        fsm.handle(kd(VK_LSHIFT, 100));
        // OS key repeat at 350ms must NOT reset press_ms to 350.
        fsm.handle(kd(VK_LSHIFT, 350));
        assert_eq!(fsm.handle(ku(VK_LSHIFT, 400)).trigger, None);

        // Repeat after taint (e.g., Shift+Click then keep holding Shift) must NOT re-arm.
        fsm.handle(kd(VK_LSHIFT, 1000));
        fsm.handle(InputEvent::MouseButtonDown(MouseButton::Left));
        fsm.handle(InputEvent::MouseButtonUp(MouseButton::Left));
        fsm.handle(kd(VK_LSHIFT, 1100)); // auto-repeat
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 1150)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
    }

    #[test]
    fn shift_plus_letter_chords_cancelled_with_zero_mask() {
        let mut fsm = SoloTapFsm::new(230);
        // Normal Shift+A (A up before Shift up)
        fsm.handle(kd(VK_LSHIFT, 10));
        fsm.handle(kd(VK_A, 30));
        fsm.handle(ku(VK_A, 60));
        assert_eq!(fsm.handle(ku(VK_LSHIFT, 90)), FsmDecision::NONE);

        // Roll-over: Shift released before A (LShift Down -> A Down -> LShift Up -> A Up)
        fsm.handle(kd(VK_LSHIFT, 200));
        fsm.handle(kd(VK_A, 220));
        assert_eq!(fsm.handle(ku(VK_LSHIFT, 240)), FsmDecision::NONE);
        assert_eq!(fsm.handle(ku(VK_A, 260)), FsmDecision::NONE);
    }

    #[test]
    fn fast_rollover_prev_key_triggers_and_masks_on_clean_release() {
        let mut fsm = SoloTapFsm::new(230);
        // Fast touch-typing rollover: O Down -> LShift Down -> O Up -> LShift Up.
        // Because O was already pressed before LShift and released before LShift Up with zero
        // intervening KeyDowns, this is a genuine solo Shift tap (not Shift+O).
        fsm.handle(kd(VK_O, 10));
        fsm.handle(kd(VK_LSHIFT, 25));
        fsm.handle(ku(VK_O, 40));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 60)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );

        // If a non-modifier key stays held across Shift release (e.g. holding W in a game and
        // tapping Shift to sprint: W Down -> LShift Down -> LShift Up -> W Up), do NOT trigger.
        fsm.handle(kd(VK_O, 200));
        fsm.handle(kd(VK_LSHIFT, 220));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 260)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
        assert_eq!(fsm.handle(ku(VK_O, 300)), FsmDecision::NONE);
    }

    #[test]
    fn rapid_shift_up_followed_by_letter_triggers_and_masks() {
        let mut fsm = SoloTapFsm::new(230);
        // LShift Down -> LShift Up -> A Down
        fsm.handle(kd(VK_LSHIFT, 10));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 45)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
        assert_eq!(fsm.handle(kd(VK_A, 50)), FsmDecision::NONE);
        assert_eq!(fsm.handle(ku(VK_A, 80)), FsmDecision::NONE);
    }

    #[test]
    fn shift_click_drag_and_wheel_cancelled_and_masked() {
        let mut fsm = SoloTapFsm::new(230);
        // Shift + Click / Drag -> no trigger, mask Shift Up so WeType won't flip.
        fsm.handle(kd(VK_LSHIFT, 10));
        fsm.handle(InputEvent::MouseButtonDown(MouseButton::Left));
        fsm.handle(InputEvent::MouseButtonUp(MouseButton::Left));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 80)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_LSHIFT),
            }
        );

        // Mouse button held BEFORE Shift pressed
        fsm.handle(InputEvent::MouseButtonDown(MouseButton::Right));
        fsm.handle(kd(VK_RSHIFT, 200));
        assert_eq!(
            fsm.handle(ku(VK_RSHIFT, 240)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_RSHIFT),
            }
        );
        fsm.handle(InputEvent::MouseButtonUp(MouseButton::Right));

        // Shift + Wheel (horizontal scroll)
        fsm.handle(kd(VK_LSHIFT, 500));
        fsm.handle(InputEvent::MouseWheel);
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 560)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
    }

    #[test]
    fn opposite_shift_and_ctrl_shift_cancelled() {
        let mut fsm = SoloTapFsm::new(230);
        // LShift + RShift: neither triggers; RShift had no intervening keydown so its release is masked.
        fsm.handle(kd(VK_LSHIFT, 10));
        fsm.handle(kd(VK_RSHIFT, 30));
        assert_eq!(
            fsm.handle(ku(VK_RSHIFT, 60)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_RSHIFT),
            }
        );
        assert_eq!(fsm.handle(ku(VK_LSHIFT, 90)), FsmDecision::NONE);

        // Ctrl + Shift (native layout switch)
        fsm.handle(kd(VK_LCONTROL, 200));
        fsm.handle(kd(VK_LSHIFT, 220));
        assert_eq!(fsm.handle(ku(VK_LSHIFT, 250)).trigger, None);
        assert_eq!(fsm.handle(ku(VK_LCONTROL, 270)), FsmDecision::NONE);
    }

    #[test]
    fn foreground_change_mid_hold_cancels_tap() {
        let mut fsm = SoloTapFsm::new(230);
        fsm.handle(kd(VK_LSHIFT, 100));
        fsm.handle(InputEvent::ForegroundChanged);
        assert_eq!(fsm.handle(ku(VK_LSHIFT, 150)).trigger, None);
    }

    #[test]
    fn injected_events_are_ignored() {
        let mut fsm = SoloTapFsm::new(230);
        fsm.handle(kd(VK_LSHIFT, 100));
        // ModeTap's own injected CapsLock toggle must not taint LShift or fire CapsLock.
        assert_eq!(
            fsm.handle(InputEvent::KeyDown {
                vk: VK_CAPITAL,
                injected: true,
                now_ms: 110,
            }),
            FsmDecision::NONE
        );
        assert_eq!(
            fsm.handle(InputEvent::KeyUp {
                vk: VK_CAPITAL,
                injected: true,
                now_ms: 115,
            }),
            FsmDecision::NONE
        );
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 140)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
    }

    #[test]
    fn rapid_lshift_rshift_alternation() {
        let mut fsm = SoloTapFsm::new(230);
        let mut t = 0u64;
        for _ in 0..5 {
            fsm.handle(kd(VK_LSHIFT, t));
            t += 40;
            assert_eq!(
                fsm.handle(ku(VK_LSHIFT, t)),
                FsmDecision {
                    trigger: Some(TrackedKey::LeftShift),
                    mask_shift_up: Some(VK_LSHIFT),
                }
            );
            t += 15;
            fsm.handle(kd(VK_RSHIFT, t));
            t += 40;
            assert_eq!(
                fsm.handle(ku(VK_RSHIFT, t)),
                FsmDecision {
                    trigger: Some(TrackedKey::RightShift),
                    mask_shift_up: Some(VK_RSHIFT),
                }
            );
            t += 15;
        }
    }

    #[test]
    fn prune_stale_keys_heals_stuck_ghost_letter_and_mouse_button() {
        let mut fsm = SoloTapFsm::new(230);

        // Fast path: empty state reports no other keys down and makes zero probes.
        assert!(!fsm.has_any_other_down(VK_LSHIFT));
        let mut probes = 0usize;
        fsm.prune_stale_keys(|_| {
            probes += 1;
            false
        });
        assert_eq!(probes, 0);

        // 1. Stuck ghost letter (A Down with missed A Up).
        fsm.handle(kd(VK_A, 10));
        assert!(fsm.has_any_other_down(VK_LSHIFT));
        fsm.prune_stale_keys(|_| false);
        assert!(!fsm.has_any_other_down(VK_LSHIFT));
        fsm.handle(kd(VK_LSHIFT, 50));
        assert!(!fsm.has_any_other_down(VK_LSHIFT));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 90)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );

        // 2. Stuck ghost mouse button (Right Down with missed Right Up).
        fsm.handle(InputEvent::MouseButtonDown(MouseButton::Right));
        assert!(fsm.has_any_other_down(VK_LSHIFT));
        let mut probed_vks = Vec::new();
        fsm.prune_stale_keys(|vk| {
            probed_vks.push(vk);
            false
        });
        assert_eq!(probed_vks, vec![VK_RBUTTON]);
        assert!(!fsm.has_any_other_down(VK_LSHIFT));
        fsm.handle(kd(VK_LSHIFT, 200));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 240)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );

        // 3. Stuck ghost modifier (LCtrl Down with missed LCtrl Up) + stuck self Shift Up.
        fsm.handle(kd(VK_LCONTROL, 300));
        assert!(fsm.has_any_other_down(VK_LSHIFT));
        fsm.prune_stale_keys(|_| false);
        fsm.handle(kd(VK_LSHIFT, 350));
        // Simulate missed LShift Up, then next fresh LShift Down heals cleanly.
        assert_ne!(fsm.state_of(TrackedKey::LeftShift), ModifierState::Idle);
        fsm.prune_stale_keys(|_| false);
        assert_eq!(fsm.state_of(TrackedKey::LeftShift), ModifierState::Idle);
        fsm.handle(kd(VK_LSHIFT, 900));
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 940)),
            FsmDecision {
                trigger: Some(TrackedKey::LeftShift),
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
    }

    #[test]
    fn prune_stale_keys_preserves_genuinely_held_key_chord() {
        const VK_W: u16 = 0x57;
        let mut fsm = SoloTapFsm::new(230);

        // User holds W (e.g. game sprint) and taps LShift while W stays physically down.
        fsm.handle(kd(VK_W, 10));
        assert!(fsm.has_any_other_down(VK_LSHIFT));
        fsm.prune_stale_keys(|vk| vk == VK_W);
        assert!(fsm.has_any_other_down(VK_LSHIFT));
        fsm.handle(kd(VK_LSHIFT, 30));

        // On LShift Up, keep LShift active and confirm W is still physically down.
        fsm.prune_stale_keys(|vk| vk == VK_W || vk == VK_LSHIFT);
        assert_eq!(
            fsm.handle(ku(VK_LSHIFT, 70)),
            FsmDecision {
                trigger: None,
                mask_shift_up: Some(VK_LSHIFT),
            }
        );
        assert_eq!(fsm.handle(ku(VK_W, 120)), FsmDecision::NONE);
    }
}
