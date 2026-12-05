use super::*;
use anyhow::ensure;
use windows::{core::{w,PWSTR},Win32::{Foundation::{WPARAM,LRESULT},Graphics::Gdi::ClientToScreen,System::Ole::{OleInitialize,OleUninitialize}}};
#[path="native_theme_test_context.rs"]mod native_context;

struct Apartment;impl Drop for Apartment{fn drop(&mut self){unsafe{OleUninitialize();}}}
struct Fixture{owner:HWND,list:HWND,_apartment:Apartment}
impl Drop for Fixture{fn drop(&mut self){let _=unsafe{DestroyWindow(self.owner)};}}
fn fixture()->anyhow::Result<Fixture>{fixture_kind(false)}
fn fixture_kind(owner_data:bool)->anyhow::Result<Fixture>{
    unsafe{OleInitialize(None)}?;let apartment=Apartment;
    unsafe{InitCommonControlsEx(&INITCOMMONCONTROLSEX{dwSize:std::mem::size_of::<INITCOMMONCONTROLSEX>()as u32,dwICC:ICC_LISTVIEW_CLASSES})}.ok()?;
    let owner=unsafe{CreateWindowExW(WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,w!("STATIC"),w!("owned list-view hit fixture"),WS_POPUP,
        -30000,-30000,460,300,None,None,None,None)}?;
    let mut value=Fixture{owner,list:HWND::default(),_apartment:apartment};
    value.list=unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),w!("SysListView32"),None,
        WS_CHILD|WS_VISIBLE|WINDOW_STYLE(LVS_REPORT|LVS_SHOWSELALWAYS|if owner_data{LVS_OWNERDATA}else{0}),10,10,420,240,Some(owner),None,None,None)}?;
    unsafe{SendMessageW(value.list,LVM_SETEXTENDEDLISTVIEWSTYLE,Some(WPARAM(LVS_EX_FULLROWSELECT as usize)),Some(LPARAM(LVS_EX_FULLROWSELECT as isize)));}
    for (index,label) in ["Name","Kind"].into_iter().enumerate(){
        let mut text=label.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let column=LVCOLUMNW{mask:LVCF_TEXT|LVCF_WIDTH,cx:190,pszText:PWSTR(text.as_mut_ptr()),..Default::default()};
        ensure!(unsafe{SendMessageW(value.list,LVM_INSERTCOLUMNW,Some(WPARAM(index)),Some(LPARAM((&column as*const LVCOLUMNW)as isize)))}.0>=0,"column insertion failed");
    }
    if owner_data{unsafe{SendMessageW(value.list,LVM_SETITEMCOUNT,Some(WPARAM(3)),None);}}
    else{for (index,label) in ["one.txt","two.txt","three.txt"].into_iter().enumerate(){
        let mut text=label.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let item=LVITEMW{mask:LVIF_TEXT,iItem:index as i32,pszText:PWSTR(text.as_mut_ptr()),..Default::default()};
        ensure!(unsafe{SendMessageW(value.list,LVM_INSERTITEMW,None,Some(LPARAM((&item as*const LVITEMW)as isize)))}.0==index as isize,"item insertion failed");
        let mut detail="Text document".encode_utf16().chain(Some(0)).collect::<Vec<_>>();
        let subitem=LVITEMW{iSubItem:1,pszText:PWSTR(detail.as_mut_ptr()),..Default::default()};
        ensure!(unsafe{SendMessageW(value.list,LVM_SETITEMTEXTW,Some(WPARAM(index)),Some(LPARAM((&subitem as*const LVITEMW)as isize)))}.0!=0,"subitem insertion failed");
    }}
    unsafe{let _=ShowWindow(owner,SW_SHOWNOACTIVATE);}
    Ok(value)
}
fn packed(window:HWND,mut point:POINT)->anyhow::Result<LPARAM>{
    unsafe{ClientToScreen(window,&mut point)}.ok()?;
    Ok(LPARAM(((point.x as u16 as u32)|((point.y as u16 as u32)<<16))as isize))
}
fn row_point(list:HWND,index:usize,x:i32)->anyhow::Result<LPARAM>{
    let mut bounds=RECT{left:LVIR_BOUNDS as i32,..Default::default()};
    ensure!(unsafe{SendMessageW(list,LVM_GETITEMRECT,Some(WPARAM(index)),Some(LPARAM((&mut bounds as*mut RECT)as isize)))}.0!=0,"item bounds unavailable");
    packed(list,POINT{x,y:(bounds.top+bounds.bottom)/2})
}
fn select(list:HWND,index:usize){
    let item=LVITEMW{state:LVIS_SELECTED,stateMask:LVIS_SELECTED,..Default::default()};
    assert_ne!(unsafe{SendMessageW(list,LVM_SETITEMSTATE,Some(WPARAM(index)),Some(LPARAM((&item as*const LVITEMW)as isize)))}.0,0);
}
fn selected(list:HWND)->Vec<usize>{
    (0..3).filter(|index|unsafe{SendMessageW(list,LVM_GETITEMSTATE,Some(WPARAM(*index)),Some(LPARAM(LVIS_SELECTED.0 as isize)))}.0!=0).collect()
}

