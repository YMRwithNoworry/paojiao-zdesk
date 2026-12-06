//! Windows 11 style Explorer window.
//!
//! The title bar is replaced by the tab strip: `WM_NCCALCSIZE` removes the
//! caption, the DWM frame is extended over the strip so DWM keeps drawing the
//! real caption buttons (with Snap Layouts) and the Mica backdrop on Windows
//! 11. The rest of the chrome is painted with Direct2D using ZSUI Fluent
//! tokens; the folder view, tree and text boxes stay native Shell / Win32.

mod bookmarks;
mod geometry;
mod window_actions;
mod tab_transfer;
mod detail_columns;
mod input;
mod keyboard;
mod routing_settings;
mod navigation;
mod address_input;
pub(crate) mod archive_actions;
mod terminal;
mod custom_commands;
mod quick_preview;
mod folder_preview;
mod folder_contents;
mod quicklook;
pub(crate) mod preview_process;
mod wps_preview;
mod preview_handlers;
mod hover_preview;
mod paint;
pub(crate) mod picker;
mod global_search;
mod search_panel;
mod integrated_search;
pub(crate) mod startup_settings;
mod context_menu;
mod context_manager;
#[cfg(test)]mod context_menu_regression;
#[cfg(test)]mod session_regression;
mod listary;
mod mouse_navigation;
mod dual_pane;
mod column_browser;
mod pane_input;
mod mouse_gestures;
mod wheel_input;
mod side_tabs;
mod folder_sizes;
mod view_memory;
mod shell_registration;
mod deferred_selection;
mod rename_follow;
pub(crate) mod local_keys;
pub(crate) fn active_folder(profile:&std::path::Path)->Option<PathBuf>{listary::most_recent_folder(profile)}
mod folder_filter;
mod file_colors;
const ACTION_PICKER_TREE:usize=0x7039;
const ACTION_EMPTY_BIN:usize=0x703a;
const ACTION_FOLDER_FILTER:usize=0x7038;
const ACTION_PICKER_JUMP:usize=0x7037;
pub(crate) mod diagnostics;
#[cfg(test)]mod integration_navigation_regression;
#[cfg(test)]
mod selection_regression;
#[cfg(test)]
mod thumbnail_regression;
#[cfg(test)]
mod geometry_regression;
#[cfg(test)]
mod interaction_regression;
#[cfg(test)]
mod search_regression;
#[cfg(test)]
mod everything_regression;

use std::{cell::{Cell, RefCell}, collections::HashMap, mem::size_of, path::PathBuf, rc::Rc};
use anyhow::{Context, Result};
use windows::{core::{PCWSTR, PWSTR}, Win32::{
    Foundation::{COLORREF, HWND, HINSTANCE, LPARAM, LRESULT, WPARAM, POINT, RECT},
    Graphics::{Dwm::DwmDefWindowProc, Gdi::{BeginPaint, BitBlt, CreateFontIndirectW, CreateSolidBrush, DeleteObject, EndPaint,
        InvalidateRect, ScreenToClient, ClientToScreen, SetBkColor, SetTextColor, HBRUSH, HDC, HFONT, PAINTSTRUCT, SRCCOPY,
        MonitorFromRect, MONITOR_DEFAULTTONULL}},
    System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW, Ole::{OleInitialize, OleUninitialize, DROPEFFECT, DROPEFFECT_LINK, DROPEFFECT_NONE}},
    UI::{Controls::*, HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi, SystemParametersInfoForDpi},
        Input::KeyboardAndMouse::*, Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*},
}};
use zsdesk_core::model::explorer::{ExplorerSession, ExplorerTab, ShellLocation, WindowPlacement};
use zsdesk_ui::{chrome::{scale, ChromeInput, ChromeLayout, Hit, Rect as LayoutRect, STRIP_H}, theme::{Mode, Palette}};
use zsdesk_windows::{gfx::{Gfx, Surface}, ole::{has_hdrop, hdrop_paths, DropHandler, DropRegistration},
    shell::{acknowledge_selection_changed, commands::ViewStatus, Crumb, ExplorerBrowserHost, NamespaceTreeHost, Panes,
        WM_BOOKMARK_PATH_DROPPED, WM_SHELL_FOLDER_INVOKED, WM_SHELL_NAVIGATED, WM_SHELL_NAVIGATION_FAILED,
        WM_SHELL_SELECTION_CHANGED, WM_TREE_NAVIGATE}, theme};
use crate::{commands::Command, storage};
use navigation::NavigationRequest;

pub(super) const ID_ADDRESS: usize = 1001;
pub(super) const ID_BOOKMARK_RENAME: usize = 1002;
pub(super) const ID_SEARCH: usize = 1007;
pub(super) const ACTION_SEARCH: usize = 2109;
pub(super) const ACTION_COMMIT_ADDRESS: usize = 2101;
pub(super) const ACTION_CANCEL_ADDRESS: usize = 2102;
pub(super) const ACTION_COMMIT_RENAME: usize = 2103;
pub(super) const ACTION_CANCEL_RENAME: usize = 2104;
pub(super) const ACTION_END_ADDRESS_EDIT: usize = 2110;
pub(super) const ACTION_FOCUS_VIEW: usize = 2111;
pub(super) const ACTION_SEARCH_SETTINGS:usize=2112;
pub(super) const ACTION_SEARCH_PAGE:usize=2113;
pub(super) const ACTION_CLOSE_SEARCH:usize=2114;
const WM_LAYOUT: u32 = WM_APP + 2;
pub(super) const WM_ACTION: u32 = WM_APP + 3;
const WM_OPEN_REQUEST: u32 = WM_APP + 4;
const TIMER_STATUS: usize = 1;
const TIMER_PAINT_IDLE: usize = 0x5b32;
const TIMER_MESSAGE: usize = 2;
const TIMER_SEARCH: usize = 3;
const TIMER_FAST_SEARCH:usize=4;
const TIMER_PLACEMENT:usize=9;
const TIMER_FOLDER_SIZES:usize=10;
const WM_FAST_SEARCH:u32=WM_APP+43;
const WM_DIAGNOSTIC:u32=WM_APP+44;
pub(super) const WM_INPUT_PREFERENCES_CHANGED:u32=WM_APP+182;
type Slot = RefCell<Option<WindowState>>;
#[derive(Clone,Copy,PartialEq,Eq)]
enum BrowserRole{Fresh,Ordinary,Results,RecycleBin}

thread_local! {
    static DEFERRED_MESSAGES: RefCell<std::collections::VecDeque<(HWND,u32,WPARAM,LPARAM)>> = const { RefCell::new(std::collections::VecDeque::new()) };
}

const EDIT_COLORS_PROPERTY:PCWSTR=windows::core::w!("ZSDesk.EditColors");
const DEFERRED_PAINT_PROPERTY:PCWSTR=windows::core::w!("ZSDesk.DeferredPaint");
#[derive(Clone,Copy)]
struct EditColors{normal:isize,focused:isize,background:u32,focus_background:u32,text:u32}
struct EditColorBrushes(EditColors);
impl Drop for EditColorBrushes{fn drop(&mut self){
    for brush in [self.0.normal,self.0.focused]{if brush!=0{let _=unsafe{DeleteObject(HBRUSH(brush as*mut _).into())};}}
}}
fn edit_colors(hwnd:HWND)->Option<EditColors>{
    let pointer=unsafe{GetPropW(hwnd,EDIT_COLORS_PROPERTY)}.0 as*const EditColorBrushes;
    (!pointer.is_null()).then(||unsafe{(*pointer).0})
}
fn replace_edit_colors(hwnd:HWND,background:u32,focus_background:u32,text:u32)->bool{
    let normal=unsafe{CreateSolidBrush(COLORREF(background))};let focused=unsafe{CreateSolidBrush(COLORREF(focus_background))};
    let brushes=Box::new(EditColorBrushes(EditColors{normal:normal.0 as isize,focused:focused.0 as isize,background,focus_background,text}));
    if normal.0.is_null()||focused.0.is_null(){return false;}
    let old=unsafe{GetPropW(hwnd,EDIT_COLORS_PROPERTY)}.0 as*mut EditColorBrushes;
    let pointer=Box::into_raw(brushes);
    if unsafe{SetPropW(hwnd,EDIT_COLORS_PROPERTY,Some(windows::Win32::Foundation::HANDLE(pointer.cast())))}.is_err(){
        unsafe{drop(Box::from_raw(pointer));}return false;
    }
    if !old.is_null(){unsafe{drop(Box::from_raw(old));}}
    true
}
fn take_deferred_paint(hwnd:HWND)->bool{
    unsafe{RemovePropW(hwnd,DEFERRED_PAINT_PROPERTY)}.is_ok_and(|value|!value.0.is_null())
}
fn release_window_properties(hwnd:HWND){
    if let Ok(value)=unsafe{RemovePropW(hwnd,EDIT_COLORS_PROPERTY)}{
        let pointer=value.0 as*mut EditColorBrushes;if !pointer.is_null(){unsafe{drop(Box::from_raw(pointer));}}
    }
    let _=take_deferred_paint(hwnd);
    for property in [windows::core::w!("ZSDesk.NativeCaption"),windows::core::w!("ZSDesk.CaptionVisual"),windows::core::w!("ZSDesk.CaptionPress")]{let _=unsafe{RemovePropW(hwnd,property)};}
}

pub(crate) fn shortcut_help_text()->&'static str{
    let text=zsdesk_core::i18n::text(input::SHORTCUTS);
    let desktop=zsdesk_core::i18n::text("桌面格子");
    if crate::edition::DESKTOP_ONLY{text.find(desktop).map(|at|&text[at..]).unwrap_or(text)}
    else if crate::edition::DESKTOP{text}else{text.split(desktop).next().unwrap_or(text).trim_end()}
}

#[cfg(test)]pub(crate) fn verify_builtin_preview_without_handlers(owner:HWND,path:&std::path::Path)->Result<()>{
    let mut preview=quick_preview::QuickPreview::open_hidden_fallback(owner,path)?;
    let state=preview.snapshot();anyhow::ensure!(state.kind=="text"&&state.notice.is_empty(),"built-in preview required an external handler: {state:?}");
    let child=state.text_child.context("built-in text child")?;let mut text=[0u16;128];let count=unsafe{GetWindowTextW(child,&mut text)};
    anyhow::ensure!(count>0,"built-in preview contained no text");preview.close();anyhow::ensure!(!preview.is_open(),"preview remained open");Ok(())
}

pub fn run(session: ExplorerSession, config_path: PathBuf, selection: Option<std::ffi::OsString>, modern: bool, secondary_window: bool,focus_search:Option<bool>) -> Result<()> {
    crate::runtime::trace("window-ole-init");
    unsafe { OleInitialize(None).context("OleInitialize failed")?; }
    let result = unsafe { run_inner(session, config_path, selection, modern, secondary_window,focus_search) };
    crate::runtime::trace("window-loop-return");
    let clipboard=zsdesk_windows::shell::file_transfer::persist_thread_clipboard();
    unsafe { OleUninitialize(); }
    crate::runtime::trace("window-ole-uninit-return");
    result.and(clipboard.map(|_|()).map_err(Into::into))
}

