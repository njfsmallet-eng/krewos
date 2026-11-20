//! X11 keysym resolution and TigerVNC-style dynamic keycode allocation for international
//! keyboards (AZERTY, accents `é è ê ç à ù`, `AltGr`, `€`, dead keys, and Mac `Cmd->Ctrl`).

use std::collections::HashMap;

pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_SHIFT_R: u32 = 0xffe2;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_CONTROL_R: u32 = 0xffe4;
pub const XK_ALT_L: u32 = 0xffe9;
pub const XK_ALT_R: u32 = 0xffea;
pub const XK_ISO_LEVEL3_SHIFT: u32 = 0xfe03;
pub const XK_SUPER_L: u32 = 0xffeb;
pub const XK_SUPER_R: u32 = 0xffec;
pub const XK_CAPS_LOCK: u32 = 0xffe5;

/// Convert a Unicode scalar value to its canonical X11 keysym (`0x0020..=0x00ff` direct
/// Latin-1 mapping, `0x20ac` EuroSign, otherwise `0x0100_0000 | codepoint`).
pub fn unicode_char_to_keysym(ch: char) -> u32 {
    let cp = ch as u32;
    if (0x0020..=0x007e).contains(&cp) || (0x00a0..=0x00ff).contains(&cp) {
        cp
    } else if cp == 0x20ac {
        0x20ac // XK_EuroSign
    } else {
        0x0100_0000 | cp
    }
}

/// Whether `keysym` represents a modifier key whose physical press/release state must be tracked.
pub fn is_modifier_keysym(keysym: u32) -> bool {
    matches!(
        keysym,
        XK_SHIFT_L
            | XK_SHIFT_R
            | XK_CONTROL_L
            | XK_CONTROL_R
            | XK_ALT_L
            | XK_ALT_R
            | XK_ISO_LEVEL3_SHIFT
            | XK_SUPER_L
            | XK_SUPER_R
            | XK_CAPS_LOCK
    )
}

/// Action returned by [`DynamicKeyMap::resolve_for_press`] telling the X11 injector which
/// keycode to press, whether an X11 `ChangeKeyboardMapping` update is needed first, and
/// whether Shift state needs temporary synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedKeyPress {
    pub keycode: u8,
    /// If `Some(sym)`, bind `[sym, sym]` onto `keycode` via `ChangeKeyboardMapping` before press.
    pub remap_keysym: Option<u32>,
    /// `Some(true)` = ensure Shift held, `Some(false)` = ensure Shift released, `None` = leave as-is.
    pub needs_shift: Option<bool>,
}

/// Pure-logic X11 keyboard mapping table + LRU dynamic keycode allocator.
///
/// Mirrors TigerVNC's dynamic keymap approach so characters absent from Xorg's default US keymap
/// (such as French AZERTY `é`, `è`, `ê`, `ç`, `à`, `ù`, `²`, `€`) are dynamically mapped onto
/// unused high X11 keycodes and injected via `XTest`.
#[derive(Debug, Clone)]
pub struct DynamicKeyMap {
    /// Existing static X11 mapping: keysym -> (keycode, needs_shift).
    static_map: HashMap<u32, (u8, bool)>,
    /// Reserved unused keycodes we may dynamically rebind (LRU ring).
    dynamic_slots: Vec<u8>,
    /// Current binding in each dynamic slot (`slot_idx -> keysym`).
    slot_bindings: Vec<Option<u32>>,
    /// Next slot index in round-robin LRU order.
    next_slot: usize,
    /// Active keycode used for currently held keysym (so release uses the exact same keycode).
    pressed_keycodes: HashMap<u32, u8>,
}

