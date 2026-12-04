//! User-defined command-bar buttons. Each runs a shell command with the
//! current folder as its working directory; variables such as `{dir}`,
//! `{file}` and `{files}` are filled in from the folder and selection, in the
//! spirit of Directory Opus / Total Commander parameters.
use super::{input::popup, WindowState};
use std::{cell::RefCell, os::windows::process::CommandExt, path::{Path, PathBuf}};
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
    },
};
use zsdesk_core::i18n::text as tr;
use zsdesk_core::model::explorer::{CustomCommand, CustomCommandShell, CustomCommandWindow, CUSTOM_COMMAND_ICONS};
use zsdesk_ui::{chrome::CommandId, menus};

/// Variables offered by the editor: (token inserted, description).
const VARIABLES: &[(&str, &str)] = &[
    ("{dir}", "当前文件夹的完整路径"),
    ("{dirname}", "当前文件夹的名称"),
    ("{file}", "第一个选中项的完整路径"),
    ("{files}", "全部选中项的完整路径（各自加引号，空格分隔）"),
    ("{name}", "第一个选中项的文件名"),
    ("{names}", "全部选中项的文件名（各自加引号）"),
    ("{stem}", "第一个选中项的文件名（不含扩展名）"),
    ("{ext}", "第一个选中项的扩展名（不含点）"),
    ("{other}", "双栏模式下另一栏的文件夹"),
    ("{input:提示文字}", "运行时弹窗询问一段文字"),
];
const SELECTION_VARIABLES: &[&str] = &["file", "files", "name", "names", "stem", "ext"];

/// Folder and selection a command runs against.
pub(super) struct Context<'a> {
    pub dir: &'a Path,
    pub selected: &'a [String],
    pub other: Option<&'a Path>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ExpandError { NeedsSelection, NeedsOtherPane, Cancelled }

/// Every `{name}` / `{name:argument}` token that names a known variable, in
/// order. Other braces (PowerShell script blocks, JSON) are left untouched.
fn tokens(template: &str) -> Vec<(std::ops::Range<usize>, String, Option<String>)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = template[from..].find('{') {
        let start = from + offset;
        let Some(length) = template[start + 1..].find(['}', '{']) else { break };
        let end = start + 1 + length;
        if template.as_bytes()[end] == b'{' { from = end; continue; }
        let inner = &template[start + 1..end];
        let (name, argument) = match inner.split_once(':') { Some((n, a)) => (n, Some(a.to_owned())), None => (inner, None) };
        let name = name.trim().to_ascii_lowercase();
        let known = matches!(name.as_str(), "dir" | "path" | "dirname" | "other" | "input") || SELECTION_VARIABLES.contains(&name.as_str());
        if known && (argument.is_none() || name == "input") { found.push((start..end + 1, name, argument)); }
        from = end + 1;
    }
    found
}

pub(super) fn needs_selection(template: &str) -> bool {
    tokens(template).iter().any(|(_, name, _)| SELECTION_VARIABLES.contains(&name.as_str()))
}

/// Escapes text meant to sit inside double quotes for the chosen shell.
fn escape(value: &str, shell: CustomCommandShell) -> String {
    match shell {
        CustomCommandShell::Cmd => value.replace('"', "\\\""),
        _ => value.chars().fold(String::with_capacity(value.len()), |mut out, ch| {
            if matches!(ch, '`' | '$' | '"') { out.push('`'); }
            out.push(ch);
            out
        }),
    }
}

fn quoted_list<'a>(values: impl Iterator<Item = &'a str>, shell: CustomCommandShell) -> String {
    values.map(|value| format!("\"{}\"", escape(value, shell))).collect::<Vec<_>>().join(" ")
}

fn file_name(path: &str) -> &str { Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or(path) }

