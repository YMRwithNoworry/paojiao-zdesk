use super::*;
use windows::{
    core::{Interface, BSTR},
    Win32::{
        System::Com::IDispatch,
        UI::Shell::{
            IFolderView2, IShellFolderViewDual3, IShellView, SVGIO_BACKGROUND, SVSI_ENSUREVISIBLE,
        },
    },
};

pub(super) struct Filter {
    pub source: usize,
    view: IShellView,
    folder: IShellFolderViewDual3,
    original: Vec<u8>,
    pub(super) value: String,
}
impl Filter {
    fn open(view: IShellView, source: usize) -> windows::core::Result<Self> {
        let dispatch: IDispatch = unsafe { view.GetItemObject(SVGIO_BACKGROUND) }?;
        let folder = dispatch.cast()?;
        let original = view
            .cast::<IFolderView2>()
            .ok()
            .and_then(|v| unsafe {
                let id = v.Item(v.GetVisibleItem(-1, false).ok()?).ok()?;
                if id.is_null() {
                    return None;
                }
                let bytes = zsdesk_windows::shell::pidl::pidl_bytes(id);
                windows::Win32::System::Com::CoTaskMemFree(Some(id.cast()));
                Some(bytes)
            })
            .unwrap_or_default();
        Ok(Self {
            source,
            view,
            folder,
            original,
            value: String::new(),
        })
    }
    fn apply(&self, value: &str) -> windows::core::Result<()> {
        let pattern = if value.is_empty() {
            String::new()
        } else {
            format!("*{value}*")
        };
        unsafe { self.folder.FilterView(&BSTR::from(pattern.as_str())) }
    }
}
impl Drop for Filter {
    fn drop(&mut self) {
        if self.apply("").is_ok() && !self.original.is_empty() {
            let _ = unsafe {
                self.view
                    .SelectItem(self.original.as_ptr().cast(), SVSI_ENSUREVISIBLE.0 as u32)
            };
        }
    }
}
struct Entry<'a> {
    filter: &'a Filter,
    result: RefCell<Option<String>>,
}
impl WindowState {
    pub(super) fn edit_folder_filter(&mut self) {
        if self.pending.is_some() || self.current_location().as_path().is_none() {
            return;
        }
        if self
            .folder_filter
            .as_ref()
            .is_some_and(|f| f.source != self.browser_source)
        {
            self.folder_filter = None;
        }
        if self.folder_filter.is_none() {
            let Some(browser) = self.browser.as_ref() else {
                return;
            };
            match unsafe { browser.current_view() }
                .and_then(|view| Filter::open(view, self.browser_source))
            {
                Ok(filter) => self.folder_filter = Some(filter),
                Err(error) => {
                    self.show_message(error.to_string());
                    return;
                }
            }
        }
        let filter = self.folder_filter.as_mut().unwrap();
        let entry = Entry {
            filter,
            result: RefCell::new(None),
        };
        let answer = unsafe {
            DialogBoxParamW(
                Some(HINSTANCE(GetModuleHandleW(None).unwrap_or_default().0)),
                PCWSTR(220usize as *const u16),
                Some(self.hwnd),
                Some(procedure),
                LPARAM(&entry as *const _ as isize),
            )
        };
        if answer <= 0 {
            let _ = filter.apply(&filter.value);
        }
        if let Some(value) = entry.result.into_inner() {
            filter.value = value;
        }
        if filter.value.is_empty() {
            self.folder_filter = None;
        }
        self.invalidate();
    }
    pub(super) fn remove_quick_access(&mut self) -> anyhow::Result<()> {
        use windows::Win32::UI::Shell::{BHID_EnumItems, IEnumShellItems, SIGDN_NORMALDISPLAY};
        use zsdesk_ui::menus;
        let root = unsafe {
            zsdesk_windows::shell::shell_item(&ShellLocation::Shell {
                pidl: None,
                parsing_name: "shell:::{679F85CB-0220-4080-B29B-5540CC05AAB6}".into(),
                title: "快速访问".into(),
            })
        }?;
        let items: IEnumShellItems = unsafe { root.BindToHandler(None, &BHID_EnumItems) }?;
        let mut rows = Vec::new();
        let mut targets = Vec::new();
        while targets.len() < 1024 {
            let mut next = [None];
            unsafe { items.Next(&mut next, None) }?;
            let Some(item) = next[0].take() else {
                break;
            };
            let folder = windows::Win32::System::SystemServices::SFGAO_FOLDER;
            if !unsafe { item.GetAttributes(folder) }.is_ok_and(|flags| flags.contains(folder)) {
                continue;
            }
            let Some(pidl) = zsdesk_windows::shell::pidl::item_pidl(&item) else {
                continue;
            };
            let name = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }?;
            let title = unsafe { name.to_string() };
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(name.0.cast())) };
            rows.push(menus::item(&title?, &targets.len().to_string()));
            targets.push((item, pidl));
        }
        let Some(id) = super::input::popup(self.hwnd, &menus::menu(rows), None) else {
            return Ok(());
        };
        let Some((item, pidl)) = id.parse::<usize>().ok().and_then(|i| targets.get(i)) else {
            return Ok(());
        };
        let menu = unsafe {
            item.BindToHandler::<_, windows::Win32::UI::Shell::IContextMenu>(
                None,
                &windows::Win32::UI::Shell::BHID_SFUIObject,
            )
        }
        .and_then(zsdesk_windows::shell::menu::ShellMenu::new)
        .or_else(|_| {
            zsdesk_windows::shell::menu::ShellMenu::for_items(self.hwnd, std::slice::from_ref(pidl))
        })?;
        menu.populate(false, false)?;
        for i in 0..unsafe { GetMenuItemCount(Some(menu.hmenu())) }.max(0) {
            let command = unsafe { GetMenuItemID(menu.hmenu(), i) };
            let mut label = [0u16; 256];
            let length =
                unsafe { GetMenuStringW(menu.hmenu(), i as u32, Some(&mut label), MF_BYPOSITION) }
                    .max(0) as usize;
            if let Some(verb) = removal_verb(
                menu.verb(command).as_deref(),
                &String::from_utf16_lossy(&label[..length]),
            ) {
                menu.invoke_verb(self.hwnd, verb, false)?;
                return Ok(());
            }
        }
        anyhow::bail!("{}", zsdesk_core::i18n::text("系统未提供此项目的移除命令"))
    }
}
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    let label = |id, value: &str| unsafe {
        let _ = SetDlgItemTextW(hwnd, id, PCWSTR(wide(value).as_ptr()));
    };
    if msg == WM_INITDIALOG {
        let entry = unsafe { &*(lp.0 as *const Entry) };
        let title = zsdesk_core::i18n::text("筛选当前文件夹");
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0);
            let _ = SetWindowTextW(hwnd, PCWSTR(wide(title).as_ptr()));
            for id in [223, 225] {
                if let Ok(c) = GetDlgItem(Some(hwnd), id) {
                    let _ = ShowWindow(c, SW_HIDE);
                }
            }
            label(221, title);
            label(
                224,
                zsdesk_core::i18n::text("输入名称筛选当前列表，清空或在文件列表按 Esc 恢复。"),
            );
            label(1, zsdesk_core::i18n::text("确定"));
            label(2, zsdesk_core::i18n::text("取消"));
            label(222, &entry.filter.value);
            if let Ok(edit) = GetDlgItem(Some(hwnd), 222) {
                SendMessageW(edit, EM_SETLIMITTEXT, Some(WPARAM(512)), None);
                let _ = SetFocus(Some(edit));
                SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
        }
        return 0;
    }
    if msg != WM_COMMAND {
        return 0;
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Entry;
    if pointer.is_null() {
        return 0;
    }
    let entry = unsafe { &*pointer };
    let id = (wp.0 & 0xffff) as i32;
    if id == 2 {
        unsafe {
            let _ = EndDialog(hwnd, 0);
        }
        return 1;
    }
    if id == 1 || (id == 222 && (wp.0 >> 16) as u32 == EN_CHANGE) {
        let mut buf = [0u16; 513];
        let n = unsafe { GetDlgItemTextW(hwnd, 222, &mut buf) } as usize;
        let value = String::from_utf16_lossy(&buf[..n]);
        match entry.filter.apply(&value) {
            Ok(()) if id == 1 => {
                entry.result.replace(Some(value));
                unsafe {
                    let _ = EndDialog(hwnd, 1);
                }
            }
            Err(error) => label(224, &error.to_string()),
            _ => {}
        }
        return 1;
    }
    0
}

