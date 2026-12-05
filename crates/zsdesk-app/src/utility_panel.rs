//! Modeless, DPI-aware utility panels sharing the application palette.
use std::{cell::{RefCell,Cell},rc::Rc,path::{Path,PathBuf},sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}}};
use anyhow::{Result,Context,ensure};
use windows::{core::{w,PCWSTR},Win32::{Foundation::*,Graphics::Gdi::*,System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*,HiDpi::GetDpiForWindow,Input::KeyboardAndMouse::*,Shell::{ShellExecuteW,SetWindowSubclass,RemoveWindowSubclass,DefSubclassProc},WindowsAndMessaging::*}}};
use crate::fast_search::{FastSearch,SearchOptions};
use zsdesk_ui::theme::{Palette,Mode};
#[path="utility_content.rs"]mod content;
use content::InfoRow;
#[path="utility_result_menu.rs"]mod result_menu;
#[path="utility_table.rs"]mod result_table;
#[path="utility_buttons.rs"] mod search_buttons;
#[path="utility_search.rs"] mod search_ui;
use search_ui::{SearchView,FIRST_FILTER,FILTERS};
use crate::{report_list,fast_search::everything::SearchSort,quick_search::details};
const PAGE_SIZE:u32=200;
const HEADINGS:[&str;5]=["名称","路径","大小","修改时间","创建时间"];

const RESULTS:u32=WM_APP+101;const UPDATE:u32=WM_APP+102;const DEBOUNCE:usize=1;const DEFERRED_RESULTS:usize=2;const DEFERRED_DETAILS:usize=3;const PRESENT_PAGE:usize=4;
thread_local!{static SEARCH:Cell<isize>=const{Cell::new(0)};}
#[cfg(test)]thread_local!{static TEST_NO_ACTIVATE:Cell<bool>=const{Cell::new(false)};}
#[derive(Clone,Copy,PartialEq)]enum Kind{Search,About,Shortcuts}
fn panel_title(kind:Kind)->&'static str{
    zsdesk_core::i18n::text(match kind{Kind::Search=>"快速搜索",Kind::About=>"关于 ZSDesk",Kind::Shortcuts=>"键盘快捷键"})
}
struct UpdateReply{alive:AtomicBool,value:Mutex<Option<Result<crate::update_check::Outcome,String>>>}
struct Panel{hwnd:HWND,edit:HWND,list:HWND,action:HWND,close:HWND,font:HFONT,title_font:HFONT,brush:HBRUSH,input_brush:HBRUSH,
    search_apps:bool,dpi:u32,text_percent:u16,palette:Palette,kind:Kind,profile:PathBuf,body:String,status:String,paths:Vec<PathBuf>,incoming:Vec<PathBuf>,awaiting_page:bool,engine:Option<FastSearch>,generation:u64,reply:Arc<UpdateReply>,adopted:bool,
    result_menu:Option<result_menu::Session>,rename_target:Option<result_menu::Target>,search_view:SearchView,sort:SearchSort,offset:u32,has_next:bool,detail_reader:Option<details::Reader>,
    info:Vec<InfoRow>,scroll:i32,busy:bool,search_error:bool,update_release:Option<crate::update_check::Release>,update_package:Option<(PathBuf,bool,String)>}
impl Drop for Panel{fn drop(&mut self){self.reply.alive.store(false,Ordering::Release);if let Some(engine)=&self.engine{engine.cancel();}
    unsafe{let _=DeleteObject(self.font.into());let _=DeleteObject(self.title_font.into());let _=DeleteObject(self.brush.into());let _=DeleteObject(self.input_brush.into());}}}
fn wide(s:&str)->Vec<u16>{s.encode_utf16().chain(Some(0)).collect()}
fn rgb(c:zsdesk_ui::theme::Color)->COLORREF{COLORREF(u32::from(c.r)|(u32::from(c.g)<<8)|(u32::from(c.b)<<16))}
fn composite(fg:zsdesk_ui::theme::Color,bg:zsdesk_ui::theme::Color)->COLORREF{
    let mix=|a:u8,b:u8|(u32::from(a)*u32::from(fg.a)+u32::from(b)*(255-u32::from(fg.a))+127)/255;
    COLORREF(mix(fg.r,bg.r)|(mix(fg.g,bg.g)<<8)|(mix(fg.b,bg.b)<<16))
}
fn text(hwnd:HWND)->String{let mut b=vec![0;unsafe{GetWindowTextLengthW(hwnd)}.max(0)as usize+1];let n=unsafe{GetWindowTextW(hwnd,&mut b)}.max(0)as usize;String::from_utf16_lossy(&b[..n])}
fn set_text(hwnd:HWND,value:&str){let _=unsafe{SetWindowTextW(hwnd,PCWSTR(wide(value).as_ptr()))};}
pub(crate) fn dispatch_if_owned(message:&MSG)->bool{
    let root=unsafe{GetAncestor(message.hwnd,GA_ROOT)};let mut name=[0u16;64];let count=unsafe{GetClassNameW(root,&mut name)}.max(0)as usize;
    if String::from_utf16_lossy(&name[..count])!="ZSDesk.UtilityPanel"{return false;}
    unsafe{let _=TranslateMessage(message);DispatchMessageW(message);}true
}
fn search_exists()->bool{SEARCH.with(|slot|unsafe{IsWindow(Some(HWND(slot.get()as*mut _)))}.as_bool())}
pub(crate) fn search_open()->bool{SEARCH.with(|slot|{let hwnd=HWND(slot.get()as*mut _);unsafe{IsWindow(Some(hwnd))}.as_bool()&&(unsafe{GetWindowLongW(hwnd,GWL_STYLE)}as u32&WS_VISIBLE.0!=0)})}
pub(crate) fn hide_search_if_foreground()->bool{
    let window=SEARCH.with(|slot|HWND(slot.get()as *mut _));
    if !window.is_invalid() && unsafe{GetForegroundWindow()}==window && search_open(){
        return unsafe{PostMessageW(Some(window),WM_CLOSE,WPARAM(0),LPARAM(0))}.is_ok();
    }false
}
pub(crate) fn close_search(){SEARCH.with(|slot|{let hwnd=HWND(slot.get()as*mut _);if unsafe{IsWindow(Some(hwnd))}.as_bool(){let _=unsafe{DestroyWindow(hwnd)};}});}
pub(crate) fn refresh_search_colors() {
    SEARCH.with(|slot| { let hwnd=HWND(slot.get() as *mut _);
        if !hwnd.is_invalid(){let _=unsafe{PostMessageW(Some(hwnd),WM_APP_SEARCH_COLORS,WPARAM(0),LPARAM(0))};}
    });
}
const WM_APP_SEARCH_COLORS:u32=WM_APP+193;
pub(crate) fn show_search(profile:&Path)->Result<()>{
    if search_exists(){
        let hwnd=SEARCH.with(|slot|HWND(slot.get()as*mut _));let ui=crate::storage::load(profile)?.ui;
        let dark=match ui.appearance.color_scheme{zsdesk_core::model::explorer::ColorScheme::Dark=>true,zsdesk_core::model::explorer::ColorScheme::Light=>false,_=>zsdesk_windows::theme::system_dark_mode()};
        let dark=dark&&!zsdesk_windows::theme::high_contrast();
        let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const RefCell<Panel>;let slot=unsafe{&*pointer};
        let theme_changed={let mut panel=slot.borrow_mut();panel.warm_search(&ui);
            if panel.text_percent!=ui.interface_text_percent{
                panel.text_percent=ui.interface_text_percent;zsdesk_windows::flyout::set_text_percent(hwnd,panel.text_percent);
                let mut r=RECT::default();if unsafe{GetWindowRect(hwnd,&mut r)}.is_ok(){panel.dpi_changed(unsafe{GetDpiForWindow(hwnd)},r);}
            }
            let changed = panel.apply_search_colors(dark);
            if changed { zsdesk_windows::theme::configure_color_scheme(ui.appearance.color_scheme); }
            if (!panel.search_view.last_query.is_empty()||panel.search_view.buttons.selected.get()!=0) && text(panel.edit).is_empty(){let last=panel.search_view.last_query.clone();set_text(panel.edit,&last);panel.search();}
            unsafe{SendMessageW(panel.edit,EM_SETSEL,Some(WPARAM(0)),Some(LPARAM(-1)));}
            changed
        };
        if theme_changed{zsdesk_windows::theme::set_dark_frame(hwnd,dark);unsafe{let _=RedrawWindow(Some(hwnd),None,None,RDW_INVALIDATE|RDW_ALLCHILDREN);}}
        let activate=true;#[cfg(test)]let activate=activate&&!TEST_NO_ACTIVATE.with(Cell::get);
        unsafe{let _=ShowWindow(hwnd,if activate && IsZoomed(hwnd).as_bool(){SW_SHOWMAXIMIZED}else if activate{SW_SHOWNORMAL}else{SW_SHOWNOACTIVATE});
            if activate{let _=SetForegroundWindow(hwnd);PostMessageW(Some(hwnd),WM_APPPLUS_FOCUS,WPARAM(0),LPARAM(0)).ok();}}
        return Ok(());
    }
    show(HWND::default(),profile,Kind::Search,String::new())?;Ok(())
}
pub(crate) fn about(owner:HWND,profile:&Path)->Result<()>{show(owner,profile,Kind::About,
    format!("ZSDesk {} {}",env!("CARGO_PKG_VERSION"),crate::edition::name())).map(|_|())}