/// Fills in variables. Single values are inserted escaped for use inside
/// double quotes; list variables quote each item themselves.
pub(super) fn expand(template: &str, shell: CustomCommandShell, cx: &Context, mut ask: impl FnMut(&str) -> Option<String>) -> Result<String, ExpandError> {
    let found = tokens(template);
    if found.iter().any(|(_, name, _)| SELECTION_VARIABLES.contains(&name.as_str())) && cx.selected.is_empty() { return Err(ExpandError::NeedsSelection); }
    if found.iter().any(|(_, name, _)| name == "other") && cx.other.is_none() { return Err(ExpandError::NeedsOtherPane); }
    let first = cx.selected.first().map(String::as_str).unwrap_or("");
    let mut out = String::with_capacity(template.len() + 64);
    let mut last = 0;
    for (range, name, argument) in found {
        out.push_str(&template[last..range.start]);
        last = range.end;
        let value = match name.as_str() {
            "dir" | "path" => escape(&cx.dir.to_string_lossy(), shell),
            "dirname" => escape(&cx.dir.file_name().map_or_else(|| cx.dir.to_string_lossy(), |n| n.to_string_lossy()), shell),
            "other" => escape(&cx.other.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(), shell),
            "file" => escape(first, shell),
            "name" => escape(file_name(first), shell),
            "stem" => escape(Path::new(first).file_stem().and_then(|n| n.to_str()).unwrap_or(""), shell),
            "ext" => escape(Path::new(first).extension().and_then(|n| n.to_str()).unwrap_or(""), shell),
            "files" => quoted_list(cx.selected.iter().map(String::as_str), shell),
            "names" => quoted_list(cx.selected.iter().map(|p| file_name(p)), shell),
            "input" => {
                let prompt = argument.as_deref().map(str::trim).filter(|p| !p.is_empty()).unwrap_or(tr("输入内容"));
                let answer = ask(prompt).ok_or(ExpandError::Cancelled)?;
                escape(&answer.replace(['\r', '\n'], " "), shell)
            }
            _ => continue,
        };
        out.push_str(&value);
    }
    out.push_str(&template[last..]);
    Ok(out)
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() { out.push(TABLE[(n >> (18 - 6 * i)) as usize & 63] as char); } else { out.push('='); }
        }
    }
    out
}

/// Builds the process for an expanded command line.
pub(super) fn process(shell: CustomCommandShell, window: CustomCommandWindow, command: &str, dir: &Path) -> Result<std::process::Command, String> {
    use super::terminal::{resolve, TerminalKind};
    let lines: Vec<&str> = command.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let mut process = match shell {
        CustomCommandShell::Cmd => {
            let executable = resolve(TerminalKind::CommandPrompt).ok_or_else(|| tr("未找到 cmd.exe").to_owned())?;
            if dir.to_string_lossy().starts_with(r"\\") { return Err(tr("CMD 不支持网络路径作为工作目录，请改用 PowerShell").into()); }
            let mut process = std::process::Command::new(executable);
            let keep = if window == CustomCommandWindow::KeepOpen { "/K" } else { "/C" };
            process.raw_arg(format!("/S {keep} \"{}\"", lines.join(" & ")));
            process
        }
        CustomCommandShell::PowerShell | CustomCommandShell::WindowsPowerShell => {
            let executable = (shell == CustomCommandShell::PowerShell).then(|| resolve(TerminalKind::PowerShell)).flatten()
                .or_else(|| resolve(TerminalKind::WindowsPowerShell)).ok_or_else(|| tr("未找到 PowerShell").to_owned())?;
            let script: Vec<u8> = lines.join("\n").encode_utf16().flat_map(u16::to_le_bytes).collect();
            let mut process = std::process::Command::new(executable);
            process.arg("-NoLogo");
            if window == CustomCommandWindow::KeepOpen { process.arg("-NoExit"); }
            if window == CustomCommandWindow::Hidden { process.arg("-NonInteractive"); }
            process.args(["-EncodedCommand", &base64(&script)]);
            process
        }
    };
    process.current_dir(dir);
    let flags = match window {
        CustomCommandWindow::Hidden => {
            process.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
            windows::Win32::System::Threading::CREATE_NO_WINDOW.0
        }
        _ => windows::Win32::System::Threading::CREATE_NEW_CONSOLE.0,
    };
    process.creation_flags(flags);
    Ok(process)
}

fn shell_working_directory(location: &zsdesk_core::model::explorer::ShellLocation) -> Option<PathBuf> {
    use zsdesk_core::model::explorer::ShellLocation;
    let path = match location {
        ShellLocation::Path(path) => path,
        ShellLocation::Search { scope: Some(path), .. } => path,
        _ => return None,
    };
    path.is_absolute().then(|| path.clone())
}