unsafe fn run_inner(session: ExplorerSession, config_path: PathBuf, selection: Option<std::ffi::OsString>, modern: bool, secondary_window: bool,focus_search:Option<bool>) -> Result<()> {
    unsafe{run_window(session,config_path,selection,modern,secondary_window,focus_search,None)}
}
unsafe fn run_window(session: ExplorerSession, config_path: PathBuf, selection: Option<std::ffi::OsString>, modern: bool, secondary_window: bool,focus_search:Option<bool>,picker:Option<picker::State>) -> Result<()> {
    unsafe { InitCommonControlsEx(&INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_BAR_CLASSES | ICC_STANDARD_CLASSES }) }.ok()?;
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None)? }.0);
    let class = wide("ZSDesk.Native.Explorer");
    let wc = WNDCLASSW {
        style: CS_DBLCLKS,
        lpfnWndProc: Some(window_proc), hInstance: instance,
        hIcon: unsafe { LoadIconW(Some(instance), PCWSTR(101usize as *const u16))? },
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? }, hbrBackground: HBRUSH::default(),
        lpszClassName: pcwstr(&class), ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };
    let placement = session.ui.window;
    let file_window=picker.is_none();
    let relaunch = file_window.then(||relaunch_command(&config_path)).flatten();
    // The slot outlives the window and every callback that can reach it.
    let mut state = WindowState::new(session, config_path, selection, modern);
    let picker_owner=picker.as_ref().and_then(|p|p.options.owner).and_then(|(raw,expected)|{
        let window=HWND(raw as *mut _);
        let mut pid=0;unsafe{GetWindowThreadProcessId(window,Some(&mut pid));}
        (pid==expected && pid!=0).then_some(window)
    });
    state.picker=picker;
    state.secondary_window = secondary_window;
    let slot = Box::new(RefCell::new(Some(state)));
    let (x, y, w, h) = initial_rect(placement);
    let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), pcwstr(&class), PCWSTR(wide("ZSDesk").as_ptr()),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, x, y, w, h, picker_owner, None, Some(instance), Some((&*slot as *const Slot).cast()))? };
    // Apply the custom frame before anything is painted.
    let _ = unsafe { SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    let created = slot.borrow_mut().as_mut().map(|s| unsafe { s.create(hwnd) });
    if let Some(Err(error)) = created {
        let text = wide(&zsdesk_core::tr_format!("无法创建文件管理窗口：{error:#}", error=error));
        unsafe { MessageBoxW(Some(hwnd), pcwstr(&text), PCWSTR(wide("ZSDesk").as_ptr()), MB_OK | MB_ICONERROR); }
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(error);
    }
    flush_deferred(hwnd,true);
    // Before the first show, so the taskbar button is created in the pin's group.
    if file_window && !cfg!(test){if let Ok(exe)=std::env::current_exe(){let _=zsdesk_windows::taskbar::repair_taskbar_shortcuts(&exe,crate::edition::application_id());}}
    if let Some((command,icon))=&relaunch{
        let _=zsdesk_windows::taskbar::set_identity(hwnd,&zsdesk_windows::taskbar::Identity{app_id:crate::edition::application_id(),
            relaunch_command:command,display_name:"ZSDesk",icon});
    }
    let accelerators = unsafe { CreateAcceleratorTableW(&accelerator_table())? };
    let _ = unsafe { ShowWindow(hwnd, if placement.is_some_and(|p| p.maximized) { SW_SHOWMAXIMIZED } else { SW_SHOW }) };
    if let Some(picker)=slot.borrow().as_ref().and_then(|state|state.picker.as_ref()){
        let _=picker.options.events.send(picker::Event::Ready{token:picker.options.token,window:hwnd.0 as isize});
        post(hwnd,WM_ACTION,ACTION_PICKER_TREE,0);
    }
    if let Some(settings)=focus_search{post(hwnd,WM_ACTION,if settings{ACTION_SEARCH_SETTINGS}else{Command::FocusSearch.id()as usize},0);}
    let mut msg = MSG::default();
    let mut quick_preview:Option<preview_process::PreviewProcess>=None;
    let mut pane_preview:Option<preview_process::PreviewProcess>=None;
    preview_process::sync_pane(hwnd,&slot,&mut pane_preview);
    let mut hover_preview=hover_preview::HoverPreview::new(hwnd);
    let mut middle_click=hover_preview::MiddleClick::new(hwnd);
    let mut gestures=mouse_gestures::MouseGestures::default();
    let mut blank_clicks=pane_input::BlankClicks::default();
    let mut rename_pause:Option<preview_process::RenamePause>=None;
    let mut last_space_preview=slot.borrow().as_ref().is_none_or(|state|state.session.ui.space_preview);
    loop {
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if result <= 0 { break; }
        if crate::utility_panel::dispatch_if_owned(&msg){continue;}
        let worker_rename=msg.hwnd==hwnd && msg.message==preview_process::RENAME_ENTRY;
        let preview_present=quick_preview.is_some()||pane_preview.is_some();
        if (preview_present||rename_pause.is_some()) && (worker_rename||matches!(msg.message,WM_KEYDOWN|WM_SYSKEYDOWN)){
            let mods=keyboard::Modifiers{control:unsafe{GetKeyState(VK_CONTROL.0 as i32)}<0,shift:unsafe{GetKeyState(VK_SHIFT.0 as i32)}<0,alt:unsafe{GetKeyState(VK_MENU.0 as i32)}<0};
            let recognized=slot.try_borrow().ok().is_some_and(|s|s.as_ref().is_some_and(|state|{
                if worker_rename{
                    [quick_preview.as_ref(),pane_preview.as_ref()].into_iter().flatten().any(|p|p.matches_sender(msg.wParam.0,msg.lParam.0 as u64) && p.rename_key()==local_keys::rename_binding(&state.session.ui))
                }else{!text_input_window(msg.hwnd)&&!text_input_window(unsafe{GetFocus()})
                    && unsafe{GetKeyState(VK_LWIN.0 as i32)}>=0 && unsafe{GetKeyState(VK_RWIN.0 as i32)}>=0
                    && (msg.hwnd==hwnd || state.file_view_for_input(msg.hwnd).is_some()) && local_keys::rename_key(&state.session.ui,msg.wParam.0 as u16,mods)}
            }));
            if recognized{
                if rename_pause.is_none(){
                    if !worker_rename{dual_pane::activate_for_message(&slot,&msg);}
                    let worker_path=if worker_rename{
                        [quick_preview.as_ref(),pane_preview.as_ref()].into_iter().flatten().find(|p|p.matches_sender(msg.wParam.0,msg.lParam.0 as u64)).map(|p|p.target().to_owned())
                    }else{None};
                    rename_pause=preview_process::RenamePause::begin(&slot,&mut quick_preview,&mut pane_preview,worker_path.as_deref());
                    if rename_pause.is_some(){hover_preview.dismiss(&mut quick_preview);}
                }
                if rename_pause.is_some(){continue;}
            }
            if worker_rename{continue;}
        }
        if rename_pause.as_ref().is_some_and(|p|p.waiting()) && matches!(msg.message,WM_KEYDOWN|WM_SYSKEYDOWN|WM_LBUTTONDOWN|WM_RBUTTONDOWN|WM_MBUTTONDOWN|WM_POINTERDOWN){rename_pause=None;}

        if matches!(msg.message,WM_KEYDOWN|WM_SYSKEYDOWN|WM_LBUTTONDOWN|WM_LBUTTONDBLCLK|WM_RBUTTONDOWN|WM_MBUTTONDOWN|WM_XBUTTONDOWN|WM_MOUSEWHEEL|WM_MOUSEHWHEEL|WM_POINTERDOWN){
            zsdesk_windows::shell::file_transfer::note_user_input(msg.hwnd);
            if let Ok(mut slot) = slot.try_borrow_mut() {
                if let Some(state) = slot.as_mut() {
                    state.observe_rename_input(unsafe { GetFocus() }, msg.hwnd, msg.message);
                }
            }
        }
        if diagnostics::dispatch(&msg){continue;}
        if picker::pre_translate(&slot,&msg){continue;}
        if address_input::pre_translate(&msg){continue;}
        if msg.message==WM_KEYDOWN && slot.try_borrow().ok().is_some_and(|s|s.as_ref().is_some_and(|w|w.columns.owns(msg.hwnd)))
            && (matches!(msg.wParam.0 as u16,0x2e|0x71) || (unsafe{GetKeyState(VK_CONTROL.0 as i32)}<0 && matches!(msg.wParam.0 as u16,0x41|0x43|0x56|0x58))) {continue;}
        dual_pane::activate_for_message(&slot,&msg);
        if pane_input::blank_double_click(&slot,&msg,&mut blank_clicks){continue;}
        if gestures.process(hwnd,&msg,&slot) { hover_preview.dismiss(&mut quick_preview);continue; }
        if mouse_navigation::pre_translate(hwnd,&msg){continue;}
        if msg.hwnd == hwnd && msg.message == preview_process::ACTIVATE_ENTRY {
            if let Some(path) = pane_preview.as_ref().and_then(|p| p.activation(&slot, msg.wParam.0, msg.lParam.0 as u64)) {
                if path.is_dir() {
                    if let Some(state) = slot.borrow_mut().as_mut() { unsafe { state.navigate_to(ShellLocation::Path(path)); } }
                } else if path.is_file() { unsafe { zsdesk_windows::shell::open_path(hwnd,&path); } }
            }
            continue;
        }
        if msg.hwnd==hwnd && msg.message==WM_TIMER && msg.wParam.0==preview_process::TIMER {
            if let Some((dark,percent,key))=slot.try_borrow().ok().and_then(|slot|slot.as_ref().map(|state|(state.dark,state.session.ui.interface_text_percent,local_keys::rename_binding(&state.session.ui)))){
                for preview in [quick_preview.as_mut(),pane_preview.as_mut()].into_iter().flatten(){let _=preview.set_dark(dark);let _=preview.set_input_preferences(percent,key);}
            }
            for error in preview_process::poll_previews(&mut quick_preview,&mut pane_preview){
                if let Ok(mut slot)=slot.try_borrow_mut(){if let Some(state)=slot.as_mut(){state.show_message(error);}}
            }
            if rename_pause.as_mut().is_some_and(|pause|!pause.tick(&slot)){
                if let Some((path,provider,dark))=rename_pause.take().and_then(|pause|pause.reopen_quick(&slot)){
                    match preview_process::PreviewProcess::open_with_options(hwnd,&path,provider,dark,false){
                        Ok(preview)=>quick_preview=Some(preview),
                        Err(error)=>if let Some(state)=slot.borrow_mut().as_mut(){state.show_message(error.to_string());},
                    }
                }
            }
            if rename_pause.is_none(){preview_process::sync_pane(hwnd,&slot,&mut pane_preview);}
            if rename_pause.is_none() && !preview_process::needs_timer(&quick_preview,&pane_preview){let _=unsafe{KillTimer(Some(hwnd),preview_process::TIMER)};}
            continue;
        }
        if middle_click.process(&msg,&slot){hover_preview.dismiss(&mut quick_preview);continue;}
        if rename_pause.is_none() && hover_preview.process(&msg,&slot,&mut quick_preview) {continue;}
        if let Some(preview)=quick_preview.as_mut().filter(|p|p.owns_window(msg.hwnd)){
            if !preview.pre_translate(&msg){unsafe{let _=TranslateMessage(&msg);DispatchMessageW(&msg);}}
            continue;
        }
        if msg.message == WM_MOUSEWHEEL {
            let handled = slot.try_borrow_mut().ok().and_then(|mut slot| slot.as_mut().map(|state| state.wheel_zoom(&msg))).unwrap_or(false);
            if handled { continue; }
        }
        let plain_key=msg.message==WM_KEYDOWN && ![VK_CONTROL,VK_SHIFT,VK_MENU].iter().any(|k|unsafe{GetKeyState(k.0 as i32)}<0);
        let enabled=slot.try_borrow().ok().and_then(|s|s.as_ref().map(|s|s.session.ui.space_preview)).unwrap_or(false);
        if enabled!=last_space_preview{
            hover_preview.dismiss(&mut quick_preview);quick_preview=None;quicklook::close_requested();last_space_preview=enabled;
        }
        if !enabled&&plain_key&&msg.wParam.0==VK_SPACE.0 as usize&&quicklook::file_view_input(&msg,&slot){hover_preview.dismiss(&mut quick_preview);}
        let preview_open=quick_preview.as_ref().is_some_and(|p|p.is_open());
        if !enabled&&!preview_open&&quicklook::key(&msg,&slot){continue;}
        if plain_key && !text_input_window(msg.hwnd)&&!text_input_window(unsafe{GetFocus()}) &&
            ((msg.wParam.0==VK_SPACE.0 as usize&&quicklook::file_view_input(&msg,&slot)) || (msg.wParam.0==VK_ESCAPE.0 as usize && preview_open)){
            if msg.lParam.0 as usize & (1usize<<30)!=0 { continue; }
            if quick_preview.as_ref().is_some_and(|p|p.is_open()){hover_preview.dismiss(&mut quick_preview);quick_preview=None;continue;}
            if msg.wParam.0==VK_SPACE.0 as usize {
                let request=preview_process::selected_preview_request(&slot);
                if let Some((path,provider,dark))=request {
                    match preview_process::PreviewProcess::open_with_options(hwnd,&path,provider,dark,false){Ok(preview)=>quick_preview=Some(preview),Err(error)=>{if let Ok(mut s)=slot.try_borrow_mut(){if let Some(s)=s.as_mut(){s.show_message(zsdesk_core::tr_format!("无法预览：{error}", error=error));}}}}
                    continue;
                }
            }
        }
        let editing = text_input_window(msg.hwnd) || text_input_window(unsafe { GetFocus() });
        if plain_key && msg.wParam.0 == VK_ESCAPE.0 as usize && !editing && window_actions::fullscreen(hwnd) {
            post(hwnd, WM_ACTION, Command::ToggleFullscreen.id() as usize, 0); continue;
        }
        let modifiers = keyboard::Modifiers { control: unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0,
            shift: unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0, alt: unsafe { GetKeyState(VK_MENU.0 as i32) } < 0 };
        if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
            if !editing && modifiers.control && modifiers.shift && !modifiers.alt && msg.wParam.0 == VK_F.0 as usize {
                post(hwnd,WM_ACTION,ACTION_FOLDER_FILTER,0);continue;
            }
            if !editing && !modifiers.control && !modifiers.alt && !modifiers.shift && msg.wParam.0 == VK_ESCAPE.0 as usize {
                if let Ok(mut s)=slot.try_borrow_mut(){if let Some(state)=s.as_mut(){
                    if state.folder_filter.take().is_some(){state.invalidate();continue;}
                }}
            }
            if !editing && local_keys::dispatch(&slot, hwnd, &msg, modifiers) {continue;}
            if let Some(action) = keyboard::resolve(msg.wParam.0 as u16, modifiers, true, editing) {
                let loading=slot.try_borrow().ok().is_some_and(|s|s.as_ref().is_some_and(|state|state.file_input_loading(msg.hwnd)));
                if loading{if let Ok(mut slot)=slot.try_borrow_mut(){if let Some(state)=slot.as_mut(){state.show_message(zsdesk_core::i18n::text("文件夹正在加载，请完成后再操作").into());}}continue;}
                let view = slot.try_borrow().ok().and_then(|s| s.as_ref().and_then(|s| s.keyboard_view(&msg, true)));
                if let Some(view) = view {
                    // Shell verbs can enter COM/modal loops: release the state borrow first.
                    let outcome = keyboard::execute_message(&view, hwnd, action, &msg);
                    if let Ok(mut state) = slot.try_borrow_mut() { if let Some(state) = state.as_mut() { state.shell_result(Some(outcome)); } }
                    continue;
                }
            }
        }
        let file_only_accelerator = modifiers.control && !modifiers.alt &&
            ((modifiers.shift && ([VK_C.0 as usize, VK_N.0 as usize].contains(&msg.wParam.0)
                || (VK_1.0 as usize..=VK_8.0 as usize).contains(&msg.wParam.0)))
            || [VK_OEM_PLUS.0 as usize, VK_OEM_MINUS.0 as usize, VK_0.0 as usize].contains(&msg.wParam.0));
        if !(editing && file_only_accelerator) && unsafe { TranslateAcceleratorW(hwnd, accelerators, &msg) } != 0 { continue; }
        if (WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) && !editing {
            let view = slot.try_borrow().ok().and_then(|s| s.as_ref().and_then(|s| s.keyboard_view(&msg, false)));
            if let Some(view) = view {
                if unsafe { view.TranslateAccelerator(&msg) } == windows::core::HRESULT(0) { continue; }
                if msg.message == WM_KEYDOWN && msg.wParam.0 == VK_BACK.0 as usize && !modifiers.control && !modifiers.shift && !modifiers.alt {
                    post(hwnd, WM_ACTION, Command::Back.id() as usize, 0); continue;
                }
            }
        }
        unsafe { let _ = TranslateMessage(&msg); DispatchMessageW(&msg); }
        if rename_pause.is_none() && ([WM_ACTION,WM_LAYOUT,WM_SIZE,WM_SHELL_SELECTION_CHANGED,WM_SHELL_NAVIGATED].contains(&msg.message)
            || (msg.message==WM_MOUSEMOVE && slot.try_borrow().ok().is_some_and(|s|s.as_ref().is_some_and(|w|w.preview_resize.is_some())))){
            preview_process::sync_pane(hwnd,&slot,&mut pane_preview);
        }
        if msg.message==WM_SHELL_SELECTION_CHANGED {
            if !enabled{quicklook::selection_changed(&msg,&slot);}
            if let Some(preview)=quick_preview.as_mut().filter(|p|p.is_open() && !p.is_hover()){
                let path=preview_process::selected_preview_request(&slot).map(|(path,_,_)|path);
                let _=preview.update(path.as_deref().unwrap_or(std::path::Path::new("")));
            }
        }
    }
    drop(hover_preview);
    drop(quick_preview);
    drop(pane_preview);
    let _ = unsafe { DestroyAcceleratorTable(accelerators) };
    // Posted payloads still own their allocation even after the receiver is destroyed.
    for message in [WM_SHELL_NAVIGATED, WM_SHELL_FOLDER_INVOKED, WM_BOOKMARK_PATH_DROPPED, WM_OPEN_REQUEST, WM_TREE_NAVIGATE, WM_SHELL_SELECTION_CHANGED,crate::routing_control::WM_RESULT,WM_DIAGNOSTIC] {
        while unsafe { PeekMessageW(&mut msg, Some(hwnd), message, message, PM_REMOVE) }.as_bool() {
            if msg.lParam.0 == 0 { continue; }
            unsafe {
                match message {
                    WM_BOOKMARK_PATH_DROPPED => drop(Box::from_raw(msg.lParam.0 as *mut PathBuf)),
                    WM_OPEN_REQUEST => drop(Box::from_raw(msg.lParam.0 as *mut crate::instance::OpenRequest)),
                    WM_SHELL_SELECTION_CHANGED => acknowledge_selection_changed(msg.lParam.0),
                    crate::routing_control::WM_RESULT => drop(Box::from_raw(msg.lParam.0 as *mut String)),
                    WM_DIAGNOSTIC=>drop(Box::from_raw(msg.lParam.0 as *mut crate::instance::DiagnosticRequest)),
                    _ => drop(Box::from_raw(msg.lParam.0 as *mut ShellLocation)),
                }
            }
        }
    }
    Ok(())
}

fn initial_rect(placement: Option<WindowPlacement>) -> (i32, i32, i32, i32) {
    if let Some(p) = placement {
        let rect = RECT { left: p.x, top: p.y, right: p.x + p.width, bottom: p.y + p.height };
        if p.width >= 480 && p.height >= 320 && !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL) }.is_invalid() {
            return (p.x, p.y, p.width, p.height);
        }
    }
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() };
    (CW_USEDEFAULT, CW_USEDEFAULT, scale(1180, dpi), scale(760, dpi))
}

fn is_text_box(hwnd: HWND) -> bool {
    [ID_ADDRESS as i32, ID_BOOKMARK_RENAME as i32, ID_SEARCH as i32].contains(&unsafe { GetDlgCtrlID(hwnd) })
}
fn text_input_window(hwnd:HWND)->bool{
    if is_text_box(hwnd){return true;}
    let mut name=[0u16;128];let length=unsafe{GetClassNameW(hwnd,&mut name)}.max(0)as usize;
    String::from_utf16_lossy(&name[..length]).to_ascii_lowercase().contains("edit")
}

/// A breadcrumb hit target inside the address box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CrumbPart { Crumb(usize), Chevron(usize), Overflow }

#[derive(Clone, Copy, Debug)]
pub(super) struct CrumbSlot { pub part: CrumbPart, pub rect: LayoutRect }

#[derive(Clone, Copy, Debug)]
pub(super) struct TabDrag { pub index: usize, pub start: POINT, pub moved: bool }
#[derive(Clone,Copy)]
pub(super) struct BookmarkDrag { pub id:u64,pub start:POINT,pub point:POINT,pub moved:bool }

/// Drop zones of the chrome shared with the OLE drop target.
#[derive(Clone, Copy, Default)]
pub(super) struct DropZones { pub bookmarks: LayoutRect, pub strip: LayoutRect, pub tabs:LayoutRect, pub identity:Option<pane_input::Identity> }

