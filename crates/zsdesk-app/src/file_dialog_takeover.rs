//! Routes compatible Open dialogs into the existing ZSDesk explorer window.
//! The original caller still performs its own validation and receives results.
use std::{collections::{HashSet,HashMap},path::{Path,PathBuf},sync::{Arc,atomic::{AtomicBool,Ordering},mpsc},thread::{self,JoinHandle},time::{Duration,Instant}};
use anyhow::{Context,Result,ensure};
use windows::{core::{w,BOOL,Interface,PCWSTR},Win32::{Foundation::{HWND,LPARAM,WPARAM},System::{Com::{CoCreateInstance,CoInitializeEx,CoUninitialize,CLSCTX_INPROC_SERVER,COINIT_MULTITHREADED},Variant::VARIANT},UI::{Accessibility::*,Controls::*,Input::KeyboardAndMouse::IsWindowEnabled,WindowsAndMessaging::*}}};
use zsdesk_core::model::explorer::ShellLocation;
use crate::window::picker::{Event,FileType,NativeReply,Options,Outcome,SelectionKind};
pub(crate) mod guard;
static DIALOG_BUSY:AtomicBool=AtomicBool::new(false);
pub(crate) fn has_active_dialog()->bool{DIALOG_BUSY.load(Ordering::Acquire)}
mod watcher;
mod capabilities;
#[cfg(test)]#[path="file_dialog_takeover/native_tests.rs"]mod native_tests;
fn trace(message:impl AsRef<str>){
    if let Some(path)=std::env::var_os("ZSDESK_DIALOG_TRACE"){
        use std::io::Write;
        if let Ok(mut file)=std::fs::OpenOptions::new().create(true).append(true).open(path){let _=writeln!(file,"{:?} {}",std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()%100000,message.as_ref());}
    }
}
fn wide(value:&str)->Vec<u16>{value.encode_utf16().chain(Some(0)).collect()}
fn class(window:HWND)->String{let mut value=[0u16;128];let n=unsafe{GetClassNameW(window,&mut value)}.max(0)as usize;String::from_utf16_lossy(&value[..n])}
fn send(window:HWND,message:u32,wp:usize,lp:isize)->Option<usize>{let mut result=0;(unsafe{SendMessageTimeoutW(window,message,WPARAM(wp),LPARAM(lp),SMTO_ABORTIFHUNG|SMTO_BLOCK,250,Some(&mut result))}.0!=0).then_some(result)}
fn text(window:HWND)->Option<String>{let mut value=vec![0u16;32768];let n=send(window,WM_GETTEXT,value.len(),value.as_mut_ptr()as isize)?;Some(String::from_utf16_lossy(&value[..n.min(value.len()-1)]))}
#[derive(Default)]struct Parts{name:HWND,types:HWND,address:HWND,shell:bool,native:bool,folder_label:bool}

fn dialog_automation() -> windows::core::Result<IUIAutomation> {
    let automation: IUIAutomation2 =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }?;
    unsafe {
        automation.SetConnectionTimeout(500)?;
        automation.SetTransactionTimeout(500)?;
    }
    automation.cast()
}
// Child visibility is meaningful before the top-level dialog is first shown.
// Do not mistake a hidden file-type control for a folder picker (or vice versa).
fn control_visible(mut window:HWND)->bool{
    if window.0.is_null(){return false;}
    let root=unsafe{GetAncestor(window,GA_ROOT)};
    for _ in 0..32{
        if window.0.is_null(){return false;}
        // Common dialogs can contain hidden child dialogs. Only the actual
        // top-level window may be ignored during pre-show recognition.
        if window==root{return class(root)=="#32770";}
        if unsafe{GetWindowLongPtrW(window,GWL_STYLE)}as u32&WS_VISIBLE.0==0{return false;}
        window=unsafe{GetParent(window)}.unwrap_or_default();
    }false
}
fn control_label(value:&str)->String{
    let value=value.replace('&',"");let mut value=value.trim().trim_end_matches([':', '：']).trim();
    // Native dialogs can append a localized accelerator, e.g. 上传(&U).
    // It is presentation, not part of the caller's selection contract.
    if let Some((prefix,suffix))=value.rsplit_once('('){
        if let Some(key)=suffix.strip_suffix(')'){
            if key.len()==1&&key.as_bytes()[0].is_ascii_alphanumeric(){value=prefix.trim_end();}
        }
    }
    value.to_lowercase()
}
fn directory_label(value:&str)->bool{matches!(control_label(value).as_str(),"文件夹"|"目录"|"folder"|"directory")}
fn folder_title(value:&str)->bool{matches!(control_label(value).as_str(),"选择文件夹"|"选择目录"|"select folder"|"choose folder"|"select directory"|"choose directory")}
fn parts(dialog:HWND)->Parts{
    unsafe extern "system" fn visit(window:HWND,p:LPARAM)->BOOL{let value=unsafe{&mut*(p.0 as*mut Parts)};let kind=class(window);let id=unsafe{GetDlgCtrlID(window)};
        // Common dialogs use either cmb13 (1148) or edt1 (1152). Folder
        // pickers expose the standalone edt1 instead of the file-name combo.
        if [1148,1152].contains(&id)&&kind=="Edit"{
            if value.name.0.is_null()||class(value.name)!="Edit"||control_visible(window){value.name=window;}
        }else if id==1148&&value.name.0.is_null()&&kind=="ComboBox"{value.name=window;}
        if id==1136&&kind=="ComboBox"{value.types=window;}if id==1001&&kind=="ToolbarWindow32"{value.address=window;}
        if id==1090&&kind=="Static"&&control_visible(window)&&text(window).is_some_and(|value|directory_label(&value)){value.folder_label=true;}
        if kind=="DUIViewWndClassName"{value.native=true;}
        if kind=="SHELLDLL_DefView"{value.shell=true;}true.into()}
    let mut value=Parts::default();let _=unsafe{EnumChildWindows(Some(dialog),Some(visit),LPARAM(&mut value as*mut _ as isize))};value
}
fn open_label(value:&str)->bool{let value=control_label(value);
    if value.contains("文件夹")||value.contains("folder"){return false;}
    value.starts_with("打开")||value.starts_with("open")||value.starts_with("选择文件")||value.starts_with("select file")
        ||value.starts_with("choose file")||value.starts_with("browse")||value.starts_with("attach")}
