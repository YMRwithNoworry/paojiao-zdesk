use super::*;
use crate::quick_search::{control, shortcut};
use std::collections::BTreeMap;
use zsdesk_ui::menus;

const RENAME: u16 = 2100;
const ACTIONS: &[(u16, &str, &str)] = &[
    (RENAME, "重命名", "F2"),
    (2115, "复制", "Ctrl+C"),
    (2116, "剪切", "Ctrl+X"),
    (2117, "粘贴", "Ctrl+V"),
    (2015, "预览窗格", "Alt+P"),
    (2013, "新建文件夹", "Ctrl+Shift+N"),
    (2001, "新建标签页", "Ctrl+T"),
    (2002, "关闭标签页", "Ctrl+W"),
    (2011, "恢复标签页", "Ctrl+Shift+T"),
    (2005, "后退", "Alt+Left"),
    (2006, "前进", "Alt+Right"),
    (2007, "上一级", "Alt+Up"),
    (2003, "下一个标签页", "Ctrl+Tab"),
    (2004, "上一个标签页", "Ctrl+Shift+Tab"),
    (2008, "地址栏", "Ctrl+L"),
    (2009, "刷新", "F5"),
    (2010, "收藏当前文件夹", "Ctrl+D"),
    (2012, "搜索", "Ctrl+F"),
    (2014, "复制路径", "Ctrl+Shift+C"),
    (2030, "新建窗口", "Ctrl+N"),
];
type Chord = (u32, u16);
pub(crate) fn help_with_bindings(body: &str, overrides: &BTreeMap<u16, String>) -> String {
    if overrides.is_empty() {
        return body.to_owned();
    }
    let mut file_window = true;
    body.lines()
        .map(|line| {
            if line == "桌面格子"
                || line == "Desktop fences"
                || line == zsdesk_core::i18n::text("桌面格子")
            {
                file_window = false;
            }
            if !file_window {
                return line.to_owned();
            }
            line.split('　')
                .map(|entry| {
                    if let Some(rest) = entry.strip_prefix("Ctrl+Tab / Ctrl+Shift+Tab ") {
                        return format!(
                            "{} / {} {rest}",
                            overrides.get(&2003).map_or("Ctrl+Tab", String::as_str),
                            overrides
                                .get(&2004)
                                .map_or("Ctrl+Shift+Tab", String::as_str)
                        );
                    }
                    for &(id, _, default) in ACTIONS {
                        let Some(value) = overrides.get(&id) else {
                            continue;
                        };
                        let special: &[&str] = match id {
                            2002 => &["Ctrl+W / Ctrl+F4"],
                            2005 => &["Alt+← / Backspace", "Alt+Left / Backspace"],
                            2006 => &["Alt+→"],
                            2007 => &["Alt+↑"],
                            2008 => &["Ctrl+L / Alt+D / F4"],
                            2012 => &["Ctrl+F / Ctrl+E / F3"],
                            _ => &[],
                        };
                        for prefix in special.iter().copied().chain(std::iter::once(default)) {
                            if let Some(tail) = entry
                                .strip_prefix(prefix)
                                .filter(|rest| rest.starts_with(' '))
                            {
                                return format!(
                                    "{value}{}{tail}",
                                    if id == 2005 { " / Backspace" } else { "" }
                                );
                            }
                        }
                    }
                    entry.to_owned()
                })
                .collect::<Vec<_>>()
                .join("　")
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn chord(value: &str) -> Option<Chord> {
    let (mods, key) = control::native_hotkey(value).ok()?;
    (!mods.contains(MOD_WIN)).then_some((mods.0 & !MOD_NOREPEAT.0, key as u16))
}
fn accel_key(a: &ACCEL) -> Chord {
    let flags = a.fVirt;
    let mut mods = 0;
    if flags.contains(FCONTROL) {
        mods |= MOD_CONTROL.0;
    }
    if flags.contains(FALT) {
        mods |= MOD_ALT.0;
    }
    if flags.contains(FSHIFT) {
        mods |= MOD_SHIFT.0;
    }
    (mods, a.key)
}
fn file_binding(action: keyboard::FileShortcut) -> Option<u16> {
    use keyboard::FileShortcut::*;
    match action {
        Copy => Some(2115),
        Cut => Some(2116),
        Paste => Some(2117),
        Rename => Some(RENAME),
        _ => None,
    }
}
fn bound_file_action(id: u16) -> Option<keyboard::FileShortcut> {
    use keyboard::FileShortcut::*;
    [Copy, Cut, Paste, Rename]
        .into_iter()
        .find(|a| file_binding(*a) == Some(id))
}
fn conflict(id: u16, key: Chord, bindings: &BTreeMap<u16, String>) -> bool {
    let (mods, vk) = key;
    let m = keyboard::Modifiers {
        control: mods & MOD_CONTROL.0 != 0,
        alt: mods & MOD_ALT.0 != 0,
        shift: mods & MOD_SHIFT.0 != 0,
    };
    bindings
        .iter()
        .any(|(&other, value)| other != id && chord(value) == Some(key))
        || accelerator_table()
            .iter()
            .any(|a| a.cmd != id && !bindings.contains_key(&a.cmd) && accel_key(a) == key)
        || keyboard::resolve(vk, m, true, false).is_some_and(|action| {
            file_binding(action).is_none_or(|owner| owner != id && !bindings.contains_key(&owner))
        })
        || key == (MOD_CONTROL.0, VK_G.0)
        || key == (MOD_CONTROL.0 | MOD_SHIFT.0, VK_F.0)
}
impl WindowState {
    pub(super) fn edit_local_shortcuts(&mut self) -> anyhow::Result<()> {
        let mut items = Vec::new();
        let mut current = storage::load(&self.config_path)?.ui.local_shortcuts;
        for &(id, label, default) in ACTIONS {
            let key = current.get(&id).map_or(default, String::as_str);
            items.push(menus::item(
                &format!("{}    {key}", zsdesk_core::i18n::text(label)),
                &id.to_string(),
            ));
        }
        items.push(menus::MenuItemSpec::Separator);
        items.push(menus::item(
            zsdesk_core::i18n::text("恢复默认快捷键"),
            "reset",
        ));
        let Some(choice) = super::input::popup(self.hwnd, &menus::menu(items), None) else {
            return Ok(());
        };
        if choice == "reset" {
            storage::update_shared_ui(&self.config_path, |ui| ui.local_shortcuts.clear())?;
            self.session.ui.local_shortcuts.clear();
            return Ok(());
        }
        let id = choice.parse::<u16>()?;
        let Some(&(_, label, default)) = ACTIONS.iter().find(|row| row.0 == id) else {
            return Ok(());
        };
        let Some(value) = shortcut::edit_local(
            self.hwnd,
            &self.config_path,
            current.remove(&id).unwrap_or_else(|| default.into()),
            zsdesk_core::i18n::text(label),
        )?
        else {
            return Ok(());
        };
        let key = chord(&value).ok_or_else(|| {
            anyhow::anyhow!("{}", zsdesk_core::i18n::text("请选择文件窗口可用的快捷键"))
        })?;
        let global = control::load(&self.config_path)?.preferences;
        anyhow::ensure!(
            !global.enabled || chord(&global.hotkey) != Some(key),
            "{}",
            zsdesk_core::i18n::text("快捷键已被占用")
        );
        self.session.ui.local_shortcuts = storage::update_shared_ui(&self.config_path, |ui| {
            anyhow::ensure!(
                !conflict(id, key, &ui.local_shortcuts),
                "{}",
                zsdesk_core::i18n::text("快捷键已被占用")
            );
            if chord(default) == Some(key) {
                ui.local_shortcuts.remove(&id);
            } else {
                ui.local_shortcuts.insert(id, value);
            }
            Ok::<_, anyhow::Error>(ui.local_shortcuts.clone())
        })??;
        Ok(())
    }
}
pub(super) fn rename_binding(ui: &zsdesk_core::model::explorer::ExplorerUi) -> (u32, u16) {
    ui.local_shortcuts
        .get(&RENAME)
        .and_then(|v| chord(v))
        .unwrap_or((0, VK_F2.0))
}
pub(super) fn rename_key(
    ui: &zsdesk_core::model::explorer::ExplorerUi,
    key: u16,
    mods: keyboard::Modifiers,
) -> bool {
    let mask = u32::from(mods.control) * MOD_CONTROL.0
        | u32::from(mods.alt) * MOD_ALT.0
        | u32::from(mods.shift) * MOD_SHIFT.0;
    (mask, key) == rename_binding(ui)
}
pub(super) fn dispatch(slot: &Slot, owner: HWND, msg: &MSG, mods: keyboard::Modifiers) -> bool {
    if unsafe { GetKeyState(VK_LWIN.0 as i32) < 0 || GetKeyState(VK_RWIN.0 as i32) < 0 } {
        return false;
    }
    let key = (
        u32::from(mods.control) * MOD_CONTROL.0
            | u32::from(mods.alt) * MOD_ALT.0
            | u32::from(mods.shift) * MOD_SHIFT.0,
        msg.wParam.0 as u16,
    );
    let decision = slot.try_borrow().ok().and_then(|s| {
        let state = s.as_ref()?;
        let bindings = &state.session.ui.local_shortcuts;
        if bindings.is_empty() {
            return None;
        }
        if let Some((&id, _)) = bindings
            .iter()
            .find(|(id, v)| ACTIONS.iter().any(|row| row.0 == **id) && chord(v) == Some(key))
        {
            return Some(Some(id));
        }
        let disabled = keyboard::resolve(key.1, mods, true, false)
            .and_then(file_binding)
            .is_some_and(|id| bindings.contains_key(&id))
            || accelerator_table()
                .iter()
                .any(|a| bindings.contains_key(&a.cmd) && accel_key(a) == key);
        disabled.then_some(None)
    });
    match decision {
        Some(Some(id)) if bound_file_action(id).is_some() => {
            let view = slot
                .try_borrow()
                .ok()
                .and_then(|s| s.as_ref()?.keyboard_view(msg, true));
            if let Some(view) = view {
                let result = keyboard::execute(&view, owner, bound_file_action(id).unwrap());
                if let Ok(mut s) = slot.try_borrow_mut() {
                    if let Some(state) = s.as_mut() {
                        state.shell_result(Some(result));
                    }
                }
            }
            true
        }
        Some(Some(id)) => {
            post(owner, WM_COMMAND, id as usize, 0);
            true
        }
        Some(None) => true,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn file_shortcut_help_follows_custom_keys_without_changing_fence_keys() {
        let overrides = [(RENAME, "Ctrl+F7".to_owned()), (2002, "Ctrl+F8".to_owned())]
            .into_iter()
            .collect();
        let help = help_with_bindings(
            "文件管理器\nF2 重命名　Ctrl+W / Ctrl+F4 关闭标签\n桌面格子\nF2 重命名",
            &overrides,
        );
        assert!(help.contains("Ctrl+F7 重命名") && help.contains("Ctrl+F8 关闭标签"));
        assert!(help.ends_with("桌面格子\nF2 重命名"));
        assert!(!help.contains("Ctrl+F4"));
    }
    #[test]
    fn custom_shortcuts_keep_text_commands_and_published_bindings_distinct() {
        let mut saved = BTreeMap::new();
        assert!(conflict(RENAME, chord("Ctrl+C").unwrap(), &saved));
        assert!(conflict(RENAME, chord("Ctrl+G").unwrap(), &saved));
        assert!(!conflict(RENAME, chord("F2").unwrap(), &saved));
        assert!(!conflict(2115, chord("Ctrl+C").unwrap(), &saved));
        saved.insert(2115, "Ctrl+Alt+C".into());
        assert!(!conflict(RENAME, chord("Ctrl+C").unwrap(), &saved));
        assert!(conflict(RENAME, chord("Ctrl+Alt+C").unwrap(), &saved));
        saved.insert(RENAME, "Ctrl+Shift+Y".into());
        assert!(conflict(2015, chord("Ctrl+Shift+Y").unwrap(), &saved));
    }
}