struct WindowState {
    picker:Option<picker::State>,
    search_panel:search_panel::SearchPanel,
    hwnd: HWND,
    dpi: u32,
    session: ExplorerSession,
    config_path: PathBuf,
    search_saved_preferences:zsdesk_core::model::explorer::SearchPreferences,
    bookmarks_saved:Vec<zsdesk_core::model::explorer::Bookmark>,
    session_ending:bool,
    shell_registry: Option<crate::shell_window_registry::Registry>,
    shell_registration_warning: bool,
    modern: bool,
    browser: Option<ExplorerBrowserHost>,
    destroyed:bool,
    browser_source: usize,
    folder_sizes: folder_sizes::FolderSizes,
    view_hwnd: HWND,
    navigation_epoch: u64,
    other_pane: dual_pane::InactivePane,
    columns: column_browser::ParentColumn,
    active_pane_right: bool,
    background_pane: bool,
    routing_pane_message: bool,
    pane_splitter_drag: Option<(i32,u16)>,
    tree: Option<NamespaceTreeHost>,
    address_edit: HWND,
    search_edit: HWND,
    rename_hwnd: HWND,
    rename_id: Option<u64>,
    tooltip: HWND,
    tooltip_text: Vec<u16>,
    font: HFONT,
    gfx: Option<Gfx>,
    surface: Option<Surface>,
    palette: Palette,
    dark: bool,
    mica: bool,
    solid_caption: bool,
    active: bool,
    layout: ChromeLayout,
    crumbs: Vec<Crumb>,
    crumb_slots: Vec<CrumbSlot>,
    crumbs_for: Option<ShellLocation>,
    address_editing: bool,
    open_chevron: Option<CrumbPart>,
    hover: Hit,
    hover_crumb: Option<CrumbPart>,
    pressed: Option<Hit>,
    tracking_mouse: bool,
    right_tab_press: Option<(input::TabRightAction,POINT)>,
    tab_drag: Option<TabDrag>,
    bookmark_drag:Option<BookmarkDrag>,
    splitter_drag: Option<(i32, i32)>,
    bookmark_resize: Option<(i32,i32)>,
    preview_resize: Option<(i32,i32)>,
    folder_filter: Option<folder_filter::Filter>,
    selected_color: Option<u8>,
    side_tab_resize:Option<(i32,i32)>,
    side_tab_scroll_drag:Option<(i32,usize)>,
    side_tab_first:Option<usize>,
    side_tab_wheel:i32,
    icons: HashMap<String, paint::IconEntry>,
    view_status: ViewStatus,
    view_mode: (i32, i32),
    bookmark_widths: Vec<i32>,
    custom_command_widths: Vec<i32>,
    bookmark_order:Vec<usize>,
    drop_registration: Option<DropRegistration>,
    drop_zones: Rc<Cell<DropZones>>,
    last_focus: HWND,
    pending: Option<NavigationRequest>,
    queued: Option<NavigationRequest>,
    shown_tab: Option<u64>,
    closed_tabs: Vec<ExplorerTab>,
    status: String,
    launch_selection: Option<std::ffi::OsString>,
    launch_selections: Vec<std::ffi::OsString>,
    deferred_selection: Option<deferred_selection::Pending>,
    rename_follow: Option<rename_follow::Watch>,
    open_requests: std::collections::VecDeque<crate::instance::OpenRequest>,
    /// Folder the current search started from, and the results location it produced.
    search_scope: Option<ShellLocation>,
    search_result: Option<ShellLocation>,
    browser_role:BrowserRole,
    native_theme_dark:Option<bool>,
    fast_search:Option<crate::fast_search::FastSearch>,
    fast_generation:u64,
    fast_submitted:Option<integrated_search::SubmittedSearch>,
    fast_found:usize,
    search_progress:Option<String>,
    fast_events:std::collections::VecDeque<crate::fast_search::SearchEvent>,
    fast_reset_pending:bool,
    fast_clearing:Option<std::time::Instant>,
    fast_restore:Option<global_search::SelectionRestore>,
    search_settings_job:Option<integrated_search::SettingsJob>,
    fullscreen_restore: Option<window_actions::FullscreenRestore>,
    wheel_remainder: i32,
    secondary_window: bool,
    session_ownership: Option<crate::instance::Instance>,
    preview_rect: Option<LayoutRect>,
}

impl WindowState {
    fn new(mut session: ExplorerSession, config_path: PathBuf, launch_selection: Option<std::ffi::OsString>, modern: bool) -> Self {
        if !modern{session.ui.context_menu.mode=zsdesk_core::model::explorer::ContextMenuMode::Original;}
        let modern=crate::context_preferences::modern(&session.ui.context_menu);
        crate::context_preferences::register(&config_path,&session.ui.context_menu);
        Self {
            picker:None,
            search_panel:search_panel::SearchPanel::default(),
            hwnd: HWND::default(), dpi: 96, search_saved_preferences:session.ui.search_preferences(),bookmarks_saved:session.bookmarks.clone(),session_ending:false,session, config_path, modern, browser: None, tree: None,
            browser_source:0,destroyed:false,folder_sizes:Default::default(),view_hwnd:HWND::default(),navigation_epoch:0,
            other_pane:Default::default(),columns:Default::default(),active_pane_right:false,background_pane:false,routing_pane_message:false,pane_splitter_drag:None,
            address_edit: HWND::default(), search_edit: HWND::default(), rename_hwnd: HWND::default(), rename_id: None,
            tooltip: HWND::default(), tooltip_text: vec![0], font: HFONT::default(), gfx: None, surface: None,
            palette: Palette::light(), dark: false, mica: false, solid_caption: false, active: true, layout: ChromeLayout::default(),
            crumbs: Vec::new(), crumb_slots: Vec::new(), crumbs_for: None, address_editing: false, open_chevron: None,
            hover: Hit::None, hover_crumb: None, pressed: None, tracking_mouse: false, right_tab_press:None, tab_drag: None,bookmark_drag:None, splitter_drag: None,bookmark_resize:None,preview_resize:None,folder_filter:None,selected_color:None,
            side_tab_resize:None,side_tab_scroll_drag:None,side_tab_first:None,side_tab_wheel:0,
            icons: HashMap::new(), view_status: ViewStatus::default(), view_mode: (0, 0), bookmark_widths: Vec::new(), custom_command_widths: Vec::new(),bookmark_order:Vec::new(),
            drop_registration: None, drop_zones: Rc::new(Cell::new(DropZones::default())), last_focus: HWND::default(),
            pending: None, queued: None, shown_tab: None, closed_tabs: Vec::new(), status: String::new(),
            launch_selection, launch_selections:Vec::new(), deferred_selection:None, rename_follow:None, open_requests: Default::default(), search_scope: None, search_result: None,
            browser_role:BrowserRole::Fresh,native_theme_dark:None,fast_search:None,fast_generation:0,fast_submitted:None,fast_found:0,search_progress:None,fast_events:Default::default(),
            fast_reset_pending:false,fast_clearing:None,fast_restore:None,
            search_settings_job:None,
            fullscreen_restore:None,wheel_remainder:0,
            secondary_window:false,
            session_ownership:None,
            preview_rect:None,
            shell_registry:None,
            shell_registration_warning:false,
        }
    }

    unsafe fn create(&mut self, hwnd: HWND) -> Result<()> {
        diagnostics::initialize();diagnostics::record("window","create",None);
        zsdesk_windows::shell::set_open_archives_externally(self.session.ui.archives_open_externally);
        self.hwnd = hwnd;
        self.dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        listary::initialize(hwnd)?;
        context_menu::install();
        zsdesk_windows::shell::set_folder_open_capture(Some(pane_input::capture_folder_open));
        let key = crate::instance::property(&self.config_path);
        if self.picker.is_none(){unsafe { SetPropW(hwnd, PCWSTR(key.as_ptr()), Some(windows::Win32::Foundation::HANDLE(1usize as *mut _)))?; }}
        let route_key = crate::routing_control::profile_property(&self.config_path);
        if self.picker.is_none(){unsafe { SetPropW(hwnd, PCWSTR(route_key.as_ptr()), Some(windows::Win32::Foundation::HANDLE(1usize as *mut _)))?; }}
        unsafe { SetPropW(hwnd, windows::core::w!("ZSDesk.Activate.v1"), Some(windows::Win32::Foundation::HANDLE(1usize as *mut _)))?; }
        let preferred_show=if self.session.ui.window.is_some_and(|p|p.maximized){SW_SHOWMAXIMIZED.0}else{SW_SHOWNORMAL.0};
        unsafe{SetPropW(hwnd,windows::core::w!("ZSDesk.PreferredShow"),Some(windows::Win32::Foundation::HANDLE(preferred_show as usize as *mut _)))?;}
        let (family, _) = zsdesk_windows::gfx::system_ui_font(Some(hwnd));
        self.gfx = Some(Gfx::new(&family).context(zsdesk_core::i18n::text("Direct2D 初始化失败"))?);
        self.address_edit = unsafe { child(hwnd, "EDIT", "", ID_ADDRESS, ES_AUTOHSCROLL as u32, false)? };
        self.search_edit = unsafe { child(hwnd, "EDIT", "", ID_SEARCH, ES_AUTOHSCROLL as u32, true)? };
        self.initialize_picker()?;
        for (edit, id) in [(self.address_edit, ID_ADDRESS), (self.search_edit, ID_SEARCH)] {
            unsafe { SetWindowSubclass(edit, Some(edit_proc), id, hwnd.0 as usize) }.ok()?;
        }
        self.tooltip = unsafe { create_tooltip(hwnd) };
        self.apply_theme();
        unsafe { self.update_font(); }
        let handler = Rc::new(ChromeDrop { hwnd: hwnd.0 as isize, zones: self.drop_zones.clone(), accepted: Cell::new(false) });
        self.drop_registration = unsafe { DropRegistration::register(hwnd, handler) }.ok();
        self.measure_bookmarks();
        self.relayout();
        let browser = self.create_browser()?;
        self.browser = Some(browser);
        if let Some(browser)=&self.browser{browser.set_context_menu_options(crate::context_preferences::native(&self.session.ui.context_menu));}
        if self.session.ui.show_tree && self.picker.is_none(){
            self.tree=unsafe{NamespaceTreeHost::create_with_options(hwnd,win_rect(self.layout.tree),self.current_location(),self.navigation_tree_options())}.ok();
        }
        self.theme_children();
        self.position_children();
        unsafe { SetTimer(Some(hwnd), TIMER_STATUS, 1200, None); }
        unsafe { self.navigate_current(); }
        if self.session.ui.dual_pane { self.ensure_dual_pane(); }
        #[cfg(not(test))]
        if self.picker.is_none(){
            self.check_integration();
            if let Err(error) = crate::routing_control::refresh_owned_target(&self.config_path, hwnd) {
                self.show_message(zsdesk_core::tr_format!("文件位置绑定检查失败：{error}", error=error));
            }
            if let Err(error) = crate::quick_search::start_if_enabled(&self.config_path) {
                self.show_message(zsdesk_core::tr_format!("后台搜索启动失败：{error:#}", error=error));
            }
            crate::update_check::start_daily(&self.config_path,hwnd);
        }
        self.update_shell_registry();
        Ok(())
    }

    /// Integration health check: if the registered executable no longer exists
    /// (moved or upgraded to another folder), point the verbs at this copy.
    fn check_integration(&mut self) {
        use zsdesk_windows::integration::{self, Integration};
        let level = integration::current();
        if level == Integration::Off { return; }
        if level==Integration::Default {
            if let Ok(exe)=std::env::current_exe(){
                if let Err(error)=integration::upgrade_default(&exe,&self.config_path.with_file_name("takeover-backup.json")) {
                    self.show_message(zsdesk_core::tr_format!("系统打开接管尚未更新：{error}", error=error));
                }
            }
        }
        let Some(command) = integration::registered_command() else { return };
        let registered = command.trim_start_matches('"').split('"').next().unwrap_or_default().to_string();
        if std::path::Path::new(&registered).exists() { return; }
        if let Ok(exe) = std::env::current_exe() {
            let backup = self.config_path.with_file_name("takeover-backup.json");
            if integration::apply(level, &exe, &backup).is_err() { self.show_message(zsdesk_core::i18n::text("系统集成需要修复：请在 ≡ → 系统集成 中重新选择").into()); }
        }
    }

    fn current_location(&self) -> &ShellLocation { self.session.current_location() }
    fn interface_dpi(&self)->u32{self.session.ui.interface_dpi(self.dpi)}
    fn s(&self, v: i32) -> i32 { scale(v,self.interface_dpi()) }
    fn client_size(&self) -> (i32, i32) {
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        (r.right, r.bottom)
    }

    /// Caption buttons (minimize, maximize, close) in client coordinates.
    pub(super) fn caption_buttons(&self) -> Option<[LayoutRect; 3]> {
        caption_rects(self.hwnd)
    }

    fn column_divider(&self,i:usize)->LayoutRect{
        if !self.columns.active{return LayoutRect::default();}
        let l=&self.layout;let (x,right)=if i==0{(self.columns.bounds.right(),l.browser.x)}else{(l.browser.right(),self.preview_rect.map_or(l.browser.right(),|r|r.x))};
        LayoutRect::new(x,l.browser.y,(right-x).max(0),l.browser.height)
    }
    pub(super) fn chrome_hit(&self,x:i32,y:i32)->Hit{
        if self.columns.active && self.column_divider(0).contains(x,y){return Hit::ColumnDivider(0);}
        if self.preview_rect.is_some_and(|r|
            x >= r.x-self.s(8) && x < r.x && y >= r.y && y < r.bottom()) {
            return Hit::PreviewSplitter;
        }
        let hit = self.layout.hit_with_top_edge(x,y,screen_edge_window(self.hwnd));
        if let Hit::Tab(index) = hit {
            if matches!(self.hover, Hit::Tab(i) | Hit::TabClose(i) if i == index)
                && self.layout.tabs.iter().any(|slot| slot.index == index && slot.close.contains(x,y)) {
                return Hit::TabClose(index);
            }
        }
        hit
    }

    /// Width covered by the DWM caption buttons, in client pixels.
    fn caption_width(&self) -> i32 {
        if window_actions::fullscreen(self.hwnd) { return scale(46*3,self.dpi); }
        let (width, _) = self.client_size();
        if let Some(bounds) = theme::caption_button_bounds(self.hwnd) {
            let mut window = RECT::default();
            let _ = unsafe { GetWindowRect(self.hwnd, &mut window) };
            let mut origin = POINT::default();
            let _ = unsafe { ClientToScreen(self.hwnd, &mut origin) };
            let left_in_client = bounds.left - (origin.x - window.left);
            if left_in_client > 0 && left_in_client < width { return width - left_in_client; }
        }
        scale(46*3,self.dpi)
    }

    fn relayout(&mut self) {
        let (width, height) = self.client_size();
        let height=(height-self.picker_height()).max(0);
        let input = ChromeInput {
            search_panel_open:self.search_panel.open,quick_scope:self.session.ui.search_switch_scope,
            search_apps:self.session.ui.search_applications && self.search_controls().scope.is_none(),
            tab_placement:self.session.ui.tab_placement,
            side_tabs_width:self.session.ui.side_tabs_width,side_tabs_compact:self.session.ui.side_tabs_compact,
            width, height, dpi:self.interface_dpi(), caption_width: self.caption_width(),
            caption_button: self.caption_buttons().map(|r|r[0]), command_bar: &self.session.ui.command_bar,
            tab_count: self.session.tabs.len(), active_tab: self.session.active_tab,
            show_tab_list:self.session.ui.tab_count_button_visible(),
            show_tree: self.session.ui.show_tree && self.tree.is_some() && (!self.session.ui.show_preview || width>=self.s(if self.session.ui.tab_placement==zsdesk_core::model::explorer::TabPlacement::Top{900}else{1110})), tree_width: self.s(self.session.ui.tree_width),
            show_bookmarks: self.session.ui.show_bookmarks,bookmarks_on_right:self.session.ui.bookmarks_on_right,bookmark_dropdown:self.session.ui.bookmark_display==zsdesk_core::model::explorer::BookmarkDisplay::Dropdown,bookmarks_width:self.s(self.session.ui.bookmarks_width),
            status_bar: true, bookmark_widths: &self.bookmark_widths, custom_command_widths: &self.custom_command_widths,
        };
        let mut layout=ChromeLayout::new(&input);
        layout.retain_tab_viewport(&self.layout,self.session.tabs.len(),self.session.active_tab);
        if layout.vertical_tabs{if let Some(first)=self.side_tab_first{layout.set_tab_viewport(self.session.tabs.len(),first);}}else{self.side_tab_first=None;}
        self.layout=layout;
        self.preview_rect=None;
        if self.columns.active {
            let (left,middle,right)=column_browser::column_rects(self.layout.browser,self.s(8),self.session.ui.preview_width.map(|dip|self.s(dip.clamp(120,32767))),self.s(120));
            self.columns.bounds=left;self.layout.browser=middle;self.preview_rect=Some(right);
        } else if self.session.ui.show_preview && self.layout.browser.width>self.s(240){
            let area=self.layout.browser;
            let width = self.session.ui.preview_width.map(|dip| self.s(dip.clamp(120,32767)))
                .unwrap_or_else(|| (area.width/3).clamp(self.s(280),self.s(520)))
                .min(area.width-self.s(160));
            self.layout.browser.width -= width + self.s(8);
            self.preview_rect=Some(LayoutRect::new(area.x+area.width-width,area.y,width,area.height));
        }
        self.layout_dual_pane();
        self.layout_crumbs();
        self.drop_zones.set(DropZones { bookmarks: if self.layout.bookmarks_row.is_empty(){self.layout.bookmark_overflow}else{self.layout.bookmarks_row}, strip: self.layout.strip,tabs:self.layout.tab_panel,
            identity:if self.background_pane{self.drop_zones.get().identity}else{self.identity_for_source(self.browser_source)} });
        let frame_height=if crate::edition::THEMED && self.mica {self.layout.browser.y}else{self.layout.strip.height};
        theme::extend_frame(self.hwnd, if self.fullscreen_restore.is_some() { 0 } else { frame_height });
    }

