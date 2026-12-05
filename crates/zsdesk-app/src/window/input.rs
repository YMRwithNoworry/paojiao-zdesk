use super::*;
use zsdesk_ui::{chrome::{CommandId, SearchPanelHit}, menus::{self, MenuItemSpec, MenuSpec, ShowState, SortKey}};
use zsdesk_windows::shell::commands::{folder_settings, set_folder_settings, Column};

#[derive(Clone,Copy,PartialEq,Eq)]
pub(super) enum TabRightAction { Menu(u64), Close(u64), CloseFromEmptyStrip(u64) }

impl TabRightAction {
    fn on_tab(id: u64, direct_close: bool, locked: bool, shift: bool) -> Self {
        if direct_close && !locked && !shift { Self::Close(id) } else { Self::Menu(id) }
    }
}

#[cfg(test)]
mod right_click_tests {
    use super::TabRightAction;
    #[test]
    fn direct_close_respects_tab_identity_locks_and_menu_override() {
        use TabRightAction::*;
        assert!(TabRightAction::on_tab(7, false, false, false) == Menu(7));
        assert!(TabRightAction::on_tab(7, true, false, false) == Close(7));
        assert!(TabRightAction::on_tab(7, true, true, false) == Menu(7));
        assert!(TabRightAction::on_tab(7, true, false, true) == Menu(7));
        assert!(Close(7) != CloseFromEmptyStrip(7));
    }
}

impl WindowState {
    fn choose_folder(&mut self,title:&str)->Option<std::path::PathBuf>{
        let initial=self.current_location().clone();
        match super::picker::choose_one(self.hwnd,&self.config_path,title,Some(initial),super::picker::SelectionKind::Folders,Vec::new()){
            Ok(path)=>path,
            Err(error)=>{self.show_message(format!("无法打开 ZDesk 文件选择窗口：{error:#}"));None}
        }
    }
    unsafe fn new_default_tab(&mut self){
        if let Ok(saved)=storage::load(&self.config_path){self.session.ui.new_tab_location=saved.ui.new_tab_location;}
        let current=self.search_controls().origin.unwrap_or_else(||self.current_location().clone());
        let location=self.session.ui.new_tab_location.target(&current);unsafe{self.new_tab(location);}
    }
    pub(super) unsafe fn rebuild_tabs(&mut self) {
        self.side_tab_first=None;self.side_tab_wheel=0;
        self.relayout();
        unsafe { self.update_address(); }
    }

    pub(super) unsafe fn action(&mut self, id: usize, _value: isize) {
        match id {
            ACTION_PICKER_TREE if self.picker.is_some() && self.session.ui.show_tree && self.tree.is_none() => {
                self.tree=unsafe{NamespaceTreeHost::create_with_options(self.hwnd,win_rect(self.layout.tree),self.current_location(),self.navigation_tree_options())}.ok();
                self.relayout();self.theme_children();self.position_children();self.invalidate();
            }
            ACTION_EMPTY_BIN if self.browser_role==BrowserRole::RecycleBin && self.pending.is_none()
                && self.navigation_epoch==_value as u64 && self.browser.as_ref().is_some_and(|b|{
                    use windows::{core::Interface, Win32::UI::Shell::{IFolderView2,SVGIO_ALLVIEW}};
                    unsafe{b.current_view().and_then(|v|v.cast::<IFolderView2>()).and_then(|v|v.ItemCount(SVGIO_ALLVIEW))}.is_ok_and(|n|n==0)
                }) => {
                context_menu::close(self.hwnd);
                match self.reset_browser_host(){
                    Ok(())=>{self.release_idle_graphics();unsafe{self.navigate_current();}},
                    Err(error)=>self.show_message(error.to_string()),
                }
            }
            ACTION_FOLDER_FILTER => self.edit_folder_filter(),
            ACTION_PICKER_JUMP if self.picker.is_some() => {
                if let Some(path)=super::listary::most_recent_folder(&self.config_path){
                    unsafe{self.navigate_to(ShellLocation::Path(path));}
                }else{self.show_message(zsdesk_core::i18n::text("没有已打开的文件夹可供跳转").into());}
            }
            ACTION_COMMIT_ADDRESS => unsafe { self.commit_address() },
            ACTION_CANCEL_ADDRESS => { self.end_address_edit(); self.focus_view(); }
            ACTION_END_ADDRESS_EDIT => if unsafe { GetFocus() } != self.address_edit { self.end_address_edit(); },
            ACTION_COMMIT_RENAME => unsafe { self.commit_bookmark_rename() },
            ACTION_CANCEL_RENAME => unsafe { self.cancel_rename() },
            ACTION_SEARCH => unsafe { self.search() },
            ACTION_SEARCH_PAGE => unsafe { self.request_integrated_search(false) },
            ACTION_CLOSE_SEARCH => unsafe { self.close_integrated_search() },
            ACTION_SEARCH_SETTINGS => unsafe { self.search_settings_menu() },
            ACTION_FOCUS_VIEW => { self.end_address_edit(); self.focus_view(); }
            _ => if let Some(command) = Command::from_id(id as u16) { unsafe { self.execute(command); } },
        }
    }

    pub(super) fn focus_view(&self) { if let Some(browser) = &self.browser { unsafe { browser.focus(); } } }

    unsafe fn execute(&mut self, command: Command) {
        if matches!(command,Command::NewFolder)&&(self.pending.is_some()||self.queued.is_some()){
            self.show_message(zsdesk_core::i18n::text("文件夹正在加载，请完成后再操作").into());return;
        }
        if matches!(command,Command::NewFolder){zsdesk_windows::shell::file_transfer::note_user_input(self.view_hwnd);}
        match command {
            Command::NewTab => unsafe { self.new_default_tab() },
            Command::CloseTab => unsafe { self.close_tab(self.session.active_tab) },
            Command::CloseOtherTabs => if self.session.tabs.len() > 1 { unsafe { self.close_group(self.session.active_tab, false) } },
            Command::ReopenTab => unsafe { self.reopen_tab() },
            Command::NextTab | Command::PreviousTab => {
                let delta = if command == Command::NextTab { 1 } else { -1 };
                let next = (self.session.active_tab as isize + delta).rem_euclid(self.session.tabs.len() as isize) as usize;
                unsafe { self.select_tab(next); }
            }
            Command::SelectTab(n) => {
                let index = if n == 9 { self.session.tabs.len() - 1 } else { (n as usize).saturating_sub(1) };
                unsafe { self.select_tab(index); }
            }
            Command::Back => unsafe { self.travel(true) },
            Command::Forward => unsafe { self.travel(false) },
            Command::Up => unsafe { self.go_up() },
            Command::FocusAddress => unsafe { self.focus_address() },
            Command::Refresh => unsafe {
                if self.columns.active{self.columns.invalidate();self.restore_folder_layout();}
                if matches!(self.current_location(), ShellLocation::Search { .. }) {
                    self.cancel_fast_search();
                    self.request_integrated_search(false);
                } else {
                    self.capture_active();
                    let result=self.browser.as_ref().map(|browser|browser.current_view().and_then(|view|view.Refresh()));
                    self.shell_result(result);
                }
            },
            Command::AddBookmark => self.add_current_bookmark(),
            Command::FocusSearch => unsafe { self.open_integrated_search() },
            Command::NewFolder => self.shell_result(self.browser.as_ref().map(|b| b.invoke_background(self.hwnd, "NewFolder"))),
            Command::CopyPath => self.copy_paths(),
            Command::TogglePreview => {
                let d=self.session.ui.show_details;
                if self.columns.active {self.choose_folder_layout(zsdesk_core::model::explorer::FolderLayout::Single);self.set_panes(false,d);}
                else{self.set_panes(!self.session.ui.show_preview,d && self.session.ui.show_preview);}
            }
            Command::ToggleDetails => { let p = self.session.ui.show_preview; self.set_panes(p && self.session.ui.show_details, !self.session.ui.show_details); }
            Command::ToggleDualPane => self.toggle_dual_pane(),
            Command::SwitchPane => {self.activate_pane(!self.active_pane_right);self.focus_view();},
            Command::NewWindow => self.new_window(),
            Command::ToggleFullscreen => self.toggle_fullscreen(),
            Command::ToggleCommandBar => self.apply_interface_choice("command-bar-visible"),
            Command::FocusNext => self.cycle_focus(false),
            Command::FocusPrevious => self.cycle_focus(true),
            Command::ZoomIn => self.zoom_view(true),
            Command::ZoomOut => self.zoom_view(false),
            Command::ResetZoom => self.set_view_dimensions(windows::Win32::UI::Shell::FVM_ICON.0,48),
            Command::ViewPreset(number) => if let Some((mode,size))=super::window_actions::view_preset(number) {self.set_view_dimensions(mode,size);},
        }
    }

    pub(super) fn shell_result(&mut self, result: Option<windows::core::Result<()>>) {
        if let Some(Err(error)) = result {
            // ERROR_CANCELLED / no selection are not failures worth reporting.
            if zsdesk_windows::shell::file_transfer::is_cancelled(error.code()){self.show_message(zsdesk_core::i18n::text("操作已取消").into());}
            else if error.code().0 as u32!=0x80070490 { self.show_message(zsdesk_core::tr_format!("操作失败：{}", zsdesk_windows::shell::file_transfer::error_message(&error))); }
        }
        self.refresh_status();
    }

    // ---- pointer --------------------------------------------------------

    pub(super) fn set_hover(&mut self, hit: Hit, crumb: Option<CrumbPart>) {
        if hit == self.hover && crumb == self.hover_crumb { return; }
        let old = self.hover;
        self.hover = hit;
        self.hover_crumb = crumb;
        self.update_tooltip();
        let rows = [self.layout.strip,self.layout.tab_panel, self.layout.nav_row, self.layout.command_row,
            self.layout.search_panel.card, self.layout.bookmarks_row, self.layout.status];
        for row in rows {
            let touches = |h: Hit| self.row_of(h) == Some(row);
            if touches(old) || touches(hit) { self.invalidate_rect(row); }
        }
        for h in [old,hit]{if let Hit::ColumnDivider(i)=h{self.invalidate_rect(self.column_divider(i));}}
        if old==Hit::PaneSplitter||hit==Hit::PaneSplitter{self.invalidate_rect(self.layout.pane_splitter);}
        if matches!(old, Hit::Splitter) || matches!(hit, Hit::Splitter) { self.invalidate_rect(self.layout.splitter); }
        if matches!(old,Hit::BookmarkSplitter)||matches!(hit,Hit::BookmarkSplitter){self.invalidate_rect(self.layout.bookmark_splitter);}
        if matches!(old,Hit::TabSplitter)||matches!(hit,Hit::TabSplitter){self.invalidate_rect(self.layout.tab_splitter);}
    }