#[test]
fn msaa_no_hit_is_not_coerced_to_childid_self(){
    assert_eq!(child_hit_id(&VARIANT::from(0i32)),Some(0));
    assert_eq!(child_hit_id(&VARIANT::from(8i32)),Some(8));
    assert_eq!(child_hit_id(&VARIANT::default()),None);
    assert_eq!(child_hit_id(&VARIANT::from(-1i32)),None);
    assert_eq!(child_hit_id(&VARIANT::from(windows::core::BSTR::from("0"))),None);
}

unsafe extern "system" fn unsupported_ids(window:HWND,message:u32,wp:WPARAM,lp:LPARAM,id:usize,_:usize)->LRESULT{
    if matches!(message,LVM_MAPINDEXTOID|LVM_MAPIDTOINDEX){return LRESULT(0);}
    if message==WM_NCDESTROY{let _=unsafe{windows::Win32::UI::Shell::RemoveWindowSubclass(window,Some(unsupported_ids),id)};}
    unsafe{windows::Win32::UI::Shell::DefSubclassProc(window,message,wp,lp)}
}
#[test]
fn unsupported_stable_ids_and_owner_data_keep_the_exact_msaa_row()->anyhow::Result<()>{
    native_context::private_desktop("menu-compat",||{
    for owner_data in [false,true]{
        let fixture=fixture_kind(owner_data)?;
        ensure!(unsafe{windows::Win32::UI::Shell::SetWindowSubclass(fixture.list,Some(unsupported_ids),1,0)}.as_bool(),"ID compatibility fixture hook");
        select(fixture.list,0);
        ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,2,220)?)?==ViewMenuTarget::Selection,"fallback item hit missing");
        ensure!(selected(fixture.list)==[2],"unsupported stable IDs retargeted the clicked file");
        select(fixture.list,0);
        ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,0,35)?)?==ViewMenuTarget::Selection,"fallback selected hit missing");
        ensure!(selected(fixture.list)==[0,2],"fallback lost existing multi-selection");
    }
    Ok(())
    })
}

#[test]
fn classic_list_view_context_hit_selects_exact_row_and_preserves_selected_group()->anyhow::Result<()>{
    use anyhow::Context;
    native_context::private_desktop("menu-selection",||{
    let fixture=fixture().context("create classic list fixture")?;select(fixture.list,0);select(fixture.list,1);
    ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,0,35)?).context("prepare selected first row")?==ViewMenuTarget::Selection,"name hit was not an item");
    ensure!(selected(fixture.list)==[0,1],"right click on a selected row lost multiple selection");
    ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,2,35)?).context("prepare unselected third row")?==ViewMenuTarget::Selection,"new item was not hit");
    ensure!(selected(fixture.list)==[2],"clicked file did not replace an unrelated selection");
    ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,0,220)?).context("prepare first-row report subitem")?==ViewMenuTarget::Selection,"report subitem was not part of its file row");
    ensure!(selected(fixture.list)==[0],"subitem hit selected the wrong row");
    ensure!(prepare(fixture.owner,fixture.list,LPARAM(-1))?==ViewMenuTarget::CurrentSelection,"keyboard menu did not preserve its selection contract");
    ensure!(selected(fixture.list)==[0],"keyboard menu changed the row");
    Ok(())
    })
}