pub(crate) fn offer_update(owner:HWND,profile:&Path,release:crate::update_check::Release)->Result<()>{
    let hwnd=show(owner,profile,Kind::About,format!("ZSDesk {} {}",env!("CARGO_PKG_VERSION"),crate::edition::name()))?;
    let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const RefCell<Panel>;
    if !pointer.is_null(){unsafe{&*pointer}.borrow_mut().update_result(Ok(crate::update_check::Outcome::Available(release)));}
    Ok(())
}
pub(crate) fn shortcuts(owner:HWND,profile:&Path,body:&str)->Result<()>{
    show(owner,profile,Kind::Shortcuts,shortcut_body(profile, body)?).map(|_|())
}
fn shortcut_body(profile:&Path, body:&str)->Result<String>{
    let shortcuts=crate::storage::load(profile)?.ui.local_shortcuts;
    let body=crate::window::local_keys::help_with_bindings(body,&shortcuts);
    let prefs=crate::quick_search::control::load(profile)?.preferences;
    Ok(zsdesk_core::tr_format!("{body}\n\n全局搜索\n{} 打开快速搜索（{}）" , prefs.hotkey, if prefs.enabled{zsdesk_core::i18n::text("已启用")}else{zsdesk_core::i18n::text("未启用")}, body=body))
}
fn show(owner:HWND,profile:&Path,kind:Kind,body:String)->Result<HWND>{
    let ui=crate::storage::load(profile)?.ui;
    let dark=match ui.appearance.color_scheme{zsdesk_core::model::explorer::ColorScheme::Dark=>true,zsdesk_core::model::explorer::ColorScheme::Light=>false,_=>zsdesk_windows::theme::system_dark_mode()};
    let dark=if kind==Kind::Search{zsdesk_windows::theme::configure_color_scheme(ui.appearance.color_scheme)}else{dark&&!zsdesk_windows::theme::high_contrast()};let palette=if kind==Kind::Search{search_ui::palette(dark)}else{Palette::for_mode(if dark{Mode::Dark}else{Mode::Light})};
    let instance=HINSTANCE(unsafe{GetModuleHandleW(None)?}.0);
    unsafe{RegisterClassW(&WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(None,IDC_ARROW)?,
        hIcon:LoadIconW(Some(instance),PCWSTR(101usize as*const u16)).unwrap_or_default(),lpszClassName:w!("ZSDesk.UtilityPanel"),..Default::default()});}
    let caption=panel_title(kind);
    let info=if kind==Kind::Shortcuts{content::shortcut_rows(&body)}else{Vec::new()};
    let state=Rc::new(RefCell::new(Panel{hwnd:HWND::default(),edit:HWND::default(),list:HWND::default(),action:HWND::default(),close:HWND::default(),
        font:HFONT::default(),title_font:HFONT::default(),brush:HBRUSH::default(),input_brush:HBRUSH::default(),search_apps:ui.search_applications,dpi:96,text_percent:ui.interface_text_percent,palette,kind,profile:profile.into(),body,
        status:match kind{Kind::Search=>String::new(),Kind::Shortcuts=>zsdesk_core::i18n::text("滚动查看全部快捷键 · Esc 关闭").into(),Kind::About=>String::new()},paths:Vec::new(),incoming:Vec::new(),awaiting_page:false,engine:None,generation:0,
        reply:Arc::new(UpdateReply{alive:AtomicBool::new(true),value:Mutex::new(None)}),adopted:false,result_menu:None,rename_target:None,search_view:if kind==Kind::Search{SearchView::load(profile)}else{SearchView::default()},sort:SearchSort::NameAsc,offset:0,has_next:false,detail_reader:None,info,scroll:0,busy:false,search_error:false,update_release:None,update_package:None}));
    let pointer=Rc::into_raw(state.clone());
    let result=unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),w!("ZSDesk.UtilityPanel"),PCWSTR(wide(caption).as_ptr()),WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU|WS_THICKFRAME|WS_CLIPCHILDREN|if kind==Kind::Search{WS_MAXIMIZEBOX|WS_MINIMIZEBOX}else{WINDOW_STYLE(0)},
        CW_USEDEFAULT,CW_USEDEFAULT,740,560,(!owner.0.is_null()).then_some(owner),None,Some(instance),Some(pointer.cast()))};
    let hwnd=match result{Ok(hwnd)=>hwnd,Err(error)=>{if !state.borrow().adopted{unsafe{drop(Rc::from_raw(pointer));}}return Err(error.into());}};
    struct Owner(HWND);impl Drop for Owner{fn drop(&mut self){if !self.0.0.is_null(){let _=unsafe{DestroyWindow(self.0)};}}}let mut owned=Owner(hwnd);
    let initialized={let mut state=unsafe{&*pointer}.borrow_mut();state.adopted=true;state.hwnd=hwnd;state.dpi=ui.interface_dpi(unsafe{GetDpiForWindow(hwnd)});zsdesk_windows::flyout::set_text_percent(hwnd,ui.interface_text_percent);state.search_view.table.dpi(state.dpi);state.init()};
    if let Err(error)=initialized{return Err(error);}
    zsdesk_windows::theme::set_dark_frame(hwnd,dark);zsdesk_windows::theme::round_corners(hwnd,false);
    if kind==Kind::Search{zsdesk_windows::theme::set_backdrop(hwnd,zsdesk_core::model::explorer::BackdropStyle::Mica);}
    let mut cursor=POINT::default();let _=unsafe{GetCursorPos(&mut cursor)};let monitor=unsafe{MonitorFromPoint(cursor,MONITOR_DEFAULTTONEAREST)};
    let mut info=MONITORINFO{cbSize:std::mem::size_of::<MONITORINFO>()as u32,..Default::default()};unsafe{GetMonitorInfoW(monitor,&mut info)}.ok()?;
    let scale=|n:i32|n*ui.interface_dpi(unsafe{GetDpiForWindow(hwnd)})as i32/96;
    let width=scale(match kind{Kind::About=>560,Kind::Shortcuts=>800,Kind::Search=>960}).min(info.rcWork.right-info.rcWork.left);
    let height=scale(match kind{Kind::About=>376,Kind::Shortcuts=>640,Kind::Search=>540}).min(info.rcWork.bottom-info.rcWork.top);
    unsafe{SetWindowPos(hwnd,None,info.rcWork.left+(info.rcWork.right-info.rcWork.left-width)/2,info.rcWork.top+(info.rcWork.bottom-info.rcWork.top-height)/3,width,height,SWP_NOZORDER|SWP_NOACTIVATE)?;}
    if kind==Kind::Search{state.borrow_mut().warm_search(&ui);SEARCH.with(|slot|slot.set(hwnd.0 as isize));}
    let activate=true;
    #[cfg(test)]let activate=activate&&!TEST_NO_ACTIVATE.with(Cell::get);
    unsafe{let _=ShowWindow(hwnd,if activate{SW_SHOWNORMAL}else{SW_SHOWNOACTIVATE});if activate{let _=SetForegroundWindow(hwnd);PostMessageW(Some(hwnd),WM_APP+103,WPARAM(0),LPARAM(0))?;}}
    owned.0=HWND::default();Ok(hwnd)
}
impl Panel{
    fn warm_search(&mut self, ui: &zsdesk_core::model::explorer::ExplorerUi) {
        self.search_apps=ui.search_applications;
        if self.search_apps{crate::application_search::warm();}
        if let Ok(button)=unsafe {GetDlgItem(Some(self.hwnd),18)}{
            let _=unsafe {ShowWindow(button,if self.search_apps{SW_SHOWNA}else{SW_HIDE})};
        }
        let options=SearchOptions::from_ui(ui);
        if !options.backend.is_builtin(){return;}
        if self.engine.is_none(){self.engine=FastSearch::for_profile(&self.profile,self.hwnd,RESULTS,options).ok();}
        if let Some(engine)=&self.engine{engine.warm_snapshot();}
    }
    fn hide_search(&mut self){
        unsafe{let _=ShowWindow(self.hwnd,SW_HIDE);}self.awaiting_page=false;
        self.cancel_result_menu();let _=unsafe{KillTimer(Some(self.hwnd),DEBOUNCE)};
        if let Some(engine)=&self.engine{engine.hide_popup();}
        self.generation=0;self.paths.clear();self.incoming.clear();self.busy=false;self.search_error=false;self.status=zsdesk_core::i18n::text("输入关键词搜索文件和文件夹").into();
        self.search_view.last_query=text(self.edit);self.offset=0;self.has_next=false;if let Some(reader)=&self.detail_reader{reader.reset(0);}self.search_view.staged=None;self.search_view.table.release(self.list);self.search_view.table.empty(self.list,result_table::Empty::Idle);set_text(self.edit,"");self.page_buttons();
    }
    fn s(&self,n:i32)->i32{n*self.dpi as i32/96}
    fn child(&self,class:PCWSTR,label:&str,id:usize,style:WINDOW_STYLE)->Result<HWND>{
        let style=if matches!(id,12|13|14)||(self.kind==Kind::Search && (matches!(id,16|17|18)||(FIRST_FILTER as usize..FIRST_FILTER as usize+FILTERS.len()).contains(&id))){style|WINDOW_STYLE(BS_OWNERDRAW as u32)}else{style};
        let hwnd=unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),class,PCWSTR(wide(label).as_ptr()),WS_CHILD|WS_VISIBLE|style,0,0,0,0,Some(self.hwnd),Some(HMENU(id as*mut _)),None,None)}?;
        unsafe{SendMessageW(hwnd,WM_SETFONT,Some(WPARAM(self.font.0 as usize)),Some(LPARAM(0)));SetWindowSubclass(hwnd,Some(control_proc),1,self.hwnd.0 as usize).ok()?;}
        if self.kind==Kind::Search && search_buttons::owns(id as i32){self.search_view.buttons.attach(hwnd,id as i32)?;}
        Ok(hwnd)
    }
    fn init(&mut self)->Result<()>{
        self.search_view.buttons.appearance(self.palette,self.dpi);
        let mut font=LOGFONTW{lfHeight:-self.s(if self.kind==Kind::Search{14}else{16}),..Default::default()};let family=wide(&zsdesk_windows::gfx::system_ui_font(None).0);font.lfFaceName[..family.len().min(32)].copy_from_slice(&family[..family.len().min(32)]);
        self.font=unsafe{CreateFontIndirectW(&font)};font.lfHeight=-self.s(if self.kind==Kind::Search{18}else{23});font.lfWeight=if self.kind==Kind::Search{400}else{600};self.title_font=unsafe{CreateFontIndirectW(&font)};
        self.brush=unsafe{CreateSolidBrush(rgb(self.palette.layer))};self.input_brush=unsafe{CreateSolidBrush(rgb(self.palette.input_focused))};
        if self.kind==Kind::Search{
            self.edit=self.child(w!("EDIT"),"",10,WINDOW_STYLE(ES_AUTOHSCROLL as u32)|WS_TABSTOP)?;
            unsafe{SendMessageW(self.edit,WM_SETFONT,Some(WPARAM(self.title_font.0 as usize)),Some(LPARAM(1)));SetWindowTheme(self.edit,w!(""),w!(""))?;SendMessageW(self.edit,EM_SETLIMITTEXT,Some(WPARAM(512)),None);}
            let cue=wide(zsdesk_core::i18n::text("搜索文件、文件夹和路径"));unsafe{SendMessageW(self.edit,EM_SETCUEBANNER,Some(WPARAM(1)),Some(LPARAM(cue.as_ptr()as isize)));}
        }else{
            self.edit=self.child(w!("STATIC"),&self.body,10,WINDOW_STYLE(windows::Win32::System::SystemServices::SS_OWNERDRAW.0)
                |WS_TABSTOP|WS_VSCROLL|WINDOW_STYLE(windows::Win32::System::SystemServices::SS_NOTIFY.0))?;
            let _=unsafe{SetWindowTheme(self.edit,if self.palette.mode==Mode::Dark{w!("DarkMode_Explorer")}else{w!("Explorer")},PCWSTR::null())};
        }
        if self.kind==Kind::Search{
            unsafe{InitCommonControlsEx(&INITCOMMONCONTROLSEX{dwSize:std::mem::size_of::<INITCOMMONCONTROLSEX>()as u32,dwICC:ICC_LISTVIEW_CLASSES}).ok()?;}
            self.list=self.child(WC_LISTVIEWW,"",11,WS_CLIPCHILDREN|WINDOW_STYLE(LVS_OWNERDATA|LVS_REPORT|LVS_SHOWSELALWAYS|LVS_SHAREIMAGELISTS|LVS_EDITLABELS)|WS_TABSTOP)?;
            self.search_view.table.attach(self.list,self.palette)?;
            self.style_list();
            for (col,title) in HEADINGS.iter().enumerate(){report_list::heading(self.list,col,zsdesk_core::i18n::text(title),120,true);}
            self.child(w!("BUTTON"),zsdesk_core::i18n::text("上一页"),16,WS_TABSTOP)?;
            self.child(w!("BUTTON"),zsdesk_core::i18n::text("下一页"),17,WS_TABSTOP)?;
            for (i,(label,_)) in FILTERS.iter().enumerate(){self.child(w!("BUTTON"),zsdesk_core::i18n::text(label),FIRST_FILTER as usize+i,WS_TABSTOP)?;}
            let apps=self.child(w!("BUTTON"),zsdesk_core::i18n::text("应用"),18,WS_TABSTOP)?;
            let _=unsafe{ShowWindow(apps,if self.search_apps{SW_SHOWNA}else{SW_HIDE})};
            self.refresh_headings();self.detail_reader=Some(details::Reader::new(self.hwnd)?);
            self.action=self.child(w!("BUTTON"),zsdesk_core::i18n::text("打开文件位置"),12,WS_TABSTOP)?;
            let _=unsafe{EnableWindow(self.action,false)};
        }else if self.kind==Kind::About{
            self.action=self.child(w!("BUTTON"),zsdesk_core::i18n::text("检查更新"),12,WS_TABSTOP)?;self.child(w!("BUTTON"),zsdesk_core::i18n::text("项目主页"),14,WS_TABSTOP)?;
            let automatic=self.child(w!("BUTTON"),zsdesk_core::i18n::text("启动时检查更新"),15,WS_TABSTOP|WINDOW_STYLE(BS_AUTOCHECKBOX as u32))?;
            unsafe{SendMessageW(automatic,BM_SETCHECK,Some(WPARAM(usize::from(crate::update_check::automatic(&self.profile)))),None);}
        }
        else{self.action=self.child(w!("BUTTON"),zsdesk_core::i18n::text("搜索快捷键设置"),12,WS_TABSTOP)?;}
        if self.kind!=Kind::Search{self.close=self.child(w!("BUTTON"),zsdesk_core::i18n::text("关闭"),13,WS_TABSTOP)?;}self.layout();Ok(())
    }
    fn refresh_language(&mut self){
        use zsdesk_core::i18n::text as tr;
        set_text(self.hwnd,panel_title(self.kind));set_text(self.close,tr("关闭"));
        match self.kind{
            Kind::Shortcuts=>{
                set_text(self.action,tr("搜索快捷键设置"));
                if let Ok(body)=shortcut_body(&self.profile,crate::window::shortcut_help_text()){
                    self.info=content::shortcut_rows(&body);self.body=body;self.update_scroll();
                }
                self.status=tr("滚动查看全部快捷键 · Esc 关闭").into();
            }
            Kind::Search=>{
                set_text(self.action,tr("打开文件位置"));self.style_list();
                for (i,(label,_)) in FILTERS.iter().enumerate(){if let Ok(b)=unsafe{GetDlgItem(Some(self.hwnd),FIRST_FILTER+i as i32)}{set_text(b,tr(label));}}
                self.refresh_headings();
                for (id,label) in [(16,"上一页"),(17,"下一页")]{if let Ok(button)=unsafe{GetDlgItem(Some(self.hwnd),id)}{set_text(button,tr(label));}}
                let cue=wide(tr("搜索文件、文件夹和路径"));
                unsafe{SendMessageW(self.edit,EM_SETCUEBANNER,Some(WPARAM(1)),Some(LPARAM(cue.as_ptr() as isize)));}
                if text(self.edit).is_empty() && self.search_view.buttons.selected.get()==0{self.status.clear();}
                else if self.busy{self.status=tr("正在搜索…").into();}
                else if !self.search_error{self.status=zsdesk_core::tr_format!("{} 个结果 · Enter 打开 · Esc 关闭",self.paths.len());}
            }
            Kind::About=>{
                let action=match (&self.update_package,&self.update_release){
                    (Some((_,true,_)),_)=>"打开更新包",(Some(_),_)=>"安装更新",(None,Some(_))=>"下载更新",_=>"检查更新",
                };
                set_text(self.action,tr(action));
                for (id,label) in [(14,"项目主页"),(15,"启动时检查更新")]{
                    if let Ok(control)=unsafe{GetDlgItem(Some(self.hwnd),id)}{set_text(control,tr(label));}
                }
            }
        }
        if self.kind==Kind::About{self.layout();}
        unsafe{let _=RedrawWindow(Some(self.hwnd),None,None,RDW_INVALIDATE|RDW_ALLCHILDREN);}
    }
    fn layout(&mut self){let mut r=RECT::default();if unsafe{GetClientRect(self.hwnd,&mut r)}.is_err(){return;}
        let s=|n|self.s(n);let width=r.right.max(0);let height=r.bottom.max(0);
        if self.kind==Kind::Search{
            self.search_layout(width,height);
            let _=unsafe{InvalidateRect(Some(self.hwnd),None,false)};return;
        }
        if self.kind==Kind::About{
            self.layout_about(width,height);self.update_scroll();
            let _=unsafe{InvalidateRect(Some(self.edit),None,false)};
            let _=unsafe{InvalidateRect(Some(self.hwnd),None,false)};
            return;
        }
        for (hwnd,x,y,w,h) in [(self.edit,s(if self.kind==Kind::Search{48}else{24}),s(if self.kind==Kind::Search{74}else{68}),width-s(if self.kind==Kind::Search{72}else{48}),if self.kind==Kind::Search{s(22)}else{height-s(160)}),
            (self.list,s(16),s(120),width-s(32),height-s(194)),(self.action,s(20),height-s(48),s(if self.kind==Kind::Shortcuts{176}else{148}),s(32)),(self.close,width-s(100),height-s(48),s(80),s(32))]{
            if !hwnd.0.is_null(){let _=unsafe{SetWindowPos(hwnd,None,x,y,w.max(1),h.max(1),SWP_NOZORDER|SWP_NOACTIVATE)};}}
        self.update_scroll();let _=unsafe{InvalidateRect(Some(self.edit),None,false)};let _=unsafe{InvalidateRect(Some(self.hwnd),None,false)};
    }
    fn search(&mut self){
        self.cancel_result_menu();
        let input=text(self.edit);
        if self.search_apps{
            if let Ok(button)=unsafe{GetDlgItem(Some(self.hwnd),18)}{
                let caption=crate::application_search::matches(&input).caption();
                if text(button)!=caption{set_text(button,&caption);}
            }
        }
        let query=search_ui::filtered_query(&input,self.search_view.buttons.selected.get());self.incoming.clear();self.search_view.staged=None;self.awaiting_page=true;self.has_next=false;self.page_buttons();
        if query.trim().is_empty(){self.clear_pending_page();if let Some(engine)=&self.engine{engine.cancel_query();}self.busy=false;self.search_error=false;self.page_buttons();self.status.clear();return;}
        if self.engine.is_none(){match crate::storage::load(&self.profile).and_then(|session|FastSearch::for_profile(&self.profile,self.hwnd,RESULTS,SearchOptions::from_ui(&session.ui))){
            Ok(engine)=>self.engine=Some(engine),Err(error)=>{self.clear_pending_page();self.busy=false;self.search_error=true;self.page_buttons();self.status=zsdesk_core::tr_format!("搜索不可用：{error:#}" , error=error);return;}}}
        self.busy=true;self.search_error=false;self.generation=self.engine.as_ref().unwrap().start_page(&query,None,self.offset,PAGE_SIZE,self.sort);if let Some(rd)=&self.detail_reader{rd.reset(self.generation);}self.status=zsdesk_core::i18n::text("正在搜索…").into();self.page_buttons();
    }
    fn invalidate_query(&mut self){
        self.cancel_result_menu();
        self.generation=0;if let Some(engine)=&self.engine{engine.cancel_query();}self.incoming.clear();self.search_view.staged=None;
        self.busy=self.search_view.buttons.selected.get()!=0||!text(self.edit).trim().is_empty();self.search_error=false;
        self.awaiting_page=true;if !self.busy{self.clear_pending_page();}self.offset=0;self.has_next=false;self.page_buttons();if let Some(rd)=&self.detail_reader{rd.reset(0);}self.status=zsdesk_core::i18n::text("正在等待输入…").into();
    }
    fn dpi_changed(&mut self,dpi:u32,rect:RECT){
        let dpi=(dpi.max(96)*u32::from(self.text_percent.clamp(100,150))+50)/100;self.search_view.table.dpi(dpi);
        self.scroll=self.scroll*dpi.max(96)as i32/self.dpi.max(96)as i32;self.dpi=dpi.max(96);self.search_view.buttons.appearance(self.palette,self.dpi);let old=self.font;let old_title=self.title_font;
        let mut font=LOGFONTW{lfHeight:-self.s(if self.kind==Kind::Search{14}else{16}),..Default::default()};let family=wide(&zsdesk_windows::gfx::system_ui_font(None).0);font.lfFaceName[..family.len().min(32)].copy_from_slice(&family[..family.len().min(32)]);
        self.font=unsafe{CreateFontIndirectW(&font)};font.lfHeight=-self.s(if self.kind==Kind::Search{18}else{23});font.lfWeight=if self.kind==Kind::Search{400}else{600};self.title_font=unsafe{CreateFontIndirectW(&font)};
        for hwnd in [self.edit,self.list,self.action,self.close]{if !hwnd.0.is_null(){unsafe{SendMessageW(hwnd,WM_SETFONT,Some(WPARAM(self.font.0 as usize)),Some(LPARAM(1)));}}}
        for id in [14,15]{if let Ok(control)=unsafe{GetDlgItem(Some(self.hwnd),id)}{unsafe{SendMessageW(control,WM_SETFONT,Some(WPARAM(self.font.0 as usize)),Some(LPARAM(1)));}}}
        if self.kind==Kind::Search{unsafe{SendMessageW(self.edit,WM_SETFONT,Some(WPARAM(self.title_font.0 as usize)),Some(LPARAM(1)));}}
        unsafe{DeleteObject(old.into());DeleteObject(old_title.into());for id in [16,17].into_iter().chain(FIRST_FILTER..FIRST_FILTER+FILTERS.len() as i32){if let Ok(b)=GetDlgItem(Some(self.hwnd),id){SendMessageW(b,WM_SETFONT,Some(WPARAM(self.font.0 as usize)),Some(LPARAM(1)));}}
            SetWindowPos(self.hwnd,None,rect.left,rect.top,rect.right-rect.left,rect.bottom-rect.top,SWP_NOZORDER|SWP_NOACTIVATE).ok();}
        self.layout();
    }
    fn paint(&self,dc:HDC){let mut r=RECT::default();let _=unsafe{GetClientRect(self.hwnd,&mut r)};unsafe{FillRect(dc,&r,self.brush);}
        if self.kind==Kind::About{return;}
        let title=match self.kind{Kind::Search=>zsdesk_core::i18n::text("快速搜索"),Kind::About=>zsdesk_core::i18n::text("关于 ZSDesk"),Kind::Shortcuts=>zsdesk_core::i18n::text("键盘快捷键")};
        if self.kind!=Kind::Search{draw_text(dc,title,RECT{left:self.s(22),top:self.s(16),right:r.right-self.s(20),bottom:self.s(54)},self.title_font,rgb(self.palette.text));}
        if self.kind==Kind::Search{
            self.draw_search(dc,r);return;
        }
        draw_text(dc,&self.status,RECT{left:self.s(22),top:r.bottom-self.s(77),right:r.right-self.s(20),bottom:r.bottom-self.s(52)},self.font,
            if self.search_error{rgb(self.palette.danger)}else{composite(self.palette.text_secondary,self.palette.layer)});
    }
    fn clear_pending_page(&mut self){
        self.awaiting_page=false;self.incoming.clear();self.paths.clear();self.search_view.staged=None;self.search_view.table.replace(self.list,&[]);
    }
    fn first_rows(&self,count:usize)->std::ops::Range<usize>{
        let first=unsafe{SendMessageW(self.list,LVM_GETTOPINDEX,None,None)}.0.max(0) as usize;
        let visible=(unsafe{SendMessageW(self.list,LVM_GETCOUNTPERPAGE,None,None)}.0.max(1) as usize)+2;
        let first=if first<count{first}else{count.saturating_sub(visible)};
        first..(first+visible).min(count)
    }
    fn prepare_page(&mut self){
        let page=std::mem::take(&mut self.incoming);
        let viewport=self.first_rows(page.len());
        if let Some(rd)=&self.detail_reader{
            rd.reset(self.generation);
            for i in viewport.clone().chain(0..viewport.start).chain(viewport.end..page.len()){
                rd.submit(self.generation,i,page[i].clone());
            }
        }
        self.search_view.staged=Some((page,std::time::Instant::now()));
        if self.page_ready(){self.present_page();}
        else{unsafe{SetTimer(Some(self.hwnd),PRESENT_PAGE,75,None);}}
    }
    fn page_ready(&self)->bool{
        self.search_view.staged.as_ref().is_some_and(|(page,since)|since.elapsed()>=std::time::Duration::from_millis(75)||self.first_rows(page.len()).all(|i|self.search_view.table.has_meta(&page[i])))
    }
    fn present_page(&mut self){
        let Some((page,_))=self.search_view.staged.take()else{return;};
        let _=unsafe{KillTimer(Some(self.hwnd),PRESENT_PAGE)};
        let changed=page!=self.paths;
        let selected=report_list::selected_rows(self.list).into_iter().filter_map(|i|self.paths.get(i).cloned()).collect::<Vec<_>>();
        self.search_view.table.replace(self.list,&page);
        self.paths=page;self.awaiting_page=false;
        if changed{
            report_list::set_selection(self.list,false);
            for (i,_) in self.paths.iter().enumerate().filter(|(_,p)|selected.contains(p)){
                let item=LVITEMW{state:LVIS_SELECTED,stateMask:LVIS_SELECTED,..Default::default()};
                unsafe{SendMessageW(self.list,LVM_SETITEMSTATE,Some(WPARAM(i)),Some(LPARAM(&item as *const _ as isize)));}
            }
        }
        crate::quick_search::timing::ready(self.generation,self.paths.len());
        if !self.paths.is_empty()&&report_list::selected(self.list).is_none(){report_list::select_first(self.list);}
        self.page_buttons();
        let _=unsafe{InvalidateRect(Some(self.hwnd),None,false)};
    }
    fn results(&mut self){let Some(engine)=&self.engine else{return;};for event in engine.poll(){
        if event.generation!=self.generation{continue;}
        if event.reset{self.awaiting_page=true;self.incoming.clear();self.search_view.staged=None;}
        self.busy=!event.finished;self.search_error=event.error.is_some()&&event.paths.is_empty()&&self.paths.is_empty();
        if event.finished || !event.paths.is_empty(){self.has_next=event.truncated;}
        if self.awaiting_page && self.search_view.staged.is_none(){
            let has_rows=!event.paths.is_empty();
            self.incoming.extend(event.paths);
            let expected=event.indexed.saturating_sub(self.offset.into()).min(PAGE_SIZE.into()) as usize;
            if event.finished || (has_rows && self.incoming.len()>=expected){
                let mut seen=std::collections::HashSet::new();
                self.incoming.retain(|p|seen.insert(p.clone()));
                self.incoming.truncate(PAGE_SIZE as usize);
                self.prepare_page();
                self.search_error=event.error.is_some()&&self.paths.is_empty();
            }
        }
        let warning=event.volumes.iter().find_map(|volume|volume.warning.as_ref()).cloned();
        self.status=event.error.unwrap_or_else(||if event.finished{warning.map_or_else(||zsdesk_core::tr_format!("共 {total} 项 · 第 {page} 页",total=event.indexed,page=self.offset/PAGE_SIZE+1),|warning|format!("{} · {warning}",zsdesk_core::tr_format!("共 {total} 项 · 第 {page} 页",total=event.indexed,page=self.offset/PAGE_SIZE+1)))}
            else if event.phase==crate::fast_search::IndexPhase::Snapshot{zsdesk_core::i18n::text("正在读取已有索引…").into()}
            else if event.scanning{if event.volumes.len()==1{zsdesk_core::tr_format!("补充 {} · 已处理 {} 项 · {} 个结果" , event.volumes[0].root.display(), event.scanned, self.paths.len())}
                else{zsdesk_core::tr_format!("{} 个结果 · 索引仍在更新" , self.paths.len())}}
            else{zsdesk_core::tr_format!("正在搜索 · {} 个结果" , self.paths.len())});
    }
        if !self.paths.is_empty()&&report_list::selected(self.list).is_none(){report_list::select_first(self.list);}self.page_buttons();
    }
    fn apply_search_colors(&mut self,dark:bool)->bool {
        let palette=search_ui::palette(dark);
        if palette==self.palette { return false; }
        self.palette=palette;
        self.search_view.buttons.appearance(palette,self.dpi);
        unsafe {
            let background=CreateSolidBrush(rgb(palette.layer));
            let input=CreateSolidBrush(rgb(palette.input_focused));
            if !background.is_invalid(){let old=std::mem::replace(&mut self.brush,background);let _=DeleteObject(old.into());}
            if !input.is_invalid(){let old=std::mem::replace(&mut self.input_brush,input);let _=DeleteObject(old.into());}
        }
        self.style_list();
        true
    }
    fn style_list(&self){self.search_view.table.theme(self.palette);zsdesk_windows::theme::theme_control(self.list,self.palette.mode==Mode::Dark);
        let header=HWND(unsafe{SendMessageW(self.list,LVM_GETHEADER,None,None)}.0 as _);
        if !header.0.is_null(){zsdesk_windows::theme::theme_control(header,self.palette.mode==Mode::Dark);}
        report_list::style(self.list,rgb(self.palette.content),composite(self.palette.text,self.palette.content));}
    fn refresh_headings(&self){
        for (col,title) in HEADINGS.iter().enumerate(){let arrow=match (col,self.sort){
            (0,SearchSort::NameAsc)|(2,SearchSort::SizeAsc)|(3,SearchSort::ModifiedAsc)=>" ↑",
            (0,SearchSort::NameDesc)|(2,SearchSort::SizeDesc)|(3,SearchSort::ModifiedDesc)=>" ↓",_=>""};
            report_list::heading(self.list,col,&format!("{}{arrow}",zsdesk_core::i18n::text(title)),0,false);}
    }
    fn page_buttons(&self){
        if self.paths.is_empty(){
            use result_table::Empty;
            let empty=if self.search_error{Empty::Failed}else if self.busy{Empty::Searching}
                else if self.search_view.buttons.selected.get()==0 && text(self.edit).trim().is_empty(){Empty::Idle}else{Empty::Missing};
            self.search_view.table.empty(self.list,empty);
        }
        // Keep the controls in the state of the displayed page until its replacement commits.
        if self.awaiting_page{return;}
        for (id,enabled) in [(12,!self.paths.is_empty()),(16,self.offset>0),(17,self.has_next)]{
            if let Ok(b)=unsafe{GetDlgItem(Some(self.hwnd),id)}{
                if unsafe{IsWindowEnabled(b)}.as_bool()!=enabled{let _=unsafe{EnableWindow(b,enabled)};}
            }
        }
    }
    fn open_selected(&mut self,location:bool){if self.awaiting_page{return;}let Some(path)=report_list::selected(self.list).and_then(|index|self.paths.get(index)).cloned()else{return;};
        if location||path.is_dir(){let args=location_arguments(&path,location);
            match crate::runtime::enqueue_local(&self.profile,args){Ok(true)=>{let _=unsafe{PostMessageW(Some(self.hwnd),WM_CLOSE,WPARAM(0),LPARAM(0))};},Ok(false)=>self.status=zsdesk_core::i18n::text("文件窗口暂时不可用，请重试").into(),Err(error)=>self.status=zsdesk_core::tr_format!("无法打开位置：{error:#}" , error=error)}
        }else{let result=unsafe{ShellExecuteW(Some(self.hwnd),w!("open"),PCWSTR(wide(&path.to_string_lossy()).as_ptr()),None,None,SW_SHOWNORMAL)};
            if result.0 as isize<=32{self.status=zsdesk_core::i18n::text("无法打开文件，请检查关联程序和文件位置").into();}else{let _=unsafe{PostMessageW(Some(self.hwnd),WM_CLOSE,WPARAM(0),LPARAM(0))};}}
    }
    fn update_result(&mut self,result:Result<crate::update_check::Outcome,String>){
        use crate::update_check::Outcome;
        match result{
            Ok(Outcome::Available(release))=>{self.status=zsdesk_core::tr_format!("发现新版本 {} · 是否下载更新？" , release.tag);self.update_release=Some(release);set_text(self.action,zsdesk_core::i18n::text("下载更新"));},
            Ok(Outcome::Current(message))=>{self.status=message;self.update_release=None;set_text(self.action,zsdesk_core::i18n::text("检查更新"));},
            Ok(Outcome::Downloaded(path,portable,hash))=>{
                self.status=if portable{zsdesk_core::i18n::text("校验完成 · 退出程序后解压更新包，保留 data 目录").into()}else{zsdesk_core::i18n::text("校验完成 · 安装前请退出正在运行的 ZSDesk").into()};
                self.update_package=Some((path,portable,hash));set_text(self.action,if portable{zsdesk_core::i18n::text("打开更新包")}else{zsdesk_core::i18n::text("安装更新")});
            },Err(error)=>self.status=error,
        }
        unsafe{EnableWindow(self.action,true);InvalidateRect(Some(self.hwnd),None,false);}
        self.layout();
    }
    fn updates(&mut self){
        if let Some((path,_,hash))=&self.update_package{
            if let Err(error)=crate::update_check::open_download(self.hwnd,path,hash){self.status=zsdesk_core::tr_format!("无法打开更新包：{error:#}" , error=error);self.update_package=None;set_text(self.action,zsdesk_core::i18n::text("重新下载"));self.layout();}return;
        }
        let release=self.update_release.clone();
        self.status=if release.is_some(){zsdesk_core::i18n::text("正在下载并校验更新…").into()}else{zsdesk_core::i18n::text("正在检查更新…").into()};unsafe{EnableWindow(self.action,false);}
        let reply=self.reply.clone();let hwnd=self.hwnd.0 as isize;
        if std::thread::Builder::new().name("zsdesk-update-check".into()).spawn(move||{
            let result=match release{Some(release)=>crate::update_check::download(&release,&reply.alive),None=>crate::update_check::check()}.map_err(|error|zsdesk_core::tr_format!("更新失败：{error:#}" , error=error));
            if reply.alive.load(Ordering::Acquire){*reply.value.lock().unwrap_or_else(|e|e.into_inner())=Some(result);let _=unsafe{PostMessageW(Some(HWND(hwnd as*mut _)),UPDATE,WPARAM(0),LPARAM(0))};}
        }).is_err(){self.status=zsdesk_core::i18n::text("无法启动更新检查").into();unsafe{EnableWindow(self.action,true);}}
        self.layout();
    }
}
fn location_arguments(path:&Path,reveal:bool)->Vec<std::ffi::OsString>{
    if reveal{vec!["--select".into(),path.as_os_str().to_owned()]}else{vec![path.as_os_str().to_owned()]}
}
fn aligned_text(dc:HDC,value:&str,rect:RECT,font:HFONT,color:COLORREF,alignment:DRAW_TEXT_FORMAT){
    let old=unsafe{SelectObject(dc,font.into())};let mut r=rect;let mut value:Vec<_>=value.encode_utf16().collect();
    unsafe{SetBkMode(dc,TRANSPARENT);SetTextColor(dc,color);DrawTextW(dc,&mut value,&mut r,alignment|DT_NOPREFIX|DT_VCENTER|DT_SINGLELINE|DT_END_ELLIPSIS);SelectObject(dc,old);}
}
fn draw_text(dc:HDC,value:&str,rect:RECT,font:HFONT,color:COLORREF){aligned_text(dc,value,rect,font,color,DT_LEFT);}
unsafe extern "system" fn procedure(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if msg==WM_NCCREATE{let create=unsafe{&*(lp.0 as*const CREATESTRUCTW)};let pointer=create.lpCreateParams as*const RefCell<Panel>;
        unsafe{&*pointer}.borrow_mut().adopted=true;unsafe{SetWindowLongPtrW(hwnd,GWLP_USERDATA,create.lpCreateParams as isize);}return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};}
    let pointer=unsafe{GetWindowLongPtrW(hwnd,GWLP_USERDATA)}as*const RefCell<Panel>;
    if pointer.is_null(){return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};}
    unsafe{Rc::increment_strong_count(pointer);}let slot=unsafe{Rc::from_raw(pointer)};
    if msg==WM_NCDESTROY{unsafe{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);let _=RemovePropW(hwnd,w!("ZSDesk.Utility.ClosePending"));}SEARCH.with(|slot|if slot.get()==hwnd.0 as isize{slot.set(0)});
        unsafe{drop(Rc::from_raw(pointer));}return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};}
    if msg==WM_CLOSE{
        let Ok(mut state)=slot.try_borrow_mut()else{
            let _=unsafe{SetPropW(hwnd,w!("ZSDesk.Utility.ClosePending"),Some(windows::Win32::Foundation::HANDLE(1usize as*mut _)))};return LRESULT(0);
        };
        if state.kind==Kind::Search&&!crate::runtime::exiting(){state.hide_search();}else{drop(state);let _=unsafe{DestroyWindow(hwnd)};}return LRESULT(0);
    }
    if msg==WM_SETFOCUS{let _=unsafe{PostMessageW(Some(hwnd),WM_APPPLUS_FOCUS,WPARAM(0),LPARAM(0))};return LRESULT(0);}
    if msg==WM_APPPLUS_FOCUS{
        let target={let Ok(state)=slot.try_borrow()else{return LRESULT(0)};if state.kind==Kind::About{state.action}else{state.edit}};
        if !target.0.is_null()&&unsafe{GetWindowLongW(hwnd,GWL_STYLE)}as u32&WS_VISIBLE.0!=0{let _=unsafe{SetFocus(Some(target))};}return LRESULT(0);
    }
    // DefWindowProc synchronously requests WM_PRINTCLIENT and child drawing.
    // System caption commands synchronously dispatch WM_CLOSE, WM_SIZE and
    // focus messages. They must never run while Panel is mutably borrowed.
    if matches!(msg,WM_PRINT|WM_SYSCOMMAND|WM_NCLBUTTONDOWN|WM_NCLBUTTONDBLCLK){return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};}
    if msg==WM_NOTIFY{if let Some(r)=unsafe{result_table::notify(lp)}{return r;}}
    if msg==WM_DRAWITEM && lp.0!=0 && search_buttons::owner_draw(unsafe{&*(lp.0 as *const DRAWITEMSTRUCT)}){return LRESULT(1);}
    let Ok(mut state)=slot.try_borrow_mut()else{
        if msg==crate::context_menu_process::progress_message(){unsafe{SetTimer(Some(hwnd),result_menu::TIMER,50,None);}return LRESULT(0);}
        if msg==details::READY{unsafe{SetTimer(Some(hwnd),DEFERRED_DETAILS,40,None);}return LRESULT(0);}
        if msg==RESULTS||msg==WM_TIMER&&wp.0==DEFERRED_RESULTS{unsafe{SetTimer(Some(hwnd),DEFERRED_RESULTS,50,None);}return LRESULT(0);}
        return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};
    };
    match msg{
        crate::language::CHANGED=>state.refresh_language(),
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_APP_SEARCH_COLORS if state.kind==Kind::Search => {
            if let Ok(session) = crate::storage::load(&state.profile) {
                let dark = match session.ui.appearance.color_scheme {
                    zsdesk_core::model::explorer::ColorScheme::Dark => true,
                    zsdesk_core::model::explorer::ColorScheme::Light => false,
                    _ => zsdesk_windows::theme::system_dark_mode(),
                } && !zsdesk_windows::theme::high_contrast();
                if state.apply_search_colors(dark) {
                    drop(state);
                    zsdesk_windows::theme::configure_color_scheme(session.ui.appearance.color_scheme);
                    zsdesk_windows::theme::set_dark_frame(hwnd,dark);
                    unsafe { let _=RedrawWindow(Some(hwnd),None,None,RDW_INVALIDATE|RDW_ALLCHILDREN); }
                }
            }
            return LRESULT(0);
        }
        WM_SIZE=>state.layout(),WM_ERASEBKGND=>return LRESULT(1),
        WM_DPICHANGED if lp.0!=0=>state.dpi_changed((wp.0&0xffff)as u32,unsafe{*(lp.0 as*const RECT)}),
        WM_GETMINMAXINFO if lp.0!=0=>{let limits=unsafe{&mut*(lp.0 as*mut MINMAXINFO)};limits.ptMinTrackSize=POINT{x:state.s(if state.kind==Kind::About{340}else{600}),y:state.s(if state.kind==Kind::About{300}else{420})};},
        WM_MOUSEWHEEL if state.kind!=Kind::Search=>state.scroll_info(0,((wp.0>>16)as i16).into()),
        WM_APPPLUS_SCROLL=>state.scroll_info(wp.0 as u32,lp.0 as i32),
        WM_CTLCOLORBTN|WM_CTLCOLORSTATIC if state.kind==Kind::About && unsafe{GetDlgCtrlID(HWND(lp.0 as *mut _))}==15=>{
            let dc=HDC(wp.0 as *mut _);
            unsafe{SetTextColor(dc,rgb(state.palette.text));SetBkColor(dc,rgb(state.palette.layer));}
            return LRESULT(state.brush.0 as isize);
        }
        WM_CTLCOLOREDIT|WM_CTLCOLORSTATIC=>{let dc=HDC(wp.0 as*mut _);unsafe{SetTextColor(dc,rgb(state.palette.text));SetBkColor(dc,rgb(state.palette.input_focused));}return LRESULT(state.input_brush.0 as isize);},
        WM_CTLCOLORLISTBOX=>return LRESULT(state.input_brush.0 as isize),
        WM_PAINT=>{let mut ps=PAINTSTRUCT::default();let dc=unsafe{BeginPaint(hwnd,&mut ps)};let band=windows_sys::Win32::Foundation::RECT{left:ps.rcPaint.left,top:ps.rcPaint.top,right:ps.rcPaint.right,bottom:ps.rcPaint.bottom};
            if state.kind==Kind::Search {
                let buffer=unsafe{zsui::WindowsBufferedPaint::begin(dc.0,&band)};
                state.paint(buffer.as_ref().map_or(dc,|b|HDC(b.hdc())));
                drop(buffer);
            }else{state.paint(dc);}
            unsafe{EndPaint(hwnd,&ps);}},
        WM_PRINTCLIENT=>{state.paint(HDC(wp.0 as*mut _));return LRESULT(0);},
        result_menu::BACKGROUND if state.kind==Kind::Search=>{
            let profile=state.profile.clone();let dark=state.palette.mode==Mode::Dark;
            let anchor=crate::flyout_menu::MenuAnchor::Point{x:lp.0 as u16 as i16 as i32,y:(lp.0>>16)as u16 as i16 as i32};
            drop(state);
            use zsdesk_ui::menus;
            let menu=menus::menu(vec![menus::item(zsdesk_core::i18n::text("刷新搜索结果"),"refresh"),
                menus::item(zsdesk_core::i18n::text("恢复默认列宽"),"widths")]);
            let prefs=crate::context_preferences::current(&profile).or_else(||crate::storage::load(&profile).ok().map(|s|s.ui.context_menu));
            let action=if prefs.as_ref().is_some_and(|p|!crate::context_preferences::modern(p)){crate::flyout_menu::native(hwnd,&menu,anchor)}
                else{crate::flyout_menu::show(hwnd,&menu,anchor,dark)};
            if let Ok(mut panel)=slot.try_borrow_mut(){match action.as_deref(){
                Some("refresh")=>panel.search(),
                Some("widths")=>{if let Err(e)=panel.search_view.reset_widths(&profile){panel.status=e.to_string();}panel.layout();}
                _=>{}
            }}
            return LRESULT(0);
        }
        WM_CONTEXTMENU if state.kind==Kind::Search&&HWND(wp.0 as *mut _)==hwnd&&lp.0!=-1=>{
            let point=POINT{x:lp.0 as u16 as i16 as i32,y:(lp.0>>16)as u16 as i16 as i32};let mut client=point;
            let mut r=RECT::default();
            if unsafe{ScreenToClient(hwnd,&mut client)}.as_bool()&&unsafe{GetClientRect(hwnd,&mut r)}.is_ok()
                &&client.y>=state.s(104)&&client.y<r.bottom-state.s(52){state.queue_background_menu(point);}
            return LRESULT(0);
        }
        WM_CONTEXTMENU if state.kind==Kind::Search&&HWND(wp.0 as *mut _)==state.list=>{
            if let Err(error)=state.begin_result_menu(lp){state.status=format!("{error:#}");}
            let _=unsafe{InvalidateRect(Some(hwnd),None,false)};return LRESULT(0);
        }
        m if state.kind==Kind::Search && (m==crate::context_menu_process::progress_message()||m==WM_TIMER&&wp.0==result_menu::TIMER)=>{
            state.poll_result_menu();return LRESULT(0);
        }
        result_menu::RENAME=>{let row=state.edit_row();let list=state.list;drop(state);
            if let Some(row)=row{unsafe{SendMessageW(list,LVM_EDITLABELW,Some(WPARAM(row)),None);}}return LRESULT(0);}
        m if state.kind==Kind::Search && m==zsdesk_windows::shell::file_transfer::result_message()=>{
            if let Some(done)=zsdesk_windows::shell::file_transfer::take_completion(hwnd,lp.0 as usize){if search_open(){state.search();state.status=done.message();}}
        }
        details::READY|WM_TIMER if msg==details::READY||wp.0==DEFERRED_DETAILS=>{
            let _=unsafe{KillTimer(Some(hwnd),DEFERRED_DETAILS)};
            let ready:Vec<_>=state.detail_reader.as_ref().map(|rd|rd.poll().collect()).unwrap_or_default();
            let mut dirty=None;let list=state.list;
            for d in ready{
                if d.generation!=state.generation{continue;}
                let paths=state.search_view.staged.as_ref().map_or(&state.paths,|(page,_)|page);
                if paths.get(d.row)!=Some(&d.path){continue;}
                let icon=state.search_view.icon(list,&d.path,d.folder);
                let value=result_table::Metadata{size:d.size,modified:d.modified,created:d.created,icon};
                if state.search_view.table.metadata(d.row,&d.path,value,!state.awaiting_page){
                    let (first,last)=dirty.get_or_insert((d.row,d.row));*first=(*first).min(d.row);*last=(*last).max(d.row);
                }
            }
            if state.page_ready(){state.present_page();}
            else if let Some((first,last))=dirty{
                unsafe{SendMessageW(list,LVM_REDRAWITEMS,Some(WPARAM(first)),Some(LPARAM(last as isize)));}
            }
            return LRESULT(0);
        }
        WM_NOTIFY if lp.0!=0 && state.kind==Kind::Search=>{
            let header=unsafe{&*(lp.0 as *const NMHDR)};
            if header.hwndFrom==state.list{
                if header.code==LVN_BEGINLABELEDITW{return LRESULT(isize::from(state.edit_row().is_none()));}
                if header.code==LVN_ENDLABELEDITW{let accepted=state.finish_rename(unsafe{&*(lp.0 as *const NMLVDISPINFOW)});return LRESULT(isize::from(accepted));}
                if header.code == LVN_BEGINDRAG && !state.awaiting_page {
                    let paths:Vec<_> = report_list::selected_rows(state.list).into_iter()
                        .filter_map(|i|state.paths.get(i).cloned()).collect();
                    drop(state);
                    if !paths.is_empty() { if let Err(error)=zsdesk_windows::shell::file_transfer::drag_paths(hwnd,&paths) {
                        if let Ok(mut state)=slot.try_borrow_mut(){state.status=error.to_string();}
                    }}
                    return LRESULT(0);
                }
                if header.code==NM_RCLICK{
                    let item=unsafe{&*(lp.0 as *const NMITEMACTIVATE)};
                    {let mut pt=item.ptAction;if unsafe{ClientToScreen(state.list,&mut pt)}.as_bool(){
                        let pos=LPARAM(((pt.x as u16 as u32)|((pt.y as u16 as u32)<<16)) as isize);
                        let _=unsafe{PostMessageW(Some(hwnd),WM_CONTEXTMENU,WPARAM(state.list.0 as usize),pos)};}}
                    return LRESULT(1);
                }
                if header.code==NM_DBLCLK && unsafe{(*(lp.0 as *const NMITEMACTIVATE)).iItem}>=0 {state.open_selected(false);}
                if header.code==LVN_COLUMNCLICK{let col=unsafe{(*(lp.0 as *const NMLISTVIEW)).iSubItem};
                    state.sort=match (col,state.sort){(0,SearchSort::NameAsc)=>SearchSort::NameDesc,(0,_)=>SearchSort::NameAsc,
                        (2,SearchSort::SizeDesc)=>SearchSort::SizeAsc,(2,_)=>SearchSort::SizeDesc,
                        (3,SearchSort::ModifiedDesc)=>SearchSort::ModifiedAsc,(3,_)=>SearchSort::ModifiedDesc,_=>return LRESULT(0)};
                    state.offset=0;state.refresh_headings();state.search();}
            }return LRESULT(0);
        }
        WM_DRAWITEM if lp.0!=0=>{let item=unsafe{&*(lp.0 as*const DRAWITEMSTRUCT)};
            if item.CtlID==10&&state.kind!=Kind::Search{state.paint_info(item.hDC,item.rcItem);return LRESULT(1);}
            if matches!(item.CtlID,12|13|14){let r=item.rcItem;let color=if item.itemState.0&ODS_SELECTED.0!=0{composite(state.palette.pressed,state.palette.layer)}else{rgb(state.palette.input_focused)};
                let primary=item.CtlID==12&&state.kind==Kind::About;let color=if primary{rgb(state.palette.accent)}else{color};
                unsafe{FillRect(item.hDC,&r,state.brush);}
                let brush=unsafe{CreateSolidBrush(color)};let pen=unsafe{CreatePen(PS_SOLID,1,composite(state.palette.divider,state.palette.input_focused))};let old_brush=unsafe{SelectObject(item.hDC,brush.into())};let old_pen=unsafe{SelectObject(item.hDC,pen.into())};
                unsafe{RoundRect(item.hDC,r.left,r.top,r.right-1,r.bottom-1,state.s(8),state.s(8));SelectObject(item.hDC,old_brush);SelectObject(item.hDC,old_pen);DeleteObject(brush.into());DeleteObject(pen.into());}
                aligned_text(item.hDC,&text(item.hwndItem),RECT{left:r.left+state.s(8),right:r.right-state.s(8),..r},state.font,
                    if primary{rgb(state.palette.accent_text)}else{composite(if item.itemState.0&ODS_DISABLED.0!=0{state.palette.text_disabled}else{state.palette.text},state.palette.input_focused)},if state.kind==Kind::About{DT_CENTER}else{DT_LEFT});
                if item.itemState.0&ODS_FOCUS.0!=0{let focus=RECT{left:r.left+3,top:r.top+3,right:r.right-4,bottom:r.bottom-4};let _=unsafe{DrawFocusRect(item.hDC,&focus)};}
                return LRESULT(1);
            }
        },
        WM_COMMAND=>{let id=wp.0&0xffff;let event=(wp.0>>16)as u32;
            if state.kind==Kind::Search&&event==BN_CLICKED&&(FIRST_FILTER as usize..FIRST_FILTER as usize+FILTERS.len()).contains(&id){
                let _=unsafe{SetFocus(Some(state.edit))};
                let filter=id-FIRST_FILTER as usize;
                if state.search_view.buttons.select(hwnd,filter){
                    crate::quick_search::timing::action("filter",filter,state.paths.len());state.offset=0;state.search();
                }
            }else if id==18 && event==BN_CLICKED && state.kind==Kind::Search && state.search_apps{
                let results=crate::application_search::matches(&text(state.edit));
                let button=unsafe{GetDlgItem(Some(hwnd),18)}.unwrap_or_default();
                let mut bounds=RECT::default();let _=unsafe{GetWindowRect(button,&mut bounds)};
                let anchor=crate::flyout_menu::MenuAnchor::Point{x:bounds.left,y:bounds.bottom};
                let dark=state.palette.mode==Mode::Dark;
                drop(state);
                if let Some(id)=crate::flyout_menu::show(hwnd,&zsdesk_ui::menus::menu(results.rows()),anchor,dark){
                    if let Err(error)=results.open(hwnd,&id){if let Ok(mut panel)=slot.try_borrow_mut(){panel.status=error.to_string();}}
                }
                return LRESULT(0);
            }else if id==13{unsafe{PostMessageW(Some(hwnd),WM_CLOSE,WPARAM(0),LPARAM(0)).ok();}}
            else if id==12&&event==BN_CLICKED{match state.kind{Kind::Search=>state.open_selected(true),Kind::About=>state.updates(),Kind::Shortcuts=>{
                let profile=state.profile.clone();
                let mut rect=RECT::default();
                let anchor=unsafe{GetWindowRect(state.action,&mut rect)}.ok().and_then(|_|{
                    let mut point=POINT{x:rect.left,y:rect.top};
                    unsafe{ScreenToClient(hwnd,&mut point)}.as_bool().then(||zsdesk_ui::chrome::Rect::new(point.x,point.y,rect.right-rect.left,rect.bottom-rect.top))
                });
                drop(state);
                let mut status=None;
                crate::window::startup_settings::show(&profile,hwnd,anchor,|text|status=Some(text));
                if !unsafe{IsWindow(Some(hwnd))}.as_bool(){return LRESULT(0);}
                let mut panel=slot.borrow_mut();
                match shortcut_body(&profile,crate::window::shortcut_help_text()){
                    Ok(body)=>{panel.info=content::shortcut_rows(&body);panel.body=body;panel.update_scroll();}
                    Err(error)=>status=Some(error.to_string()),
                }
                if let Some(text)=status{panel.status=text;}
                let _=unsafe{InvalidateRect(Some(panel.edit),None,false)};
                let _=unsafe{InvalidateRect(Some(hwnd),None,false)};
                return LRESULT(0);
            }}}
            else if id==14&&state.kind==Kind::About{unsafe{ShellExecuteW(Some(hwnd),w!("open"),w!("https://github.com/qiu7824/zsdesk/releases"),None,None,SW_SHOWNORMAL);}}
            else if id==15&&state.kind==Kind::About{
                if let Ok(check)=unsafe{GetDlgItem(Some(hwnd),15)}{
                    let enabled=unsafe{SendMessageW(check,BM_GETCHECK,None,None)}.0!=0;
                    if let Err(error)=crate::update_check::set_automatic(&state.profile,enabled){state.status=zsdesk_core::tr_format!("无法保存更新设置：{error:#}" , error=error);unsafe{SendMessageW(check,BM_SETCHECK,Some(WPARAM(usize::from(!enabled))),None);}}
                }
            }
            else if id==10&&event==EN_CHANGE&&state.kind==Kind::Search{crate::quick_search::timing::action("input",state.search_view.buttons.selected.get(),state.paths.len());state.invalidate_query();unsafe{SetTimer(Some(hwnd),DEBOUNCE,40,None);}}
            else if state.kind==Kind::Search && !state.awaiting_page && event==BN_CLICKED && (id==16 || id==17){
                if id==16 && state.offset>0{state.offset=state.offset.saturating_sub(PAGE_SIZE);state.search();}
                else if id==17 && state.has_next{state.offset=state.offset.saturating_add(PAGE_SIZE);state.search();}
            }},
        WM_TIMER if wp.0==PRESENT_PAGE=>{
            if state.page_ready(){state.present_page();}else if state.search_view.staged.is_none(){let _=unsafe{KillTimer(Some(hwnd),PRESENT_PAGE)};}
            return LRESULT(0);
        }
        WM_TIMER if wp.0==DEBOUNCE=>{if unsafe{GetPropW(state.edit,w!("ZSDesk.ImeActive"))}.0.is_null(){let _=unsafe{KillTimer(Some(hwnd),DEBOUNCE)};state.search();}},
        WM_TIMER if wp.0==DEFERRED_RESULTS=>{let _=unsafe{KillTimer(Some(hwnd),DEFERRED_RESULTS)};state.results();},
        RESULTS=>state.results(),UPDATE=>{let result=state.reply.value.lock().unwrap_or_else(|e|e.into_inner()).take();if let Some(result)=result{state.update_result(result);}},
        search_ui::WIDTH_CHANGED=>{let profile=state.profile.clone();let dpi=state.dpi;
            if let Err(e)=state.search_view.note_width(&profile,wp.0,lp.0 as i32,dpi){state.status=e.to_string();}}
        search_ui::COPY_PATH=>{if let Err(e)=state.copy_result_selection(wp.0!=0){state.status=e.to_string();}}
        search_ui::MOVE_SELECTION=>state.move_selection(lp.0),
        WM_APPPLUS_OPEN=>state.open_selected(wp.0!=0),
        _=>{drop(state);return unsafe{DefWindowProcW(hwnd,msg,wp,lp)};},
    }
    if !matches!(msg,WM_PAINT|WM_ERASEBKGND){let _=unsafe{InvalidateRect(Some(hwnd),None,false)};if state.kind!=Kind::Search && !state.list.0.is_null(){let _=unsafe{InvalidateRect(Some(state.list),None,false)};}if state.kind!=Kind::Search && !state.action.0.is_null(){let _=unsafe{InvalidateRect(Some(state.action),None,false)};}}
    drop(state);
    if unsafe{RemovePropW(hwnd,w!("ZSDesk.Utility.ClosePending"))}.is_ok_and(|value|!value.0.is_null()){let _=unsafe{PostMessageW(Some(hwnd),WM_CLOSE,WPARAM(0),LPARAM(0))};}
    LRESULT(0)
}
const WM_APPPLUS_FOCUS:u32=WM_APP+103;const WM_APPPLUS_OPEN:u32=WM_APP+104;
const WM_APPPLUS_SCROLL:u32=WM_APP+105;
#[cfg(test)]#[path="utility_panel_tests.rs"]mod tests;
unsafe extern "system" fn control_proc(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM,id:usize,data:usize)->LRESULT{
    if (LVM_FIRST..LVM_FIRST+0x200).contains(&msg){return unsafe{DefSubclassProc(hwnd,msg,wp,lp)};}
    let parent=HWND(data as*mut _);
    if msg==WM_IME_STARTCOMPOSITION{let _=unsafe{SetPropW(hwnd,w!("ZSDesk.ImeActive"),Some(HANDLE(1usize as*mut _)))};}
    if msg==WM_IME_ENDCOMPOSITION{let _=unsafe{RemovePropW(hwnd,w!("ZSDesk.ImeActive"))};}
    if msg==WM_NCDESTROY{let _=unsafe{RemovePropW(hwnd,w!("ZSDesk.ImeActive"))};let _=unsafe{RemoveWindowSubclass(hwnd,Some(control_proc),id)};}
    let child_id=unsafe{GetDlgCtrlID(hwnd)};
    if child_id==11 && msg==WM_SHOWWINDOW && wp.0==0{crate::quick_search::timing::intermediate(true,||0);}
    if child_id==11 && msg==WM_CONTEXTMENU {
        let _=unsafe{PostMessageW(Some(parent),WM_CONTEXTMENU,WPARAM(hwnd.0 as usize),lp)};return LRESULT(0);
    }
    if child_id==11 && (msg==WM_KEYDOWN||msg==WM_SYSKEYDOWN) && (wp.0==VK_APPS.0 as usize || wp.0==VK_F10.0 as usize && unsafe{GetKeyState(VK_SHIFT.0 as i32)}<0){
        let _=unsafe{PostMessageW(Some(parent),WM_CONTEXTMENU,WPARAM(hwnd.0 as usize),LPARAM(-1))};return LRESULT(0);
    }
    if child_id==11&&msg==WM_NOTIFY&&lp.0!=0{
        let notification=unsafe{&*(lp.0 as *const NMHDR)};
        if matches!(notification.code,HDN_ENDTRACKW|HDN_ENDTRACKA){
            let h=unsafe{&*(lp.0 as *const NMHEADERW)};
            if h.iItem>=0 && (h.iItem as usize)<HEADINGS.len() && !h.pitem.is_null(){let width=unsafe{(*h.pitem).cxy};
                let _=unsafe{PostMessageW(Some(parent),search_ui::WIDTH_CHANGED,WPARAM(h.iItem as usize),LPARAM(width as isize))};}
        }
    }
    let shortcut_page=unsafe{GetDlgItem(Some(parent),10)}.is_ok_and(|body|unsafe{GetWindowLongW(body,GWL_STYLE)}as u32&WS_TABSTOP.0!=0)
        &&unsafe{GetDlgItem(Some(parent),11)}.is_err();
    let info=shortcut_page&&unsafe{GetDlgCtrlID(hwnd)}==10;
    if info&&msg==WM_VSCROLL{let _=unsafe{SendMessageW(parent,WM_APPPLUS_SCROLL,Some(WPARAM(wp.0&0xffff)),None)};return LRESULT(0);}
    if shortcut_page&&msg==WM_MOUSEWHEEL{let delta=((wp.0>>16)as u16)as i16;let _=unsafe{SendMessageW(parent,WM_APPPLUS_SCROLL,None,Some(LPARAM(delta as isize)))};return LRESULT(0);}
    if !unsafe{GetPropW(hwnd,w!("ZSDesk.ImeActive"))}.0.is_null(){return unsafe{DefSubclassProc(hwnd,msg,wp,lp)};}
    if msg==WM_KEYDOWN{
        if wp.0==VK_ESCAPE.0 as usize{unsafe{PostMessageW(Some(parent),WM_CLOSE,WPARAM(0),LPARAM(0)).ok();}return LRESULT(0);}
        if wp.0==VK_RETURN.0 as usize&&(matches!(unsafe{GetDlgCtrlID(hwnd)},12|13|14) || search_buttons::owns(unsafe{GetDlgCtrlID(hwnd)})){let _=unsafe{PostMessageW(Some(parent),WM_COMMAND,WPARAM(GetDlgCtrlID(hwnd)as usize),LPARAM(hwnd.0 as isize))};return LRESULT(0);}
        if wp.0==VK_RETURN.0 as usize&&matches!(unsafe{GetDlgCtrlID(hwnd)},10|11)&&unsafe{GetDlgItem(Some(parent),11)}.is_ok(){unsafe{PostMessageW(Some(parent),WM_APPPLUS_OPEN,WPARAM((GetKeyState(VK_CONTROL.0 as i32)<0)as usize),LPARAM(0)).ok();}return LRESULT(0);}
        if shortcut_page&&[VK_DOWN.0 as usize,VK_UP.0 as usize,VK_NEXT.0 as usize,VK_PRIOR.0 as usize,VK_HOME.0 as usize,VK_END.0 as usize].contains(&wp.0){
            let code=match wp.0 as u16{key if key==VK_UP.0=>0,key if key==VK_DOWN.0=>1,key if key==VK_PRIOR.0=>2,key if key==VK_NEXT.0=>3,key if key==VK_HOME.0=>6,_=>7};
            let _=unsafe{SendMessageW(parent,WM_APPPLUS_SCROLL,Some(WPARAM(code)),None)};return LRESULT(0);
        }
        if let Ok(list)=unsafe{GetDlgItem(Some(parent),11)}{
            let ctrl=unsafe{GetKeyState(VK_CONTROL.0 as i32)}<0;
            if ctrl && wp.0==b'L' as usize{if let Ok(edit)=unsafe{GetDlgItem(Some(parent),10)}{unsafe{let _=SetFocus(Some(edit));SendMessageW(edit,EM_SETSEL,Some(WPARAM(0)),Some(LPARAM(-1)));}}return LRESULT(0);}
            if ctrl && matches!(wp.0,0x21|0x22){let id=if wp.0==0x21{16}else{17};let _=unsafe{PostMessageW(Some(parent),WM_COMMAND,WPARAM(id),LPARAM(0))};return LRESULT(0);}
            if hwnd==list && ctrl && wp.0==b'A' as usize{report_list::set_selection(list,true);return LRESULT(0);}
            if hwnd==list && ctrl && wp.0==b'C' as usize{let _=unsafe{PostMessageW(Some(parent),search_ui::COPY_PATH,WPARAM((GetKeyState(VK_SHIFT.0 as i32)<0)as usize),LPARAM(0))};return LRESULT(0);}
            if child_id==10 && !ctrl && matches!(wp.0,0x26|0x28){let step=if wp.0==0x26{-1}else{1};
                let _=unsafe{PostMessageW(Some(parent),search_ui::MOVE_SELECTION,WPARAM(0),LPARAM(step))};return LRESULT(0);}
        }
        if wp.0==VK_TAB.0 as usize{if let Ok(next)=unsafe{GetNextDlgTabItem(parent,Some(hwnd),GetKeyState(VK_SHIFT.0 as i32)<0)}{let _=unsafe{SetFocus(Some(next))};}return LRESULT(0);}
    }
    unsafe{DefSubclassProc(hwnd,msg,wp,lp)}
}