fn parse_index(rest: &str, prefix: &str) -> Option<usize> { rest.strip_prefix(prefix)?.parse().ok() }

impl WindowState {
    pub(super) fn custom_command_enabled(&self, index: usize, selected: bool) -> bool {
        let Some(command) = self.session.ui.command_bar.custom.get(index) else { return false };
        shell_working_directory(self.current_location()).is_some() && (selected || !needs_selection(&command.command))
    }

    pub(super) fn custom_command_tooltip(&self, index: usize) -> String {
        let Some(command) = self.session.ui.command_bar.custom.get(index) else { return String::new() };
        let name = command.name.trim();
        let line = command.command.lines().next().unwrap_or("").trim();
        let line = if line.chars().count() > 80 { format!("{}…", line.chars().take(80).collect::<String>()) } else { line.to_owned() };
        if name.is_empty() { line } else { format!("{name}\n{line}") }
    }

    pub(super) fn run_custom_command(&mut self, index: usize) {
        let Some(command) = self.session.ui.command_bar.custom.get(index).cloned() else { return };
        if command.command.trim().is_empty() { self.show_message(tr("这个自定义命令还没有设置命令行").into()); return; }
        if self.pending.is_some() { self.show_message(tr("请等待文件夹打开后再运行命令").into()); return; }
        let Some(dir) = shell_working_directory(self.current_location()) else {
            self.show_message(tr("此位置没有文件系统工作目录，请先打开文件夹").into()); return;
        };
        let selected = if self.view_status.selected > 0 { self.browser.as_ref().map(|b| b.selection_paths()).unwrap_or_default() } else { Vec::new() };
        let other = self.other_folder_destination();
        let owner = self.hwnd;
        let title = if command.name.trim().is_empty() { tr("运行命令").to_owned() } else { command.name.trim().to_owned() };
        let context = Context { dir: &dir, selected: &selected, other: other.as_deref() };
        let line = match expand(&command.command, command.shell, &context, |prompt| ask_text(owner, &title, prompt)) {
            Ok(line) => line,
            Err(ExpandError::Cancelled) => return,
            Err(ExpandError::NeedsSelection) => { self.show_message(tr("这个命令需要先选中文件或文件夹").into()); return; }
            Err(ExpandError::NeedsOtherPane) => { self.show_message(tr("这个命令需要打开双栏模式，并在另一栏打开文件夹").into()); return; }
        };
        let result = process(command.shell, command.window, &line, &dir).and_then(|mut process| {
            process.env("ZSDESK_DIR", &dir).env("ZSDESK_FILE", selected.first().map(String::as_str).unwrap_or(""))
                .env("ZSDESK_FILES", selected.join("\n"));
            process.spawn().map_err(|error| error.to_string())
        });
        match result {
            Ok(_) => self.show_message(zsdesk_core::tr_format!("已运行：{}", title)),
            Err(error) => self.show_message(zsdesk_core::tr_format!("无法运行 {}：{error}", title, error = error)),
        }
    }

    /// Right-click on a command-bar button.
    pub(super) fn command_bar_menu(&mut self, id: CommandId) {
        let anchor = self.layout.command_rect(id);
        let mut items = Vec::new();
        if let CommandId::Custom(index) = id {
            let index = index as usize;
            let last = self.session.ui.command_bar.custom.len().saturating_sub(1);
            items.push(menus::entry(tr("运行"), &format!("custom-command-run-{index}"), self.custom_command_enabled(index, self.view_status.selected > 0), false));
            items.push(zsdesk_ui::menus::MenuItemSpec::Separator);
            items.extend(menus::custom_command_actions(index, last));
            items.push(zsdesk_ui::menus::MenuItemSpec::Separator);
        }
        let mut more = menus::custom_commands_menu(&self.session.ui.command_bar);
        if matches!(id, CommandId::Custom(_)) { more.truncate(2); }
        items.extend(more);
        let Some(choice) = popup(self.hwnd, &menus::menu(items), anchor) else { return };
        if let Some(rest) = choice.strip_prefix("custom-command-") { self.custom_command_action(rest); }
    }

