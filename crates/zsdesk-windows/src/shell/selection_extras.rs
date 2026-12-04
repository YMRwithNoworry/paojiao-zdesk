//! Commands whose target is the original selection, independent of the worker view.
use super::menu::{common_command_visible, context_menu_options, ShellMenu, APP_FIRST};
use crate::desktop;
use std::path::PathBuf;
use windows::{
    core::{Interface, Result, PCWSTR},
    Win32::{
        Foundation::{E_INVALIDARG, HWND, POINTL},
        System::{
            Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ},
            Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE},
            SystemServices::MK_LBUTTON,
        },
        UI::{
            Shell::{FOLDERID_SendTo, IShellLinkW, SHOpenFolderAndSelectItems, ShellLink},
            WindowsAndMessaging::*,
        },
    },
};

enum Command {
    Reveal(PathBuf),
    Send(Vec<u8>),
}
pub(super) struct ExtraCommands {
    base: u32,
    commands: Vec<Command>,
}
fn wide(label: &str) -> Vec<u16> {
    label.encode_utf16().chain(Some(0)).collect()
}
impl ExtraCommands {
    pub fn count(&self) -> usize {
        self.commands.len()
    }
    pub fn handles(&self, id: u32) -> bool {
        id.checked_sub(self.base)
            .is_some_and(|i| (i as usize) < self.count())
    }
    pub fn attach(
        menu: &ShellMenu,
        pidls: &[Vec<u8>],
        existing: usize,
        background: bool,
    ) -> Result<Self> {
        let mut extra = Self {
            base: APP_FIRST + existing as u32,
            commands: Vec::new(),
        };
        if background || pidls.is_empty() {
            return Ok(extra);
        }
        let options = context_menu_options();
        let shortcut = if pidls.len() == 1 {
            super::file_transfer::paths_from_pidls(pidls)
                .ok()
                .and_then(|paths| paths.into_iter().next())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
                })
        } else {
            None
        };
        if shortcut.is_none() && (options.modern || options.drawn) {
            return Ok(extra);
        }
        let root = menu.hmenu();
        let mut has_send = false;
        let mut reveal_position = None;
        for i in 0..unsafe { GetMenuItemCount(Some(root)) }.max(0) {
            let mut text = [0u16; 192];
            let n = unsafe { GetMenuStringW(root, i as u32, Some(&mut text), MF_BYPOSITION) }.max(0)
                as usize;
            let label = String::from_utf16_lossy(&text[..n])
                .replace('&', "")
                .to_lowercase();
            let id = unsafe { GetMenuItemID(root, i) };
            let verb = if shortcut.is_some() && ShellMenu::is_shell_id(id) {
                menu.verb(id).unwrap_or_default()
            } else {
                String::new()
            };
            has_send |= verb.eq_ignore_ascii_case("sendto")
                || label.starts_with("发送到")
                || label.starts_with("send to");
            if verb.eq_ignore_ascii_case("opencontaining")
                || label.starts_with("打开文件所在")
                || label == "open file location"
            {
                reveal_position = Some(i as u32);
            }
        }
        if pidls.len() == 1
            && common_command_visible(&options, "opencontaining", "打开文件所在位置")
        {
            if let Some(path) = shortcut {
                let id = extra.base as usize;
                let label = wide(zsdesk_core::i18n::text("打开文件所在位置"));
                if let Some(pos) = reveal_position {
                    unsafe {
                        ModifyMenuW(
                            root,
                            pos,
                            MF_BYPOSITION | MF_STRING,
                            id,
                            PCWSTR(label.as_ptr()),
                        )
                    }?;
                } else {
                    unsafe { AppendMenuW(root, MF_STRING, id, PCWSTR(label.as_ptr())) }?;
                }
                extra.commands.push(Command::Reveal(path));
            }
        }
        if !has_send
            && !options.modern
            && !options.drawn
            && common_command_visible(&options, "sendto", "发送到")
        {
            if let Some(folder) = desktop::known_folder(&FOLDERID_SendTo) {
                let entries = desktop::enumerate_folder(&folder).unwrap_or_default();
                let submenu = unsafe { CreatePopupMenu() }?;
                let start = extra.count();
                for entry in entries
                    .into_iter()
                    .filter(|entry| !entry.ghosted && entry.name != "desktop.ini")
                    .take(512)
                {
                    let label = wide(&entry.name.replace('&', "&&"));
                    let id = extra.base as usize + extra.count();
                    if unsafe { AppendMenuW(submenu, MF_STRING, id, PCWSTR(label.as_ptr())) }
                        .is_ok()
                    {
                        extra.commands.push(Command::Send(entry.pidl));
                    }
                }
                let label = wide(zsdesk_core::i18n::text("发送到"));
                if extra.count() == start
                    || unsafe {
                        AppendMenuW(root, MF_POPUP, submenu.0 as usize, PCWSTR(label.as_ptr()))
                    }
                    .is_err()
                {
                    extra.commands.truncate(start);
                    unsafe {
                        let _ = DestroyMenu(submenu);
                    }
                }
            }
        }
        Ok(extra)
    }
    pub fn execute(&self, owner: HWND, id: u32, pidls: &[Vec<u8>]) -> Result<()> {
        match self
            .commands
            .get((id - self.base) as usize)
            .ok_or(E_INVALIDARG)?
        {
            Command::Reveal(path) => {
                let target = shortcut_target(path)?;
                unsafe { SHOpenFolderAndSelectItems(target.as_ptr().cast(), None, 0) }
            }
            Command::Send(destination) => {
                let data = desktop::data_object(owner, pidls)?;
                let target = desktop::item_drop_target(owner, destination)?;
                let mut effect = DROPEFFECT_COPY | DROPEFFECT_LINK;
                unsafe { target.DragEnter(&data, MK_LBUTTON, POINTL::default(), &mut effect) }?;
                if effect == DROPEFFECT_NONE {
                    unsafe { target.DragLeave() }?;
                    return Err(E_INVALIDARG.into());
                }
                unsafe { target.Drop(&data, Default::default(), POINTL::default(), &mut effect) }
            }
        }
    }
}