#[test]
fn classic_list_view_background_header_and_edit_controls_are_distinct()->anyhow::Result<()>{
    native_context::private_desktop("menu-hit",||{
    let fixture=fixture()?;select(fixture.list,1);
    let background=packed(fixture.list,POINT{x:400,y:220})?;
    ensure!(prepare(fixture.owner,fixture.owner,background)?==ViewMenuTarget::Background,"empty client area was not background");
    ensure!(selected(fixture.list)==[1],"background classification changed the item selection");
    let header=HWND(unsafe{SendMessageW(fixture.list,LVM_GETHEADER,None,None)}.0 as*mut _);
    ensure!(!header.0.is_null(),"header missing");
    ensure!(classify(fixture.owner,fixture.owner,packed(header,POINT{x:30,y:5})?)==ViewMenuTarget::NativeControl,"header was treated as blank file space");
    let edit=unsafe{CreateWindowExW(WINDOW_EX_STYLE::default(),w!("EDIT"),w!("rename field"),WS_CHILD|WS_VISIBLE,270,100,100,25,Some(fixture.list),None,None,None)}?;
    ensure!(classify(fixture.owner,fixture.owner,packed(edit,POINT{x:10,y:10})?)==ViewMenuTarget::NativeControl,"filename edit was intercepted");
    let outside=packed(fixture.owner,POINT{x:-5,y:-5})?;
    ensure!(classify(fixture.owner,fixture.owner,outside)==ViewMenuTarget::NativeControl,"non-client/outside point became background");
    let mut pid=0;unsafe{GetWindowThreadProcessId(GetForegroundWindow(),Some(&mut pid));}
    ensure!(pid!=std::process::id(),"owned offscreen controls took foreground focus");
    Ok(())
    })
}

#[test]
fn msaa_list_selection_is_independent_of_foreground_focus()->anyhow::Result<()>{
    native_context::private_desktop("menu-no-focus",||{
        use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        let fixture=fixture()?;
        ensure!(unsafe{windows::Win32::UI::Shell::SetWindowSubclass(fixture.list,Some(unsupported_ids),1,0)}.as_bool(),"ID compatibility fixture hook");
        select(fixture.list,0);select(fixture.list,1);
        let focus=unsafe{GetFocus()};
        ensure!(focus!=fixture.list,"fixture already owns keyboard focus");
        select_list_accessible(fixture.list,2)?;
        ensure!(selected(fixture.list)==[2],"MSAA selection requires unavailable foreground focus");
        ensure!(unsafe{GetFocus()}==focus,"selection unexpectedly changed keyboard focus");
        select_list_accessible(fixture.list,0)?;
        ensure!(selected(fixture.list)==[0],"MSAA selection used stale focus/row identity");
        select(fixture.list,2);select_list_accessible(fixture.list,2)?;
        ensure!(selected(fixture.list)==[0,2],"selected row lost existing group");
        Ok(())
    })
}

#[test]
fn v6_stable_list_identity_selects_the_clicked_row()->anyhow::Result<()>{
    native_context::private_desktop("menu-v6",||{
        let output=std::env::temp_dir().join(format!("zsdesk-menu-target-v6-{}",std::process::id()));
        std::fs::create_dir(&output)?;
        struct Output(std::path::PathBuf);impl Drop for Output{fn drop(&mut self){let _=std::fs::remove_dir(&self.0);}}
        let output=Output(output);
        let controls=native_context::CommonControls::activate(Some(&output.0))?;
        ensure!(controls.version()[0]>=6,"v6 fixture activation failed");
        let fixture=fixture()?;
        ensure!(list_identity(fixture.list,2).is_some(),"v6 stable row identity is unavailable");
        select(fixture.list,0);select(fixture.list,1);
        ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,2,35)?)?==ViewMenuTarget::Selection,"v6 row hit missing");
        ensure!(selected(fixture.list)==[2],"v6 selected an unrelated row");
        select(fixture.list,0);
        ensure!(prepare(fixture.owner,fixture.owner,row_point(fixture.list,0,220)?)?==ViewMenuTarget::Selection,"v6 subitem hit missing");
        ensure!(selected(fixture.list)==[0,2],"v6 lost existing multi-selection");
        Ok(())
    })
}