    fn position_children(&mut self) {
        self.position_picker();
        let dpi=self.interface_dpi();self.columns.position(self.font,dpi);
        if let Some(browser) = &self.browser { unsafe { browser.resize(win_rect(self.layout.browser)); } }
        if self.columns.active {
            let gutter = unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, self.dpi) } + self.s(12);
            self.columns.fit_middle(self.layout.browser.width - gutter);
        }
        self.position_other_pane();
        if let Some(tree) = &self.tree {
            let visible = self.session.ui.show_tree && !self.layout.tree.is_empty();
            if visible { unsafe { tree.resize(win_rect(self.layout.tree)); } }
            tree.set_visible(visible);
        }
        let line = self.edit_line_height();
        let field = self.layout.search;
        let pad = self.s(10);
        let buttons=self.layout.search_panel.scope_toggle.width+self.layout.search_panel.apps.width;
        unsafe { move_control(self.search_edit, LayoutRect::new(field.x + pad, field.y + (field.height - line) / 2, (field.width - pad - self.s(34) - buttons).max(0), line)); }
        let address = self.layout.address;
        unsafe { move_control(self.address_edit, LayoutRect::new(address.x + pad, address.y + (address.height - line) / 2, (address.width - pad * 2).max(0), line)); }
        let _ = unsafe { ShowWindow(self.address_edit, if self.address_editing { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        if let (Some(index), false) = (self.renamed_bookmark_index(), self.rename_hwnd.0.is_null()) {
            {
                let r=self.bookmark_rect(index);
                let pad = self.s(8);
                unsafe { move_control(self.rename_hwnd, LayoutRect::new(r.x + pad, r.y + (r.height - line) / 2, r.width.max(self.s(140)) - pad * 2, line)); }
            }
        }
        self.invalidate();
    }

    fn edit_line_height(&self) -> i32 {
        let mut metrics = windows::Win32::Graphics::Gdi::TEXTMETRICW::default();
        let dc = unsafe { windows::Win32::Graphics::Gdi::GetDC(Some(self.address_edit)) };
        let old = unsafe { windows::Win32::Graphics::Gdi::SelectObject(dc, self.font.into()) };
        let _ = unsafe { windows::Win32::Graphics::Gdi::GetTextMetricsW(dc, &mut metrics) };
        unsafe { windows::Win32::Graphics::Gdi::SelectObject(dc, old); windows::Win32::Graphics::Gdi::ReleaseDC(Some(self.address_edit), dc); }
        (metrics.tmHeight + self.s(2)).max(self.s(16))
    }

    unsafe fn resize(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        if dpi != self.dpi {
            self.dpi = dpi;
            unsafe { self.update_font(); }
            self.icons.clear();
            self.measure_bookmarks();
        }
        // Keep native panes at their normal dimensions while the main window
        // is iconic; a zero-sized Shell view can retain stale layout on restore.
        if unsafe { IsIconic(self.hwnd) }.as_bool() {
            self.surface=None;
            self.icons.clear();
            if let Some(gfx)=&self.gfx{gfx.release_device_resources();}
            return;
        }
        self.relayout();
        self.position_children();
    }

    fn set_text_percent(&mut self, percent:u16) {
        let switch_renderer = (self.session.ui.interface_text_percent == 100) != (percent == 100);
        self.session.ui.interface_text_percent = percent;
        unsafe { self.update_font(); }
        self.crumbs_for = None;
        if switch_renderer {
            self.native_theme_dark = None;
            self.other_pane.native_theme_dark = None;
            self.rebuild_color_scheme_views();
        }
    }
    unsafe fn update_font(&mut self) {
        zsdesk_windows::flyout::set_text_percent(self.hwnd,self.session.ui.interface_text_percent);
        let mut metrics = NONCLIENTMETRICSW { cbSize: size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = unsafe { SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, metrics.cbSize, Some((&mut metrics as *mut NONCLIENTMETRICSW).cast()), 0, self.dpi) };
        let old = self.font;
        metrics.lfMessageFont.lfHeight=(i64::from(metrics.lfMessageFont.lfHeight)*i64::from(self.session.ui.interface_text_percent)/100) as i32;
        let font=unsafe{CreateFontIndirectW(&metrics.lfMessageFont)};if font.is_invalid(){return;}self.font=font;
        for hwnd in [self.address_edit, self.search_edit, self.rename_hwnd, self.tooltip] {
            if !hwnd.0.is_null() { unsafe { SendMessageW(hwnd, WM_SETFONT, Some(WPARAM(self.font.0 as usize)), Some(LPARAM(1))); } }
        }
        self.picker_fonts();self.apply_content_font();let dpi=self.interface_dpi();self.columns.position(self.font,dpi);
        if !old.0.is_null() { let _ = unsafe { DeleteObject(old.into()) }; }
    }

    /// Follows the system app mode for the chrome, DWM frame and Shell controls.
    fn apply_theme(&mut self) {
        let prefs=if crate::edition::THEMED {self.session.ui.appearance.clone()}
            else {zsdesk_core::model::explorer::AppearancePreferences::default()};
        self.dark = theme::configure_color_scheme(self.session.ui.appearance.color_scheme);
        zsdesk_windows::flyout::refresh_system();
        self.palette = Palette::for_mode(if self.dark { Mode::Dark } else { Mode::Light });
        if let Some(accent) = theme::system_accent(self.dark) { self.palette = self.palette.with_accent(accent); }
        theme::allow_dark_for_window(self.hwnd,self.dark);
        theme::set_dark_frame(self.hwnd, self.dark);
        theme::round_corners(self.hwnd, false);
        theme::round_corners(self.tooltip, true);
        self.mica = theme::set_backdrop(self.hwnd, prefs.backdrop);
        self.solid_caption = theme::match_accented_caption(self.hwnd, colorref(self.palette.strip), colorref(self.palette.text));
        unsafe {
            if self.mica { let _=SetPropW(self.hwnd,windows::core::w!("ZSDesk.NativeCaption"),Some(windows::Win32::Foundation::HANDLE(1usize as *mut _))); }
            else { let _=RemovePropW(self.hwnd,windows::core::w!("ZSDesk.NativeCaption")); }
        }
        let (normal, focused, text) = (colorref(self.palette.input), colorref(self.palette.input_focused), colorref(self.palette.text));
        let _=replace_edit_colors(self.hwnd,normal,focused,text);
        let cue = wide(&zsdesk_core::tr_format!("搜索 {}", self.current_location().title()));
        unsafe { SendMessageW(self.search_edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(cue.as_ptr() as isize))); }
        // Chrome owns the edit surface and border. An Explorer-themed native
        // edit paints another theme-dependent layer over this explicit palette.
        for edit in [self.address_edit, self.search_edit] {
            let _=unsafe{windows::Win32::UI::Controls::SetWindowTheme(edit,windows::core::w!(""),windows::core::w!(""))};
            let _=unsafe{InvalidateRect(Some(edit),None,true)};
        }
    }

    fn refresh_system_theme(&mut self){
        // A changed caption/frame mode invalidates an in-progress press.
        unsafe{SendMessageW(self.hwnd,WM_CANCELMODE,None,None);}
        let previous=self.dark;self.apply_theme();self.theme_children();
        if previous!=self.dark{self.rebuild_color_scheme_views();}
        self.relayout();self.position_children();self.invalidate();
    }

    fn theme_children(&self) {
        // DefView owns its ItemsView theme lifecycle. Retheming it during
        // asynchronous navigation suppresses selection backgrounds in new views.
        if let Some(tree) = &self.tree { tree.apply_theme(self.dark, colorref(self.palette.content), colorref(self.palette.text)); }
        if let Some(browser)=&self.browser {browser.set_content_background(self.dark,colorref(self.palette.content));}
        self.theme_other_pane();self.apply_content_font();
    }

    fn apply_content_font(&self){
        if self.font.is_invalid(){return;}
        if let Some(tree)=&self.tree{tree.set_label_font(self.font,self.session.ui.interface_text_percent!=100);}
        for browser in [&self.browser,&self.other_pane.browser].into_iter().flatten(){
            if let Some(view)=browser.view_window(){apply_view_font(view,self.font,self.session.ui.interface_text_percent!=100);}
        }
    }
    fn invalidate(&self) { let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) }; }
    fn invalidate_rect(&self, r: LayoutRect) {
        let rect = win_rect(r);
        let _ = unsafe { InvalidateRect(Some(self.hwnd), Some(&rect), false) };
    }

    fn keyboard_view(&self, msg: &MSG, allow_chrome: bool) -> Option<windows::Win32::UI::Shell::IShellView> {
        if self.pending.is_some() { return None; }
        let browser = self.browser.as_ref()?;
        let view = browser.view_window()?;
        let focus = unsafe { GetFocus() };
        let in_view = focus == view || unsafe { IsChild(view, focus) }.as_bool();
        let chrome = allow_chrome && (focus == self.hwnd || (focus.0.is_null() && msg.hwnd == self.hwnd));
        if !in_view && !chrome { return None; }
        unsafe { browser.current_view().ok() }
    }

    fn owns_live_focus(&self, target: HWND) -> bool {
        !target.0.is_null() && unsafe { IsWindow(Some(target)) }.as_bool()
            && unsafe { IsChild(self.hwnd, target) }.as_bool()
            && unsafe { IsWindowVisible(target) }.as_bool()
            && unsafe { IsWindowEnabled(target) }.as_bool()
    }

    fn refresh_status(&mut self) {
        if let Some(browser)=&self.browser { browser.settle_frame_layout(); }
        if let Some(browser)=&self.other_pane.browser { browser.settle_frame_layout(); }
        let status = self.browser.as_ref().map(|b| b.status()).unwrap_or_default();
        let mode = self.browser.as_ref().and_then(|b| b.view_mode()).unwrap_or((0, 0));
        if self.browser_role==BrowserRole::RecycleBin && self.view_status.items>0 && status.items==0 && self.pending.is_none(){
            post(self.hwnd,WM_ACTION,ACTION_EMPTY_BIN,self.navigation_epoch as isize);
        }
        if status != self.view_status || mode != self.view_mode {
            let selection_changed = (status.selected > 0) != (self.view_status.selected > 0);
            self.view_status = status;
            self.view_mode = mode;
            self.invalidate_rect(self.layout.status);
            if selection_changed { self.invalidate_rect(self.layout.command_row); }
        }
    }

    fn show_message(&mut self, text: String) {
        self.status = text;
        self.relayout();self.position_children();
        unsafe { SetTimer(Some(self.hwnd), TIMER_MESSAGE, 6000, None); }
        self.invalidate_rect(self.layout.command_row);
        self.invalidate_rect(self.layout.status);
    }

    fn save(&mut self) {
        if self.picker.is_some(){return;}
        if self.secondary_window{
            match crate::instance::try_own_session(&self.config_path){
                Ok(Some(owner))=>{self.session_ownership=Some(owner);self.secondary_window=false;},
                Ok(None)=>{},
                Err(error)=>{diagnostics::record("session","ownership-check-failed",None);crate::runtime::trace(&format!("session ownership: {error:#}"));},
            }
        }
        if let Ok(saved)=storage::load(&self.config_path){self.session.ui.file_dialog_takeover=saved.ui.file_dialog_takeover;self.session.ui.folder_layouts=saved.ui.folder_layouts;}
        if let Some(options)=crate::context_preferences::current(&self.config_path){self.session.ui.context_menu=options;}
        match storage::save_window_with_shared_preferences(&self.config_path,&self.canonical_session(),self.secondary_window,&self.search_saved_preferences,&self.bookmarks_saved){
            Ok((preferences,bookmarks))=>{
                self.session.ui.apply_search_preferences(&preferences);self.search_saved_preferences=preferences;
                self.session.next_id=self.session.next_id.max(bookmarks.iter().map(|b|b.id).max().unwrap_or(0).saturating_add(1));
                if self.session.bookmarks!=bookmarks{
                    self.session.bookmarks=bookmarks.clone();
                    if self.rename_id.is_some()&&self.renamed_bookmark_index().is_none(){unsafe{self.cancel_rename();}}
                    self.measure_bookmarks();self.relayout();self.position_children();
                }
                self.bookmarks_saved=bookmarks;
            },
            Err(e)=>self.show_message(zsdesk_core::tr_format!("保存会话失败：{e}", e=e)),
        }
    }

    fn toggle_file_dialog_takeover(&mut self){
        let value=!storage::load(&self.config_path).map_or(self.session.ui.file_dialog_takeover,|saved|saved.ui.file_dialog_takeover);
        match storage::save_file_dialog_takeover(&self.config_path,value){Ok(())=>{self.session.ui.file_dialog_takeover=value;let _=crate::quick_search::start_if_enabled(&self.config_path);},Err(error)=>self.show_message(zsdesk_core::tr_format!("无法保存文件选择设置：{error}", error=error))}
    }

    fn remember_placement(&mut self) {
        if self.fullscreen_restore.is_some() { return; }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        if unsafe { GetWindowPlacement(self.hwnd, &mut placement) }.is_ok() {
            let mut r = placement.rcNormalPosition;
            // rcNormalPosition is in workspace coordinates; convert by the work-area offset.
            let (dx, dy) = if !unsafe{IsZoomed(self.hwnd)}.as_bool()&&!unsafe{IsIconic(self.hwnd)}.as_bool()
                &&unsafe{GetWindowRect(self.hwnd,&mut r)}.is_ok(){(0,0)}else{work_area_offset(self.hwnd)};
            self.session.ui.window = Some(WindowPlacement { x: r.left + dx, y: r.top + dy, width: r.right - r.left, height: r.bottom - r.top,
                maximized: geometry::restore_maximized(placement.showCmd, placement.flags.0) });
        }
    }

    unsafe fn destroy(&mut self) {
        if std::mem::replace(&mut self.destroyed,true){return;}
        if let Some(picker)=&self.picker{
            // Return while the UI is closing, before Shell COM teardown can
            // delay completion and cause the original caller to reappear.
            let _=picker.options.events.send(picker::Event::Finished{token:picker.options.token,result:Ok(picker.result.borrow().clone())});
            unsafe{let _=ShowWindow(self.hwnd,SW_HIDE);}
        }
        #[cfg(test)]println!("window teardown: registry");
        if let Some(mut registry)=self.shell_registry.take(){registry.stop();}
        pane_input::discard(self.hwnd);
        diagnostics::record("window","close",None);diagnostics::close(self.hwnd);
        context_menu::destroy(self.hwnd);
        self.folder_sizes.cancel();
        self.cancel_fast_search();self.fast_search=None;
        #[cfg(test)]println!("window teardown: capture");
        unsafe { self.capture_active(); self.commit_bookmark_rename(); }
        #[cfg(test)]println!("window teardown: other pane");
        self.columns.release_middle();self.destroy_other_pane();
        self.remember_placement();
        self.drop_registration = None;
        #[cfg(test)]println!("window teardown: tree");
        self.tree = None;
        #[cfg(test)]println!("window teardown: browser");
        self.browser = None;
        #[cfg(test)]println!("window teardown: save");
        self.save();
        if !self.font.0.is_null() { let _ = unsafe { DeleteObject(self.font.into()) }; self.font = HFONT::default(); }
        #[cfg(test)]println!("window teardown: complete");
    }
}

