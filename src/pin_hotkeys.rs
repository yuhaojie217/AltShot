use crate::pin_store::{parse_optional_hotkey, HotkeyAction, HotkeySettings};

pub type Key = (u32, u32);

pub const ACTION_COUNT: usize = 7;
// 14 hotkey IDs (20..=33) guarantee 7 active + 7 candidate bindings can coexist
// during atomic hot-swap and rollback without releasing active keys first.
pub const HOTKEY_ID_START: i32 = 20;
pub const HOTKEY_ID_END: i32 = 33;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    pub id: i32,
    pub key: Key,
}

pub type Bindings = [Option<Binding>; ACTION_COUNT];
pub const EMPTY: Bindings = [None; ACTION_COUNT];

pub fn parse_all(hotkeys: &HotkeySettings) -> Result<[Option<Key>; ACTION_COUNT], String> {
    let mut parsed: [Option<Key>; ACTION_COUNT] = [None; ACTION_COUNT];
    for action in HotkeyAction::ALL {
        let idx = action.index();
        let raw = hotkeys.get(action);
        let key = parse_optional_hotkey(raw)
            .map_err(|e| format!("{}快捷键无效：{e}", action.label()))?;
        if let Some(k) = key {
            for prev in HotkeyAction::ALL.into_iter().take(idx) {
                if parsed[prev.index()] == Some(k) {
                    return Err(format!(
                        "{}与{}快捷键冲突（均为 {}）",
                        prev.label(),
                        action.label(),
                        raw.trim()
                    ));
                }
            }
        }
        parsed[idx] = key;
    }
    Ok(parsed)
}

// Keep previous registrations alive until new keys and settings file both succeed.
pub fn reserve(
    current: Bindings,
    keys: [Option<Key>; ACTION_COUNT],
    mut register: impl FnMut(Binding) -> bool,
) -> Bindings {
    let mut next = EMPTY;
    for (i, opt_key) in keys.into_iter().enumerate() {
        let Some(key) = opt_key else {
            continue;
        };
        if let Some(binding) = current.into_iter().flatten().find(|b| b.key == key) {
            next[i] = Some(binding);
            continue;
        }
        let preferred_id = HOTKEY_ID_START + i as i32;
        let id = std::iter::once(preferred_id)
            .chain(HOTKEY_ID_START..=HOTKEY_ID_END)
            .find(|id| !current.iter().chain(&next).flatten().any(|b| b.id == *id))
            .expect("14 IDs are enough for 7 current and 7 new bindings");
        let binding = Binding { id, key };
        if register(binding) {
            next[i] = Some(binding);
        }
    }
    next
}

pub fn conflicts(
    hotkeys: &HotkeySettings,
    keys: [Option<Key>; ACTION_COUNT],
    bindings: Bindings,
) -> Option<String> {
    let mut errs = Vec::new();
    for action in HotkeyAction::ALL {
        let i = action.index();
        if keys[i].is_some() && bindings[i].is_none() {
            errs.push(format!(
                "{}快捷键 {} 已被其他软件占用",
                action.label(),
                hotkeys.get(action).trim()
            ));
        }
    }
    (!errs.is_empty()).then(|| errs.join("；"))
}

pub fn release_unused(from: Bindings, keep: Bindings, mut unregister: impl FnMut(i32)) {
    for binding in from.into_iter().flatten() {
        if !keep.contains(&Some(binding)) {
            unregister(binding.id);
        }
    }
}

pub fn action_for_id(bindings: Bindings, id: i32) -> Option<HotkeyAction> {
    HotkeyAction::ALL
        .into_iter()
        .find(|a| bindings[a.index()].is_some_and(|b| b.id == id))
}

pub fn key_for_id(bindings: Bindings, id: i32) -> Option<Key> {
    bindings.into_iter().flatten().find(|b| b.id == id).map(|b| b.key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swapping_keys_never_releases_or_reregisters() {
        let mut hk = HotkeySettings::default();
        let keys1 = parse_all(&hk).unwrap();
        let current = reserve(EMPTY, keys1, |_| true);
        std::mem::swap(&mut hk.shot, &mut hk.pin);
        let keys2 = parse_all(&hk).unwrap();
        let next = reserve(current, keys2, |_| panic!("already owned"));
        assert_eq!(next[HotkeyAction::Shot.index()], current[HotkeyAction::Pin.index()]);
        assert_eq!(next[HotkeyAction::Pin.index()], current[HotkeyAction::Shot.index()]);
        release_unused(current, next, |_| panic!("still needed"));
    }

    #[test]
    fn internal_conflict_is_rejected_before_registration() {
        let mut hk = HotkeySettings::default();
        hk.pin = "Alt+1".into();
        let err = parse_all(&hk).unwrap_err();
        assert!(err.contains("冲突"), "unexpected err: {err}");
    }

    #[test]
    fn disabled_actions_are_allowed_and_do_not_report_conflict() {
        let mut hk = HotkeySettings::default();
        hk.long = String::new();
        hk.ocr = "   ".into();
        let keys = parse_all(&hk).unwrap();
        assert!(keys[HotkeyAction::Long.index()].is_none());
        assert!(keys[HotkeyAction::Ocr.index()].is_none());
        let bindings = reserve(EMPTY, keys, |_| true);
        assert!(bindings[HotkeyAction::Long.index()].is_none());
        assert!(conflicts(&hk, keys, bindings).is_none());
    }

    #[test]
    fn system_conflict_rolls_back_only_newly_registered_keys() {
        let old_hk = HotkeySettings::default();
        let old_keys = parse_all(&old_hk).unwrap();
        let current = reserve(EMPTY, old_keys, |_| true);

        let mut new_hk = old_hk.clone();
        new_hk.pin = "Alt+A".into();
        new_hk.quick_save = "Alt+X".into();
        let new_keys = parse_all(&new_hk).unwrap();
        // Simulate Alt+X already taken by another app.
        let next = reserve(current, new_keys, |b| b.key.1 != b'X' as u32);
        assert!(next[HotkeyAction::Pin.index()].is_some());
        assert!(next[HotkeyAction::QuickSave.index()].is_none());
        let err = conflicts(&new_hk, new_keys, next).unwrap();
        assert!(err.contains("Alt+X"));

        let mut freed = Vec::new();
        release_unused(next, current, |id| freed.push(id));
        assert_eq!(freed.len(), 1);
        assert_eq!(freed[0], next[HotkeyAction::Pin.index()].unwrap().id);
    }
}