fn qq_upload_signature(native:bool,title:Option<&str>,accept:&str)->bool{
    native&&control_label(accept)=="确认"&&title.is_some_and(|title|control_label(title)=="请选择")
}
fn selection_kind(accept:&str,file_controls:bool,folder_field:bool)->Option<SelectionKind>{
    let accept=control_label(accept);
    if accept.is_empty()||accept.starts_with("保存")||accept.starts_with("另存")||accept.starts_with("save")
        ||matches!(accept.as_str(),"取消"|"cancel"|"替换"|"replace"){return None;}
    let folder=accept.starts_with("选择文件夹")||accept.starts_with("选择此文件夹")||accept.starts_with("选择目录")
        ||accept.starts_with("select folder")||accept.starts_with("choose folder")||accept.starts_with("select directory")||accept.starts_with("choose directory");
    let upload=accept=="上传"||accept=="upload";
    // The associated folder field is the explicit directory contract. The
    // caller may independently name its acceptance button Upload, Open or OK.
    // Conflicting directory/file evidence must leave the native dialog intact.
    if folder||folder_field{return (!file_controls).then_some(SelectionKind::Folders);}
    let confirm=matches!(accept.as_str(),"确定"|"ok"|"确认"|"confirm");
    if file_controls&&(open_label(&accept)||upload||confirm){return Some(SelectionKind::Files);}
    None
}
fn folder_field_label(automation:&IUIAutomation,name:HWND)->bool{
    let Ok(element)=(unsafe{automation.ElementFromHandle(name)})else{return false;};
    if unsafe{element.CurrentName()}.is_ok_and(|name|directory_label(&name.to_string())){return true;}
    unsafe{element.CurrentLabeledBy()}.and_then(|label|unsafe{label.CurrentName()}).is_ok_and(|name|directory_label(&name.to_string()))
}
fn dialog_kind(dialog:HWND,parts:&Parts,automation:Option<&IUIAutomation>)->Option<SelectionKind>{
    let accept=unsafe{GetDlgItem(Some(dialog),1)}.ok().and_then(text)?;
    if control_visible(parts.types)&&qq_upload_signature(parts.native,text(dialog).as_deref(),&accept){
        return Some(SelectionKind::Files);
    }
    // IFileOpenDialog omits the type combo when the caller has no filters.
    // Its filename combo still distinguishes it from the folder edit (1152).
    let file_controls = control_visible(parts.types)
        || (parts.native && control_visible(parts.name) && unsafe { GetDlgCtrlID(parts.name) } == 1148);
    let folder_field=parts.folder_label||text(dialog).is_some_and(|title|folder_title(&title))
        ||(!file_controls&&automation.is_some_and(|automation|folder_field_label(automation,parts.name)));
    selection_kind(&accept,file_controls,folder_field)
}

fn shell_item_name(item: &windows::Win32::UI::Shell::IShellItem, kind: windows::Win32::UI::Shell::SIGDN) -> Option<String> {
    let raw = unsafe { item.GetDisplayName(kind) }.ok()?;
    let result=unsafe{raw.to_string()}.ok();
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(raw.0.cast())); }
    result.filter(|name|!name.trim().is_empty())
}

fn known_folder_item(id: &windows::core::GUID) -> Option<windows::Win32::UI::Shell::IShellItem> {
    use windows::Win32::UI::Shell::{SHGetKnownFolderItem, KF_FLAG_DONT_VERIFY};
    unsafe { SHGetKnownFolderItem(id, KF_FLAG_DONT_VERIFY, None) }.ok()
}

fn profile_display_name()->Option<String>{
    use windows::Win32::UI::Shell::{FOLDERID_UsersFiles, SIGDN_NORMALDISPLAY};
    shell_item_name(&known_folder_item(&FOLDERID_UsersFiles)?, SIGDN_NORMALDISPLAY)
}

fn known_folder_path(label: &str) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{
        FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos,
        SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORADDRESSBAR,
    };
    if profile_display_name().is_some_and(|name| name.eq_ignore_ascii_case(label)) {
        return dirs::home_dir();
    }
    // The address toolbar uses localized captions for known folders. Resolve them
    // through the Shell so a relocated Documents or Downloads keeps its real path.
    [FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Videos]
        .iter()
        .filter_map(known_folder_item)
        .find_map(|item| {
            [SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORADDRESSBAR]
                .into_iter()
                .any(|kind| shell_item_name(&item, kind).is_some_and(|name| name.eq_ignore_ascii_case(label)))
                .then(|| shell_item_name(&item, SIGDN_FILESYSPATH).map(PathBuf::from))
                .flatten()
        })
}