/// Relaunch command and icon recorded on the window for taskbar pins. A
/// non-default profile is passed back so a pin reopens the same profile.
fn relaunch_command(config_path:&std::path::Path)->Option<(String,String)>{
    let exe=std::env::current_exe().ok()?;let exe=exe.to_string_lossy().into_owned();
    let default=std::path::absolute(crate::storage::config_path()).ok();
    let mut command=format!("\"{exe}\"");
    if default.as_deref()!=Some(config_path){
        if let Some(profile)=config_path.parent(){command.push_str(&format!(" --profile-dir \"{}\"",profile.display()));}
    }
    Some((command,format!("{exe},0")))
}

fn work_area_offset(hwnd: HWND) -> (i32, i32) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top)
    } else { (0, 0) }
}

/// Frame thickness used for the resize border (matches the system caption metrics).
// Apply the application font to standard child controls that support WM_SETFONT.
fn apply_view_font(view:HWND,font:HFONT,custom:bool){
    unsafe extern "system" fn each(child:HWND,param:LPARAM)->windows::core::BOOL{
        let mut class=[0u16;32];let n=unsafe{GetClassNameW(child,&mut class)}.max(0)as usize;
        if ["SysListView32","SysHeader32"].iter().any(|v|v.encode_utf16().eq(class[..n].iter().copied())){
            let key=windows::core::w!("ZSDesk.CustomViewFont");
            let custom=param.0!=0;
            if custom || !unsafe{GetPropW(child,key)}.is_invalid(){
                if unsafe{SendMessageW(child,WM_GETFONT,None,None)}.0!=param.0{
                    unsafe{SendMessageW(child,WM_SETFONT,Some(WPARAM(param.0 as usize)),Some(LPARAM(1)));}
                }
                if custom{unsafe{let _=SetPropW(child,key,Some(windows::Win32::Foundation::HANDLE(1usize as _)));}}
                else{unsafe{let _=RemovePropW(child,key);}}
            }
        }true.into()
    }
    let p=LPARAM(if custom{font.0 as isize}else{0});
    unsafe{let _=each(view,p);let _=EnumChildWindows(Some(view),Some(each),p);}
}

fn frame_size(dpi: u32) -> (i32, i32) {
    let padded = unsafe { GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) };
    (unsafe { GetSystemMetricsForDpi(SM_CXFRAME, dpi) } + padded, unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) } + padded)
}

fn resize_cursor(hit:u32)->Option<PCWSTR>{
    Some(match hit{HTLEFT|HTRIGHT=>IDC_SIZEWE,HTTOP|HTBOTTOM=>IDC_SIZENS,
        HTTOPLEFT|HTBOTTOMRIGHT=>IDC_SIZENWSE,HTTOPRIGHT|HTBOTTOMLEFT=>IDC_SIZENESW,_=>return None})
}
fn caption_rects(hwnd:HWND)->Option<[LayoutRect;3]>{
    let mut client=RECT::default();unsafe{GetClientRect(hwnd,&mut client)}.ok()?;
    if client.right<=0{return None;}
    let dpi=unsafe{GetDpiForWindow(hwnd)}.max(96);
    if !window_actions::fullscreen(hwnd){
        // DWM's group bounds can include the invisible resize frame. Use the
        // actual minimize/maximize/close rectangles when Windows supplies them.
        let mut info = TITLEBARINFOEX { cbSize: std::mem::size_of::<TITLEBARINFOEX>() as u32, ..Default::default() };
        unsafe { DefWindowProcW(hwnd, WM_GETTITLEBARINFOEX, WPARAM(0), LPARAM(&mut info as *mut _ as isize)); }
        let mut origin = POINT::default();
        if unsafe { ClientToScreen(hwnd,&mut origin) }.as_bool() {
            let rects=[2,3,5].map(|i| {let r=info.rgrect[i];LayoutRect::new(r.left-origin.x,(r.top-origin.y).max(0),r.right-r.left,r.bottom-r.top)});
            let [min,max,close]=rects;
            if min.x>=0 && min.width>0 && min.height>0 && max.width>0 && close.width>0 &&
                min.right().abs_diff(max.x)<=1 && max.right().abs_diff(close.x)<=1 && close.x<client.right {
                return Some(rects);
            }
        }
        if let Some(bounds)=theme::caption_button_bounds(hwnd){
            let mut window=RECT::default();unsafe{GetWindowRect(hwnd,&mut window)}.ok()?;
            let mut origin=POINT::default();unsafe{ClientToScreen(hwnd,&mut origin)}.ok().ok()?;
            let x=bounds.left-(origin.x-window.left);let y=(bounds.top-(origin.y-window.top)).max(0);
            let width=(bounds.right-bounds.left)/3;let height=bounds.bottom-(origin.y-window.top)-y;
            if width>0&&height>0&&x>=0&&x<client.right{return Some([0,1,2].map(|i|LayoutRect::new(x+width*i,y,width,height)));}
        }
    }
    let width=scale(46,dpi);Some([0,1,2].map(|i|LayoutRect::new(client.right-width*(3-i),0,width,scale(STRIP_H,dpi))))
}
fn painted_caption_hit(hwnd:HWND,mut point:POINT)->Option<u32>{
    unsafe{ScreenToClient(hwnd,&mut point)}.ok().ok()?;
    let mut buttons=caption_rects(hwnd)?;
    if screen_edge_window(hwnd){
        let mut client=RECT::default();unsafe{GetClientRect(hwnd,&mut client)}.ok()?;
        buttons=geometry::screen_edge_caption_buttons(buttons,client.right);
    }
    buttons.iter().zip([HTMINBUTTON,HTMAXBUTTON,HTCLOSE]).find_map(|(rect,hit)|rect.contains(point.x,point.y).then_some(hit))
}
fn caption_hit(hwnd:HWND,point:POINT)->Option<u32>{
    let fallback=painted_caption_hit(hwnd,point);
    if native_caption(hwnd){
        let position=LPARAM(((point.x as u16 as u32)|((point.y as u16 as u32)<<16))as isize);
        let mut result=LRESULT(0);
        if unsafe{DwmDefWindowProc(hwnd,WM_NCHITTEST,WPARAM(0),position,&mut result)}.as_bool(){
            let padding=if caption_padding_hit(hwnd,point){fallback}else{None};
            let hit=geometry::native_caption_hit(result.0,padding)as u32;
            return [HTMINBUTTON,HTMAXBUTTON,HTCLOSE].contains(&hit).then_some(hit);
        }
    }
    fallback
}
fn screen_edge_window(hwnd:HWND)->bool{
    window_actions::fullscreen(hwnd)||unsafe{IsZoomed(hwnd)}.as_bool()
}
fn caption_padding_hit(hwnd:HWND,mut point:POINT)->bool{
    if !screen_edge_window(hwnd)||painted_caption_hit(hwnd,point).is_none(){return false;}
    if !unsafe{ScreenToClient(hwnd,&mut point)}.as_bool(){return false;}
    caption_rects(hwnd).is_some_and(|buttons|buttons.iter().all(|rect|!rect.contains(point.x,point.y)))
}
fn native_caption(hwnd:HWND)->bool{
    !window_actions::fullscreen(hwnd)&&!unsafe{GetPropW(hwnd,windows::core::w!("ZSDesk.NativeCaption"))}.0.is_null()
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if (msg==WM_ACTIVATE&&(wp.0&0xffff)==0)||(msg==WM_ACTIVATEAPP&&wp.0==0){pane_input::invalidate_blank_clicks(hwnd);}
    if msg==WM_NCDESTROY{zsdesk_windows::shell::file_dialogs::release(hwnd);release_window_properties(hwnd);}
    let native_caption = native_caption(hwnd);
    // A queued move can carry the previous button's hit code after a layout or
    // DPI change. Use the same coordinates as the click and the current frame.
    let wp = if msg == WM_NCMOUSEMOVE && [HTMINBUTTON, HTMAXBUTTON, HTCLOSE].contains(&(wp.0 as u32)) {
        let point = POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
        WPARAM(caption_hit(hwnd, point).unwrap_or(HTCAPTION) as usize)
    } else { wp };
    let caption_message = matches!(msg, WM_NCHITTEST | WM_NCMOUSEMOVE | WM_NCMOUSELEAVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP | WM_NCLBUTTONDBLCLK);
    let owns_caption_press=!unsafe{GetPropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"))}.0.is_null();
    let padding_press=msg==WM_NCLBUTTONDOWN&&caption_padding_hit(hwnd,POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)});
    // Native buttons must share DWM's exact hit map with DWM's own drawing.
    // An aggregate caption rectangle split into thirds is only a fallback for
    // painted buttons; it must not override native button widths or hover.
    if native_caption && caption_message && (!owns_caption_press||msg==WM_NCMOUSELEAVE) && !padding_press {
        let mut result = LRESULT(0);
        if unsafe { DwmDefWindowProc(hwnd, msg, wp, lp, &mut result) }.as_bool() {
            if msg==WM_NCHITTEST{
                let point=POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)};
                let padding=caption_padding_hit(hwnd,point).then(||painted_caption_hit(hwnd,point)).flatten();
                result=LRESULT(geometry::native_caption_hit(result.0,padding));
                if unsafe{IsZoomed(hwnd)}.as_bool()&&geometry::is_resize_hit(result.0 as u32){return unsafe{hit_test(hwnd,lp)};}
            }
            return result;
        }
    }
    // Keep the native pressed/hover tracking loop outside the WindowState
    // borrow. Only painted buttons and extra screen-edge pixels need capture.
    if native_caption&&!owns_caption_press&&!padding_press
        &&matches!(msg,WM_NCLBUTTONDOWN|WM_NCLBUTTONUP|WM_NCLBUTTONDBLCLK)
        &&[HTMINBUTTON,HTMAXBUTTON,HTCLOSE].contains(&(wp.0 as u32)){
        return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};
    }
    if msg==WM_NCHITTEST&&screen_edge_window(hwnd){
        let mut point=POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)};
        if let Some(hit)=caption_hit(hwnd,point){return LRESULT(hit as isize);}
        if unsafe{ScreenToClient(hwnd,&mut point)}.as_bool(){
            let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
            if !pointer.is_null(){if let Ok(slot)=unsafe{&*pointer}.try_borrow(){
                if slot.as_ref().is_some_and(|state|matches!(state.chrome_hit(point.x,point.y),Hit::Tab(_)|Hit::TabClose(_))){return LRESULT(HTCLIENT as isize);}
            }}
        }
    }
    if msg==WM_APPCOMMAND&&mouse_navigation::app_command(hwnd,wp,lp){return LRESULT(1);}
    if msg==WM_TIMER&&wp.0==context_menu::TIMER{context_menu::poll(hwnd);return LRESULT(0);}
    if msg==WM_TIMER&&wp.0==context_menu::PREWARM_TIMER{context_menu::prewarm(hwnd);return LRESULT(0);}
    if msg!=0&&msg==crate::context_menu_process::progress_message(){context_menu::poll(hwnd);return LRESULT(0);}
    if msg == WM_NCHITTEST {
        if let Some(hit)=caption_hit(hwnd,POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)}){return LRESULT(hit as isize);}
        if window_actions::fullscreen(hwnd) { return LRESULT(HTCLIENT as isize); }
        let mut bounds=RECT::default();
        if unsafe {GetWindowRect(hwnd,&mut bounds)}.is_ok() {
            let point=POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)};
            let resizable=unsafe {GetWindowLongPtrW(hwnd,GWL_STYLE)} as u32 & WS_THICKFRAME.0 != 0;
            if let Some(hit)=geometry::resize_hit(bounds,point,frame_size(unsafe {GetDpiForWindow(hwnd)}.max(96)),unsafe {IsZoomed(hwnd)}.as_bool(),resizable) {
                return LRESULT(hit as isize);
            }
        }
    }
    if msg == WM_NCCALCSIZE && window_actions::fullscreen(hwnd) { return LRESULT(0); }
    if let Some(result) = zsdesk_windows::shell::menu::forward_menu_message(msg, wp, lp) { return result; }
    // Child controls own their cursor, including edit/IME and native Shell
    // cursors. Returning FALSE lets the child finish WM_SETCURSOR processing.
    if msg == WM_SETCURSOR && wp.0 != hwnd.0 as usize { return LRESULT(0); }
    if msg == WM_SETCURSOR {
        if [HTCAPTION, HTMINBUTTON, HTMAXBUTTON, HTCLOSE].contains(&((lp.0&0xffff)as u32)){
            if let Ok(cursor)=unsafe{LoadCursorW(None,IDC_ARROW)}{unsafe{SetCursor(Some(cursor));}return LRESULT(1);}
        }
        if let Some(cursor)=resize_cursor((lp.0&0xffff)as u32){
            if let Ok(cursor)=unsafe{LoadCursorW(None,cursor)}{unsafe{SetCursor(Some(cursor));}return LRESULT(1);}
        }
    }
    // The painted buttons must use the same rectangles for input. DWM may
    // return HTCAPTION for an extended frame after maximizing.
    // DwmDefWindowProc has already had first refusal for a native caption.
    // When it declines button input, keep the same explicit fallback used by
    // the painted caption instead of entering DefWindowProc's tracking loop.
    if matches!(msg,WM_NCLBUTTONDOWN|WM_NCLBUTTONDBLCLK)&&[HTMINBUTTON,HTMAXBUTTON,HTCLOSE].contains(&(wp.0 as u32)){
        unsafe{SetPropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"),Some(windows::Win32::Foundation::HANDLE(wp.0 as*mut _))).ok();SetCapture(hwnd);}
        track_caption_buttons(hwnd,msg,wp);return LRESULT(0);
    }
    let caption_press=unsafe{GetPropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"))}.0 as usize;
    if caption_press!=0&&matches!(msg,WM_LBUTTONUP|WM_NCLBUTTONUP|WM_CAPTURECHANGED|WM_CANCELMODE){
        let _=unsafe{RemovePropW(hwnd,windows::core::w!("ZSDesk.CaptionPress"))};
        // Cancel/capture loss must disarm before ReleaseCapture re-enters this
        // procedure; never release a different window's mouse capture.
        if unsafe{GetCapture()}==hwnd{let _=unsafe{ReleaseCapture()};}
        if matches!(msg,WM_LBUTTONUP|WM_NCLBUTTONUP){
            let mut p=POINT{x:x_lparam(lp.0),y:y_lparam(lp.0)};
            if msg==WM_LBUTTONUP{let _=unsafe{ClientToScreen(hwnd,&mut p)};}
            if caption_hit(hwnd,p)==Some(caption_press as u32){
                let command=match caption_press as u32{HTCLOSE=>SC_CLOSE,HTMINBUTTON=>SC_MINIMIZE,_=>if window_actions::fullscreen(hwnd)||unsafe{IsZoomed(hwnd)}.as_bool(){SC_RESTORE}else{SC_MAXIMIZE}};
                post(hwnd,WM_SYSCOMMAND,command as usize,0);
            }
        }
        track_caption_buttons(hwnd,WM_NCMOUSELEAVE,WPARAM(0));return LRESULT(0);
    }
    if msg==WM_CANCELMODE&&unsafe{GetCapture()}==hwnd{let _=unsafe{ReleaseCapture()};}
    if caption_press != 0 && msg == WM_MOUSEMOVE {
        let mut point = POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
        let _ = unsafe { ClientToScreen(hwnd, &mut point) };
        let hit = caption_hit(hwnd, point).unwrap_or(0);
        track_caption_buttons(hwnd, WM_NCLBUTTONDOWN, WPARAM(if hit == caption_press as u32 { hit as usize } else { 0 }));
        return LRESULT(0);
    }
    track_caption_buttons(hwnd, msg, wp);
    // DWM draws and hit-tests the caption buttons in the extended frame.
    let mut dwm_result = LRESULT(0);
    let strip_right_button=wp.0 as u32==HTCAPTION && matches!(msg,WM_NCRBUTTONDOWN|WM_NCRBUTTONDBLCLK|WM_NCRBUTTONUP);
    if !caption_message && !strip_right_button && unsafe { DwmDefWindowProc(hwnd, msg, wp, lp, &mut dwm_result) }.as_bool() {
        return dwm_result;
    }
    match msg {
        WM_NCCREATE => {
            let cs = unsafe { &*(lp.0 as *const CREATESTRUCTW) };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize); }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_NCCALCSIZE if lp.0 != 0 => {
            let client = if wp.0 != 0 { unsafe { std::ptr::addr_of_mut!((*(lp.0 as *mut NCCALCSIZE_PARAMS)).rgrc[0]) } }
                else { lp.0 as *mut RECT };
            let proposed = unsafe { *client };
            let _ = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            let (_, frame_y) = frame_size(unsafe { GetDpiForWindow(hwnd) }.max(96));
            unsafe { *client = geometry::captionless_client(proposed, *client, IsZoomed(hwnd).as_bool(), frame_y); }
            // No WVR_VALIDRECTS: the native preserved rectangles describe a
            // caption that this window removed. Repaint using the new bounds.
            return LRESULT(0);
        }
        WM_NCHITTEST => return unsafe { hit_test(hwnd, lp) },
        WM_ERASEBKGND => return LRESULT(1),
        WM_CTLCOLOREDIT => {
            if let Some(colors)=edit_colors(hwnd){
                let dc = HDC(wp.0 as *mut _);
                let is_focused = unsafe { GetFocus() }.0 == lp.0 as *mut _;
                unsafe { SetTextColor(dc,COLORREF(colors.text));SetBkColor(dc,COLORREF(if is_focused{colors.focus_background}else{colors.background})); }
                let brush=if is_focused{colors.focused}else{colors.normal};if brush!=0{return LRESULT(brush);}
            }
        }
        WM_COPYDATA if lp.0 != 0 => {
            let data = unsafe { &*(lp.0 as *const COPYDATASTRUCT) };
            if data.dwData==tab_transfer::MESSAGE {
                return tab_transfer::receive(hwnd,HWND(wp.0 as *mut _),data);
            }
            if data.dwData==crate::instance::FOCUS_SEARCH_MAGIC{
                if data.cbData!=1||data.lpData.is_null(){return LRESULT(0);}
                let settings=unsafe{*(data.lpData as*const u8)};if settings>1{return LRESULT(0);}
                post(hwnd,WM_ACTION,if settings==1{ACTION_SEARCH_SETTINGS}else{Command::FocusSearch.id()as usize},0);return LRESULT(1);
            }
            if matches!(data.dwData,crate::reveal::VERIFY_THIS_PC|crate::reveal::VERIFY_RECYCLE_BIN)&&data.cbData==0{
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                let accepted=!pointer.is_null()&&unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|state.pending.is_none()&&state.queued.is_none()&&match (data.dwData,state.current_location()) {
                    (crate::reveal::VERIFY_THIS_PC,ShellLocation::ThisPc)=>true,
                    (crate::reveal::VERIFY_RECYCLE_BIN,ShellLocation::Shell{parsing_name,..})=>zsdesk_windows::shell::is_recycle_bin_name(parsing_name),
                    _=>false,
                }));
                return LRESULT(accepted as isize);
            }
            if data.dwData==crate::reveal::VERIFY_SHELL {
                if data.lpData.is_null()||data.cbData>65536{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as*const u8,data.cbData as usize)};
                let Ok((Some(ShellLocation::Shell{parsing_name:expected,..}),None))=serde_json::from_slice::<(Option<ShellLocation>,Option<String>)>(bytes)else{return LRESULT(0);};
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                let accepted=!pointer.is_null()&&unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|
                    state.pending.is_none()&&state.queued.is_none()&&matches!(state.current_location(),ShellLocation::Shell{parsing_name,..} if crate::explorer_forwarder::same_shell_parsing_name(parsing_name,&expected))));
                return LRESULT(accepted as isize);
            }
            if data.dwData==crate::reveal::VERIFY_TAG {
                if data.lpData.is_null()||data.cbData>1024*1024{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as*const u8,data.cbData as usize)};
                let Some((folder,names))=crate::reveal::decode(bytes)else{return LRESULT(0);};
                let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const Slot;
                if pointer.is_null(){return LRESULT(0);}
                let accepted=unsafe{&*pointer}.try_borrow().ok().is_some_and(|slot|slot.as_ref().is_some_and(|state|{
                    if state.pending.is_some()||state.queued.is_some()||!state.current_location().as_path().is_some_and(|path|crate::explorer_forwarder::same_path(path,&folder)){return false;}
                    if names.is_empty(){return true;}
                    let selected=state.browser.as_ref().map(|browser|browser.selection_paths_limit(128)).unwrap_or_default();
                    selected.len()==names.len()&&names.iter().all(|name|selected.iter().any(|path|crate::explorer_forwarder::same_path(std::path::Path::new(path),&folder.join(name))))
                }));
                return LRESULT(accepted as isize);
            }
            if data.dwData == crate::instance::ACTIVATE_MAGIC && data.cbData == 0 {
                return LRESULT(unsafe { crate::instance::activate(hwnd) } as isize);
            }
            if data.dwData==crate::instance::DIAGNOSTICS_MAGIC{
                if data.lpData.is_null() || data.cbData>65536{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as *const u8,data.cbData as usize)};
                let Ok(request)=serde_json::from_slice::<crate::instance::DiagnosticRequest>(bytes)else{return LRESULT(0);};
                if !request.output.is_absolute(){return LRESULT(0);}
                let p=Box::into_raw(Box::new(request));
                if unsafe{PostMessageW(Some(hwnd),WM_DIAGNOSTIC,WPARAM(0),LPARAM(p as isize))}.is_err(){unsafe{drop(Box::from_raw(p));}return LRESULT(0);}
                return LRESULT(1);
            }
            if data.dwData==crate::reveal::COPYDATA_TAG {
                if data.lpData.is_null() || data.cbData>1024*1024{return LRESULT(0);}
                let bytes=unsafe{std::slice::from_raw_parts(data.lpData as *const u8,data.cbData as usize)};
                let Some((folder,selections))=crate::reveal::decode(bytes) else{return LRESULT(0);};
                let payload=Box::into_raw(Box::new(crate::instance::OpenRequest{location:ShellLocation::Path(folder),selection:None,selections}));
                if unsafe{PostMessageW(Some(hwnd),WM_OPEN_REQUEST,WPARAM(0),LPARAM(payload as isize))}.is_err(){unsafe{drop(Box::from_raw(payload));}return LRESULT(0);}
                return LRESULT(1);
            }
            if data.dwData != crate::instance::OPEN_MAGIC || data.cbData > 65536 || data.lpData.is_null() { return LRESULT(0); }
            let bytes = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u8>(), data.cbData as usize) };
            let Ok((target, selection)) = serde_json::from_slice::<(Option<ShellLocation>, Option<String>)>(bytes) else { return LRESULT(0) };
            if let Some(location) = target {
                let payload = Box::into_raw(Box::new(crate::instance::OpenRequest { location, selection: selection.map(Into::into), selections:Vec::new() }));
                if unsafe { PostMessageW(Some(hwnd), WM_OPEN_REQUEST, WPARAM(0), LPARAM(payload as isize)) }.is_err() {
                    unsafe { drop(Box::from_raw(payload)); }
                    return LRESULT(0);
                }
            }
            return LRESULT(1);
        }
        WM_GETMINMAXINFO if lp.0 != 0 => {
            let _ = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            info.ptMinTrackSize = POINT { x: scale(640, dpi), y: scale(420, dpi) };
            return LRESULT(0);
        }
        WM_DPICHANGED if lp.0 != 0 => {
            let r = unsafe { &*(lp.0 as *const RECT) };
            let _ = unsafe { SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE) };
            // A DPI change can keep the same physical size and omit WM_SIZE.
            // Rebuild fonts, size-specific icons and all child metrics anyway.
            post(hwnd, WM_LAYOUT, 0, 0);
            return LRESULT(0);
        }
        _ => {}
    }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Slot;
    if pointer.is_null() { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) }; }
    if msg == WM_NCDESTROY {
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); }
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // DefWindowProc must run outside the state borrow for system commands.
    // It enters modal move/size loops and dispatches WM_DESTROY synchronously.
    if msg==WM_SYSCOMMAND&&window_actions::fullscreen(hwnd)&&matches!((wp.0 as u32)&0xfff0,SC_RESTORE|SC_MAXIMIZE){
        post(hwnd,WM_ACTION,Command::ToggleFullscreen.id()as usize,0);return LRESULT(0);
    }
    if msg==pane_input::MESSAGE&&pane_input::dispatch_context_menu(hwnd,wp.0){return LRESULT(0);}
    // Calls into Shell and native controls may synchronously re-enter this procedure.
    let Ok(mut slot) = (unsafe { &*pointer }).try_borrow_mut() else {
        return unsafe { reentrant(hwnd, msg, wp, lp) };
    };
    let Some(state) = slot.as_mut() else { return unsafe { DefWindowProcW(hwnd, msg, wp, lp) } };
    if state.hwnd.0.is_null() {
        if msg==WM_CLOSE{defer_message(hwnd,msg,wp,lp);return LRESULT(0);}
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let result = unsafe { state.handle(msg, wp, lp) };
    if msg != WM_DESTROY&&!state.destroyed { state.publish_shell_windows(); }
    if msg == WM_DESTROY { *slot = None; }
    let live=slot.as_ref().is_some_and(|state|!state.destroyed);
    drop(slot);
    flush_deferred(hwnd,live);
    if take_deferred_paint(hwnd)&&live { let _ = unsafe { InvalidateRect(Some(hwnd), None, false) }; }
    result.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) })
}