fn removal_verb(verb: Option<&str>, title: &str) -> Option<&'static str> {
    let allowed = [
        "unpinfromhome",
        "removefromhome",
        "removefromfrequent",
        "removefromrecent",
    ];
    if let Some(verb) = verb.filter(|v| !v.is_empty()) {
        return allowed
            .into_iter()
            .find(|name| verb.eq_ignore_ascii_case(name));
    }
    // Some namespace providers omit the canonical string. Only invoke a known
    // collection verb, never a numbered command inferred from its caption.
    let title = title
        .split('\t')
        .next()
        .unwrap_or("")
        .replace(['&', '“', '”', '"'], "")
        .to_lowercase();
    match title.split('(').next().unwrap_or("").trim() {
        "从快速访问取消固定" | "unpin from quick access" => Some("unpinfromhome"),
        "从快速访问中删除" | "从快速访问中移除" | "remove from quick access" => {
            Some("removefromhome")
        }
        _ => None,
    }
}
#[cfg(test)]
mod tests {
    use super::removal_verb;
    #[test]
    fn quick_access_commands_never_use_filesystem_delete() {
        for title in [
            "从“快速访问”取消固定(&Q)",
            "从“快速访问”中删除(&V)",
            "Unpin from Quick access",
        ] {
            assert!(removal_verb(None, title).is_some());
        }
        assert_eq!(
            removal_verb(Some("removefromfrequent"), ""),
            Some("removefromfrequent")
        );
        assert_eq!(removal_verb(Some("delete"), "从快速访问中删除"), None);
        assert_eq!(removal_verb(None, "删除(&D)"), None);
        assert_eq!(removal_verb(Some("pintohome"), "固定到快速访问"), None);
    }
}