fn initial_location(value:&str)->Option<ShellLocation>{
    let value=value.split_once(": ").or_else(||value.split_once('：')).map_or(value,|(_,value)|value).trim();
    if value.is_empty(){return None;}
    if Path::new(value).is_absolute(){return Some(ShellLocation::Path(value.into()));}
    match value.to_lowercase().as_str(){"桌面"|"desktop"=>zsdesk_windows::desktop::user_desktop().map(ShellLocation::Path),"此电脑"|"this pc"=>Some(ShellLocation::ThisPc),
        "主文件夹"|"home"=>Some(ShellLocation::Shell{pidl:None,parsing_name:"shell:HomeFolder".into(),title:zsdesk_core::i18n::text("主文件夹").into()}),
        _=>known_folder_path(value).map(ShellLocation::Path)}
}
fn pattern(label:&str)->String{
    let value=label.replace('（',"(").replace('）',")");
    value.split('(').skip(1).filter_map(|part|part.split(')').next()).filter(|part|part.contains('*')||part.contains('?'))
        .last().filter(|part|part.len()<=512).map(str::trim).unwrap_or("*").to_string()
}
fn types(window:HWND)->(Vec<FileType>,usize){
    let count=send(window,CB_GETCOUNT,0,0).filter(|count|*count<=64).unwrap_or(0);let mut result=Vec::new();
    for index in 0..count{let Some(len)=send(window,CB_GETLBTEXTLEN,index,0).filter(|len|*len<4096)else{continue;};let mut value=vec![0u16;len+1];
        if send(window,CB_GETLBTEXT,index,value.as_mut_ptr()as isize).is_none(){continue;}let label=String::from_utf16_lossy(&value[..len]);result.push(FileType{pattern:pattern(&label),label});}
    if result.is_empty(){result.push(FileType{label:"所有文件 (*.*)".into(),pattern:"*".into()});}
    let index=send(window,CB_GETCURSEL,0,0).unwrap_or(0).min(result.len()-1);(result,index)
}
fn multiple(automation:&IUIAutomation,dialog:HWND)->Option<bool>{
    let root=unsafe{automation.ElementFromHandle(dialog)}.ok()?;
    let list=unsafe{automation.CreatePropertyCondition(UIA_ControlTypePropertyId,&VARIANT::from(UIA_ListControlTypeId.0))}.ok()?;
    let grid=unsafe{automation.CreatePropertyCondition(UIA_ControlTypePropertyId,&VARIANT::from(UIA_DataGridControlTypeId.0))}.ok()?;
    let condition=unsafe{automation.CreateOrCondition(&list,&grid)}.ok()?;
    let lists=unsafe{root.FindAll(TreeScope_Descendants,&condition)}.ok()?;
    for index in 0..unsafe{lists.Length()}.ok()?.min(32){let item=unsafe{lists.GetElement(index)}.ok()?;
        if let Ok(selection)=unsafe{item.GetCurrentPatternAs::<IUIAutomationSelectionPattern>(UIA_SelectionPatternId)}{return unsafe{selection.CurrentCanSelectMultiple()}.ok().map(|value|value.as_bool());}}
    None
}
#[derive(Clone,PartialEq)]
struct Contract{kind:SelectionKind,name:isize,types:isize,multiple:bool,accept:String,initial:ShellLocation}
#[derive(Default)]
struct StableContract {
    observed:Option<(Contract,Instant)>,
    last_probe:Option<Instant>,
    location: Option<(String, Option<ShellLocation>)>,
    first_probe:Option<Instant>,
    unrecognized_since:Option<Instant>,
}
/// A caller's first dialog often loads UI Automation while the shell view is
/// already present. An unreadable action tree is transient during that time;
/// preserving the native dialog on the first failed read made the first open
/// in every process fall back, so users had to open the dialog twice.
const INSPECTION_GRACE:Duration=Duration::from_millis(2500);
/// A masked dialog whose loaded controls never match a supported contract is
/// released promptly instead of staying invisible until the watcher expires.
const UNRECOGNIZED_RELEASE:Duration=Duration::from_millis(1500);
fn inspection_retry(reason:capabilities::Preservation,first_probe:Instant,now:Instant)->bool{
    reason==capabilities::Preservation::InspectionUnavailable&&now.saturating_duration_since(first_probe)<INSPECTION_GRACE
}
impl StableContract{
    fn initial_location(&mut self, address: HWND) -> Option<ShellLocation> {
        let breadcrumb = text(address)?;
        if let Some((previous, location)) = &self.location {
            if previous == &breadcrumb { return location.clone(); }
        }
        let location = initial_location(&breadcrumb);
        self.location = Some((breadcrumb, location.clone()));
        location
    }