/// Hover/press state of the caption buttons. Without Mica the strip is opaque and
/// ZSDesk paints the buttons itself, while DWM keeps hit-testing them.
fn caption_visual(hwnd: HWND) -> (u32, bool) {
    let value = unsafe { GetPropW(hwnd, windows::core::w!("ZSDesk.CaptionVisual")) }.0 as usize;
    ((value & 0xffff) as u32, value & 0x10000 != 0)
}

fn track_caption_buttons(hwnd: HWND, msg: u32, wp: WPARAM) {
    let code = wp.0 as u32;
    let is_button = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE].contains(&code);
    let (old, pressed) = caption_visual(hwnd);
    let new = match msg {
        WM_NCMOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = unsafe { TrackMouseEvent(&mut track) };
            (if is_button { code } else { 0 }, pressed && is_button && code == old)
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => (if is_button { code } else { 0 }, is_button),
        WM_NCLBUTTONUP => (if is_button { code } else { 0 }, false),
        WM_NCMOUSELEAVE | WM_MOUSEMOVE | WM_CANCELMODE | WM_CAPTURECHANGED | WM_KILLFOCUS => (0, false),
        _ => return,
    };
    if new != (old, pressed) {
        unsafe { let _ = SetPropW(hwnd, windows::core::w!("ZSDesk.CaptionVisual"), Some(windows::Win32::Foundation::HANDLE((new.0 as usize | ((new.1 as usize) << 16)) as *mut _))); }
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };
        let strip = RECT { bottom: scale(STRIP_H, dpi), ..client };
        let _ = unsafe { InvalidateRect(Some(hwnd), Some(&strip), false) };
    }
}

/// Messages that arrive while a modal loop holds the state.
unsafe fn reentrant(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        crate::language::CHANGED=>{defer_message(hwnd,msg,wp,lp);LRESULT(0)},
        WM_SETCURSOR if (lp.0 & 0xFFFF) as u32 == HTCLIENT && !text_input_window(HWND(wp.0 as *mut _)) => {
            if let Ok(cursor)=unsafe{LoadCursorW(None,IDC_ARROW)} {unsafe{SetCursor(Some(cursor));}}
            LRESULT(1)
        }
        WM_SETTINGCHANGE if theme_setting_changed(wp,lp)=>{
            // WM_SETTINGCHANGE may carry a borrowed system string. Convert it
            // to a pointer-free refresh before deferring through a modal loop.
            defer_message(hwnd,WM_THEMECHANGED,WPARAM(0),LPARAM(0));LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            unsafe { BeginPaint(hwnd, &mut ps); let _ = EndPaint(hwnd, &ps); }
            let _=unsafe{SetPropW(hwnd,DEFERRED_PAINT_PROPERTY,Some(windows::Win32::Foundation::HANDLE(1usize as*mut _)))};
            LRESULT(0)
        }
        column_browser::CHANGED=>{let _=zsdesk_windows::shell::notify::read_change(wp,lp);unsafe{SetTimer(Some(hwnd),column_browser::RELOAD,180,None);}LRESULT(0)}
        column_browser::READY | WM_CLOSE | picker::WM_NATIVE_REPLY | WM_LAYOUT | WM_ACTION | WM_SHELL_NAVIGATED | WM_SHELL_FOLDER_INVOKED | WM_SHELL_NAVIGATION_FAILED | WM_BOOKMARK_PATH_DROPPED
        | WM_OPEN_REQUEST | WM_TREE_NAVIGATE | WM_SHELL_SELECTION_CHANGED | crate::routing_control::WM_RESULT | WM_FAST_SEARCH | WM_DIAGNOSTIC
        | WM_CANCELMODE | WM_CAPTURECHANGED | WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED | WM_SYSCOLORCHANGE | pane_input::MESSAGE | crate::shell_window_registry::WM_SELECT => {
            defer_message(hwnd,msg,wp,lp);
            LRESULT(0)
        }
        WM_SIZE => { defer_message(hwnd,WM_LAYOUT,WPARAM(0),LPARAM(0)); LRESULT(0) }
        message if message >= 0xC000 && message == zsdesk_windows::shell::menu::failure_message() => {
            defer_message(hwnd,msg,wp,lp); LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn defer_message(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM){
    DEFERRED_MESSAGES.with(|pending|{
        let mut pending=pending.borrow_mut();
        if [WM_LAYOUT,WM_FAST_SEARCH,WM_THEMECHANGED,WM_DWMCOMPOSITIONCHANGED,WM_SYSCOLORCHANGE].contains(&message) && pending.iter().any(|(h,m,_,_)|*h==hwnd && *m==message){return;}
        pending.push_back((hwnd,message,wp,lp));
    });
}

fn theme_setting_changed(wp:WPARAM,lp:LPARAM)->bool{
    wp.0==SPI_SETHIGHCONTRAST.0 as usize || (lp.0!=0&&unsafe{PCWSTR(lp.0 as*const u16).to_string()}.is_ok_and(|value|value=="ImmersiveColorSet"))
}
fn flush_deferred(hwnd:HWND,live:bool){
    let messages=DEFERRED_MESSAGES.with(|pending|std::mem::take(&mut *pending.borrow_mut()));
    for(h,message,wp,lp)in messages{
        if h!=hwnd {defer_message(h,message,wp,lp);continue;}
        if live && unsafe{PostMessageW(Some(h),message,wp,lp)}.is_ok(){continue;}
        if lp.0==0{continue;}
        unsafe{match message{
            WM_BOOKMARK_PATH_DROPPED=>drop(Box::from_raw(lp.0 as *mut PathBuf)),
            WM_OPEN_REQUEST=>drop(Box::from_raw(lp.0 as *mut crate::instance::OpenRequest)),
            WM_SHELL_SELECTION_CHANGED=>acknowledge_selection_changed(lp.0),
            crate::routing_control::WM_RESULT=>drop(Box::from_raw(lp.0 as *mut String)),
            WM_DIAGNOSTIC=>drop(Box::from_raw(lp.0 as *mut crate::instance::DiagnosticRequest)),
            WM_SHELL_NAVIGATED|WM_SHELL_FOLDER_INVOKED|WM_TREE_NAVIGATE=>drop(Box::from_raw(lp.0 as *mut ShellLocation)),
            _=>{},
        }}
    }
}

unsafe fn hit_test(hwnd: HWND, lp: LPARAM) -> LRESULT {
    let mut point = POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    let maximized=unsafe {IsZoomed(hwnd)}.as_bool();
    let mut window = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_ok() {
        let resizable = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_THICKFRAME.0 != 0;
        if let Some(edge) = geometry::resize_hit(window, point, frame_size(dpi), maximized, resizable) {
            return LRESULT(edge as isize);
        }
    }
    let mut default = unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, WPARAM(0), lp) };
    if maximized && geometry::is_resize_hit(default.0 as u32) {default=LRESULT(HTBORDER as isize);}
    if [HTMINBUTTON, HTMAXBUTTON, HTCLOSE, HTSYSMENU].contains(&(default.0 as u32)) { return default; }
    let _ = unsafe { ScreenToClient(hwnd, &mut point) };
    let mut client = RECT::default();let _ = unsafe { GetClientRect(hwnd, &mut client) };
    if point.x < 0 || point.y < 0 || point.x >= client.right || point.y >= client.bottom { return default; }
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Slot;
    let hit = (!pointer.is_null()).then(|| unsafe { &*pointer }.try_borrow().ok()
        .and_then(|s| s.as_ref().map(|s| s.chrome_hit(point.x, point.y)))).flatten();
    match hit {
        Some(Hit::Caption) => LRESULT(HTCAPTION as isize),
        None if point.y < scale(STRIP_H, dpi) => LRESULT(HTCAPTION as isize),
        _ => LRESULT(HTCLIENT as isize),
    }
}