    /// Handles a `custom-command-…` menu id from the settings or button menus.
    pub(super) fn custom_command_action(&mut self, rest: &str) {
        let mut list = self.session.ui.command_bar.custom.clone();
        if let Some(index) = parse_index(rest, "run-") { self.run_custom_command(index); return; }
        let changed = if rest == "add" {
            match edit_command(self.hwnd, &CustomCommand::default(), true) { Some(command) => { list.push(command); true } None => false }
        } else if let Some(key) = rest.strip_prefix("template-") {
            match zsdesk_core::model::explorer::custom_command_templates().into_iter().find(|(k, _, _)| *k == key) {
                Some((_, _, template)) => match edit_command(self.hwnd, &template, true) { Some(command) => { list.push(command); true } None => false },
                None => false,
            }
        } else if let Some(index) = parse_index(rest, "edit-") {
            match list.get(index).and_then(|current| edit_command(self.hwnd, current, false)) { Some(command) => { list[index] = command; true } None => false }
        } else if let Some(index) = parse_index(rest, "delete-") {
            if index < list.len() { list.remove(index); true } else { false }
        } else if let Some(index) = parse_index(rest, "left-") {
            if index > 0 && index < list.len() { list.swap(index - 1, index); true } else { false }
        } else if let Some(index) = parse_index(rest, "right-") {
            if index + 1 < list.len() { list.swap(index, index + 1); true } else { false }
        } else { false };
        if changed { self.save_custom_commands(list); }
    }

    fn save_custom_commands(&mut self, list: Vec<CustomCommand>) {
        let saved = list.clone();
        match crate::storage::update_shared_ui(&self.config_path, move |ui| { ui.command_bar.custom = saved; }) {
            Ok(()) => {
                self.session.ui.command_bar.custom = list;
                if !self.session.ui.command_bar.visible && !self.session.ui.command_bar.custom.is_empty() { self.session.ui.command_bar.visible = true; let _ = crate::storage::update_shared_ui(&self.config_path, |ui| ui.command_bar.visible = true); }
                self.measure_bookmarks(); self.relayout(); self.position_children(); self.invalidate(); self.publish_input_preferences();
            }
            Err(error) => self.show_message(zsdesk_core::tr_format!("无法保存自定义命令：{error:#}", error = error)),
        }
    }
}

// ---- dialogs ---------------------------------------------------------------

const EDITOR: u16 = 240;
const NAME: i32 = 242;
const ICON: i32 = 244;
const COMMAND: i32 = 246;
const INSERT: i32 = 247;
const SHELL: i32 = 249;
const WINDOW: i32 = 251;
const SHOW_LABEL: i32 = 252;
const HELP: i32 = 253;
const PROMPT: u16 = 260;
const PROMPT_TEXT: i32 = 261;
const PROMPT_FIELD: i32 = 262;

const SHELLS: &[(CustomCommandShell, &str)] = &[
    (CustomCommandShell::PowerShell, "PowerShell 7（没有则用 5.1）"),
    (CustomCommandShell::WindowsPowerShell, "Windows PowerShell"),
    (CustomCommandShell::Cmd, "命令提示符 (cmd)"),
];
const WINDOWS: &[(CustomCommandWindow, &str)] = &[
    (CustomCommandWindow::KeepOpen, "新终端窗口，运行后保持打开"),
    (CustomCommandWindow::CloseOnExit, "新终端窗口，运行结束后关闭"),
    (CustomCommandWindow::Hidden, "后台运行，不显示窗口"),
];

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
fn set_text(hwnd: HWND, id: i32, text: &str) { let _ = unsafe { SetDlgItemTextW(hwnd, id, PCWSTR(wide(text).as_ptr())) }; }
fn get_text(hwnd: HWND, id: i32) -> String {
    let Ok(control) = (unsafe { GetDlgItem(Some(hwnd), id) }) else { return String::new() };
    let length = unsafe { GetWindowTextLengthW(control) }.max(0) as usize;
    let mut buffer = vec![0u16; length + 1];
    let copied = unsafe { GetWindowTextW(control, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..copied])
}
fn combo_fill(hwnd: HWND, id: i32, labels: impl Iterator<Item = String>, selected: usize) {
    let Ok(combo) = (unsafe { GetDlgItem(Some(hwnd), id) }) else { return };
    for label in labels {
        let text = wide(&label);
        unsafe { SendMessageW(combo, CB_ADDSTRING, None, Some(LPARAM(text.as_ptr() as isize))) };
    }
    unsafe { SendMessageW(combo, CB_SETCURSEL, Some(WPARAM(selected)), None) };
}
fn combo_selected(hwnd: HWND, id: i32) -> usize {
    let Ok(combo) = (unsafe { GetDlgItem(Some(hwnd), id) }) else { return 0 };
    let index = unsafe { SendMessageW(combo, CB_GETCURSEL, None, None) }.0;
    index.max(0) as usize
}