    fn observe(&mut self,value:Contract,now:Instant)->bool{
        if self.observed.as_ref().is_none_or(|(previous,_)|previous!=&value){self.observed=Some((value,now));return false;}
        self.observed.as_ref().is_some_and(|(_,since)|now.saturating_duration_since(*since)>=Duration::from_millis(150))
    }
    fn reset(&mut self){self.observed=None;}
}
struct Session{source:guard::Identity,name:HWND,types:HWND,kind:SelectionKind,multiple:bool,accept:String,token:u64,picker:Option<isize>,guard:Option<guard::Guard>,early:Option<watcher::Claim>,worker:Option<JoinHandle<()>>,fallback:bool}
struct PendingReturn{outcome:Outcome,started:Instant,reported_wait:bool,folder_navigation:Option<PathBuf>}
fn same_folder(location:Option<zsdesk_core::model::explorer::ShellLocation>,path:&Path)->bool{
    location.and_then(|location|location.as_path().map(Path::to_path_buf)).is_some_and(|folder|crate::explorer_forwarder::same_path(&folder,path))
}
fn folder_navigation_pending(kind:SelectionKind,outcome:&Outcome,location:Option<zsdesk_core::model::explorer::ShellLocation>)->Option<PathBuf>{
    if !kind.folders()||location.is_none(){return None;}
    let Outcome::Selected{paths,..}=outcome else{return None;};
    (paths.len()==1&&!same_folder(location,&paths[0])).then(||paths[0].clone())
}
fn folder_navigation_ready(target:&Path,location:Option<zsdesk_core::model::explorer::ShellLocation>,name:&str)->bool{
    let name=name.trim().trim_matches('"');
    same_folder(location,target)&&(name.is_empty()||target.file_name().is_some_and(|leaf|name==leaf.to_string_lossy()))
}
fn native_choice(source:HWND,id:i32)->Result<()>{
    let button=unsafe{GetDlgItem(Some(source),id)}.context("原窗口的确认或取消按钮不可用")?;
    // A real BN_CLICKED notification carries the originating button HWND.
    // lParam=0 is a menu command and can follow a different caller path.
    unsafe{PostMessageW(Some(source),WM_COMMAND,WPARAM(id as usize),LPARAM(button.0 as isize))}?;Ok(())
}
impl Session{
    fn restore(&mut self){self.guard.take();self.early.take();}
    fn picker_alive(&self)->bool{self.picker.is_some_and(|window|unsafe{GetPropW(HWND(window as*mut _),crate::window::picker::MARKER)}.0 as usize==self.token as usize)}
    fn close_picker(&mut self){self.restore();self.fallback=true;if let Some(window)=self.picker{let _=crate::window::picker::native_reply(window,self.token,NativeReply::Fallback);}}
    fn poll(&mut self,enabled:bool){
        if !enabled||!self.source.matches(){self.close_picker();return;}
        if self.early.as_ref().is_some_and(|claim|!claim.active()){self.close_picker();return;}
        if self.guard.as_mut().is_some_and(guard::Guard::exited){
            // The picker can close before its STA has finished COM teardown.
            // Its eventual Selected result must still reach the caller.
            if self.picker_alive(){self.close_picker();}else{self.restore();}
        }
    }
    fn finish(&mut self,outcome:Outcome)->Result<()>{
        if self.fallback||!self.source.matches(){self.restore();return Ok(());}
        match outcome{
            Outcome::Cancelled=>{native_choice(self.source.hwnd(),2)?;},
            Outcome::Selected{paths,filter}=>{
                crate::window::picker::validate_paths(&paths,self.multiple,self.kind).map_err(anyhow::Error::msg)?;
                let actual=parts(self.source.hwnd());let accept=unsafe{GetDlgItem(Some(self.source.hwnd()),1)}.ok().and_then(text);
                ensure!(actual.name==self.name&&accept.as_deref()==Some(self.accept.as_str()),"文件选择窗口已改变");
                let automation=dialog_automation().context("无法确认原窗口的选择模式")?;
                ensure!(dialog_kind(self.source.hwnd(),&actual,Some(&automation))==Some(self.kind),"原窗口的文件或文件夹选择模式已改变");
                if !self.types.0.is_null()&&self.types==actual.types{
                    send(self.types,CB_SETCURSEL,filter,0).context("文件类型切换失败")?;
                    let owner=unsafe{GetParent(self.types)}.context("文件类型控件父窗口不可用")?;
                    send(owner,WM_COMMAND,1136|((CBN_SELCHANGE as usize)<<16),self.types.0 as isize).context("文件类型通知失败")?;
                    send(owner,WM_COMMAND,1136|((CBN_SELENDOK as usize)<<16),self.types.0 as isize).context("文件类型确认失败")?;
                    send(owner,WM_COMMAND,1136|((CBN_CLOSEUP as usize)<<16),self.types.0 as isize).context("文件类型收尾失败")?;
                    #[cfg(test)]eprintln!("filter owner={} control_id={} selected={:?}",class(owner),unsafe{GetDlgCtrlID(self.types)},send(self.types,CB_GETCURSEL,0,0));
                }
                let current_folder=self.kind.folders()&&paths.len()==1&&same_folder(text(actual.address).and_then(|value|initial_location(&value)),&paths[0]);
                let value=if current_folder{String::new()}else{paths.iter().map(|path|format!("\"{}\"",path.to_string_lossy())).collect::<Vec<_>>().join(" ")};let value=wide(&value);
                ensure!(send(self.name,WM_SETTEXT,0,value.as_ptr()as isize).is_some_and(|result|result!=0),"文件选择结果未能返回");
                // Only the caller's Open command can validate and accept paths.
                native_choice(self.source.hwnd(),1)?;
            },
        }Ok(())
    }
}
impl Drop for Session{fn drop(&mut self){self.restore();if self.worker.as_ref().is_some_and(JoinHandle::is_finished){if let Some(worker)=self.worker.take(){let _=worker.join();}}}}
pub struct Bridge{stop:Arc<AtomicBool>,worker:Option<JoinHandle<()>>}
impl Bridge{
    pub fn start(profile:&Path)->Result<Option<Self>>{
        let profile=profile.to_path_buf();let stop=Arc::new(AtomicBool::new(false));let signal=stop.clone();
        let worker=thread::Builder::new().name("zsdesk-file-dialogs".into()).spawn(move||{let _=run(&profile,&signal);})?;
        Ok(Some(Self{stop,worker:Some(worker)}))
    }
}
impl Drop for Bridge{fn drop(&mut self){self.stop.store(true,Ordering::Release);if self.worker.as_ref().is_some_and(JoinHandle::is_finished){if let Some(worker)=self.worker.take(){let _=worker.join();}}}}
fn run(profile:&Path,stop:&AtomicBool)->Result<()>{
    use windows::Win32::{Foundation::{CloseHandle,GetLastError,ERROR_ALREADY_EXISTS},System::Threading::CreateMutexW};
    let mutex=unsafe{CreateMutexW(None,false,w!("Local\\ZSDesk.CommonFilePicker"))}?;let existing=unsafe{GetLastError()}==ERROR_ALREADY_EXISTS;
    struct Owned(windows::Win32::Foundation::HANDLE);impl Drop for Owned{fn drop(&mut self){let _=unsafe{CloseHandle(self.0)};}}let _owned=Owned(mutex);if existing{return Ok(());}
    unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.ok()?;struct Apartment;impl Drop for Apartment{fn drop(&mut self){unsafe{CoUninitialize();}}}let _apartment=Apartment;
    struct ActiveDialogs;impl Drop for ActiveDialogs{fn drop(&mut self){DIALOG_BUSY.store(false,std::sync::atomic::Ordering::Release);}}let _busy=ActiveDialogs;
    let mut automation:Option<IUIAutomation>=None;
    let(tx,rx)=mpsc::channel();let mut sessions=Vec::<Session>::new();let mut preparing=Vec::<watcher::Claim>::new();let mut contracts=HashMap::<u64,StableContract>::new();
    let mut watcher:Option<watcher::Connection>=None;let mut enabled=false;let mut returning=HashMap::<u64,PendingReturn>::new();
    let mut refresh=Instant::now()-Duration::from_secs(3);let mut last_error=None::<String>;let mut previous=String::new();let mut completed=0u64;
    let mut last_kind=None::<&'static str>;let mut last_confirmation=None::<&'static str>;
    let mut preserved_native=0u64;let mut last_preservation=None::<&'static str>;let mut last_candidate=None::<watcher::Signature>;
    while !stop.load(Ordering::Acquire){
        if refresh.elapsed()>=Duration::from_secs(1){
            enabled=crate::storage::load_or_default(profile).is_ok_and(|session|session.ui.file_dialog_takeover);refresh=Instant::now();
            if watcher.as_mut().is_some_and(watcher::Connection::exited){watcher.take();preparing.clear();}
            if enabled&&watcher.is_none(){match watcher::Connection::spawn(){Ok(value)=>watcher=Some(value),Err(error)=>last_error=Some(error.to_string())}}
            if let Some(watcher)=&watcher{let _=watcher.enable(enabled);let _=watcher.heartbeat();}
            if enabled&&automation.is_none(){match dialog_automation(){Ok(value)=>automation=Some(value),Err(error)=>last_error=Some(error.to_string())}}
            if !enabled{automation=None;preparing.clear();contracts.clear();last_candidate=None;}
        }
        for event in rx.try_iter(){match event{
            Event::Ready{token,window}=>if let Some(session)=sessions.iter_mut().find(|session|session.token==token){
                trace(format!("TRACE ready token={token}"));
                session.picker=Some(window);
                if enabled&&session.source.matches()&&session.early.as_ref().is_none_or(watcher::Claim::active){
                    let dialog = session.source.hwnd();
                    let part = parts(dialog);
                    if part.name != session.name || dialog_kind(dialog, &part, automation.as_ref()) != Some(session.kind) {
                        session.close_picker();
                        continue;
                    }
                    match capabilities::inspect(dialog,&part,session.kind,automation.as_ref()){
                        // The contract was fully inspected before the picker
                        // started. A momentarily unreadable tree is not a new
                        // caller contract; only definite extra actions are.
                        Err(capabilities::Preservation::InspectionUnavailable)=>{trace(format!("TRACE ready-inspection-unavailable token={token}"));}
                        Err(reason)=>{session.close_picker();preserved_native+=1;last_preservation=Some(reason.key());last_kind=Some("native");last_confirmation=None;continue;}
                        Ok(true)=>{if !crate::window::picker::native_reply(window,token,NativeReply::MobileUpload){session.close_picker();continue;}}
                        Ok(false)=>{}
                    }
                    let before=unsafe{GetForegroundWindow()};
                    let mut previous_pid=0;
                    unsafe{GetWindowThreadProcessId(before,Some(&mut previous_pid));}
                    let result=if let Some(early)=&session.early{early.bind(window)}else{guard::Guard::hide(session.source.clone(),window,token).map(|guard|session.guard=Some(guard))};
                    if let Err(error)=result{last_error=Some(error.to_string());session.close_picker();}
                    else {
                        let foreground=unsafe {GetForegroundWindow()};
                        let mut pid=0;
                        unsafe {GetWindowThreadProcessId(foreground,Some(&mut pid));}
                        let shell=unsafe{GetShellWindow()};
                        let released_to_desktop=previous_pid==session.source.pid && (!shell.is_invalid() && foreground==shell);
                        if pid==session.source.pid || released_to_desktop || foreground.0.is_null() {
                            let _=unsafe {SetForegroundWindow(HWND(window as *mut _))};
                        }
                    }
                }else{session.close_picker();}
            },
            Event::UseOriginal{token}=>if let Some(session)=sessions.iter_mut().find(|session|session.token==token){
                if !returning.contains_key(&token) && !session.fallback{
                    session.close_picker();last_kind=Some("native");last_preservation=Some("user-requested-native");
                }
            },
            Event::Submit{token,outcome}=>if let Some(session)=sessions.iter_mut().find(|session|session.token==token){
                if session.fallback||!session.source.matches(){continue;}
                if returning.contains_key(&token)&&!matches!(outcome,Outcome::Cancelled){continue;}
                let native=parts(session.source.hwnd());let folder_navigation=folder_navigation_pending(session.kind,&outcome,text(native.address).and_then(|value|initial_location(&value)));
                match session.finish(outcome.clone()){
                    Ok(())=>{last_confirmation=Some("pending");returning.insert(token,PendingReturn{outcome,started:Instant::now(),reported_wait:false,folder_navigation});},
                    Err(error)=>{last_confirmation=Some("rejected");last_error=Some(format!("选择结果回传失败：{error:#}"));if let Some(window)=session.picker{let reply=if returning.contains_key(&token){NativeReply::Waiting}else{NativeReply::Rejected};let _=crate::window::picker::native_reply(window,token,reply);}},
                }
            },
            Event::Finished{token,result}=>if let Some(index)=sessions.iter().position(|session|session.token==token){let mut session=sessions.remove(index);
                returning.remove(&token);session.restore();if let Err(error)=result{last_error=Some(error);}
            },
        }}
        let mut index=0;
        while index<sessions.len(){
            let session=&mut sessions[index];let token=session.token;
            if let Some(pending)=returning.get_mut(&token){
                if !session.source.matches(){
                    let reply=if matches!(pending.outcome,Outcome::Cancelled){NativeReply::Cancelled}else{NativeReply::Accepted};
                    if session.picker.is_some_and(|window|crate::window::picker::native_reply(window,token,reply))||!session.picker_alive(){
                        last_confirmation=Some(if matches!(pending.outcome,Outcome::Cancelled){"cancelled"}else{"accepted"});
                        sessions.remove(index);returning.remove(&token);completed+=1;last_error=None;continue;
                    }
                    index+=1;continue;
                }
                if pending.started.elapsed()>=Duration::from_millis(150)&&unsafe{IsWindowEnabled(session.source.hwnd())}.as_bool(){
                    if let Some(target)=pending.folder_navigation.as_ref(){
                        let native=parts(session.source.hwnd());let location=text(native.address).and_then(|value|initial_location(&value));
                        if native.name==session.name&&text(native.name).is_some_and(|name|folder_navigation_ready(target,location,&name)){
                            // Some folder pickers consume a typed absolute path
                            // as navigation first. Confirm the current folder
                            // only after both navigation and text consumption
                            // are observed; never repeat the initial submission.
                            pending.folder_navigation=None;pending.started=Instant::now();
                            let empty=wide("");
                            if send(session.name,WM_SETTEXT,0,empty.as_ptr()as isize).is_some_and(|result|result!=0){
                                if let Err(error)=native_choice(session.source.hwnd(),1){last_error=Some(format!("文件夹确认失败：{error:#}"));}
                            }else{last_error=Some("原程序的文件夹输入状态未能完成确认".into());}
                        }
                    }
                }
                if !pending.reported_wait&&pending.started.elapsed()>=Duration::from_secs(2){
                    last_confirmation=Some("awaiting_caller");
                    pending.reported_wait=true;last_error=Some("原程序尚未确认选择结果，选择窗口保持打开".into());
                    if let Some(window)=session.picker{let _=crate::window::picker::native_reply(window,token,NativeReply::Waiting);}
                }
                if matches!(pending.outcome,Outcome::Cancelled)&&pending.started.elapsed()>=Duration::from_secs(8){
                    last_error=Some("原程序未响应取消，已恢复原选择窗口".into());session.close_picker();
                }
            }
            session.poll(enabled);if session.fallback{returning.remove(&token);}index+=1;
        }
        if let Some(watcher)=&watcher{preparing.extend(watcher.claims());}
        preparing.retain(watcher::Claim::active);
        contracts.retain(|token,_|preparing.iter().any(|claim|claim.token()==*token));
        if enabled&&sessions.len()<4{
            let mut index=0;
            while index<preparing.len()&&sessions.len()<4{
                let source=preparing[index].source();let dialog=source.hwnd();let token=preparing[index].token();
                let entry=contracts.entry(token).or_default();
                if entry.last_probe.is_some_and(|at|at.elapsed()<Duration::from_millis(35)){index+=1;continue;}
                let now=Instant::now();entry.last_probe=Some(now);let first_probe=*entry.first_probe.get_or_insert(now);
                let part=parts(dialog);
                let Some(kind)=(part.shell&&control_visible(part.name))
                    .then(||dialog_kind(dialog,&part,automation.as_ref())).flatten()
                else {
                    entry.reset();
                    if part.shell && control_visible(part.name) {
                        let since = *entry.unrecognized_since.get_or_insert(now);
                        if since.elapsed() >= UNRECOGNIZED_RELEASE {
                            trace(format!("TRACE unrecognized-dialog token={token}"));
                            last_candidate=Some(watcher::signature(dialog,source.pid));
                            contracts.remove(&token);
                            drop(preparing.remove(index));
                            preserved_native += 1;
                            last_preservation = Some("unrecognized-dialog");
                            last_kind = Some("native");
                            last_confirmation = None;
                            continue;
                        }
                    } else {
                        entry.unrecognized_since = None;
                    }
                    index += 1;
                    continue;
                };
                entry.unrecognized_since = None;
                if let Some(initial) = entry.initial_location(part.address) {
                    let Some(multiple) = automation.as_ref().and_then(|automation|multiple(automation,dialog)) else {
                        entry.reset();index+=1;continue;
                    };
                    let accept=unsafe{GetDlgItem(Some(dialog),1)}.ok().and_then(text).unwrap_or_default();
                    let file_types = if !kind.folders() && control_visible(part.types) { part.types } else { HWND::default() };
                    let contract=Contract{kind,name:part.name.0 as isize,types:file_types.0 as isize,multiple,accept:accept.clone(),initial:initial.clone()};
                    // Initialization may briefly expose the default file-mode
                    // controls before applying FOS_PICKFOLDERS. Keep the native
                    // window masked while its complete contract settles.
                    if !entry.observe(contract,Instant::now()){index+=1;continue;}
                    // The confirmation buttons can join the automation tree after the
                    // filename edit and Shell view. Inspect the settled controls.
                    if let Err(reason)=capabilities::inspect(dialog,&part,kind,automation.as_ref()){
                        if inspection_retry(reason,first_probe,Instant::now()) {
                            trace(format!("TRACE inspect-retry token={token}"));
                            index+=1;continue;
                        }
                        contracts.remove(&token);drop(preparing.remove(index));
                        preserved_native+=1;last_preservation=Some(reason.key());last_kind=Some("native");last_confirmation=None;continue;
                    }
                    if !preparing[index].active(){index+=1;continue;}
                    trace(format!("TRACE start-picker token={token}"));
                    contracts.remove(&token);let early=preparing.remove(index);let(types,filter)=types(file_types);
                    let initial_name=if kind.folders(){String::new()}else{text(part.name).filter(|name|!name.contains(['*','?'])).unwrap_or_default()};
                    let owner=unsafe {GetWindow(dialog,GW_OWNER)}.ok().and_then(|window|{
                        let mut pid=0;unsafe{GetWindowThreadProcessId(window,Some(&mut pid));}
                        (pid==source.pid).then_some((window.0 as isize,pid))
                    });
                    let options=Options{owner,token,title:kind.title().into(),initial,multiple,kind,initial_name,types,filter,events:tx.clone()};
                    let config=profile.to_path_buf();let report=tx.clone();
                    let worker=thread::Builder::new().name("zsdesk-picker-window".into()).spawn(move||{
                        let result=std::panic::catch_unwind(||crate::storage::load_or_default(&config).and_then(|session|crate::window::picker::run(session,config,options)))
                            .map_err(|_|"文件选择窗口异常退出".to_owned()).and_then(|result|result.map_err(|error|format!("{error:#}")));
                        let _=report.send(Event::Finished{token,result});
                    })?;
                    last_kind=Some(if kind.folders(){"folder"}else{"file"});last_confirmation=None;
                    sessions.push(Session{source,name:part.name,types:file_types,kind,multiple,accept,token,picker:None,guard:None,early:Some(early),worker:Some(worker),fallback:false});
                }else{trace(format!("TRACE no-initial-location token={token}"));entry.reset();index+=1;}
            }
        }
        DIALOG_BUSY.store(!sessions.is_empty()||!returning.is_empty()||!preparing.is_empty(),std::sync::atomic::Ordering::Release);
        if let Some(watcher)=&watcher{if let Some(signature)=watcher.latest_observation(){last_candidate=Some(signature);}}
        let status=serde_json::json!({"pid":std::process::id(),"enabled":enabled,"active_pickers":sessions.len(),"awaiting_caller":returning.len(),"last_kind":last_kind,"last_confirmation":last_confirmation,"completed":completed,"last_error":last_error,"early_masking":watcher.is_some(),"preserved_native":preserved_native,"last_preservation":last_preservation,"last_candidate":last_candidate}).to_string();
        if status!=previous{let _=crate::quick_search::control::atomic_write(&profile.with_file_name("file-dialog-takeover-status.json"),status.as_bytes());previous=status;}
        thread::sleep(Duration::from_millis(10));
    }
    for session in &mut sessions{session.close_picker();}Ok(())
}