impl WindowState {
    unsafe fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if msg==crate::shell_window_registry::WM_SELECT {
            self.apply_shell_selections();return Some(LRESULT(0));
        }
        if msg>=0xc000 && msg==shell_registration::taskbar_created_message() {
            if let Some(registry)=&mut self.shell_registry{registry.restart();}
            return Some(LRESULT(0));
        }
        if dual_pane::browser_message(msg) && !self.routing_pane_message { return self.route_browser_message(msg,wp,lp); }
        let point = || POINT { x: x_lparam(lp.0), y: y_lparam(lp.0) };
        match msg {
            picker::WM_NATIVE_REPLY=>{self.picker_native_reply(wp.0 as u64,lp.0);return Some(LRESULT(0));},
            WM_QUERYENDSESSION=>return Some(LRESULT(1)),
            WM_ENDSESSION=>{self.session_ending=wp.0!=0;if self.session_ending{self.save();}return None;},
            // Release Shell hosts while the owner is still a live window.
            // WM_DESTROY is the fallback for direct/native destruction.
            WM_CLOSE=>{if !self.session_ending&&self.picker_close_pending(){return Some(LRESULT(0));}unsafe{self.destroy();}return None;},
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = unsafe { BeginPaint(self.hwnd, &mut ps) };
                self.paint_update(dc,ps.rcPaint);
                if self.surface.is_some(){unsafe {SetTimer(Some(self.hwnd),TIMER_PAINT_IDLE,zsdesk_windows::gfx::PAINT_IDLE_MS,None);}}
                let _ = unsafe { EndPaint(self.hwnd, &ps) };
            }
            WM_SIZE => {unsafe { self.resize();SetTimer(Some(self.hwnd),TIMER_PLACEMENT,300,None); }},
            WM_EXITSIZEMOVE => { self.remember_placement(); self.save(); unsafe { self.resize(); } }
            WM_LAYOUT => unsafe { self.resize() },
            WM_ACTIVATE => {
                if wp.0&0xffff==0{self.right_tab_press=None;}
                let activation = (wp.0 & 0xFFFF) as u32;
                let active = activation != WA_INACTIVE;
                if active {
                    if let Ok(saved)=storage::load(&self.config_path) {
                        self.session.ui.local_shortcuts=saved.ui.local_shortcuts;
                        self.session.ui.file_colors=saved.ui.file_colors;
                        self.session.ui.hide_file_colors=saved.ui.hide_file_colors;
                        self.session.ui.columns=saved.ui.columns;
                        if self.preview_resize.is_none(){self.session.ui.preview_width=saved.ui.preview_width;}
                    }
                    context_menu::schedule_prewarm(self.hwnd);
                }
                if !active {
                    let focus = unsafe { GetFocus() };
                    self.last_focus = if self.owns_live_focus(focus) { focus } else { HWND::default() };
                }
                self.active = active;
                self.relayout();
                self.invalidate_rect(self.layout.strip);
                if activation == WA_ACTIVE {
                    let target = self.last_focus;
                    if self.owns_live_focus(target) { let _ = unsafe { SetFocus(Some(target)) }; }
                    else if let Some(b) = &self.browser { unsafe { b.focus(); } }
                }
                return Some(LRESULT(0));
            }
            WM_SETTINGCHANGE => {
                let area = if lp.0 != 0 { unsafe { PCWSTR(lp.0 as *const u16).to_string() }.unwrap_or_default() } else { String::new() };
                if theme_setting_changed(wp,lp) {self.refresh_system_theme();self.icons.clear();}
                if self.tree.as_ref().is_some_and(|tree|tree.libraries_preference_changed(self.session.ui.navigation_show_libraries)) {
                    self.rebuild_navigation_tree();
                } else if let Some(tree) = &self.tree { tree.refresh_metrics(); }
                if area == "ShellState" || area.is_empty() { self.invalidate(); }
            }
            WM_THEMECHANGED | WM_DWMCOMPOSITIONCHANGED | WM_DWMCOLORIZATIONCOLORCHANGED | WM_SYSCOLORCHANGE => self.refresh_system_theme(),
            rename_follow::WM_CHANGED=>{self.renamed_item_notification(wp,lp);}
            folder_sizes::WM_CHANGED=>{let change=zsdesk_windows::shell::notify::read_change(wp,lp);if change.event!=0{self.folder_sizes_changed();}}
            WM_TIMER => {
                if wp.0==deferred_selection::TIMER{self.poll_pane_selections();}
                if wp.0==rename_follow::TIMER{self.poll_rename_follow();}
                if wp.0==TIMER_PLACEMENT{let _=unsafe{KillTimer(Some(self.hwnd),TIMER_PLACEMENT)};self.remember_placement();self.save();}
                if wp.0 == TIMER_PAINT_IDLE {
                    let _=unsafe{KillTimer(Some(self.hwnd),TIMER_PAINT_IDLE)};
                    self.release_idle_graphics();
                    zsdesk_windows::gfx::reclaim_unused_heap_pages();
                }
                if wp.0 == TIMER_STATUS { self.update_shell_registry();self.refresh_status();self.poll_search_settings();self.poll_pane_searches();self.poll_folder_sizes(); }
                if wp.0 == TIMER_FOLDER_SIZES{self.poll_folder_sizes_inner();}
                if wp.0 == TIMER_SEARCH { let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_SEARCH) }; unsafe { self.live_search(); } }
                if wp.0 == TIMER_FAST_SEARCH { let _=unsafe{KillTimer(Some(self.hwnd),TIMER_FAST_SEARCH)};self.poll_pane_searches(); }
                if wp.0 == TIMER_MESSAGE {
                    let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_MESSAGE) };
                    self.status.clear();
                    self.relayout();self.position_children();
                    self.invalidate_rect(self.layout.command_row);
                    self.invalidate_rect(self.layout.status);
                }
            }
            WM_MOUSEMOVE => self.mouse_move(point(), wp.0),
            WM_MOUSEWHEEL=>{let message=MSG{hwnd:self.hwnd,message:msg,wParam:wp,lParam:lp,..Default::default()};if self.side_tabs_wheel(&message){return Some(LRESULT(0));}},
            WM_MOUSELEAVE => {
                self.tracking_mouse = false;
                if self.tab_drag.is_none() && self.splitter_drag.is_none()&&self.bookmark_resize.is_none()&&self.side_tab_resize.is_none()&&self.side_tab_scroll_drag.is_none() { self.set_hover(Hit::None, None); }
            }
            WM_LBUTTONDOWN => self.mouse_down(point()),
            WM_LBUTTONUP => self.mouse_up(point()),
            WM_LBUTTONDBLCLK => self.double_click(point()),
            WM_MBUTTONUP => self.middle_click(point()),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => {
                if !self.tab_strip_right_button(point(),true){return None;}
            }
            WM_RBUTTONUP => {
                if !self.tab_strip_right_button(point(),false){self.right_click(point());}
            }
            WM_NCRBUTTONDOWN | WM_NCRBUTTONDBLCLK | WM_NCRBUTTONUP if wp.0 as u32==HTCAPTION => {
                let mut p=point();
                if !unsafe{ScreenToClient(self.hwnd,&mut p)}.as_bool() || !self.tab_strip_right_button(p,msg!=WM_NCRBUTTONUP){return None;}
            }
            WM_CANCELMODE => {
                self.right_tab_press=None;
                self.tab_drag = None;self.bookmark_drag=None; self.splitter_drag = None; self.bookmark_resize=None;self.preview_resize=None;self.pane_splitter_drag=None;self.side_tab_resize=None;self.side_tab_scroll_drag=None; self.pressed = None;
                if unsafe { GetCapture() } == self.hwnd { let _ = unsafe { ReleaseCapture() }; }
                self.set_hover(Hit::None, None); self.invalidate();
            }
            WM_CAPTURECHANGED => { self.right_tab_press=None;self.tab_drag = None;self.bookmark_drag=None; self.splitter_drag = None; self.bookmark_resize=None;self.preview_resize=None;self.pane_splitter_drag=None;self.side_tab_resize=None;self.side_tab_scroll_drag=None; self.pressed = None; self.invalidate(); }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT {
                    let mut p = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut p) };
                    let _ = unsafe { ScreenToClient(self.hwnd, &mut p) };
                    let cursor = match self.chrome_hit(p.x, p.y) {
                        Hit::Splitter | Hit::PaneSplitter | Hit::TabSplitter | Hit::BookmarkSplitter | Hit::PreviewSplitter => Some(IDC_SIZEWE),
                        Hit::Address if !self.address_editing && self.crumb_at(p.x, p.y).is_none() => Some(IDC_IBEAM),
                        _ => None,
                    };
                    let cursor = cursor.or(self.side_tab_resize.or(self.splitter_drag).or(self.bookmark_resize).or(self.preview_resize).or(self.pane_splitter_drag.map(|(x,w)|(x,i32::from(w)))).map(|_| IDC_SIZEWE)).unwrap_or(IDC_ARROW);
                    if let Ok(c) = unsafe { LoadCursorW(None, cursor) } { unsafe { SetCursor(Some(c)); } }
                    return Some(LRESULT(1));
                }
            }
            WM_SETFOCUS => {
                if let Some(b) = &self.browser { unsafe { b.focus(); } }
                return Some(LRESULT(0));
            }
            WM_CTLCOLORLISTBOX if self.columns.owns(HWND(lp.0 as *mut _)) => {
                use windows::Win32::Graphics::Gdi::{GetStockObject,SetDCBrushColor,DC_BRUSH};
                unsafe{SetDCBrushColor(HDC(wp.0 as *mut _),COLORREF(colorref(self.palette.content)));}
                return Some(LRESULT(unsafe{GetStockObject(DC_BRUSH)}.0 as isize));
            }
            WM_DRAWITEM if self.columns.draw(lp,self.font,&self.palette,self.interface_dpi()) => return Some(LRESULT(1)),
            column_browser::CHANGED => {
                let _=zsdesk_windows::shell::notify::read_change(wp,lp);
                if self.columns.active{unsafe{SetTimer(Some(self.hwnd),column_browser::RELOAD,180,None);}}
                return Some(LRESULT(0));
            }
            WM_TIMER if wp.0==column_browser::RELOAD=>{
                let _=unsafe{KillTimer(Some(self.hwnd),column_browser::RELOAD)};
                if self.columns.active && self.pending.is_none(){self.columns.invalidate();self.refresh_parent_column();}
                return Some(LRESULT(0));
            }
            column_browser::READY => { self.column_results(); return Some(LRESULT(0)); }
            WM_COMMAND if self.columns.activate_file(wp,lp) => return Some(LRESULT(0)),
            WM_COMMAND if self.columns.is_selection(wp,lp) => {self.column_selection();return Some(LRESULT(0));}
            WM_COMMAND => {
                let id = wp.0 & 0xFFFF;
                let code = (wp.0 >> 16) as u32;
                if self.picker_command(id,code){return Some(LRESULT(0));}
                if lp.0 != 0 {
                    // Notifications from native EDIT children.
                    if (id == ID_ADDRESS || id == ID_SEARCH) && (code == EN_SETFOCUS || code == EN_KILLFOCUS) {
                        self.invalidate_rect(self.layout.nav_row);
                        if id==ID_SEARCH && code==EN_SETFOCUS && !self.search_panel.open { post(self.hwnd,WM_ACTION,Command::FocusSearch.id() as usize,0); }
                        if id == ID_ADDRESS && code == EN_KILLFOCUS { post(self.hwnd, WM_ACTION, ACTION_END_ADDRESS_EDIT, 0); }
                    }
                    if id == ID_BOOKMARK_RENAME && code == EN_KILLFOCUS { post(self.hwnd, WM_ACTION, ACTION_COMMIT_RENAME, 0); }
                    // Search as you type, after a short pause (like Windows 11).
                    if id == ID_SEARCH && code == EN_CHANGE && unsafe { GetFocus() } == self.search_edit {
                        unsafe { SetTimer(Some(self.hwnd), TIMER_SEARCH, 250, None); }
                    }
                } else {
                    if Command::from_id(id as u16).is_some_and(Command::pane_specific) {
                        self.queue_pane_action(self.browser_source,id);
                    }else{post(self.hwnd, WM_ACTION, id, 0);}
                }
                return Some(LRESULT(0));
            }
            WM_ACTION => unsafe { self.action(wp.0, lp.0) },
            pane_input::MESSAGE => self.receive_pane_input(wp.0),
            WM_SHELL_NAVIGATED => if lp.0 != 0 { unsafe { self.navigation_completed(*Box::from_raw(lp.0 as *mut ShellLocation)); } context_menu::schedule_prewarm(self.hwnd); },
            WM_SHELL_FOLDER_INVOKED => if lp.0 != 0 { unsafe { self.navigate_to(*Box::from_raw(lp.0 as *mut ShellLocation)); } },
            WM_SHELL_NAVIGATION_FAILED => unsafe { self.navigation_failed() },
            WM_SHELL_SELECTION_CHANGED => { unsafe { acknowledge_selection_changed(lp.0); } self.columns.preview_file=None;self.refresh_color();self.refresh_status();self.picker_selection_changed();context_menu::schedule_prewarm(self.hwnd); }
            zsdesk_windows::shell::WM_SHELL_PICKER_ACCEPT=>self.picker_accept_view(),
            WM_TREE_NAVIGATE => if lp.0 != 0 {
                let location = unsafe { *Box::from_raw(lp.0 as *mut ShellLocation) };
                if wp.0 != 0 { unsafe { self.new_tab(location); } } else { unsafe { self.navigate_from_tree(location); } }
            },
            WM_BOOKMARK_PATH_DROPPED => if lp.0 != 0 { self.add_bookmark_path(unsafe { *Box::from_raw(lp.0 as *mut PathBuf) }); },
            WM_OPEN_REQUEST => if lp.0 != 0 { unsafe { self.open_requested(*Box::from_raw(lp.0 as *mut crate::instance::OpenRequest)); } },
            WM_FAST_SEARCH => self.poll_pane_searches(),
            WM_DIAGNOSTIC=>if lp.0!=0{let request=unsafe{Box::from_raw(lp.0 as *mut crate::instance::DiagnosticRequest)};let _=self.write_diagnostics(&request);},
            crate::language::CHANGED=>{
                if let Ok(saved)=storage::load(&self.config_path){self.session.ui.language=saved.ui.language;}
                self.crumbs_for=None;self.measure_bookmarks();self.relayout();self.position_children();
                unsafe{self.update_address();}self.refresh_status();self.invalidate();
            },
            WM_INPUT_PREFERENCES_CHANGED=>if let Ok(saved)=storage::load(&self.config_path){
                pane_input::invalidate_blank_clicks(self.hwnd);
                self.session.ui.single_click_blank_up=saved.ui.single_click_blank_up;
                self.session.ui.double_click_blank_up=saved.ui.double_click_blank_up;
                if self.session.ui.navigation_show_libraries != saved.ui.navigation_show_libraries {
                    self.session.ui.navigation_show_libraries = saved.ui.navigation_show_libraries;
                    self.rebuild_navigation_tree();
                }
                self.session.ui.right_click_close_tab = saved.ui.right_click_close_tab;
                if self.session.ui.bookmark_display!=saved.ui.bookmark_display||self.session.ui.navigation_divider!=saved.ui.navigation_divider||self.session.ui.interface_text_percent!=saved.ui.interface_text_percent{
                    unsafe{self.commit_bookmark_rename();}self.session.ui.bookmark_display=saved.ui.bookmark_display;self.session.ui.navigation_divider=saved.ui.navigation_divider;
                    if self.session.ui.interface_text_percent!=saved.ui.interface_text_percent{self.set_text_percent(saved.ui.interface_text_percent);}
                    self.measure_bookmarks();unsafe{self.resize();}self.invalidate();
                }
                if self.session.ui.tab_style!=saved.ui.tab_style {
                    self.session.ui.tab_style=saved.ui.tab_style;self.invalidate();
                }
                if self.session.ui.tab_selection_emphasis!=saved.ui.tab_selection_emphasis{
                    self.session.ui.tab_selection_emphasis=saved.ui.tab_selection_emphasis;self.invalidate();
                }
            },
            crate::update_check::NOTICE=>if let Some(release)=crate::update_check::take_notice(&self.config_path){
                if let Err(error)=crate::utility_panel::offer_update(self.hwnd,&self.config_path,release){self.show_message(zsdesk_core::tr_format!("无法显示更新信息：{error:#}", error=error));}
            },
            crate::routing_control::WM_RESULT => if lp.0!=0{self.show_message(unsafe{*Box::from_raw(lp.0 as *mut String)});},
            message if message>=0xC000&&message==zsdesk_windows::shell::file_transfer::result_message()=>{
                let code=wp.0 as u32;
                let completion=zsdesk_windows::shell::file_transfer::take_completion(self.hwnd,lp.0 as usize);
                if let Some(completion)=completion{self.show_message(completion.message());self.receive_transfer_completion(&completion);}
                else if zsdesk_windows::shell::file_transfer::is_cancelled(windows::core::HRESULT(code as i32)){self.show_message(zsdesk_core::i18n::text("文件操作已取消").into());}
                else if code!=0{self.show_message(zsdesk_core::tr_format!("文件操作未完成：{}", zsdesk_windows::shell::file_transfer::error_message(&windows::core::Error::from_hresult(windows::core::HRESULT(code as i32)))));}
            },
        message if message >= 0xC000 && (message == zsdesk_windows::shell::menu::failure_message()||message==zsdesk_windows::shell::file_transfer::result_message()) => {
                self.show_message(zsdesk_core::tr_format!("系统右键操作未完成（0x{:08X}），请查看诊断日志。", wp.0 as u32));
            }
            WM_DESTROY => { crate::runtime::trace("window-destroy");zsdesk_windows::taskbar::clear_identity(self.hwnd);unsafe { self.destroy(); PostQuitMessage(0); }crate::runtime::trace("window-quit-posted"); }
            _ => return None,
        }
        Some(LRESULT(0))
    }
}