fn dark_dialog() -> bool { zsdesk_windows::theme::menus_dark() && !zsdesk_windows::theme::high_contrast() }

fn theme_dialog(hwnd: HWND, dark: bool, caption: &str, controls: &[i32]) {
    zsdesk_windows::theme::set_dark_frame(hwnd, dark);
    zsdesk_windows::theme::round_corners(hwnd, false);
    let _ = unsafe { SetWindowTextW(hwnd, PCWSTR(wide(caption).as_ptr())) };
    for &id in controls {
        if let Ok(control) = unsafe { GetDlgItem(Some(hwnd), id) } { zsdesk_windows::theme::theme_control(control, dark); }
    }
}

/// Dark dialog colours, matching the search shortcut dialog.
fn dark_colors(msg: u32, wp: WPARAM) -> isize {
    let dc = HDC(wp.0 as *mut _);
    let background = if msg == WM_CTLCOLOREDIT || msg == WM_CTLCOLORLISTBOX { 0x383838 } else { 0x202020 };
    unsafe {
        SetTextColor(dc, COLORREF(0xf3f3f3));
        SetBkColor(dc, COLORREF(background));
        SetDCBrushColor(dc, COLORREF(background));
        GetStockObject(DC_BRUSH).0 as isize
    }
}

struct Editor { initial: CustomCommand, adding: bool, result: RefCell<Option<CustomCommand>>, dark: bool }

/// Shows the editor; `None` when cancelled.
pub(super) fn edit_command(owner: HWND, initial: &CustomCommand, adding: bool) -> Option<CustomCommand> {
    let state = Editor { initial: initial.clone(), adding, result: RefCell::new(None), dark: dark_dialog() };
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.ok()?.0);
    unsafe { DialogBoxParamW(Some(instance), PCWSTR(EDITOR as usize as *const u16), Some(owner), Some(editor_procedure), LPARAM(&state as *const _ as isize)) };
    state.result.into_inner()
}

fn help_text() -> String {
    let mut text = String::from(tr("可用变量（按所选 Shell 转义，建议放在双引号里）："));
    for (token, description) in VARIABLES { text.push_str(&format!("\n{token}  {}", tr(description))); }
    text
}