impl DynamicKeyMap {
    /// Build from an X11 `GetKeyboardMapping` reply (`min_keycode`, `keysyms_per_keycode`, `keysyms`).
    pub fn from_x11_mapping(min_keycode: u8, keysyms_per_keycode: u8, keysyms: &[u32]) -> Self {
        let per_kc = (keysyms_per_keycode as usize).max(1);
        let keycode_count = keysyms.len() / per_kc;
        let mut static_map: HashMap<u32, (u8, bool)> = HashMap::new();
        let mut used_keycodes = [false; 256];

        // Pass 1: record unshifted (col 0) entries first so unshifted wins over shifted duplicates.
        for offset in 0..keycode_count {
            let Some(kc) = min_keycode.checked_add(offset as u8) else {
                break;
            };
            let slice = &keysyms[offset * per_kc..(offset + 1) * per_kc];
            if slice.iter().any(|&s| s != 0) {
                used_keycodes[kc as usize] = true;
            }
            let sym0 = slice[0];
            if sym0 != 0 {
                static_map.entry(sym0).or_insert((kc, false));
            }
        }
        // Pass 2: record shifted (col 1) entries when not already mapped unshifted.
        if per_kc >= 2 {
            for offset in 0..keycode_count {
                let Some(kc) = min_keycode.checked_add(offset as u8) else {
                    break;
                };
                let slice = &keysyms[offset * per_kc..(offset + 1) * per_kc];
                let sym1 = slice[1];
                if sym1 != 0 && sym1 != slice[0] {
                    static_map.entry(sym1).or_insert((kc, true));
                }
            }
        }

        // Collect unused high keycodes (from 254 down to 200) for dynamic Unicode/AZERTY binding.
        let mut dynamic_slots = Vec::new();
        for kc in (200u8..=254u8).rev() {
            if kc >= min_keycode && !used_keycodes[kc as usize] {
                dynamic_slots.push(kc);
                if dynamic_slots.len() >= 12 {
                    break;
                }
            }
        }
        // Fallback if all 200..=254 had entries: pick 8 highest keycodes <= 254 not used by
        // modifiers or core ASCII keys.
        if dynamic_slots.is_empty() {
            for kc in (240u8..=254u8).rev() {
                if kc >= min_keycode {
                    dynamic_slots.push(kc);
                    if dynamic_slots.len() >= 8 {
                        break;
                    }
                }
            }
        }
        let slot_bindings = vec![None; dynamic_slots.len()];

        Self {
            static_map,
            dynamic_slots,
            slot_bindings,
            next_slot: 0,
            pressed_keycodes: HashMap::new(),
        }
    }

    /// Resolve a key press for `keysym`.
    pub fn resolve_for_press(&mut self, keysym: u32) -> Option<ResolvedKeyPress> {
        if keysym == 0 {
            return None;
        }
        if let Some(&(keycode, needs_shift)) = self.static_map.get(&keysym) {
            self.pressed_keycodes.insert(keysym, keycode);
            let shift_req = if is_modifier_keysym(keysym) {
                None
            } else {
                Some(needs_shift)
            };
            return Some(ResolvedKeyPress {
                keycode,
                remap_keysym: None,
                needs_shift: shift_req,
            });
        }

        // Already bound in a dynamic slot? Reuse without extra ChangeKeyboardMapping.
        for (idx, bound) in self.slot_bindings.iter().enumerate() {
            if *bound == Some(keysym) {
                let keycode = self.dynamic_slots[idx];
                self.pressed_keycodes.insert(keysym, keycode);
                return Some(ResolvedKeyPress {
                    keycode,
                    remap_keysym: None,
                    needs_shift: Some(false),
                });
            }
        }

        if self.dynamic_slots.is_empty() {
            return None;
        }

        // Pick the next slot that is not currently held down.
        let count = self.dynamic_slots.len();
        let mut chosen = self.next_slot % count;
        for step in 0..count {
            let candidate = (self.next_slot + step) % count;
            let kc = self.dynamic_slots[candidate];
            if !self.pressed_keycodes.values().any(|&held| held == kc) {
                chosen = candidate;
                break;
            }
        }
        self.next_slot = (chosen + 1) % count;
        self.slot_bindings[chosen] = Some(keysym);
        let keycode = self.dynamic_slots[chosen];
        self.pressed_keycodes.insert(keysym, keycode);
        Some(ResolvedKeyPress {
            keycode,
            remap_keysym: Some(keysym),
            needs_shift: Some(false),
        })
    }