    fn row_of(&self, hit: Hit) -> Option<LayoutRect> {
        Some(match hit {
            Hit::ColumnDivider(i)=>self.column_divider(i),
            Hit::None | Hit::Splitter | Hit::PaneSplitter | Hit::TabSplitter | Hit::BookmarkSplitter | Hit::PreviewSplitter => return None,
            Hit::TabScrollbar=>self.layout.tab_panel,
            Hit::PaneHeader(index)=>self.layout.pane_headers[index],
            Hit::Tab(_) | Hit::TabClose(_) | Hit::NewTab if self.layout.vertical_tabs=>self.layout.tab_panel,
            Hit::Caption | Hit::Tab(_) | Hit::TabClose(_) | Hit::NewTab | Hit::TabList | Hit::AppMenu => self.layout.strip,
            Hit::Search if self.search_panel.open => self.layout.search,
            Hit::SearchPanel(_) => self.layout.search,
            Hit::Back | Hit::Forward | Hit::Up | Hit::Refresh | Hit::ToggleCommandBar | Hit::Address | Hit::Search => self.layout.nav_row,
            Hit::Command(_) => self.layout.command_row,
            Hit::BookmarkOverflow if self.layout.bookmarks_row.is_empty()=>self.layout.nav_row,
            Hit::BookmarkOverflow=>self.layout.bookmarks_row,
            Hit::Bookmark(_) | Hit::BookmarksBar => self.layout.bookmarks_row,
            Hit::StatusDetails | Hit::StatusTiles | Hit::StatusDualPane | Hit::StatusColumns | Hit::Status => self.layout.status,
        })
    }