#[cfg(test)]mod tests{
    use super::*;
    #[test]fn profile_breadcrumb_resolves_the_localized_shell_display_name()->Result<()>{
        unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.ok()?;
        struct Apartment;impl Drop for Apartment{fn drop(&mut self){unsafe{CoUninitialize();}}}
        let _apartment=Apartment;
        let label=profile_display_name().context("current user shell folder")?;
        assert_eq!(initial_location(&format!("地址: {label}")),dirs::home_dir().map(zsdesk_core::model::explorer::ShellLocation::Path));
        Ok(())
    }
    #[test]
    fn known_folder_breadcrumbs_resolve_to_their_shell_paths() -> Result<()> {
        use windows::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Downloads, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORADDRESSBAR};
        use zsdesk_core::model::explorer::ShellLocation;
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        struct Apartment;
        impl Drop for Apartment { fn drop(&mut self) { unsafe { CoUninitialize(); } } }
        let _apartment = Apartment;
        let mut checked = false;
        for id in [FOLDERID_Documents, FOLDERID_Downloads] {
            let Some(item) = known_folder_item(&id) else { continue; };
            let expected = shell_item_name(&item, SIGDN_FILESYSPATH).context("known folder path")?;
            for kind in [SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEFORADDRESSBAR] {
                let label = shell_item_name(&item, kind).context("known folder breadcrumb")?;
                assert_eq!(initial_location(&format!("地址: {label}")), Some(ShellLocation::Path(PathBuf::from(&expected))));
                checked = true;
            }
        }
        assert!(checked, "expected at least one configured Windows known folder");
        Ok(())
    }
    #[test]fn folder_followup_requires_confirmed_navigation_and_consumed_input(){
        use zsdesk_core::model::explorer::ShellLocation;
        let target=PathBuf::from(r"E:\selected folder");let selected=Outcome::Selected{paths:vec![target.clone()],filter:0};
        assert_eq!(folder_navigation_pending(SelectionKind::Folders,&selected,Some(ShellLocation::ThisPc)),Some(target.clone()));
        assert!(folder_navigation_pending(SelectionKind::Folders,&selected,Some(ShellLocation::Path(target.clone()))).is_none());
        assert!(folder_navigation_pending(SelectionKind::Files,&selected,Some(ShellLocation::ThisPc)).is_none());
        assert!(!folder_navigation_ready(&target,Some(ShellLocation::ThisPc),""));
        assert!(!folder_navigation_ready(&target,Some(ShellLocation::Path(target.clone())),r#""E:\selected folder""#));
        assert!(folder_navigation_ready(&target,Some(ShellLocation::Path(target.clone())),"selected folder"));
        assert!(folder_navigation_ready(&target,Some(ShellLocation::Path(target.clone())),""));
        assert!(folder_navigation_pending(SelectionKind::Folders,&Outcome::Cancelled,Some(ShellLocation::ThisPc)).is_none());
    }
    #[test]fn exact_folder_picker_titles_preserve_the_directory_contract(){
        for title in ["选择文件夹","Select folder","选择目录","Choose directory"]{
            assert_eq!(selection_kind("Open",false,folder_title(title)),Some(SelectionKind::Folders));
        }
        for title in ["选择文件","选择文件夹中的文件","Select files","Upload"]{assert!(!folder_title(title));}
        assert_eq!(selection_kind("Save",false,folder_title("Select folder")),None);
        assert_eq!(selection_kind("Open",true,folder_title("Select folder")),None);
    }
    #[test]fn folder_mode_must_settle_after_transient_file_controls(){
        let start=Instant::now();let mut observed=StableContract::default();
        let file=Contract{kind:SelectionKind::Files,name:1,types:2,multiple:true,accept:"上传".into(),initial:zsdesk_core::model::explorer::ShellLocation::ThisPc};
        assert!(!observed.observe(file.clone(),start));
        assert!(!observed.observe(file.clone(),start+Duration::from_millis(100)));
        let folder=Contract{kind:SelectionKind::Folders,types:0,multiple:false,..file};
        assert!(!observed.observe(folder.clone(),start+Duration::from_millis(120)));
        assert!(!observed.observe(folder.clone(),start+Duration::from_millis(269)));
        assert!(observed.observe(folder.clone(),start+Duration::from_millis(270)));
        observed.reset();assert!(!observed.observe(folder,start+Duration::from_millis(300)));
    }
    #[test]
    #[ignore="Owned hidden window hierarchy; no input or caller windows"]
    fn native_folder_mode_ignores_a_hidden_nested_dialog()->Result<()>{
        let root=unsafe{CreateWindowExW(WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,w!("#32770"),w!("Nested control visibility fixture"),WS_POPUP,-30000,-30000,200,100,None,None,None,None)}?;
        struct Window(HWND);impl Drop for Window{fn drop(&mut self){let _=unsafe{DestroyWindow(self.0)};}}let _root=Window(root);
        let group=unsafe{CreateWindowExW(WINDOW_EX_STYLE(0),w!("#32770"),None,WS_CHILD,0,0,100,50,Some(root),None,None,None)}?;
        let types=unsafe{CreateWindowExW(WINDOW_EX_STYLE(0),w!("COMBOBOX"),None,WS_CHILD|WS_VISIBLE,0,0,80,20,Some(group),None,None,None)}?;
        assert!(!control_visible(types),"hidden inner dialog exposed a file-type control");
        assert_eq!(selection_kind("上传",control_visible(types),true),Some(SelectionKind::Folders));
        unsafe{let _=ShowWindow(group,SW_SHOWNA);}
        assert!(!unsafe{IsWindowVisible(root)}.as_bool());
        assert!(control_visible(types),"only the top-level pre-show state may be ignored");
        unsafe{let _=ShowWindow(types,SW_HIDE);}
        assert!(!control_visible(types));Ok(())
    }
    #[test]fn first_dialog_inspection_failures_are_retried_before_preserving_native(){
        use capabilities::Preservation;let start=Instant::now();
        assert!(inspection_retry(Preservation::InspectionUnavailable,start,start+Duration::from_millis(300)));
        assert!(!inspection_retry(Preservation::InspectionUnavailable,start,start+INSPECTION_GRACE));
        for reason in [Preservation::MixedSelection,Preservation::AdditionalSelectionAction,Preservation::ConfirmationDropdown]{
            assert!(!inspection_retry(reason,start,start),"definite caller contracts must never be retried into a takeover");
        }
    }
    #[test]fn only_file_open_actions_are_admitted(){for value in ["打开(&O)","Open","选择文件","Choose file","Browse...","Attach"]{assert!(open_label(value));}for value in ["保存(&S)","Save","确定","Confirm","Cancel","选择文件夹","Select Folder"]{assert!(!open_label(value));}}
    #[test]fn confirm_actions_require_a_native_file_list_contract(){
        assert!(qq_upload_signature(true,Some("请选择"),"确认"));
        assert!(!qq_upload_signature(false,Some("请选择"),"确认"));
        assert!(!qq_upload_signature(true,Some("选择文件夹"),"确认"));
        assert!(!qq_upload_signature(true,Some("请选择"),"打开(&O)"));
        assert_eq!(selection_kind("确认",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("Confirm",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("确认",false,false),None);
    }
    #[test]fn folder_selection_requires_an_explicit_folder_contract(){
        for label in ["选择文件夹","选择此文件夹","Select Folder","Choose directory"]{
            assert_eq!(selection_kind(label,false,false),Some(SelectionKind::Folders));assert_eq!(selection_kind(label,true,false),None);
        }
        for label in ["Upload","上传","上传(&U)","Upload (&U)","打开(&O)","Open","确定","OK","确认","Confirm","Choose file","Browse...","Attach","添加到项目"]{
            assert_eq!(selection_kind(label,false,true),Some(SelectionKind::Folders),"{label}");
            assert_eq!(selection_kind(label,true,true),None,"conflicting folder and file controls: {label}");
        }
        assert_eq!(selection_kind("Upload",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("上传(&U)",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("打开(&O)",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("确定",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("OK",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("Choose files",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("Browse...",true,false),Some(SelectionKind::Files));
        assert_eq!(selection_kind("确定",false,false),None);
        assert_eq!(selection_kind("OK",true,true),None);
        for label in ["保存(&S)","Save","Save As","替换","Cancel",""]{for types in [false,true]{assert_eq!(selection_kind(label,types,true),None);}}
        for label in ["Upload","Open","确定","OK"]{assert_eq!(selection_kind(label,false,false),None);}
        for label in ["文件夹：","目录:","Folder:","&Folder:","文件夹(&F)："]{assert!(directory_label(label));}
        for label in ["文件名：","File name:","选择文件夹上传"]{assert!(!directory_label(label));}
    }
    #[test]fn filter_labels_preserve_masks_and_default_to_all(){assert_eq!(pattern("文本文件 (*.txt;*.log)"),"*.txt;*.log");assert_eq!(pattern("文档（*.docx）"),"*.docx");assert_eq!(pattern("Files"),"*");}
    #[test]fn initial_location_preserves_unc_and_chinese_paths(){use zsdesk_core::model::explorer::ShellLocation;assert_eq!(initial_location(r"地址: E:\中文 资料"),Some(ShellLocation::Path(r"E:\中文 资料".into())));assert_eq!(initial_location(r"Address: \\server\share"),Some(ShellLocation::Path(r"\\server\share".into())));}
}