fn shortcut_target(path: &std::path::Path) -> Result<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
    unsafe {
        link.cast::<IPersistFile>()?
            .Load(PCWSTR(name.as_ptr()), STGM_READ)
    }?;
    let target = unsafe { link.GetIDList() }?;
    if target.is_null() {
        return Err(E_INVALIDARG.into());
    }
    let bytes = super::pidl::checked_pidl_bytes(target);
    unsafe {
        CoTaskMemFree(Some(target.cast()));
    }
    bytes.ok_or_else(|| E_INVALIDARG.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persisted_shortcut_resolves_to_target_instead_of_its_own_folder() -> anyhow::Result<()> {
        use std::{fs, os::windows::ffi::OsStrExt, path::Path};
        use windows::Win32::System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
        };
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe {
                    CoUninitialize();
                }
            }
        }
        let _apartment = Apartment;
        let folder = std::env::temp_dir().join(format!(
            "zsdesk-lnk-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&folder)?;
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Fixture(folder.clone());
        let target_dir = folder.join("目标目录");
        fs::create_dir(&target_dir)?;
        let target = target_dir.join("目标 文件.txt");
        fs::write(&target, b"test")?;
        let shortcut = folder.join("start menu.lnk");
        let wide_path = |path: &Path| {
            path.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let link: IShellLinkW =
            unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }?;
        unsafe {
            link.SetPath(PCWSTR(wide_path(&target).as_ptr()))?;
            link.cast::<IPersistFile>()?
                .Save(PCWSTR(wide_path(&shortcut).as_ptr()), true)?;
        }
        let item = super::super::pidl::location_pidl(
            &zsdesk_core::model::explorer::ShellLocation::Path(shortcut.clone()),
        )
        .unwrap();
        let menu = ShellMenu::for_items(HWND::default(), std::slice::from_ref(&item))?;
        menu.populate(true, false)?;
        let extra = ExtraCommands::attach(&menu, &[item], 0, false)?;
        let expected_shortcut = shortcut.canonicalize()?;
        assert!(extra
            .commands
            .iter()
            .any(|c| matches!(c,Command::Reveal(p) if p.canonicalize().ok().as_ref()==Some(&expected_shortcut))));
        let pidl = shortcut_target(&shortcut)?;
        let resolved = super::super::file_transfer::paths_from_pidls(&[pidl])?;
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].canonicalize()?, target.canonicalize()?);
        Ok(())
    }
}