    fn update_tooltip(&mut self) {
        if self.tooltip.0.is_null() { return; }
        let tab_title = |i: usize| self.session.tabs.get(i).map(|t| t.current().address()).unwrap_or_default();
        let (text, rect): (String, LayoutRect) = match self.hover {
            Hit::Tab(i) => (tab_title(i), self.layout.tabs.iter().find(|t| t.index == i).map(|t| t.rect).unwrap_or_default()),
            Hit::TabClose(i) => (if self.session.tabs.get(i).is_some_and(|t|t.locked){zsdesk_core::i18n::text("标签页已锁定；右键可解锁")}else{zsdesk_core::i18n::text("关闭标签页 (Ctrl+W)")}.into(), self.layout.tabs.iter().find(|t| t.index == i).map(|t| t.close).unwrap_or_default()),
            Hit::NewTab => (zsdesk_core::i18n::text("新建标签页 (Ctrl+T)").into(), self.layout.new_tab),
            Hit::TabList => (zsdesk_core::tr_format!("所有标签页（{} 个）", self.session.tabs.len()), self.layout.tab_list),
            Hit::AppMenu => (zsdesk_core::i18n::text("菜单").into(), self.layout.app_menu),
            Hit::Back => (zsdesk_core::i18n::text("后退 (Alt+左箭头)").into(), self.layout.back),
            Hit::Forward => (zsdesk_core::i18n::text("前进 (Alt+右箭头)").into(), self.layout.forward),
            Hit::Up => (zsdesk_core::i18n::text("上移到上一级 (Alt+上箭头)").into(), self.layout.up),
            Hit::Refresh => (zsdesk_core::i18n::text("刷新 (F5)").into(), self.layout.refresh),
            Hit::ToggleCommandBar => (zsdesk_core::tr_format!("{}命令栏 (Ctrl+F1)", if self.session.ui.command_bar.visible{zsdesk_core::i18n::text("收起")}else{zsdesk_core::i18n::text("展开")}),self.layout.command_toggle),
            Hit::Search => (zsdesk_core::i18n::text("搜索文件和文件夹 (Ctrl+F)").into(), self.layout.search),
            Hit::SearchPanel(action) => {
                let panel = &self.layout.search_panel;
                match action {
                    SearchPanelHit::Category(index) => {
                        let labels = [zsdesk_core::i18n::text("全部文件和文件夹"), zsdesk_core::i18n::text("只显示文件夹"), zsdesk_core::i18n::text("只显示文档"), zsdesk_core::i18n::text("只显示图片"), zsdesk_core::i18n::text("只显示视频"), zsdesk_core::i18n::text("只显示音频")];
                        (labels.get(index as usize).copied().unwrap_or("").into(), panel.categories.get(index as usize).copied().unwrap_or_default())
                    }
                    SearchPanelHit::Apps => (zsdesk_core::i18n::text("匹配的应用").into(),panel.apps),
                    SearchPanelHit::ToggleScope => {
                        let label=if self.search_controls().scope.is_some(){"当前文件夹 · 切换到全部磁盘"}else{"全部磁盘 · 切换到文件夹"};
                        (zsdesk_core::i18n::text(label).into(),panel.scope_toggle)
                    }
                    SearchPanelHit::Scope => {
                        let scope = self.search_controls().scope.map(|path| path.to_string_lossy().into_owned()).unwrap_or_else(|| zsdesk_core::i18n::text("全部磁盘").into());
                        (zsdesk_core::tr_format!("搜索范围：{scope}；点击更改", scope=scope), panel.scope)
                    }
                    SearchPanelHit::Sort => (zsdesk_core::i18n::text("更改全部搜索结果的排序方式").into(), panel.sort),
                    SearchPanelHit::Previous => (zsdesk_core::i18n::text("上一页搜索结果").into(), panel.previous),
                    SearchPanelHit::Next => (zsdesk_core::i18n::text("下一页搜索结果").into(), panel.next),
                    SearchPanelHit::Clear => (zsdesk_core::i18n::text("清空搜索内容").into(), panel.clear),
                    SearchPanelHit::Close => (zsdesk_core::i18n::text("关闭搜索并返回原文件夹 (Esc)").into(), panel.close),
                    SearchPanelHit::Submit => (zsdesk_core::i18n::text("开始搜索 (Enter)").into(), panel.submit),
                    SearchPanelHit::IndexSettings => (zsdesk_core::i18n::text("打开 Everything 索引设置").into(), panel.index_settings),
                    SearchPanelHit::Retry => if let Some(error) = self.search_controls().error {
                        (zsdesk_core::tr_format!("重试搜索：{error}", error=error), panel.retry)
                    } else { (String::new(), LayoutRect::default()) },
                }
            }
            Hit::Command(CommandId::Custom(index)) => (self.custom_command_tooltip(index as usize), self.layout.command_rect(CommandId::Custom(index)).unwrap_or_default()),
            Hit::Command(id) => (id.tooltip().into(), self.layout.command_rect(id).unwrap_or_default()),
            Hit::BookmarkOverflow=>(zsdesk_core::i18n::text("Ctrl+D 收藏当前目录，也可拖入文件夹").into(),self.layout.bookmark_overflow),
            Hit::Bookmark(i) => (self.bookmark_index(i).and_then(|index|self.session.bookmarks.get(index)).map(|b|if b.is_folder{if self.session.ui.bookmark_display==zsdesk_core::model::explorer::BookmarkDisplay::Categories{b.display_name.clone()}else{zsdesk_core::tr_format!("{}：点击展开或折叠，拖入项目可分类", b.display_name)}}else{b.target.address()}).unwrap_or_default(), self.layout.bookmarks.get(i).copied().unwrap_or_default()),
            Hit::StatusDetails => (zsdesk_core::i18n::text("在窗口中显示每一项的相关信息 (Ctrl+Shift+6)").into(), self.layout.status_details),
            Hit::StatusTiles => (zsdesk_core::i18n::text("使用大缩略图显示项 (Ctrl+Shift+2)").into(), self.layout.status_tiles),
            Hit::StatusColumns => (zsdesk_core::i18n::text("多栏显示（父文件夹、当前文件夹、预览）").into(),self.layout.status_columns),
            Hit::StatusDualPane => (zsdesk_core::i18n::text("开启或关闭双栏布局").into(),self.layout.status_dual_pane),
            Hit::PaneHeader(index) => (self.pane_title(index==1),self.layout.pane_headers[index]),
            _ => (String::new(), LayoutRect::default()),
        };
        self.tooltip_text = wide(&text);
        unsafe { SendMessageW(self.tooltip, TTM_POP, None, None); }
        let info = TTTOOLINFOW { cbSize: size_of::<TTTOOLINFOW>() as u32, uFlags: TTF_SUBCLASS, hwnd: self.hwnd, uId: 1,
            rect: win_rect(rect), lpszText: PWSTR(self.tooltip_text.as_mut_ptr()), ..Default::default() };
        unsafe {
            SendMessageW(self.tooltip, TTM_NEWTOOLRECTW, None, Some(LPARAM(&info as *const TTTOOLINFOW as isize)));
            SendMessageW(self.tooltip, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&info as *const TTTOOLINFOW as isize)));
        }
    }

    pub(super) fn mouse_move(&mut self, p: POINT, _keys: usize) {
        if self.side_tabs_mouse_move(p){return;}
        if let Some(mut drag)=self.bookmark_drag {
            let x=unsafe{GetSystemMetricsForDpi(SM_CXDRAG,self.dpi)}.max(1);let y=unsafe{GetSystemMetricsForDpi(SM_CYDRAG,self.dpi)}.max(1);
            if (p.x-drag.start.x).abs()>x||(p.y-drag.start.y).abs()>y{drag.moved=true;}
            drag.point=p;self.bookmark_drag=Some(drag);self.set_hover(self.chrome_hit(p.x,p.y),None);self.invalidate_rect(self.layout.bookmarks_row);return;
        }
        if let Some((start, initial)) = self.preview_resize {
            let pixels = i64::from(initial + start - p.x);
            self.session.ui.preview_width = Some((pixels * 96 / i64::from(self.interface_dpi())).clamp(120,32767) as i32);
            self.relayout();
            self.position_children();
            self.invalidate();
            return;
        }
        if let Some((start_x,start_width))=self.bookmark_resize {
            let width=(start_width+start_x-p.x).max(self.s(120));
            self.session.ui.bookmarks_width=((i64::from(width)*96/i64::from(self.interface_dpi()))as i32).clamp(120,600);
            self.relayout();self.position_children();self.invalidate();return;
        }
        if let Some((start_x,ratio))=self.pane_splitter_drag {
            let width=self.layout.browser.width+self.layout.other_browser.width;
            if width>0 {
                self.session.ui.pane_ratio=(i32::from(ratio)+(p.x-start_x)*1000/width).clamp(200,800)as u16;
                self.relayout();self.position_children();
            }
            return;
        }
        if !self.tracking_mouse {
            let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            self.tracking_mouse = unsafe { TrackMouseEvent(&mut track) }.is_ok();
        }
        if let Some((start_x, start_w)) = self.splitter_drag {
            let width = (start_w + p.x - start_x).max(self.s(zsdesk_ui::chrome::MIN_TREE_W));
            let dip = (width as i64 * 96 / self.interface_dpi() as i64) as i32;
            if dip != self.session.ui.tree_width {
                self.session.ui.tree_width = dip.clamp(120, 800);
                self.relayout();
                self.position_children();
            }
            return;
        }
        if let Some(mut drag) = self.tab_drag {
            let threshold = unsafe { GetSystemMetricsForDpi(if self.layout.vertical_tabs { SM_CYDRAG } else { SM_CXDRAG }, self.dpi) };
            if !drag.moved && (p.x-drag.start.x).abs().max((p.y-drag.start.y).abs()) > threshold { drag.moved = true; }
            if drag.moved {
                let target = self.layout.tab_drag_target(p.x, p.y);
                if let Some(target) = target.filter(|&t| t != drag.index && t < self.session.tabs.len()) {
                    let tab = self.session.tabs.remove(drag.index);
                    self.session.tabs.insert(target, tab);
                    self.session.active_tab = target;
                    drag.index = target;
                    self.relayout();
                    self.invalidate_rect(if self.layout.vertical_tabs { self.layout.tab_panel } else { self.layout.strip });
                }
            }
            self.tab_drag = Some(drag);
            return;
        }
        let hit = self.chrome_hit(p.x, p.y);
        let crumb = if hit == Hit::Address { self.crumb_at(p.x, p.y) } else { None };
        self.set_hover(hit, crumb);
    }

    /// Released outside the window, or well away from the tab strip across
    /// its axis (like browsers): the tab leaves for a new window.
    fn tab_dragged_out(&self,p:POINT)->bool{
        let mut client=RECT::default();let _=unsafe{GetClientRect(self.hwnd,&mut client)};
        let outside=p.x<client.left||p.y<client.top||p.x>=client.right||p.y>=client.bottom;
        let margin=self.s(48);
        let away=if self.layout.vertical_tabs{let panel=self.layout.tab_panel;p.x<panel.x-margin||p.x>panel.right()+margin}
            else{let strip=self.layout.strip;p.y<strip.y-margin||p.y>strip.bottom()+margin};
        outside||away
    }

    pub(super) fn mouse_down(&mut self, p: POINT) {
        let hit = self.chrome_hit(p.x, p.y);
        if hit != Hit::Address { self.end_address_edit(); }
        self.pressed = Some(hit);
        if self.side_tabs_mouse_down(hit,p){return;}
        match hit {
            Hit::Bookmark(slot)=>{
                if let Some(index)=self.bookmark_index(slot){self.bookmark_drag=Some(BookmarkDrag{id:self.session.bookmarks[index].id,start:p,point:p,moved:false});unsafe{SetCapture(self.hwnd);}}
            },
            Hit::Tab(i) => {
                unsafe { self.select_tab(i); }
                self.tab_drag = Some(TabDrag { index: self.session.active_tab, start: p, moved: false });
                unsafe { SetCapture(self.hwnd); }
            }
            Hit::PreviewSplitter => {
                if let Some(rect) = self.preview_rect {
                    self.preview_resize = Some((p.x, rect.width));
                    unsafe { SetCapture(self.hwnd); }
                }
            }
            Hit::BookmarkSplitter=>{self.bookmark_resize=Some((p.x,self.layout.bookmarks_row.width));unsafe{SetCapture(self.hwnd);}},
            Hit::Splitter => { self.splitter_drag = Some((p.x, self.layout.tree.width)); unsafe { SetCapture(self.hwnd); } }
            Hit::PaneSplitter => {self.pane_splitter_drag=Some((p.x,self.session.ui.pane_ratio));unsafe{SetCapture(self.hwnd);}},
            Hit::PaneHeader(index)=>{self.activate_pane(index==1);self.focus_view();self.pressed=None;return;},
            Hit::Address if self.crumb_at(p.x, p.y).is_none() && !self.address_editing => { self.pressed = None; unsafe { self.focus_address(); } return; }
            Hit::Search => { self.pressed = None; unsafe { self.open_integrated_search(); } return; }
            Hit::SearchPanel(_) => unsafe { let _ = SetCapture(self.hwnd); },
            Hit::None | Hit::Status | Hit::BookmarksBar => {}
            _ => unsafe { let _ = SetCapture(self.hwnd); },
        }
        if let Some(row) = self.row_of(hit) { self.invalidate_rect(row); }
    }

    pub(super) fn mouse_up(&mut self, p: POINT) {
        let pressed = self.pressed.take();
        let had_capture = unsafe { GetCapture() } == self.hwnd;
        if self.side_tabs_mouse_up(had_capture){return;}
        if let Some(drag)=self.bookmark_drag.take(){
            if drag.moved{if had_capture{let _=unsafe{ReleaseCapture()};}self.finish_bookmark_drag(drag.id,p);self.invalidate_rect(self.layout.bookmarks_row);return;}
        }
        if self.preview_resize.take().is_some() {
            if had_capture {let _=unsafe{ReleaseCapture()};}
            let width=self.session.ui.preview_width;
            if let Err(error)=storage::update_shared_ui(&self.config_path,|ui|ui.preview_width=width){self.show_message(error.to_string());}
            self.invalidate();
            return;
        }
        if self.bookmark_resize.take().is_some(){if had_capture{let _=unsafe{ReleaseCapture()};}self.save();self.invalidate();return;}
        if self.pane_splitter_drag.take().is_some() {if had_capture{let _=unsafe{ReleaseCapture()};}self.save();self.invalidate();return;}
        if self.splitter_drag.take().is_some() { if had_capture { let _ = unsafe { ReleaseCapture() }; } self.save(); self.invalidate(); return; }
        if let Some(drag) = self.tab_drag.take() {
            if had_capture { let _ = unsafe { ReleaseCapture() }; }
            if drag.moved && self.merge_dragged_tab(drag.index,p){return;}
            if drag.moved && self.tab_dragged_out(p) { unsafe { self.tear_off_tab(drag.index); } return; }
            if drag.moved { self.save(); }
            return;
        }
        if had_capture { let _ = unsafe { ReleaseCapture() }; }
        let hit = self.chrome_hit(p.x, p.y);
        if let Some(row) = self.row_of(hit) { self.invalidate_rect(row); }
        if pressed != Some(hit) { return; }
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        match hit {
            Hit::TabClose(i) => unsafe { self.close_tab(i) },
            Hit::NewTab => unsafe { self.new_default_tab() },
            Hit::TabList => unsafe { self.tab_list_menu() },
            Hit::AppMenu => unsafe { self.app_menu() },
            Hit::Back => unsafe { self.execute(Command::Back) },
            Hit::Forward => unsafe { self.execute(Command::Forward) },
            Hit::Up => unsafe { self.execute(Command::Up) },
            Hit::Refresh => unsafe { self.execute(Command::Refresh) },
            Hit::ToggleCommandBar => self.apply_interface_choice("command-bar-visible"),
            Hit::SearchPanel(action) => unsafe { self.search_panel_action(action) },
            Hit::Address => if let Some(part) = self.crumb_at(p.x, p.y) { unsafe { self.crumb_click(part, ctrl); } },
            Hit::Command(id) => unsafe { self.command(id) },
            Hit::Bookmark(i) => unsafe { self.open_bookmark(i, ctrl) },
            Hit::BookmarkOverflow => unsafe { self.bookmarks_overflow() },
            Hit::StatusDetails => self.set_view(menus::view_choice("details")),
            Hit::StatusTiles => self.set_view(menus::view_choice("large")),
            Hit::StatusColumns => self.toggle_columns(),
            Hit::StatusDualPane => self.toggle_dual_pane(),
            _ => {}
        }
    }

    pub(super) fn middle_click(&mut self, p: POINT) {
        match self.chrome_hit(p.x, p.y) {
            Hit::Tab(i) | Hit::TabClose(i) => unsafe { self.close_tab(i) },
            Hit::Bookmark(i) => unsafe { self.open_bookmark(i, true) },
            Hit::Address => if let Some(CrumbPart::Crumb(i)) = self.crumb_at(p.x, p.y) {
                let location = self.crumbs[i].location.clone();
                unsafe { self.new_tab(location); }
            },
            _ => {}
        }
    }

    pub(super) fn double_click(&mut self,p:POINT) {
        if let Hit::Bookmark(slot)=self.chrome_hit(p.x,p.y) {
            if unsafe{self.bookmark_double_click(slot)} {
                self.bookmark_drag=None;self.pressed=None;
                if unsafe{GetCapture()}==self.hwnd{let _=unsafe{ReleaseCapture()};}
                return;
            }
        }
        if self.session.ui.double_click_close_tab {
            if let Hit::Tab(index)=self.chrome_hit(p.x,p.y) {
                self.tab_drag=None;self.pressed=None;
                if unsafe{GetCapture()}==self.hwnd{let _=unsafe{ReleaseCapture()};}
                unsafe{self.close_tab(index);}return;
            }
        }
        self.mouse_down(p);
    }

    pub(super) fn tab_strip_right_button(&mut self,p:POINT,down:bool)->bool {
        let tab=match self.layout.tab_strip_right_hit(p.x,p.y,screen_edge_window(self.hwnd)){
            Some(Hit::Tab(i))=>self.session.tabs.get(i).map(|tab| {
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                (i, TabRightAction::on_tab(tab.id, self.session.ui.right_click_close_tab, tab.locked, shift))
            }),
            Some(Hit::Caption)=>self.session.tabs.get(self.session.active_tab).map(|tab|(self.session.active_tab,TabRightAction::CloseFromEmptyStrip(tab.id))),
            _=>None,
        };
        if down{
            self.right_tab_press=tab.map(|(_,action)|(action,p));
            return tab.is_some();
        }
        let press=self.right_tab_press.take();
        if let (Some((pressed,start)),Some((index,action)))=(press,tab){
            let dx=unsafe{GetSystemMetricsForDpi(SM_CXDRAG,self.dpi)}.max(1);
            let dy=unsafe{GetSystemMetricsForDpi(SM_CYDRAG,self.dpi)}.max(1);
            if pressed==action && (start.x-p.x).abs()<dx && (start.y-p.y).abs()<dy {
                match action{
                    TabRightAction::Menu(_)=>unsafe{self.tab_menu(index)},
                    TabRightAction::Close(_) | TabRightAction::CloseFromEmptyStrip(_)=>unsafe{self.close_tab(index)},
                }
            }
        }
        press.is_some() || tab.is_some()
    }

    pub(super) fn right_click(&mut self, p: POINT) {
        match self.chrome_hit(p.x, p.y) {
            Hit::Tab(i) | Hit::TabClose(i) => unsafe { self.tab_menu(i) },
            Hit::Bookmark(i) => unsafe { self.bookmark_menu(i) },
            Hit::BookmarksBar | Hit::BookmarkOverflow => unsafe { self.bookmarks_bar_menu() },
            Hit::Command(id) => self.command_bar_menu(id),
            Hit::Address => {
                let target = match self.crumb_at(p.x, p.y) { Some(CrumbPart::Crumb(i)) => self.crumbs[i].location.clone(), _ => self.current_location().clone() };
                let spec = menus::menu(vec![
                    menus::item(zsdesk_core::i18n::text("在新标签页中打开"), "open-tab"),
                    menus::item(zsdesk_core::i18n::text("复制地址"), "copy"),
                    menus::item(zsdesk_core::i18n::text("编辑地址"), "edit"),
                ]);
                match popup(self.hwnd, &spec, None).as_deref() {
                    Some("open-tab") => unsafe { self.new_tab(target) },
                    Some("copy") => {
                        if let Err(error) = zsdesk_windows::shell::file_transfer::set_text(self.hwnd, &target.address()) {
                            self.show_message(error.to_string());
                        }
                    }
                    Some("edit") => unsafe { self.focus_address() },
                    _ => {}
                }
            }
            _ => {}
        }
    }

    unsafe fn crumb_click(&mut self, part: CrumbPart, new_tab: bool) {
        match part {
            CrumbPart::Crumb(i) => {
                let location = self.crumbs[i].location.clone();
                if new_tab { unsafe { self.new_tab(location); } } else { unsafe { self.navigate_to(location); } }
            }
            CrumbPart::Chevron(i) => {
                let rect = self.crumb_slots.iter().find(|s| s.part == part).map(|s| s.rect);
                self.open_chevron = Some(part);
                self.invalidate_rect(self.layout.nav_row);
                let children = unsafe { zsdesk_windows::shell::child_folders(&self.crumbs[i].location, 400) };
                let items: Vec<MenuItemSpec> = if children.is_empty() {
                    vec![menus::entry(zsdesk_core::i18n::text("（没有子文件夹）"), "none", false, false)]
                } else {
                    children.iter().enumerate().map(|(n, c)| menus::item(&c.title.replace('&', "&&"), &format!("c{n}"))).collect()
                };
                let choice = popup(self.hwnd, &menus::menu(items), rect);
                self.open_chevron = None;
                self.invalidate_rect(self.layout.nav_row);
                if let Some(n) = choice.and_then(|c| c.strip_prefix('c').and_then(|n| n.parse::<usize>().ok())) {
                    if let Some(child) = children.get(n) { unsafe { self.navigate_to(child.location.clone()); } }
                }
            }
            CrumbPart::Overflow => {
                let shown = self.crumb_slots.iter().find_map(|s| match s.part { CrumbPart::Crumb(i) => Some(i), _ => None }).unwrap_or(0);
                let items: Vec<MenuItemSpec> = self.crumbs[..shown].iter().enumerate().rev()
                    .map(|(n, c)| menus::item(&c.title.replace('&', "&&"), &format!("c{n}"))).collect();
                let rect = self.crumb_slots.first().map(|s| s.rect);
                if let Some(n) = popup(self.hwnd, &menus::menu(items), rect).and_then(|c| c.strip_prefix('c').and_then(|n| n.parse::<usize>().ok())) {
                    let location = self.crumbs[n].location.clone();
                    unsafe { self.navigate_to(location); }
                }
            }
        }
    }

    // ---- command bar ----------------------------------------------------

    pub(super) unsafe fn command(&mut self, id: CommandId) {
        if (self.pending.is_some()||self.queued.is_some())&&matches!(id,CommandId::ExtractHere|CommandId::New|CommandId::NewFolder|CommandId::Cut|CommandId::Copy|CommandId::Paste|CommandId::Rename|CommandId::Share|CommandId::Delete){
            self.show_message(zsdesk_core::i18n::text("文件夹正在加载，请完成后再操作").into());return;
        }
        zsdesk_windows::shell::file_transfer::note_user_input(self.view_hwnd);
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let hwnd = self.hwnd;
        match id {
            CommandId::ExtractHere => self.extract_selected_archives(),
            CommandId::NewFolder => unsafe { self.execute(Command::NewFolder); },
            CommandId::New => {
                let rect = self.layout.command_rect(id).unwrap_or_default();
                let point = self.screen_point(rect.x, rect.bottom());
                let result = self.browser.as_ref().zip(self.identity_for_source(self.browser_source)).map(|(b,identity)|{
                    let view=unsafe{b.current_view()?};let preferences=self.menu_source_preferences(identity.source)?;
                    super::context_menu::show_new(hwnd,&view,identity,point,preferences)
                });
                self.shell_result(result);
            }
            CommandId::Cut => { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "cut", false)); self.shell_result(r); }
            CommandId::Copy => { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "copy", false)); self.shell_result(r); }
            CommandId::Paste => { let r = self.browser.as_ref().map(|b| b.invoke_background(hwnd, "paste")); self.shell_result(r); }
            CommandId::Rename => { let r = self.browser.as_ref().map(|b| b.rename_selection()); self.shell_result(r); }
            CommandId::Share => { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "Windows.ModernShare", false)); self.shell_result(r); }
            CommandId::Delete => { let r = self.browser.as_ref().map(|b| b.invoke_selection(hwnd, "delete", shift)); self.shell_result(r); }
            CommandId::Sort => unsafe {
                if matches!(self.current_location(), ShellLocation::Search { .. }) {
                    self.search_panel_action(SearchPanelHit::Sort);
                } else { self.sort_menu(); }
            },
            CommandId::View => unsafe { self.view_menu() },
            CommandId::More => unsafe { self.more_menu() },
            CommandId::DetailsPane => unsafe { self.execute(Command::ToggleDetails) },
            CommandId::PreviewPane => unsafe { self.execute(Command::TogglePreview) },
            CommandId::Custom(index) => self.run_custom_command(index as usize),
        }
        self.focus_view();
    }

    fn screen_point(&self, x: i32, y: i32) -> POINT {
        let mut p = POINT { x, y };
        let _ = unsafe { ClientToScreen(self.hwnd, &mut p) };
        p
    }

    pub(super) fn set_panes(&mut self, preview: bool, details: bool) {
        if self.columns.active && (!preview || details){self.choose_folder_layout(zsdesk_core::model::explorer::FolderLayout::Single);}
        self.set_panes_with_rebuild(preview,details,false);
    }
    pub(super) fn set_panes_with_rebuild(&mut self,preview:bool,details:bool,force:bool){
        let details_changed=self.session.ui.show_details!=details;
        self.session.ui.show_preview = preview;
        self.session.ui.show_details = details;
        self.save();
        if !details_changed&&!force {unsafe{self.resize();}return;}
        // IExplorerBrowser reads pane visibility only while initializing, so the
        // view is recreated and returns to the same folder, selection and layout.
        unsafe { self.capture_active(); }
        self.folder_sizes.cancel();self.cancel_fast_search();self.browser = None;self.browser_role=BrowserRole::Fresh;
        self.pending = None;
        self.queued = None;
        self.shown_tab = None;
        let created=self.create_browser();
        match created {
            Ok(browser) => {browser.set_context_menu_options(crate::context_preferences::native(&self.session.ui.context_menu));self.browser = Some(browser);},
            Err(error) => self.show_message(zsdesk_core::tr_format!("无法切换窗格：{error}", error=error)),
        }
        self.icons.clear();
        unsafe { self.resize(); }
        self.theme_children();
        unsafe { self.navigate_current(); }
        self.invalidate_rect(self.layout.command_row);
    }

    fn set_view(&mut self, choice: Option<menus::ViewChoice>) {
        let Some(choice) = choice else { return };
        if let Some(browser) = &self.browser {
            if let Err(err) = browser.set_view_mode(choice.mode, choice.icon_size) { self.show_message(zsdesk_core::tr_format!("视图切换失败：{err}", err=err)); }
            else { unsafe { self.capture_active(); } self.save(); }
        }
        self.refresh_status();
    }

    unsafe fn view_menu(&mut self) {
        let (mode, icon) = self.browser.as_ref().and_then(|b| b.view_mode()).unwrap_or((0, 0));
        let (hidden, extensions) = folder_settings();
        let show = ShowState {
            navigation: self.session.ui.show_tree, preview: self.session.ui.show_preview || self.columns.active, details: self.session.ui.show_details,
            bookmarks: self.session.ui.show_bookmarks, checkboxes: self.browser.as_ref().is_some_and(|b| b.checkboxes()),
            extensions, hidden,
        };
        let anchor = self.layout.command_rect(CommandId::View);
        let mut menu = menus::view_menu(mode, icon, show);
        if mode == 4 && !self.columns.active {
            let mut columns=Vec::new();
            if let Some((modified,created))=self.browser.as_ref().and_then(|browser|browser.date_columns()){
                columns.push(menus::entry(zsdesk_core::i18n::text("修改时间"),"column-modified",true,modified));
                columns.push(menus::entry(zsdesk_core::i18n::text("创建时间"),"column-created",true,created));
            }
            columns.push(menus::item(zsdesk_core::i18n::text("选择详细信息…"),"column-choose"));
            if self.current_location().as_path().is_some() {
                columns.push(menus::MenuItemSpec::Separator);
                columns.push(menus::item(zsdesk_core::i18n::text("将当前列设为所有文件夹的默认列"),"column-set-default"));
                columns.push(menus::entry(zsdesk_core::i18n::text("恢复系统默认列"),"column-reset-default",!self.session.ui.columns.folder_default.is_empty(),false));
            }
            menu.items.push(menus::submenu(zsdesk_core::i18n::text("详细信息列"),columns));
        }
        let choice = popup(self.hwnd, &menu, anchor);
        match choice.as_deref() {
            Some("column-choose")=>{
                if let Some(browser)=&self.browser {
                    match super::detail_columns::choose(self.hwnd,browser,self.dark){
                        Ok(true)=>{unsafe{self.capture_active();}self.save();}
                        Ok(false)=>{}
                        Err(error)=>self.show_message(error.to_string()),
                    }
                }
            }
            Some(id @ ("column-set-default" | "column-reset-default")) => {
                let captured=if id=="column-set-default" {self.browser.as_ref().and_then(|browser|browser.current_columns())} else {Some((Vec::new(),0))};
                if let Some((columns,dpi))=captured {
                    match crate::storage::update_shared_ui(&self.config_path,|ui|{
                        ui.columns.folder_default=columns;ui.columns.folder_default_dpi=dpi;ui.columns.custom_folders.clear();ui.columns.clone()
                    }) {
                        Ok(saved)=>{
                            let set=!saved.folder_default.is_empty();self.session.ui.columns=saved;
                            self.show_message(zsdesk_core::i18n::text(if set {"已设为默认列，打开其他文件夹时生效"} else {"已恢复系统默认列，新打开的文件夹按文件夹类型显示"}).into());
                        }
                        Err(error)=>self.show_message(error.to_string()),
                    }
                }
            }
            Some(id @ ("column-modified" | "column-created")) => {
                if let Some(browser) = &self.browser {
                    match browser.toggle_date_column(id=="column-created") {
                        Ok(()) => { unsafe { self.capture_active(); } self.save(); },
                        Err(error) => self.show_message(error.to_string()),
                    }
                }
            }
            Some("show-nav") => {
                self.session.ui.show_tree = !show.navigation;self.rebuild_navigation_tree();self.save();unsafe{self.resize();}
                // A hidden tree is not synced while navigating; catch up when shown again.
                if let Some(tree) = self.tree.as_ref().filter(|_| self.session.ui.show_tree) {
                    let current = self.current_location().clone();
                    if !matches!(current, ShellLocation::Search { .. }) { unsafe { tree.select_location_with_policy(&current,self.navigation_auto_expand()); } }
                }
            }
            Some("show-preview") => self.set_panes(!show.preview, false),
            Some("show-details") => self.set_panes(false, !show.details),
            Some("show-bookmarks") => { self.session.ui.show_bookmarks = !show.bookmarks; self.save(); unsafe { self.rebuild_bookmarks(); } }
            Some("show-checkboxes") => { if let Some(b) = &self.browser { let _ = b.set_checkboxes(!show.checkboxes); } }
            Some("show-extensions") => { set_folder_settings(None, Some(!show.extensions)); unsafe { self.execute(Command::Refresh); } }
            Some("show-hidden") => { set_folder_settings(Some(!show.hidden), None); unsafe { self.execute(Command::Refresh); } }
            Some(id) => self.set_view(menus::view_choice(id)),
            None => {}
        }
    }

    unsafe fn sort_menu(&mut self) {
        let to_key = |c: Column| match c { Column::Name => SortKey::Name, Column::Modified => SortKey::Modified, Column::Type => SortKey::Type, Column::Size => SortKey::Size, Column::Created => SortKey::Created };
        let to_column = |k: SortKey| match k { SortKey::Name => Column::Name, SortKey::Modified => Column::Modified, SortKey::Type => Column::Type, SortKey::Size => Column::Size, SortKey::Created => Column::Created };
        let Some(browser) = &self.browser else { return };
        let current = browser.sort();
        let group = browser.group().map(to_key);
        let anchor = self.layout.command_rect(CommandId::Sort);
        let mut spec=menus::sort_menu(current.map(|(c, a)| (to_key(c), a)), group);
        spec.items.push(MenuItemSpec::Separator);
        let ordinary=self.current_location().as_path().is_some()&&self.pending.is_none();
        spec.items.push(menus::entry(zsdesk_core::i18n::text("计算并按总大小排序"),"folder-size-sort",ordinary,false));
        spec.items.push(menus::entry(zsdesk_core::i18n::text("文件夹大小概览…"),"folder-size-ranking",ordinary,false));
        let choice = popup(self.hwnd, &spec, anchor);
        if choice.as_deref()==Some("folder-size-sort"){
            if !self.session.ui.everything_folder_sizes{self.session.ui.everything_folder_sizes=true;if !self.persist_search_preferences(){return;}self.cancel_folder_sizes();}
            let result=self.browser.as_ref().map(|browser|{browser.set_view_mode(4,16)?;zsdesk_windows::shell::folder_totals::ensure_size_visible(&unsafe{browser.current_view()}?) });
            if result.as_ref().is_some_and(|result|result.is_err()){self.shell_result(result);return;}
            self.poll_folder_sizes();
            if self.folder_sizes.active(){self.shell_result(self.browser.as_ref().map(|browser|browser.set_sort(Column::Size,false)));}
            return;
        }
        if choice.as_deref()==Some("folder-size-ranking"){
            if let (Some(identity),Some(directory))=(self.identity_for_source(self.browser_source),self.current_location().as_path()){
                if let Err(error)=super::folder_sizes::show_ranking(self.hwnd,identity,&self.config_path,directory){self.show_message(zsdesk_core::tr_format!("无法打开文件夹总大小：{error:#}", error=error));}
            }
            return;
        }
        let Some(browser) = &self.browser else { return };
        let (column, ascending) = current.unwrap_or((Column::Name, true));
        let result = match choice.as_deref() {
            Some("sort-asc") => browser.set_sort(column, true),
            Some("sort-desc") => browser.set_sort(column, false),
            Some("group-none") => browser.set_group(None),
            Some(id) if id.starts_with("group-") => browser.set_group(menus::sort_key(id).map(to_column)),
            Some(id) => match menus::sort_key(id) { Some(key) => browser.set_sort(to_column(key), ascending), None => Ok(()) },
            None => Ok(()),
        };
        self.shell_result(Some(result));
    }

    unsafe fn more_menu(&mut self) {
        let anchor = self.layout.command_rect(CommandId::More);
        let mut spec=menus::more_menu(self.view_status.selected > 0, crate::edition::NETWORK);
        let recycle=matches!(self.current_location(),ShellLocation::Shell{parsing_name,..} if zsdesk_windows::shell::is_recycle_bin_name(parsing_name));
        if recycle{spec.items.insert(0,menus::entry(zsdesk_core::i18n::text("清空回收站…"),"empty-recycle-bin",true,false));}
        if self.session.ui.dual_pane{
            let available=self.view_status.selected>0&&self.current_location().as_path().is_some()
                &&self.other_folder_destination().is_some_and(|target|self.current_location().as_path().is_none_or(|source|!crate::explorer_forwarder::same_path(source,&target)));
            spec.items.push(MenuItemSpec::Separator);
            spec.items.push(menus::entry(zsdesk_core::i18n::text("复制到另一栏"),"copy-to-other-pane",available,false));
            spec.items.push(menus::entry(zsdesk_core::i18n::text("移动到另一栏"),"move-to-other-pane",available,false));
        }
        spec.items.push(MenuItemSpec::Separator);
        spec.items.push(self.search_options_menu());
        let choice = popup(self.hwnd, &spec, anchor);
        if let Some(id)=choice.as_deref(){if unsafe{self.apply_search_option(id)}{return;}}
        let hwnd = self.hwnd;
        match choice.as_deref() {
            Some("copy-to-other-pane")=>self.transfer_to_other_pane(false),
            Some("move-to-other-pane")=>self.transfer_to_other_pane(true),
            Some("empty-recycle-bin") if recycle=>{
                let result=unsafe{windows::Win32::UI::Shell::SHEmptyRecycleBinW(Some(hwnd),PCWSTR::null(),0)};
                self.shell_result(Some(result));
                unsafe{self.execute(Command::Refresh);}
            },
            Some("undo") => {
                let view = self.browser.as_ref().and_then(|b| unsafe { b.current_view() }.ok());
                let result = view.map(|view| keyboard::execute(&view, hwnd, keyboard::FileShortcut::Undo));
                self.shell_result(result);
            }
            Some("select-all") => if let Some(b) = &self.browser { b.select_all(true) },
            Some("select-none") => if let Some(b) = &self.browser { b.select_all(false) },
            Some("select-invert") => {
                let result = self.browser.as_ref().map(|b| b.invert_selection());
                self.shell_result(result);
            }
            Some("copy-path") => self.copy_paths(),
            Some("terminal") => self.open_terminal(),
            Some("properties") => {
                let r = self.browser.as_ref().map(|b| if self.view_status.selected > 0 { b.invoke_selection(hwnd, "properties", false) } else { b.invoke_background(hwnd, "properties") });
                self.shell_result(r);
            }
            Some("options") => open_folder_options(),
            Some("map-drive") if crate::edition::NETWORK => {
                use windows::Win32::NetworkManagement::WNet::{WNetConnectionDialog, RESOURCETYPE_DISK};
                let _ = unsafe { WNetConnectionDialog(hwnd, RESOURCETYPE_DISK.0) };
                if matches!(self.current_location(), ShellLocation::ThisPc) { unsafe { self.execute(Command::Refresh); } }
            }
            Some("disconnect-drive") if crate::edition::NETWORK => {
                use windows::Win32::NetworkManagement::WNet::{WNetDisconnectDialog, RESOURCETYPE_DISK};
                let _ = unsafe { WNetDisconnectDialog(Some(hwnd), RESOURCETYPE_DISK.0) };
                if matches!(self.current_location(), ShellLocation::ThisPc) { unsafe { self.execute(Command::Refresh); } }
            }
            Some("add-netplace") if crate::edition::NETWORK => {
                // System wizard for network locations (SMB shares, FTP sites, WebDAV).
                if std::process::Command::new("rundll32.exe").args(["shwebsvc.dll,AddNetPlaceRunDll"]).spawn().is_err() {
                    self.show_message(zsdesk_core::i18n::text("无法打开“添加网络位置”向导").into());
                }
            }
            _ => {}
        }
        self.refresh_status();
    }

    fn copy_paths(&mut self) {
        let mut paths = self.browser.as_ref().map(|b| b.selection_paths()).unwrap_or_default();
        if paths.is_empty() { paths.push(self.current_location().address()); }
        let text = paths.iter().map(|p| if p.contains(' ') { format!("\"{p}\"") } else { p.clone() }).collect::<Vec<_>>().join("\r\n");
        match zsdesk_windows::shell::file_transfer::set_text(self.hwnd, &text) {
            Ok(()) => self.show_message(zsdesk_core::tr_format!("已复制 {} 个路径", paths.len())),
            Err(error) => self.show_message(error.to_string()),
        }
    }

    fn open_terminal(&mut self) {
        self.launch_default_terminal();
    }

    fn app_menu_spec(&self)->MenuSpec{
        use zsdesk_windows::integration::{self, Integration};
        let state = menus::AppMenuState {
            forward_unhandled_windows:self.session.ui.forward_unhandled_windows,
            desktop_running: crate::edition::DESKTOP.then(desktop_host_running),
            integration: match integration::current() { Integration::Off => 0, Integration::ContextMenu => 1, Integration::Default => 2 },
            win_e_agent: zsdesk_windows::desktop::win_e_agent_command().is_some(),
        };
        // The menu shows the effective navigation expansion (system default included).
        let mut menu_ui=self.session.ui.clone();
        if let Ok(saved)=storage::load(&self.config_path){menu_ui.language=saved.ui.language;menu_ui.file_dialog_takeover=saved.ui.file_dialog_takeover;}
        menu_ui.navigation_auto_expand=Some(self.navigation_auto_expand());
        menus::app_menu_with_capabilities(state, &menu_ui, crate::edition::THEMED)
    }

    /// Applies a checkable preference from ≡ while the menu stays open.
    /// Actions (dialogs, windows, rebuilds) return false and close the menu.
    fn apply_menu_toggle(&mut self,id:&str)->bool{
        if id.starts_with("context-menu-") || id.starts_with("context-action-") {
            if menus::apply_context_menu_setting(&mut self.session.ui.context_menu,id){
                if !self.persist_context_menu(){return true;}
                self.modern=crate::context_preferences::modern(&self.session.ui.context_menu);
                let options=crate::context_preferences::native(&self.session.ui.context_menu);
                zsdesk_windows::shell::menu::set_context_menu_options(options.clone());
                if let Some(browser)=&self.browser{browser.set_context_menu_options(options);}
                self.save();
            }
            return true;
        }
        if id.starts_with("appearance-") { if crate::edition::THEMED || id.starts_with("appearance-color-") { self.apply_appearance_choice(id); } return true; }
        if id=="integration-file-dialog-takeover" {
            self.toggle_file_dialog_takeover();return true;
        }
        if id=="integration-forward-unhandled" {
            self.session.ui.forward_unhandled_windows=!self.session.ui.forward_unhandled_windows;self.save();
            let _=crate::quick_search::start_if_enabled(&self.config_path);return true;
        }
        if !menus::interface_action(id) && menus::apply_interface_setting(&mut self.session.ui.clone(), id) {
            if id=="navigation-auto-expand" {self.session.ui.navigation_auto_expand=Some(self.navigation_auto_expand());}
            self.apply_interface_choice(id);
            return true;
        }
        false
    }

    unsafe fn app_menu(&mut self) {
        self.sync_search_preferences();
        if let Ok(saved)=storage::load(&self.config_path){self.session.ui.tab_selection_emphasis=saved.ui.tab_selection_emphasis;self.session.ui.tab_style=saved.ui.tab_style;self.session.ui.navigation_show_libraries=saved.ui.navigation_show_libraries;self.session.ui.right_click_close_tab=saved.ui.right_click_close_tab;self.session.ui.startup_location=saved.ui.startup_location;
            self.session.ui.single_click_blank_up=saved.ui.single_click_blank_up;
            self.session.ui.double_click_blank_up=saved.ui.double_click_blank_up;
            self.session.ui.context_menu=saved.ui.context_menu;crate::context_preferences::publish(&self.config_path,&self.session.ui.context_menu);}
        let anchor = Some(self.layout.app_menu);
        let spec=self.app_menu_spec();let hwnd=self.hwnd;
        // Toggles are applied inside; only an action closes the menu and reaches the match.
        let choice = popup_persistent(hwnd, &spec, anchor, &mut |id| self.apply_menu_toggle(id).then(||self.app_menu_spec()));
        match choice.as_deref() {
            Some("new-tab") => unsafe { self.new_default_tab() },
            Some("new-window")=>self.new_window(),
            Some("profile-open")=>{
                if let Some(directory)=self.config_path.parent(){unsafe{self.new_tab(ShellLocation::Path(directory.to_path_buf()));}}
            },
            Some("profile-folder")=>{
                if let Some(directory)=self.choose_folder(zsdesk_core::i18n::text("选择默认配置目录")){
                    match storage::choose_profile_directory(Some(&directory)){
                        Ok(())=>self.show_message(zsdesk_core::i18n::text("已保存默认配置目录。下次普通启动使用所选目录；空目录使用初始设置。").into()),
                        Err(error)=>self.show_message(error.to_string()),
                    }
                }
            },
            Some("profile-default")=>match storage::choose_profile_directory(None){
                Ok(())=>self.show_message(zsdesk_core::i18n::text("下次普通启动使用默认配置目录").into()),
                Err(error)=>self.show_message(error.to_string()),
            },
            Some("diagnostics")=>if let Err(error)=diagnostics::show(self.hwnd){self.show_message(zsdesk_core::tr_format!("无法打开诊断日志：{error}", error=error));},
            Some("quick-search-shortcut" | "shortcuts-global") => match crate::quick_search::shortcut::edit(self.hwnd,&self.config_path) {
                Ok(Some(message))=>self.show_message(message), Err(error)=>self.show_message(error.to_string()), _=>{}
            },
            Some("system-text-size")=>{
                let result=unsafe{windows::Win32::UI::Shell::ShellExecuteW(Some(self.hwnd),windows::core::w!("open"),windows::core::w!("ms-settings:easeofaccess-display"),None,None,SW_SHOWNORMAL)};
                if result.0 as isize<=32{self.show_message(zsdesk_core::i18n::text("无法打开 Windows 文字大小设置").into());}
            },
            Some("quick-search-settings") => unsafe { self.search_settings_menu(); },
            Some("quick-search-open")=>if let Err(error)=crate::quick_search::launch(&self.config_path,false){self.show_message(zsdesk_core::tr_format!("无法打开快速搜索：{error:#}", error=error));},
            Some("manage-context-commands")=>self.load_context_catalog(),
            Some("manage-native-first-page")=>self.load_native_apps(),
            Some(id @ ("startup-restore"|"startup-this-pc"|"startup-folder")) => {
                use zsdesk_core::model::explorer::StartupLocation;
                let location=match id {
                    "startup-restore"=>StartupLocation::RestoreSession,
                    "startup-this-pc"=>StartupLocation::ThisPc,
                    _=>{let Some(path)=self.choose_folder(zsdesk_core::i18n::text("选择默认打开的文件夹"))else{return;};StartupLocation::Folder(path)},
                };
                match storage::save_startup_location(&self.config_path,&location){
                    Ok(())=>{self.session.ui.startup_location=location;self.show_message(zsdesk_core::i18n::text("默认位置已保存，下次重新打开窗口时生效").into());},
                    Err(error)=>self.show_message(zsdesk_core::tr_format!("默认位置未保存：{error}", error=error)),
                }
            },
            Some(id @ ("new-tab-this-pc"|"new-tab-current"|"new-tab-folder"))=>{
                use zsdesk_core::model::explorer::NewTabLocation;
                let location=match id{"new-tab-this-pc"=>NewTabLocation::ThisPc,"new-tab-current"=>NewTabLocation::CurrentFolder,
                    _=>{let Some(path)=self.choose_folder(zsdesk_core::i18n::text("选择新标签页打开的文件夹"))else{return;};NewTabLocation::Folder(path)}};
                match storage::save_new_tab_location(&self.config_path,&location){Ok(())=>{self.session.ui.new_tab_location=location;self.show_message(zsdesk_core::i18n::text("新标签页位置已保存").into());},Err(error)=>self.show_message(zsdesk_core::tr_format!("新标签页位置未保存：{error}", error=error))}
            },
            Some(id @ ("tab-color-selected" | "tab-color-inactive")) => self.apply_interface_choice(id),
            Some("search-rebuild-index") => self.rebuild_search_index(),
            Some("dual-pane") => self.toggle_dual_pane(),
            Some(id) if self.search_engine_menu_action(id) => {},
            Some(id @ ("search-backend-everything"|"search-everything-program")) => {
                let saved=self.session.ui.everything_executable.as_deref();
                let choice=if id=="search-backend-everything" && crate::fast_search::everything::available(saved){
                    Ok(self.session.ui.everything_executable.clone())
                }else{crate::fast_search::everything::choose_executable(self.hwnd,&self.config_path,Some(self.current_location().clone()))};
                match choice{
                    Ok(Some(path))=>{
                        self.session.ui.everything_executable=Some(path);
                        self.session.ui.search_backend=zsdesk_core::model::explorer::SearchBackendPreference::Everything;
                        if self.persist_search_preferences(){self.search_backend_changed();}
                    }
                    Ok(None)=>{},Err(error)=>self.show_message(error.to_string()),
                }
            },
            Some(id) if id.starts_with("custom-command-") => self.custom_command_action(&id["custom-command-".len()..]),
            Some(id) if id.starts_with("appearance-") => if crate::edition::THEMED || id.starts_with("appearance-color-") { self.apply_appearance_choice(id); },
            Some(id) if id.starts_with("context-menu-") || id.starts_with("context-action-") => {
                if menus::apply_context_menu_setting(&mut self.session.ui.context_menu,id){
                    if !self.persist_context_menu(){return;}
                    self.modern=crate::context_preferences::modern(&self.session.ui.context_menu);
                    let options=crate::context_preferences::native(&self.session.ui.context_menu);
                    zsdesk_windows::shell::menu::set_context_menu_options(options.clone());
                    if let Some(browser)=&self.browser{browser.set_context_menu_options(options);}
                    self.save();
                }
            },
            Some("routing-settings") => self.show_routing_settings(),
            Some("desktop-start") => self.launch_desktop(&[]),
            Some("desktop-organize") => self.launch_desktop(&["--organize".into()]),
            Some("desktop-map") => match self.current_location().as_path() {
                Some(path) => { let path = path.to_string_lossy().into_owned(); self.launch_desktop(&["--map".into(), path]); }
                None => self.show_message(zsdesk_core::i18n::text("只能映射文件系统中的文件夹").into()),
            },
            Some("desktop-quit") => self.launch_desktop(&["--quit".into()]),
            Some("desktop-tray") => self.launch_desktop(&["--tray".into()]),
            Some("integration-win-e") => self.toggle_win_e_agent(),
            Some(id @ ("integration-off" | "integration-context" | "integration-default" | "integration-restore")) => self.set_integration(id),
            Some("integration-forward-unhandled") => {
                let registered=zsdesk_windows::integration::current()==zsdesk_windows::integration::Integration::Default;
                let current=storage::load(&self.config_path).map(|saved|saved.ui).unwrap_or_else(|_|self.session.ui.clone());
                let enabled=if registered{!current.forward_unhandled_windows}else{!current.forward_while_running};
                match storage::save_forwarding(&self.config_path,registered,enabled){
                    Ok(())=>{
                        if registered{self.session.ui.forward_unhandled_windows=enabled;}else{self.session.ui.forward_while_running=enabled;}
                        let _=crate::quick_search::control::signal(&self.config_path,"reload");
                        if let Err(error)=crate::quick_search::start_if_enabled(&self.config_path){self.show_message(zsdesk_core::tr_format!("窗口接管启动失败：{error:#}", error=error));}
                    },Err(error)=>self.show_message(zsdesk_core::tr_format!("无法保存窗口接管设置：{error:#}", error=error)),
                }
            },
            Some("integration-file-dialog-takeover") => self.toggle_file_dialog_takeover(),
            Some("bookmark") => self.add_current_bookmark(),
            Some("folder-options") => open_folder_options(),
            Some(id) if menus::apply_interface_setting(&mut self.session.ui.clone(), id) => self.apply_interface_choice(id),
            Some("file-colors")=>{if let Err(error)=self.colors_menu(){self.show_message(error.to_string());}},
            Some("folder-filter")=>self.edit_folder_filter(),
            Some("quick-access-remove")=>{
                if let Err(error)=self.remove_quick_access(){self.show_message(error.to_string());}
            }
            Some("local-keys") => {
                if let Err(error)=self.edit_local_shortcuts(){self.show_message(error.to_string());}
            }
            Some("shortcuts") => {
                let text = shortcut_help_text();
                if let Err(error)=crate::utility_panel::shortcuts(self.hwnd,&self.config_path,text){self.show_message(zsdesk_core::tr_format!("无法打开快捷键窗口：{error:#}", error=error));}
            }
            Some("about") => {
                if let Err(error)=crate::utility_panel::about(self.hwnd,&self.config_path){self.show_message(zsdesk_core::tr_format!("无法打开关于窗口：{error:#}", error=error));}
            }
            _ => {}
        }
    }

    fn toggle_win_e_agent(&mut self) {
        use zsdesk_windows::desktop::{set_win_e_agent_autostart, win_e_agent_command};
        if win_e_agent_command().is_some() {
            if !set_win_e_agent_autostart(None) {
                self.show_message("无法移除 Win+E 登录启动项".into());
                return;
            }
            match crate::win_e_agent::stop() {
                Ok(_) => self.show_message("已关闭 Win+E 接管和登录启动项；此电脑仍可从 ZSDesk 菜单打开".into()),
                Err(error) => self.show_message(format!("已移除登录启动项，但停止当前 Agent 失败：{error}")),
            }
            return;
        }
        let text = wide("启用后，当前用户登录时会启动一个轻量后台进程拦截 Win+E，并在 ZSDesk 中打开“此电脑”。该进程只处理 Win+E；关闭 ZSDesk 窗口不会停止它。可随时在此关闭。继续？");
        if unsafe { MessageBoxW(Some(self.hwnd), pcwstr(&text), PCWSTR(wide("接管 Win+E").as_ptr()), MB_OKCANCEL | MB_ICONQUESTION) } != IDOK { return; }
        let Ok(exe) = std::env::current_exe() else { return };
        let startup = format!("\"{}\" --win-e-agent", exe.display());
        if !set_win_e_agent_autostart(Some(&startup)) {
            self.show_message("无法写入当前用户登录启动项".into());
            return;
        }
        let child = std::process::Command::new(&exe).arg("--win-e-agent").spawn();
        match child {
            Ok(mut child) => {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if child.try_wait().ok().flatten().is_some() {
                    let _ = set_win_e_agent_autostart(None);
                    self.show_message("Win+E 后台钩子启动失败，已撤销登录启动项".into());
                } else {
                    self.show_message("Win+E 已接管；此电脑将在 ZSDesk 中打开".into());
                }
            }
            Err(error) => {
                let _ = set_win_e_agent_autostart(None);
                self.show_message(format!("无法启动 Win+E 后台进程，已撤销登录启动项：{error}"));
            }
        }
    }

    pub(super) fn apply_appearance_choice(&mut self, id: &str) {
        if self.pending.is_some(){self.show_message(zsdesk_core::i18n::text("当前文件夹正在加载，请完成后切换主题").into());return;}
        let old=self.session.ui.appearance.clone();
        if !menus::apply_appearance(&mut self.session.ui.appearance,id) || self.session.ui.appearance==old { return; }
        self.apply_theme();self.theme_children();
        if old.color_scheme!=self.session.ui.appearance.color_scheme {
            self.rebuild_color_scheme_views();
        }
        self.save();self.relayout();self.position_children();self.invalidate();
        let _=crate::quick_search::control::signal(&self.config_path,"reload");
    }

    /// Applies an interface preference chosen in ≡ and refreshes what it affects.
    pub(super) fn publish_input_preferences(&self){
        struct Target{pid:u32,key:Vec<u16>}
        unsafe extern "system" fn each(window:HWND,parameter:LPARAM)->windows::core::BOOL{
            let target=unsafe{&*(parameter.0 as*const Target)};let mut pid=0;
            unsafe{GetWindowThreadProcessId(window,Some(&mut pid));}
            if pid==target.pid&&unsafe{GetPropW(window,PCWSTR(target.key.as_ptr()))}.0 as usize==1{
                let _=unsafe{PostMessageW(Some(window),WM_INPUT_PREFERENCES_CHANGED,WPARAM(0),LPARAM(0))};
            }true.into()
        }
        let target=Target{pid:std::process::id(),key:crate::instance::property(&self.config_path)};
        let _=unsafe{EnumWindows(Some(each),LPARAM(&target as*const Target as isize))};
    }
    pub(super) fn apply_interface_choice(&mut self, id: &str) {
        if id.starts_with("navigation-libraries-") {
            match storage::update_shared_ui(&self.config_path,|ui| {
                menus::apply_interface_setting(ui,id);
                ui.navigation_show_libraries
            }) {
                Ok(preference)=>{
                    self.session.ui.navigation_show_libraries=preference;
                    self.rebuild_navigation_tree();self.publish_input_preferences();
                }
                Err(error)=>self.show_message(error.to_string()),
            }
            return;
        }
        if id.starts_with("tab-radius-") || id.starts_with("tab-color-") {
            let mut color=None;
            if matches!(id,"tab-color-selected"|"tab-color-inactive") {
                use windows_sys::Win32::UI::Controls::Dialogs::{ChooseColorW,CHOOSECOLORW,CC_FULLOPEN,CC_RGBINIT};
                let selected=id=="tab-color-selected";
                let rgb=if selected {self.session.ui.tab_style.selected_color} else {self.session.ui.tab_style.inactive_color};
                let base=if selected {self.palette.layer} else {self.palette.strip};
                let [r,g,b]=rgb.unwrap_or([base.r,base.g,base.b]);
                let mut custom=[0xffffffu32;16];
                let mut dialog:CHOOSECOLORW=unsafe{std::mem::zeroed()};
                dialog.lStructSize=std::mem::size_of_val(&dialog) as u32;
                dialog.hwndOwner=self.hwnd.0;
                dialog.rgbResult=u32::from_le_bytes([r,g,b,0]);
                dialog.lpCustColors=custom.as_mut_ptr();
                dialog.Flags=CC_FULLOPEN|CC_RGBINIT;
                if unsafe{ChooseColorW(&mut dialog)}==0 {return;}
                let [r,g,b,_]=dialog.rgbResult.to_le_bytes();
                color=Some([r,g,b]);
            }
            match storage::update_shared_ui(&self.config_path,|ui|{
                match id {
                    "tab-color-selected"=>ui.tab_style.selected_color=color,
                    "tab-color-inactive"=>ui.tab_style.inactive_color=color,
                    _=>{menus::apply_interface_setting(ui,id);}
                }
                ui.tab_style
            }) {
                Ok(style)=>{self.session.ui.tab_style=style;self.invalidate();self.publish_input_preferences();}
                Err(e)=>self.show_message(e.to_string()),
            }
            return;
        }
        if id.starts_with("bookmarks-display-")||id.starts_with("navigation-divider-")||id.starts_with("interface-text-"){
            match storage::update_shared_ui(&self.config_path,|ui|{menus::apply_interface_setting(ui,id);(ui.bookmark_display,ui.navigation_divider,ui.interface_text_percent)}){
                Ok((display,divider,percent))=>{
                    unsafe{self.commit_bookmark_rename();}self.session.ui.bookmark_display=display;self.session.ui.navigation_divider=divider;
                    if self.session.ui.interface_text_percent!=percent{self.set_text_percent(percent);}
                    self.measure_bookmarks();unsafe{self.resize();}self.invalidate();self.publish_input_preferences();
                },
                Err(e)=>self.show_message(zsdesk_core::tr_format!("保存会话失败：{e}",e=e)),
            }
            return;
        }
        if matches!(id, "single-click-blank-up" | "double-click-blank-up") {
            match storage::update_shared_ui(&self.config_path, |ui| {
                menus::apply_interface_setting(ui, id);
                (ui.single_click_blank_up, ui.double_click_blank_up)
            }) {
                Ok((single, double)) => {
                    self.session.ui.single_click_blank_up = single;
                    self.session.ui.double_click_blank_up = double;
                    pane_input::invalidate_blank_clicks(self.hwnd);
                    self.publish_input_preferences();
                }
                Err(error) => self.show_message(error.to_string()),
            }
            return;
        }
        if matches!(id, "tab-selection-emphasis" | "right-click-close-tab") {
            let field: fn(&mut zsdesk_core::model::explorer::ExplorerUi) -> &mut bool =
                if id == "right-click-close-tab" { |ui| &mut ui.right_click_close_tab } else { |ui| &mut ui.tab_selection_emphasis };
            match storage::toggle_tab_preference(&self.config_path, field) {
                Ok(enabled) => { *field(&mut self.session.ui) = enabled; self.invalidate(); self.publish_input_preferences(); },
                Err(error)=>self.show_message(zsdesk_core::tr_format!("无法保存标签显示设置：{error:#}", error=error)),
            }return;
        }
        if let Some(language)=crate::language::choice(id){
            match crate::language::save_and_apply(&self.config_path,language){
                Ok(())=>{self.session.ui.language=language;self.show_message(zsdesk_core::i18n::text("界面语言已切换").into());},
                Err(error)=>self.show_message(zsdesk_core::tr_format!("无法保存语言设置：{error:#}", error=error)),
            }return;
        }
        if id=="explorer-tray"{
            let enabled=!storage::load(&self.config_path).map_or(self.session.ui.explorer_tray,|saved|saved.ui.explorer_tray);
            match storage::save_explorer_tray(&self.config_path,enabled){Ok(())=>{self.session.ui.explorer_tray=enabled;crate::runtime::refresh_tray();},Err(error)=>self.show_message(zsdesk_core::tr_format!("无法保存托盘设置：{error:#}", error=error))}return;
        }
        if !menus::apply_interface_setting(&mut self.session.ui,id) { return; }
        if id.starts_with("tab-placement-"){self.side_tab_first=None;self.side_tab_wheel=0;}
        zsdesk_windows::shell::set_open_archives_externally(self.session.ui.archives_open_externally);
        if (id.starts_with("search-backend-")||id.starts_with("search-native-")||id=="everything-folder-sizes"||id=="search-everything-clear")&&!self.persist_search_preferences(){return;}
        if id=="search-applications" && self.session.ui.search_applications {crate::application_search::warm();}
        if id=="everything-folder-sizes" {self.cancel_folder_sizes();}
        if id=="interface-navigation" || id=="navigation-recycle-bin" || id=="navigation-network" || id.starts_with("navigation-this-pc-") {self.rebuild_navigation_tree();}
        self.crumbs_for=None;
        if matches!(id,"search-all-files"|"search-current-folder"|"search-switch-scope"){
            let origin=self.search_scope.as_ref().unwrap_or_else(||self.current_location());
            let scope=super::integrated_search::default_scope(&self.session.ui,origin);
            self.search_controls_mut().scope=scope;
            unsafe{SetTimer(Some(self.hwnd),TIMER_SEARCH,20,None);}
        }
        self.save();
        if id=="explorer-tray"{crate::runtime::refresh_tray();}
        self.measure_bookmarks();self.relayout();self.position_children();
        if id=="everything-folder-sizes" {self.poll_folder_sizes();}
        if id.starts_with("search-backend-")||id.starts_with("search-native-")||id=="search-everything-clear"{self.search_backend_changed();}
        if (id=="navigation-auto-expand" || id=="navigation-expand-system" || id=="interface-navigation") && self.pending.is_none() && self.session.ui.show_tree {
            if let Some(tree)=&self.tree {
                let location=self.current_location();
                if !matches!(location,ShellLocation::Search{..}) { unsafe {tree.select_location_with_policy(location,self.navigation_auto_expand());} }
            }
        }
        unsafe{self.update_address();}self.invalidate();
    }

    /// Index administration is reached only through explicit menu actions.
    fn search_engine_menu_action(&mut self, id: &str) -> bool {
        match id {
            "search-engine-status"=>{self.sync_search_preferences();if let Err(error)=super::diagnostics::show_search(self.hwnd,&self.config_path){self.show_message(zsdesk_core::tr_format!("无法显示搜索引擎状态：{error:#}", error=error));}},
            "search-index-settings" => self.launch_search_settings(),
            _ => return false,
        };
        true
    }

    /// 规划 §6.1.8: per-user takeover with backup and one-click restore.
    fn set_integration(&mut self, id: &str) {
        use zsdesk_windows::integration::{self, Integration};
        let level = match id { "integration-context" => Integration::ContextMenu, "integration-default" => Integration::Default, _ => Integration::Off };
        if level == Integration::Default {
            let text = wide(zsdesk_core::i18n::text("Win+E、文件夹、磁盘和桌面“此电脑”将用 ZSDesk 打开（仅当前用户）。\n\n修改前会备份原有设置，可随时在 ≡ → 系统集成 → 不接管系统资源管理器 中还原。\n\n继续？"));
            if unsafe { MessageBoxW(Some(self.hwnd), pcwstr(&text), PCWSTR(wide("默认用 ZSDesk 打开").as_ptr()), MB_OKCANCEL | MB_ICONQUESTION) } != IDOK { return; }
        }
        let Ok(exe) = std::env::current_exe() else { return };
        let backup = self.config_path.with_file_name("takeover-backup.json");
        let result=if level==Integration::Default{integration::apply_confirmed_default(&exe,&backup)}
            else{integration::apply(level,&exe,&backup)};
        match result {
            Ok(()) => {
                let message=match level {
                Integration::Off => zsdesk_core::i18n::text("已恢复接管前的文件夹设置").into(),
                Integration::ContextMenu => zsdesk_core::i18n::text("已添加右键菜单“使用 ZSDesk 打开”").into(),
                Integration::Default => zsdesk_core::i18n::text("Win+E、文件夹、磁盘和此电脑将默认用 ZSDesk 打开").into(),
                };self.show_message(message);
                if let Err(error)=crate::routing_control::configure(&self.config_path,level==Integration::Default,self.hwnd){self.show_message(zsdesk_core::tr_format!("文件夹设置已保存；文件位置转发未更新：{error}", error=error));}
                if let Err(error)=crate::quick_search::start_if_enabled(&self.config_path){self.show_message(zsdesk_core::tr_format!("后台接管未启动：{error}", error=error));}
            },
            Err(error) => self.show_message(zsdesk_core::tr_format!("系统集成未完成：{error}", error=error)),
        }
    }

    fn launch_desktop(&mut self, extra: &[String]) {
        let Ok(exe) = std::env::current_exe() else { return };
        let mut command = std::process::Command::new(exe);
        command.arg("--desktop").args(extra);
        if let Some(dir) = self.config_path.parent() { command.arg("--profile-dir").arg(dir); }
        if let Err(error) = command.spawn() { self.show_message(zsdesk_core::tr_format!("无法启动桌面格子：{error}", error=error)); }
    }

    unsafe fn tab_list_menu(&mut self) {
        let titles: Vec<String> = self.session.tabs.iter().map(|t|if t.locked{zsdesk_core::tr_format!("[锁定] {}", t.current().title())}else{t.current().title()}).collect();
        let spec = menus::tab_list_menu(&titles, self.session.active_tab, !self.closed_tabs.is_empty());
        match popup(self.hwnd, &spec, Some(self.layout.tab_list)).as_deref() {
            Some("restore") => unsafe { self.reopen_tab() },
            Some(id) => if let Some(i) = id.strip_prefix("tab-").and_then(|n| n.parse().ok()) { unsafe { self.select_tab(i); } },
            None => {}
        }
    }

    unsafe fn tab_menu(&mut self, index: usize) {
        if index >= self.session.tabs.len() { return; }
        let spec = menus::tab_menu(self.session.tabs.len(), index, !self.closed_tabs.is_empty(),self.session.tabs[index].locked);
        match popup(self.hwnd, &spec, None).as_deref() {
            Some("new") => unsafe { self.new_default_tab() },
            Some("duplicate") => { let location = self.session.tabs[index].current().clone(); unsafe { self.new_tab(location); } }
            Some("bookmark") => { let l = self.session.tabs[index].current().clone(); self.add_bookmark(l.title(), l); }
            Some("lock")=>{
                let tab=&mut self.session.tabs[index];tab.locked=!tab.locked;let id=tab.id;let locked=tab.locked;
                for request in [&mut self.pending,&mut self.queued].into_iter().flatten(){if request.tab.id==id{request.tab.locked=locked;}}
                self.save();unsafe{self.rebuild_tabs();}
            },
            Some("close") => unsafe { self.close_tab(index) },
            Some("restore") => unsafe { self.reopen_tab() },
            Some(action @ ("close-others" | "close-right")) => unsafe { self.close_group(index, action == "close-right") },
            _ => {}
        }
    }

    pub(super) unsafe fn close_group(&mut self, index: usize, right_only: bool) {
        if index>=self.session.tabs.len(){return;}
        let keep = self.session.tabs[index].id;
        let old = self.session.active_tab().id;
        let closable:std::collections::HashSet<_>=self.session.closable_tab_group(index,right_only).into_iter().collect();
        unsafe { self.capture_active(); }
        self.session.tabs.retain(|tab| {
            let remove = closable.contains(&tab.id);
            if remove { self.closed_tabs.push(tab.clone()); }
            !remove
        });
        let excess = self.closed_tabs.len().saturating_sub(20);
        self.closed_tabs.drain(..excess);
        self.session.active_tab = self.session.tabs.iter().position(|t| t.id == old)
            .unwrap_or_else(|| self.session.tabs.iter().position(|t| t.id == keep).unwrap());
        if self.queued.as_ref().is_some_and(|q| !self.session.tabs.iter().any(|t| t.id == q.tab.id)) { self.queued = None; }
        unsafe { self.rebuild_tabs(); }
        if old != self.session.active_tab().id { unsafe { self.navigate_current(); } }
        self.save();
    }

    unsafe fn search(&mut self) {
        let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_SEARCH) };
        unsafe { self.request_integrated_search(true); }
    }

    /// Called after typing pauses: searches, or returns to the folder when cleared.
    pub(super) unsafe fn live_search(&mut self) {
        unsafe { self.request_integrated_search(true); }
    }

    pub(super) fn in_search_results(&self) -> bool { self.search_result.as_ref() == Some(self.current_location()) }

}