/// Real Shell view over a folder: the details header must stay a native control,
/// in both the DirectUI and the classic list renderer.
#[test]
#[ignore="Hosts a real Shell view; requires ZSDESK_HEADER_FIXTURE (absolute folder)"]
fn shell_details_header_is_a_native_control()->anyhow::Result<()>{
    use zsdesk_core::model::explorer::ShellLocation;
    let folder=std::path::PathBuf::from(std::env::var_os("ZSDESK_HEADER_FIXTURE").ok_or_else(||anyhow::anyhow!("fixture required"))?);
    unsafe{OleInitialize(None)}?;let _apartment=Apartment;
    let owner=unsafe{CreateWindowExW(WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,w!("STATIC"),w!("header fixture"),WS_POPUP|WS_CLIPCHILDREN,
        40,40,900,600,None,None,None,None)}?;
    struct Window(HWND);impl Drop for Window{fn drop(&mut self){let _=unsafe{DestroyWindow(self.0)};}}
    let _window=Window(owner);
    unsafe{let _=ShowWindow(owner,SW_SHOWNOACTIVATE);}
    let pump=|ms:u64|{let end=std::time::Instant::now()+std::time::Duration::from_millis(ms);
        while std::time::Instant::now()<end{let mut m=MSG::default();
            while unsafe{PeekMessageW(&mut m,None,0,0,PM_REMOVE)}.as_bool(){
                if matches!(m.message,crate::shell::WM_SHELL_NAVIGATED|crate::shell::WM_SHELL_FOLDER_INVOKED)&&m.lParam.0!=0{unsafe{drop(Box::from_raw(m.lParam.0 as*mut ShellLocation));}continue;}
                if m.message==crate::shell::WM_SHELL_SELECTION_CHANGED{unsafe{crate::shell::acknowledge_selection_changed(m.lParam.0);}continue;}
                unsafe{let _=TranslateMessage(&m);DispatchMessageW(&m);}}
            std::thread::sleep(std::time::Duration::from_millis(5));}};
    let mut report=Vec::new();
    for classic in [false,true]{
        let browser=unsafe{crate::shell::ExplorerBrowserHost::create_transient(owner,RECT{left:0,top:0,right:880,bottom:580},false,crate::shell::Panes::default())}?;
        browser.use_list_renderer(classic);
        unsafe{browser.navigate(&ShellLocation::Path(folder.clone()))}?;pump(1500);
        browser.set_view_mode(4,16)?;pump(400);
        let view=browser.view_window().ok_or_else(||anyhow::anyhow!("no view window"))?;
        // Find the header window anywhere below the view.
        unsafe extern "system" fn visit(window:HWND,lp:LPARAM)->windows::core::BOOL{
            let found=unsafe{&mut*(lp.0 as*mut Vec<(HWND,String)>)};found.push((window,class(window)));true.into()}
        let mut children:Vec<(HWND,String)>=Vec::new();
        let _=unsafe{EnumChildWindows(Some(view),Some(visit),LPARAM((&mut children as*mut Vec<(HWND,String)>)as isize))};
        let header=children.iter().find(|(w,c)|c=="SysHeader32"&&unsafe{IsWindowVisible(*w)}.as_bool()).map(|(w,_)|*w);
        let mut rect=RECT::default();
        let point=if let Some(header)=header{unsafe{GetWindowRect(header,&mut rect)}?;POINT{x:(rect.left+rect.right)/2,y:(rect.top+rect.bottom)/2}}
            else{unsafe{GetWindowRect(view,&mut rect)}?;POINT{x:rect.left+200,y:rect.top+12}};
        let packed=LPARAM(((point.x as u16 as u32)|((point.y as u16 as u32)<<16))as isize);
        let from_view=classify(view,view,packed);
        let from_header=header.map(|h|classify(view,h,packed));
        let at=unsafe{WindowFromPoint(point)};
        // Right-click the header exactly as the mouse does and read the menu that opens.
        let menu_items=std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let watcher={let menu_items=menu_items.clone();let pid=std::process::id();std::thread::spawn(move||{
            for _ in 0..300{std::thread::sleep(std::time::Duration::from_millis(10));
                let found=unsafe{FindWindowW(w!("#32768"),None)}.ok();
                if let Some(menu)=found{let mut owner=0;unsafe{GetWindowThreadProcessId(menu,Some(&mut owner));}
                    if owner==pid{let hmenu=HMENU(unsafe{SendMessageW(menu,0x01E1,None,None)}.0 as*mut _);
                        let count=unsafe{GetMenuItemCount(Some(hmenu))};let mut names=Vec::new();
                        for i in 0..count.max(0){let mut text=[0u16;128];let n=unsafe{GetMenuStringW(hmenu,i as u32,Some(&mut text),MF_BYPOSITION)};
                            if n>0{names.push(String::from_utf16_lossy(&text[..n as usize]));}}
                        *menu_items.lock().unwrap()=names;
                        unsafe{let _=PostMessageW(Some(menu),WM_KEYDOWN,WPARAM(0x1B),LPARAM(0));let _=PostMessageW(Some(menu),WM_KEYDOWN,WPARAM(0x1B),LPARAM(0));}return;}}
            }})};
        let mut client=point;let _=unsafe{windows::Win32::Graphics::Gdi::ScreenToClient(at,&mut client)};
        let lp=LPARAM(((client.x as u16 as u32)|((client.y as u16 as u32)<<16))as isize);
        unsafe{let _=PostMessageW(Some(at),WM_RBUTTONDOWN,WPARAM(2),lp);let _=PostMessageW(Some(at),WM_RBUTTONUP,WPARAM(0),lp);}
        pump(1500);let _=watcher.join();
        let opened=menu_items.lock().unwrap().clone();
        report.push(format!("classic={classic} classes={:?} header={header:?} point={point:?} at={} view-source={from_view:?} header-source={from_header:?} menu={opened:?}",
            children.iter().map(|(_,c)|c.as_str()).collect::<Vec<_>>(),class(at)));
        drop(browser);pump(200);
    }
    println!("{}",report.join("\n"));
    Ok(())
}