unsafe extern "system" fn editor_procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        let state = unsafe { &*(lp.0 as *const Editor) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0) };
        theme_dialog(hwnd, state.dark, tr(if state.adding { "添加自定义命令" } else { "编辑自定义命令" }),
            &[NAME, ICON, COMMAND, INSERT, SHELL, WINDOW, SHOW_LABEL, 1, 2]);
        for (id, label) in [(241, "按钮名称"), (243, "图标"), (245, "命令（工作目录为当前文件夹；可写多行）"), (INSERT, "插入变量…"),
            (248, "用哪个 Shell 运行"), (250, "窗口"), (SHOW_LABEL, "在按钮上显示名称"), (1, "保存"), (2, "取消")] {
            set_text(hwnd, id, tr(label));
        }
        set_text(hwnd, NAME, &state.initial.name);
        set_text(hwnd, COMMAND, &state.initial.command.replace("\r\n", "\n").replace('\n', "\r\n"));
        set_text(hwnd, HELP, &help_text());
        let icon = CUSTOM_COMMAND_ICONS.iter().position(|(key, _)| *key == state.initial.icon).unwrap_or(0);
        combo_fill(hwnd, ICON, CUSTOM_COMMAND_ICONS.iter().map(|(_, label)| tr(label).to_owned()), icon);
        combo_fill(hwnd, SHELL, SHELLS.iter().map(|(_, label)| tr(label).to_owned()), SHELLS.iter().position(|(s, _)| *s == state.initial.shell).unwrap_or(0));
        combo_fill(hwnd, WINDOW, WINDOWS.iter().map(|(_, label)| tr(label).to_owned()), WINDOWS.iter().position(|(w, _)| *w == state.initial.window).unwrap_or(0));
        let _ = unsafe { CheckDlgButton(hwnd, SHOW_LABEL, if state.initial.show_label { BST_CHECKED } else { BST_UNCHECKED }) };
        return 1;
    }
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Editor;
    if p.is_null() { return 0; }
    let state = unsafe { &*p };
    match msg {
        WM_COMMAND => match (wp.0 & 0xffff) as i32 {
            1 => {
                let command = get_text(hwnd, COMMAND).replace("\r\n", "\n").trim().to_owned();
                if command.is_empty() {
                    unsafe { MessageBoxW(Some(hwnd), PCWSTR(wide(tr("请填写要运行的命令")).as_ptr()), PCWSTR(wide(tr("自定义命令")).as_ptr()), MB_OK | MB_ICONINFORMATION) };
                    return 1;
                }
                let mut name = get_text(hwnd, NAME).trim().to_owned();
                if name.is_empty() { name = command.split_whitespace().next().unwrap_or("").chars().take(24).collect(); }
                let icon = CUSTOM_COMMAND_ICONS.get(combo_selected(hwnd, ICON)).map_or("terminal", |(key, _)| key).to_owned();
                state.result.replace(Some(CustomCommand {
                    name, icon, command,
                    shell: SHELLS.get(combo_selected(hwnd, SHELL)).map_or_else(Default::default, |(s, _)| *s),
                    window: WINDOWS.get(combo_selected(hwnd, WINDOW)).map_or_else(Default::default, |(w, _)| *w),
                    show_label: unsafe { IsDlgButtonChecked(hwnd, SHOW_LABEL) } == BST_CHECKED.0,
                }));
                let _ = unsafe { EndDialog(hwnd, 1) };
                1
            }
            2 => { let _ = unsafe { EndDialog(hwnd, 0) }; 1 }
            INSERT => {
                let Ok(button) = (unsafe { GetDlgItem(Some(hwnd), INSERT) }) else { return 1 };
                let mut rect = RECT::default();
                let _ = unsafe { GetWindowRect(button, &mut rect) };
                let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return 1 };
                for (index, (token, description)) in VARIABLES.iter().enumerate() {
                    let label = wide(&format!("{token}\t{}", tr(description)));
                    let _ = unsafe { AppendMenuW(menu, MF_STRING, index + 1, PCWSTR(label.as_ptr())) };
                }
                let chosen = unsafe { TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, rect.left, rect.bottom, None, hwnd, None) }.0 as usize;
                let _ = unsafe { DestroyMenu(menu) };
                if let Some((token, _)) = chosen.checked_sub(1).and_then(|index| VARIABLES.get(index)) {
                    if let Ok(edit) = unsafe { GetDlgItem(Some(hwnd), COMMAND) } {
                        let text = wide(token);
                        unsafe {
                            let _ = SetFocus(Some(edit));
                            SendMessageW(edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(text.as_ptr() as isize)));
                        }
                    }
                }
                1
            }
            _ => 0,
        },
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX if state.dark => dark_colors(msg, wp),
        WM_CLOSE => { let _ = unsafe { EndDialog(hwnd, 0) }; 1 }
        WM_NCDESTROY => { unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) }; 0 }
        _ => 0,
    }
}

struct Prompt<'a> { title: &'a str, prompt: &'a str, result: RefCell<Option<String>>, dark: bool }