pub(super) const SHORTCUTS: &str = "文件管理器\nCtrl+T 新建标签　Ctrl+W / Ctrl+F4 关闭标签　Ctrl+Shift+T 恢复标签\nCtrl+Tab / Ctrl+Shift+Tab 切换标签　Ctrl+1…9 第 N 个标签\nAlt+← / Backspace 后退　Alt+→ 前进　Alt+↑ 上一级　F5 刷新\nCtrl+L / Alt+D / F4 地址栏　Ctrl+F / Ctrl+E / F3 搜索（输入即搜）\nCtrl+Shift+N 新建文件夹　Ctrl+Shift+C 复制路径　Ctrl+D 收藏\nAlt+P 预览窗格　Alt+Shift+P 详细信息窗格　Ctrl+F1 展开/收起命令栏\nF2 重命名　Del 删除　Shift+Del 永久删除　Alt+Enter 属性　Ctrl+A 全选\n右键标签打开菜单；启用右键关闭后，Shift+右键打开菜单。右键标签栏空白处关闭当前标签\n标签中键关闭，拖动排序；收藏中键在新标签打开\n\n桌面格子\n鼠标悬停 展开折叠的格子　双击标题 折叠/展开　拖动标题 移动　拖动边缘 调整大小\nEnter 打开　F2 重命名　Del 删除　Ctrl+A / C / X / V 全选/复制/剪切/粘贴\n方向键 选择　Backspace 返回上一级（文件夹格子）　F5 刷新\n双击桌面空白处 隐藏/显示全部格子";