    /// Resolve the keycode to release for `keysym`.
    pub fn resolve_for_release(&mut self, keysym: u32) -> Option<u8> {
        if let Some(kc) = self.pressed_keycodes.remove(&keysym) {
            return Some(kc);
        }
        if let Some(&(kc, _)) = self.static_map.get(&keysym) {
            return Some(kc);
        }
        for (idx, bound) in self.slot_bindings.iter().enumerate() {
            if *bound == Some(keysym) {
                return Some(self.dynamic_slots[idx]);
            }
        }
        None
    }

    /// Look up the keycode for Left Shift (used when temporarily syncing Shift for shifted keysyms).
    pub fn shift_l_keycode(&self) -> Option<u8> {
        self.static_map.get(&XK_SHIFT_L).map(|&(kc, _)| kc)
    }

    /// Drain all currently held keycodes (used when a client disconnects so no keys stay stuck).
    pub fn drain_pressed_keycodes(&mut self) -> Vec<u8> {
        self.pressed_keycodes.drain().map(|(_, kc)| kc).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_us_keymap() -> DynamicKeyMap {
        // Minimal X11 mapping starting at keycode 8 with 2 keysyms/keycode:
        // kc 38 -> ('a', 'A'), kc 50 -> (Shift_L, 0), kc 37 -> (Control_L, 0),
        // kc 11 -> ('2', '@'), kc 200..254 unused.
        let min_kc = 8u8;
        let per_kc = 2u8;
        let mut syms = vec![0u32; (255 - min_kc as usize) * per_kc as usize];
        let mut put = |kc: u8, s0: u32, s1: u32| {
            let off = (kc - min_kc) as usize * per_kc as usize;
            syms[off] = s0;
            syms[off + 1] = s1;
        };
        put(11, b'2' as u32, b'@' as u32);
        put(37, XK_CONTROL_L, 0);
        put(38, b'a' as u32, b'A' as u32);
        put(50, XK_SHIFT_L, 0);
        DynamicKeyMap::from_x11_mapping(min_kc, per_kc, &syms)
    }

    #[test]
    fn resolves_static_unshifted_shifted_and_modifier_keys() {
        let mut km = sample_us_keymap();
        assert_eq!(km.shift_l_keycode(), Some(50));

        let a = km.resolve_for_press(b'a' as u32).expect("a");
        assert_eq!(a.keycode, 38);
        assert_eq!(a.remap_keysym, None);
        assert_eq!(a.needs_shift, Some(false));

        let at = km.resolve_for_press(b'@' as u32).expect("@");
        assert_eq!(at.keycode, 11);
        assert_eq!(at.remap_keysym, None);
        assert_eq!(at.needs_shift, Some(true));

        let ctrl = km.resolve_for_press(XK_CONTROL_L).expect("ctrl");
        assert_eq!(ctrl.keycode, 37);
        assert_eq!(ctrl.needs_shift, None);
    }

    #[test]
    fn dynamically_allocates_and_reuses_slots_for_french_azerty_characters() {
        let mut km = sample_us_keymap();
        let e_acute = unicode_char_to_keysym('é');
        let euro = unicode_char_to_keysym('€');
        let c_cedilla = unicode_char_to_keysym('ç');

        assert_eq!(e_acute, 0x00e9);
        assert_eq!(euro, 0x20ac);
        assert_eq!(c_cedilla, 0x00e7);

        let first = km.resolve_for_press(e_acute).expect("é press 1");
        assert_eq!(first.remap_keysym, Some(e_acute));
        assert_eq!(first.needs_shift, Some(false));
        assert_eq!(km.resolve_for_release(e_acute), Some(first.keycode));

        // Second press of `é` reuses the already-mapped slot with zero X11 remap.
        let second = km.resolve_for_press(e_acute).expect("é press 2");
        assert_eq!(second.keycode, first.keycode);
        assert_eq!(second.remap_keysym, None);

        // Pressing `€` while `é` is held chooses a distinct slot.
        let euro_res = km.resolve_for_press(euro).expect("€ press");
        assert_ne!(euro_res.keycode, first.keycode);
        assert_eq!(euro_res.remap_keysym, Some(euro));

        // Disconnecting drains all held keys so nothing stays stuck.
        let held = km.drain_pressed_keycodes();
        assert_eq!(held.len(), 2);
    }
}