/// Asks for the text of an `{input}` variable; `None` when cancelled.
fn ask_text(owner: HWND, title: &str, prompt: &str) -> Option<String> {
    let state = Prompt { title, prompt, result: RefCell::new(None), dark: dark_dialog() };
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }.ok()?.0);
    unsafe { DialogBoxParamW(Some(instance), PCWSTR(PROMPT as usize as *const u16), Some(owner), Some(prompt_procedure), LPARAM(&state as *const _ as isize)) };
    state.result.into_inner()
}

unsafe extern "system" fn prompt_procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    if msg == WM_INITDIALOG {
        let state = unsafe { &*(lp.0 as *const Prompt) };
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp.0) };
        theme_dialog(hwnd, state.dark, state.title, &[PROMPT_FIELD, 1, 2]);
        set_text(hwnd, PROMPT_TEXT, state.prompt);
        set_text(hwnd, 1, tr("运行"));
        set_text(hwnd, 2, tr("取消"));
        if let Ok(field) = unsafe { GetDlgItem(Some(hwnd), PROMPT_FIELD) } { let _ = unsafe { SetFocus(Some(field)) }; }
        return 0;
    }
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Prompt;
    if p.is_null() { return 0; }
    let state = unsafe { &*p };
    match msg {
        WM_COMMAND => match (wp.0 & 0xffff) as i32 {
            1 => { state.result.replace(Some(get_text(hwnd, PROMPT_FIELD))); let _ = unsafe { EndDialog(hwnd, 1) }; 1 }
            2 => { let _ = unsafe { EndDialog(hwnd, 0) }; 1 }
            _ => 0,
        },
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT if state.dark => dark_colors(msg, wp),
        WM_CLOSE => { let _ = unsafe { EndDialog(hwnd, 0) }; 1 }
        WM_NCDESTROY => { unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) }; 0 }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context<'a>(selected: &'a [String]) -> Context<'a> { Context { dir: Path::new(r"C:\Work\my app"), selected, other: None } }

    #[test]
    fn variables_expand_from_folder_and_selection() {
        let selected = vec![r"C:\Work\my app\a b.txt".to_owned(), r"C:\Work\my app\c.rs".to_owned()];
        let shell = CustomCommandShell::Cmd;
        let line = expand(r#"tool "{dir}" "{file}" {files} {name} {stem}.{ext} {dirname} {names}"#, shell, &context(&selected), |_| None).unwrap();
        assert_eq!(line, r#"tool "C:\Work\my app" "C:\Work\my app\a b.txt" "C:\Work\my app\a b.txt" "C:\Work\my app\c.rs" a b.txt a b.txt my app "a b.txt" "c.rs""#);
    }

    #[test]
    fn unknown_braces_and_script_blocks_are_kept() {
        let line = expand("Get-ChildItem | ForEach-Object { $_.Name } {unknown} {dir:x} {DIR}", CustomCommandShell::PowerShell, &context(&[]), |_| None).unwrap();
        assert_eq!(line, r"Get-ChildItem | ForEach-Object { $_.Name } {unknown} {dir:x} C:\Work\my app");
    }

    #[test]
    fn input_is_requested_once_per_token_and_escaped_for_the_shell() {
        let mut prompts = Vec::new();
        let line = expand(r#"codex "{input:要做什么？}""#, CustomCommandShell::PowerShell, &context(&[]), |prompt| { prompts.push(prompt.to_owned()); Some("say \"hi\" $env\nnext".into()) }).unwrap();
        assert_eq!(prompts, ["要做什么？"]);
        assert_eq!(line, "codex \"say `\"hi`\" `$env next\"");
        assert_eq!(expand("codex {input}", CustomCommandShell::Cmd, &context(&[]), |_| None), Err(ExpandError::Cancelled));
    }

    #[test]
    fn selection_and_other_pane_requirements_are_reported() {
        assert!(needs_selection("7z a out.7z {files}"));
        assert!(!needs_selection("codex \"{input:x}\" {dir}"));
        assert_eq!(expand("open {file}", CustomCommandShell::Cmd, &context(&[]), |_| None), Err(ExpandError::NeedsSelection));
        assert_eq!(expand("diff {dir} {other}", CustomCommandShell::Cmd, &context(&[]), |_| None), Err(ExpandError::NeedsOtherPane));
    }

    #[test]
    fn base64_matches_known_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