fn desktop_host_running() -> bool {
    unsafe { FindWindowW(windows::core::w!("ZSDesk.Native.DesktopHost"), PCWSTR::null()) }.is_ok_and(|h| !h.0.is_null())
}

fn open_folder_options() {
    let _ = std::process::Command::new("rundll32.exe").args(["shell32.dll,Options_RunDLL", "0"]).spawn();
}

/// Shows a ZSUI menu spec as a Windows 11 style flyout. `anchor` (client
/// rect) places it below a button; otherwise it opens at the cursor.
pub(super) fn popup(owner: HWND, spec: &MenuSpec, anchor: Option<LayoutRect>) -> Option<String> {
    crate::flyout_menu::show(owner, spec, screen_anchor(owner, anchor), zsdesk_windows::theme::menus_dark())
}

fn screen_anchor(owner: HWND, anchor: Option<LayoutRect>) -> crate::flyout_menu::MenuAnchor {
    use crate::flyout_menu::{MenuAnchor, MenuBounds};
    match anchor {
        Some(r) => {
            let mut corners = [POINT { x: r.x, y: r.y }, POINT { x: r.right(), y: r.bottom() }];
            for corner in &mut corners { let _ = unsafe { ClientToScreen(owner, corner) }; }
            MenuAnchor::Below(MenuBounds::new(corners[0].x, corners[0].y, corners[1].x, corners[1].y))
        }
        None => { let mut point = POINT::default(); let _ = unsafe { GetCursorPos(&mut point) }; MenuAnchor::Point { x: point.x, y: point.y } }
    }
}

/// Like [`popup`], but toggles for which `apply` returns a new spec keep it open.
pub(super) fn popup_persistent(owner: HWND, spec: &MenuSpec, anchor: Option<LayoutRect>, apply: &mut dyn FnMut(&str) -> Option<MenuSpec>) -> Option<String> {
    crate::flyout_menu::show_persistent(owner, spec, screen_anchor(owner, anchor), zsdesk_windows::theme::menus_dark(), apply)
}