/// Default folder columns and the remembered search-results layout.
#[test]
#[ignore="Hosts a real Shell view; requires ZSDESK_HEADER_FIXTURE (absolute folder with files)"]
fn default_and_results_columns_are_applied()->anyhow::Result<()>{
    use zsdesk_core::model::explorer::{ShellLocation,ViewColumn};
    let folder=std::path::PathBuf::from(std::env::var_os("ZSDESK_HEADER_FIXTURE").ok_or_else(||anyhow::anyhow!("fixture required"))?);
    unsafe{OleInitialize(None)}?;let _apartment=Apartment;
    let owner=unsafe{CreateWindowExW(WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE,w!("STATIC"),w!("columns fixture"),WS_POPUP|WS_CLIPCHILDREN,
        -30000,-30000,900,600,None,None,None,None)}?;
    struct Window(HWND);impl Drop for Window{fn drop(&mut self){let _=unsafe{DestroyWindow(self.0)};}}
    let _window=Window(owner);
    let pump=|ms:u64|{let end=std::time::Instant::now()+std::time::Duration::from_millis(ms);
        while std::time::Instant::now()<end{let mut m=MSG::default();
            while unsafe{PeekMessageW(&mut m,None,0,0,PM_REMOVE)}.as_bool(){
                if matches!(m.message,crate::shell::WM_SHELL_NAVIGATED|crate::shell::WM_SHELL_FOLDER_INVOKED)&&m.lParam.0!=0{unsafe{drop(Box::from_raw(m.lParam.0 as*mut ShellLocation));}continue;}
                if m.message==crate::shell::WM_SHELL_SELECTION_CHANGED{unsafe{crate::shell::acknowledge_selection_changed(m.lParam.0);}continue;}
                unsafe{let _=TranslateMessage(&m);DispatchMessageW(&m);}}
            std::thread::sleep(std::time::Duration::from_millis(5));}};
    let create=||unsafe{crate::shell::ExplorerBrowserHost::create_transient(owner,RECT{left:0,top:0,right:880,bottom:580},false,crate::shell::Panes::default())};
    let browser=create()?;
    unsafe{browser.navigate(&ShellLocation::Path(folder.clone()))}?;pump(1200);browser.set_view_mode(4,16)?;pump(300);
    let (original,dpi)=browser.current_columns().ok_or_else(||anyhow::anyhow!("no columns"))?;
    println!("system default: {:?}",original.iter().map(|c|(c.key.property_id,c.width)).collect::<Vec<_>>());
    ensure!(original.len()>=3,"fixture needs at least three columns");
    // A default of Name + the last two columns, reversed, with distinct widths.
    let default:Vec<ViewColumn>=[&original[0],&original[original.len()-1],&original[original.len()-2]].into_iter()
        .zip([301,122,143]).map(|(c,w)|ViewColumn{key:c.key.clone(),width:w}).collect();
    ensure!(browser.apply_folder_columns(&default,dpi),"default columns were not applied");pump(200);
    let (applied,_)=browser.current_columns().unwrap();
    ensure!(applied==default,"default columns differ: {applied:?}");
    // A folder already showing the default keeps its own widths.
    let mut resized=default.clone();resized[1].width=200;
    ensure!(browser.apply_folder_columns(&resized,dpi),"matching keys rejected");pump(100);
    ensure!(browser.current_columns().unwrap().0==default,"remembered widths were overwritten");
    drop(browser);pump(200);

    // Results view: a fresh host shows the saved layout immediately.
    let saved:Vec<ViewColumn>=default.iter().zip([420,88,99]).map(|(c,w)|ViewColumn{key:c.key.clone(),width:w}).collect();
    for round in 0..2{
        let browser=create()?;
        if round==1{browser.set_results_columns(saved.clone(),dpi);}
        unsafe{browser.navigate(&ShellLocation::Search{query:"x".into(),scope:None})}?;pump(1200);
        let (shown,_)=browser.current_columns().ok_or_else(||anyhow::anyhow!("no result columns"))?;
        println!("results round {round}: {:?}",shown.iter().map(|c|(c.key.property_id,c.width)).collect::<Vec<_>>());
        if round==1{ensure!(shown==saved,"saved results layout not applied: {shown:?}");}
        drop(browser);pump(200);
    }
    Ok(())
}