/// Bookmarks bar and tab strip accept files/folders dragged from anywhere.
struct ChromeDrop { hwnd: isize, zones: Rc<Cell<DropZones>>, accepted: Cell<bool> }

impl ChromeDrop {
    fn zone(&self, point: POINT) -> Option<bool> {
        let hwnd = HWND(self.hwnd as *mut _);
        let mut p = point;
        let _ = unsafe { ScreenToClient(hwnd, &mut p) };
        let zones = self.zones.get();
        if zones.bookmarks.contains(p.x, p.y) { Some(true) } else if zones.strip.contains(p.x, p.y)||zones.tabs.contains(p.x,p.y) { Some(false) } else { None }
    }
}

impl DropHandler for ChromeDrop {
    fn enter(&self, data: &windows::Win32::System::Com::IDataObject, _keys: u32, point: POINT, _allowed: DROPEFFECT) -> DROPEFFECT {
        self.accepted.set(has_hdrop(data));
        self.over(0, point, DROPEFFECT_LINK)
    }
    fn over(&self, _keys: u32, point: POINT, _allowed: DROPEFFECT) -> DROPEFFECT {
        if self.accepted.get() && self.zone(point).is_some() { DROPEFFECT_LINK } else { DROPEFFECT_NONE }
    }
    fn leave(&self) { self.accepted.set(false); }
    fn dropped(&self, data: &windows::Win32::System::Com::IDataObject, _keys: u32, point: POINT, _allowed: DROPEFFECT) -> DROPEFFECT {
        let Some(bookmarks) = self.zone(point).filter(|_| self.accepted.get()) else { return DROPEFFECT_NONE };
        let paths=hdrop_paths(data).into_iter().take(32).collect::<Vec<_>>();
        if !bookmarks{
            let sent=self.zones.get().identity.is_some_and(|identity|
                pane_input::post_tab_paths(HWND(self.hwnd as*mut _),identity,paths));
            return if sent{DROPEFFECT_LINK}else{DROPEFFECT_NONE};
        }
        for path in paths {
            let payload = Box::into_raw(Box::new(path));
            if unsafe { PostMessageW(Some(HWND(self.hwnd as *mut _)), WM_BOOKMARK_PATH_DROPPED, WPARAM(0), LPARAM(payload as isize)) }.is_err() {
                unsafe { drop(Box::from_raw(payload)); }
            }
        }
        DROPEFFECT_LINK
    }
}

unsafe fn child(parent: HWND, class: &str, text: &str, id: usize, style: u32, visible: bool) -> windows::core::Result<HWND> {
    let visible = if visible { WS_VISIBLE } else { WINDOW_STYLE(0) };
    unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), PCWSTR(wide(class).as_ptr()), PCWSTR(wide(text).as_ptr()),
        WS_CHILD | visible | WS_TABSTOP | WINDOW_STYLE(style), 0, 0, 1, 1, Some(parent), Some(HMENU(id as *mut _)), None, None) }
}

unsafe fn create_tooltip(owner: HWND) -> HWND {
    let Ok(tip) = (unsafe { CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, PCWSTR::null(), WS_POPUP | WINDOW_STYLE(TTS_NOPREFIX | TTS_ALWAYSTIP),
        CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, Some(owner), None, None, None) }) else { return HWND::default() };
    let mut empty = [0u16];
    let info = TTTOOLINFOW { cbSize: size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_SUBCLASS, hwnd: owner, uId: 1,
        lpszText: PWSTR(empty.as_mut_ptr()), ..Default::default() };
    unsafe { SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM(&info as *const TTTOOLINFOW as isize))); }
    unsafe { SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(600))); }
    tip
}

pub(super) unsafe fn move_control(hwnd: HWND, r: LayoutRect) {
    if !hwnd.0.is_null() { let _ = unsafe { MoveWindow(hwnd, r.x, r.y, r.width, r.height, true) }; }
}
pub(super) fn win_rect(r: LayoutRect) -> RECT { RECT { left: r.x, top: r.y, right: r.x + r.width, bottom: r.y + r.height } }
pub(super) fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }
pub(super) fn pcwstr(s: &[u16]) -> PCWSTR { PCWSTR(s.as_ptr()) }
pub(super) fn post(hwnd: HWND, msg: u32, wp: usize, lp: isize) { let _ = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(wp), LPARAM(lp)) }; }
pub(super) fn x_lparam(v: isize) -> i32 { (v as i16) as i32 }
pub(super) fn y_lparam(v: isize) -> i32 { ((v >> 16) as i16) as i32 }
pub(super) fn colorref(c: zsdesk_ui::theme::Color) -> u32 {
    // Flatten translucent tokens onto white/black is unnecessary: EDIT colors are opaque.
    (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16)
}

fn accelerator_table() -> Vec<ACCEL> {
    let mut table: Vec<(ACCEL_VIRT_FLAGS, VIRTUAL_KEY, Command)> = vec![
        (FCONTROL | FVIRTKEY, VK_T, Command::NewTab), (FCONTROL | FVIRTKEY, VK_W, Command::CloseTab),
        (FCONTROL | FVIRTKEY, VK_F4, Command::CloseTab), (FCONTROL | FALT | FVIRTKEY, VK_W, Command::CloseOtherTabs),
        (FCONTROL | FSHIFT | FVIRTKEY, VK_T, Command::ReopenTab), (FCONTROL | FVIRTKEY, VK_TAB, Command::NextTab),
        (FCONTROL | FSHIFT | FVIRTKEY, VK_TAB, Command::PreviousTab), (FALT | FVIRTKEY, VK_LEFT, Command::Back),
        (FALT | FVIRTKEY, VK_RIGHT, Command::Forward), (FALT | FVIRTKEY, VK_UP, Command::Up),
        (FCONTROL | FVIRTKEY, VK_L, Command::FocusAddress), (FALT | FVIRTKEY, VK_D, Command::FocusAddress),
        (FVIRTKEY, VK_F4, Command::FocusAddress), (FVIRTKEY, VK_F5, Command::Refresh),
        (FCONTROL | FVIRTKEY, VK_D, Command::AddBookmark), (FCONTROL | FVIRTKEY, VK_F, Command::FocusSearch),
        (FCONTROL | FVIRTKEY, VK_E, Command::FocusSearch), (FVIRTKEY, VK_F3, Command::FocusSearch),
        (FCONTROL | FSHIFT | FVIRTKEY, VK_N, Command::NewFolder), (FCONTROL | FSHIFT | FVIRTKEY, VK_C, Command::CopyPath),
        (FALT | FVIRTKEY, VK_P, Command::TogglePreview), (FALT | FSHIFT | FVIRTKEY, VK_P, Command::ToggleDetails),
        (FCONTROL | FVIRTKEY, VK_N, Command::NewWindow),
        (FVIRTKEY, VK_F11, Command::ToggleFullscreen),
        (FCONTROL | FVIRTKEY, VK_F1, Command::ToggleCommandBar),
        (FVIRTKEY, VK_F6, Command::FocusNext), (FSHIFT | FVIRTKEY, VK_F6, Command::FocusPrevious),
        (FCONTROL | FVIRTKEY, VK_R, Command::Refresh),
        (FCONTROL | FVIRTKEY, VK_OEM_PLUS, Command::ZoomIn),
        (FCONTROL | FVIRTKEY, VK_OEM_MINUS, Command::ZoomOut),
        (FCONTROL | FVIRTKEY, VK_0, Command::ResetZoom),
    ];
    for n in 1..=9u8 {
        table.push((FCONTROL | FVIRTKEY, VIRTUAL_KEY(VK_0.0 + n as u16), Command::SelectTab(n)));
    }
    for n in 1..=8u8 {
        table.push((FCONTROL | FSHIFT | FVIRTKEY, VIRTUAL_KEY(VK_0.0 + n as u16), Command::ViewPreset(n)));
    }
    table.into_iter().map(|(flags, key, c)| ACCEL { fVirt: flags, key: key.0, cmd: c.id() }).collect()
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, parent: usize) -> LRESULT {
    if id==ID_ADDRESS {
        if msg==WM_GETDLGCODE && wp.0==VK_RETURN.0 as usize {
            return LRESULT(unsafe{DefSubclassProc(hwnd,msg,wp,lp)}.0 | DLGC_WANTMESSAGE as isize);
        }
        if address_input::handle(hwnd,msg,wp) {return LRESULT(0);}
        if msg==WM_NCDESTROY {address_input::end(hwnd);}
    }
    // EDIT focus notifications can arrive while the parent state is borrowed
    // by Shell. Queue the transition directly so reentrancy cannot lose it.
    if msg==WM_KILLFOCUS && id==ID_ADDRESS {post(HWND(parent as *mut _),WM_ACTION,ACTION_END_ADDRESS_EDIT,0);}
    if msg==WM_SETFOCUS && id==ID_SEARCH {post(HWND(parent as *mut _),WM_ACTION,Command::FocusSearch.id() as usize,0);}
    if msg == WM_KEYDOWN && wp.0 == VK_A.0 as usize && unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0
        && unsafe { GetKeyState(VK_MENU.0 as i32) } >= 0 {
        unsafe { SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1))); }
        return LRESULT(0);
    }
    if msg == WM_KEYDOWN && [VK_RETURN.0 as usize, VK_ESCAPE.0 as usize, VK_TAB.0 as usize].contains(&wp.0) {
        // Let the IME commit or cancel a composition before handling navigation.
        if edit_composing(hwnd) {return unsafe{DefSubclassProc(hwnd,msg,wp,lp)};}
        let enter = wp.0 == VK_RETURN.0 as usize;
        let action = match (id, wp.0) {
            (_, k) if k == VK_TAB.0 as usize => ACTION_FOCUS_VIEW,
            (ID_SEARCH, _) if enter => ACTION_SEARCH,
            (ID_SEARCH, _) => ACTION_CLOSE_SEARCH,
            (ID_ADDRESS, _) if enter => return LRESULT(0),
            (ID_ADDRESS, _) => ACTION_CANCEL_ADDRESS,
            (_, _) if enter => ACTION_COMMIT_RENAME,
            _ => ACTION_CANCEL_RENAME,
        };
        post(HWND(parent as *mut _), WM_ACTION, action, 0);
        return LRESULT(0);
    }
    // Swallow the beep for Enter/Escape/Tab characters.
    if msg == WM_CHAR && [0x01, 0x0D, 0x1B, 0x09].contains(&wp.0) { return LRESULT(0); }
    if msg == WM_NCDESTROY { unsafe { let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id); } }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn edit_composing(hwnd:HWND)->bool{
    use windows::Win32::UI::Input::Ime::{ImmGetContext,ImmReleaseContext,ImmGetCompositionStringW,GCS_COMPSTR};
    let context=unsafe{ImmGetContext(hwnd)};
    if context.0.is_null(){return false;}
    let composing=unsafe{ImmGetCompositionStringW(context,GCS_COMPSTR,None,0)}>0;
    let _=unsafe{ImmReleaseContext(hwnd,context)};composing
}

#[cfg(test)]mod deferred_tests{
    use super::*;
    #[test]
    fn ctrl_a_selects_owned_edit_text_without_changing_it() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, SetKeyboardState};
        struct OwnedEdit { owner: HWND, keys: Option<[u8; 256]> }
        impl Drop for OwnedEdit {
            fn drop(&mut self) { unsafe {
                if let Some(keys) = &self.keys { let _ = SetKeyboardState(keys); }
                let _ = DestroyWindow(self.owner);
            } }
        }
        unsafe {
            let owner = CreateWindowExW(WS_EX_NOACTIVATE, windows::core::w!("STATIC"), windows::core::w!("text shortcut test"),
                WS_POPUP, 0, 0, 160, 40, None, None, None, None).unwrap();
            let mut owned = OwnedEdit { owner, keys: None };
            let edit = child(owner, "EDIT", "alpha beta", ID_ADDRESS, ES_AUTOHSCROLL as u32, false).unwrap();
            SetWindowSubclass(edit, Some(edit_proc), ID_ADDRESS, owner.0 as usize).ok().unwrap();
            let mut keys = [0u8; 256];
            GetKeyboardState(&mut keys).unwrap();
            owned.keys = Some(keys);
            keys[VK_CONTROL.0 as usize] = 0x80;
            keys[VK_MENU.0 as usize] = 0;
            SetKeyboardState(&keys).unwrap();
            SendMessageW(edit, WM_KEYDOWN, Some(WPARAM(VK_A.0 as usize)), None);
            let selection = SendMessageW(edit, EM_GETSEL, None, None).0 as u32;
            assert_eq!((selection & 0xffff, selection >> 16), (0, 10));
            SendMessageW(edit, WM_CHAR, Some(WPARAM(1)), None);
            let mut text = [0u16; 32];
            let length = GetWindowTextW(edit, &mut text).max(0) as usize;
            assert_eq!(String::from_utf16_lossy(&text[..length]), "alpha beta");
            assert!(!IsWindowVisible(edit).as_bool());
        }
    }
    #[test]fn modal_messages_wait_without_reposting_and_layout_is_coalesced(){
        DEFERRED_MESSAGES.with(|q|q.borrow_mut().clear());
        let h=HWND::default();
        defer_message(h,WM_LAYOUT,WPARAM(0),LPARAM(0));defer_message(h,WM_LAYOUT,WPARAM(0),LPARAM(0));
        defer_message(h,WM_ACTION,WPARAM(10),LPARAM(1));defer_message(h,WM_ACTION,WPARAM(11),LPARAM(2));
        let q=DEFERRED_MESSAGES.with(|q|std::mem::take(&mut *q.borrow_mut()));
        assert_eq!(q.len(),3);assert_eq!(q[1].2.0,10);assert_eq!(q[2].3.0,2);
    }
}
