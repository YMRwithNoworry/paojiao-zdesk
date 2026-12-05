use super::*;
use windows::Win32::Graphics::{Direct2D::ID2D1Bitmap, Imaging::IWICBitmapSource};
use zsdesk_ui::{chrome::{format_size, CommandId}, theme::glyph};
use zsdesk_windows::{gfx::{Align, Canvas, Color, RectF, TextStyle}, shell::{icons, pidl}};

#[cfg(test)]#[path="tab_contrast_regression.rs"]mod tab_contrast_regression;

/// Shell icon converted once to WIC and uploaded per render-target generation.
pub(super) struct IconEntry { wic: Option<IWICBitmapSource>, bitmap: Option<(u64, ID2D1Bitmap)> }

pub(super) fn c(color: zsdesk_ui::theme::Color) -> Color { Color::rgba8(color.r, color.g, color.b, color.a) }
fn rf(r: LayoutRect) -> RectF { RectF::new(r.x as f32, r.y as f32, r.width as f32, r.height as f32) }

fn paint_chrome_layer(cv: &Canvas, rect: LayoutRect, layer: Color, translucent: bool) {
    let rect = rf(rect);
    if translucent {
        cv.clear_rect(rect);
        cv.fill(rect, layer.with_alpha(0.18));
    } else {
        cv.fill(rect, layer);
    }
}

// A paint band can contain only the command row, below all navigation controls.
fn paint_navigation_band(cv: &Canvas, layout: &ChromeLayout, top: i32, bottom: i32, layer: Color, translucent: bool) {
    let row = layout.nav_row;
    let start = row.y.max(top);
    let end = layout.top.min(bottom);
    if start < end {
        paint_chrome_layer(cv, LayoutRect::new(row.x, start, row.width, end - start), layer, translucent);
    }
}

pub(super) const UI_TEXT: f32 = 12.0;
use zsdesk_ui::chrome::TAB_ICON_DIP as ICON_DIP;

fn pixel_aligned_icon(rect: RectF) -> RectF {
    RectF::new(rect.x.round(), rect.y.round(), rect.w.round().max(1.0), rect.h.round().max(1.0))
}

/// Window-independent tab painting also used by the memory-raster regression.
fn paint_selected_tab(cv:&Canvas,r:RectF,vertical:bool,dpi:u32,appearance:zsdesk_ui::theme::TabAppearance,radius:Option<u8>){
    let Some(fill)=appearance.fill else{return;};let s=|value:f32|value*dpi as f32/96.0;
    let corner = |default:f32| s(radius.map(f32::from).unwrap_or(default)).min(r.w*0.5).min(r.h*0.5);
    if let Some(border)=appearance.border{
        let card=RectF::new(r.x+s(1.0),r.y+s(1.0),(r.w-s(2.0)).max(0.0),(r.h-s(2.0)).max(0.0));
        cv.round(card,corner(6.0),c(fill));cv.stroke_round(card,corner(6.0),c(border),s(1.0));
    }else if vertical{cv.round(r,corner(6.0),c(fill));}
    else{cv.tab_shape(r,corner(8.0),corner(8.0).min(s(6.0)),c(fill));}
}

impl WindowState {
    pub(super) fn sf(&self, v: f32) -> f32 { v * self.interface_dpi() as f32 / 96.0 }
    pub(super) fn ui_style(&self) -> TextStyle { TextStyle::ui(self.sf(UI_TEXT)) }

    /// Resolves (and caches) the small Shell icon for a location.
    fn icon_for(&mut self, location: &ShellLocation) -> Option<ID2D1Bitmap> {
        let px = self.s(ICON_DIP);
        self.cached_icon(format!("{px}|{}", location.address()), |gfx| {
            let icon = resolve_icon(location, px)?;
            gfx.wic_from_icon(icon.0)
        })
    }

    fn bookmark_category_icon(&mut self) -> Option<ID2D1Bitmap> {
        let px = self.s(ICON_DIP);
        self.cached_icon(format!("category:{px}"), |gfx| {
            let index = icons::icon_index_for_name("folder", true)?;
            let icon = icons::OwnedIcon(icons::system_icon(index, px)?);
            gfx.white_folder_icon(icon.0)
        })
    }

    fn cached_icon(&mut self, key: String, load: impl FnOnce(&Gfx) -> Option<IWICBitmapSource>) -> Option<ID2D1Bitmap> {
        let gfx = self.gfx.as_ref()?;
        let generation = gfx.generation();
        if !self.icons.contains_key(&key) {
            let wic = load(gfx);
            if self.icons.len() > 256 { self.icons.clear(); }
            self.icons.insert(key.clone(), IconEntry { wic, bitmap: None });
        }
        let entry = self.icons.get_mut(&key)?;
        if entry.bitmap.as_ref().is_none_or(|(g, _)| *g != generation) {
            entry.bitmap = entry.wic.as_ref().and_then(|w| gfx.upload(w)).map(|b| (generation, b));
        }
        entry.bitmap.as_ref().map(|(_, b)| b.clone())
    }

    #[cfg(test)]
    pub(super) fn paint(&mut self) { self.paint_to(None); }

    pub(super) fn release_idle_graphics(&mut self) {
        self.surface=None;
        for icon in self.icons.values_mut(){icon.bitmap=None;}
        if let Some(gfx)=&self.gfx{gfx.release_device_resources();}
    }

    pub(super) fn paint_update(&mut self,dc:HDC,dirty:RECT){self.paint_to(Some((dc,dirty)));}

    fn paint_to(&mut self,destination:Option<(HDC,RECT)>) {
        if unsafe{IsIconic(self.hwnd)}.as_bool(){return;}
        let (width, height) = self.client_size();
        if width<=0||height<=0{return;}
        let client=RECT{left:0,top:0,right:width,bottom:height};
        let dirty=destination.map_or(client,|(_,r)|RECT{left:r.left.max(0),top:r.top.max(0),right:r.right.min(width),bottom:r.bottom.min(height)});
        if dirty.left>=dirty.right||dirty.top>=dirty.bottom{return;}
        if destination.is_some_and(|(dc,_)|!unsafe{windows::Win32::Graphics::Gdi::RectVisible(dc,&dirty)}.as_bool()){
            return;
        }
        // The Shell child paints its own file list. Keep a short reusable DIB
        // for the surrounding chrome instead of backing the whole client twice.
        let band_height=if destination.is_some(){height.min(64)}else{height};
        if Surface::ensure(&mut self.surface, width, band_height).is_none() { return; }
        // Collect icons first: uploading needs `&mut self`, drawing only `&self`.
        let damaged=|r:LayoutRect|!r.is_empty()&&r.x<dirty.right&&r.right()>dirty.left&&r.y<dirty.bottom&&r.bottom()>dirty.top;
        let mut tab_icons=Vec::new();
        if damaged(self.layout.strip)||damaged(self.layout.tab_panel){
            for slot in 0..self.layout.tabs.len(){
                let location=self.session.tabs[self.layout.tabs[slot].index].current().clone();tab_icons.push(self.icon_for(&location));
            }
        }
        let address_icon=if damaged(self.layout.address){let location=self.current_location().clone();self.icon_for(&location)}else{None};
        let bookmark_icons:Vec<_>=if damaged(self.layout.bookmarks_row){
            (0..self.layout.bookmarks.len()).map(|i|{
                let index=self.bookmark_index(i)?;let b=&self.session.bookmarks[index];
                if b.is_folder { return self.bookmark_category_icon(); }
                let location=b.target.clone();
                self.icon_for(&location)
            }).collect()
        }else{Vec::new()};
        let (Some(gfx), Some(surface)) = (self.gfx.as_ref(), self.surface.as_ref()) else { return };
        let mut top=dirty.top/band_height*band_height;
        while top<dirty.bottom{
            let area=RECT{left:dirty.left,top:top.max(dirty.top),right:dirty.right,bottom:(top+band_height).min(dirty.bottom)};
            if destination.is_none_or(|(dc,_)|unsafe{windows::Win32::Graphics::Gdi::RectVisible(dc,&area)}.as_bool()){
                let touches=|r:LayoutRect|!r.is_empty()&&r.y<top+band_height&&r.bottom()>top;
                let l=&self.layout;
                let result=gfx.draw_band(surface,top,|cv|{
                    if touches(l.strip)||touches(l.tab_panel)||touches(l.tab_splitter){self.paint_strip(cv,&tab_icons);}
                    paint_navigation_band(cv, l, top, top + band_height, c(self.palette.layer), crate::edition::THEMED && self.mica);
                    if touches(l.nav_row){self.paint_nav(cv,address_icon.as_ref());}
                    if touches(l.command_row)||touches(l.command_toggle){self.paint_commands(cv);}
                    if touches(l.search_panel.card){self.paint_search_panel(cv);}
                    self.paint_content(cv);
                    if touches(l.bookmarks_row)||touches(l.bookmark_splitter){self.paint_bookmarks(cv,&bookmark_icons);}
                    if touches(l.status){self.paint_status(cv);}
                    self.paint_picker(cv);
                });
                if result.is_err(){self.icons.values_mut().for_each(|e|e.bitmap=None);return;}
                if let Some((dc,_))=destination{
                    let _=unsafe{BitBlt(dc,area.left,area.top,area.right-area.left,area.bottom-area.top,Some(surface.dc),area.left,area.top-top,SRCCOPY)};
                }
            }
            top+=band_height;
        }
    }

    fn button_fill(&self, cv: &Canvas, rect: LayoutRect, hit: Hit, radius: f32) {
        if rect.is_empty() { return; }
        let p = &self.palette;
        if self.pressed == Some(hit) && self.hover == hit { cv.round(rf(rect), radius, c(p.pressed)); }
        else if self.hover == hit { cv.round(rf(rect), radius, c(p.hover)); }
    }

    fn paint_strip(&self, cv: &Canvas, icons: &[Option<ID2D1Bitmap>]) {
        let p = &self.palette;
        let strip = rf(self.layout.strip);
        // With a system material, transparent pixels expose the DWM backdrop; otherwise use the
        // Windows 11 tab-strip tint. DWM draws the caption buttons above either.
        cv.clear_rect(strip);
        // Fullscreen has no extended DWM frame: transparent pixels otherwise
        // become black and hide the dark caption glyphs.
        if !self.mica || self.solid_caption || window_actions::fullscreen(self.hwnd) {
            cv.fill(strip, c(p.strip));
            if self.solid_caption && native_caption(self.hwnd) {
                if let Some([min, _, close]) = self.caption_buttons() {
                    cv.clear_rect(rf(LayoutRect::new(min.x,min.y,close.right()-min.x,close.height)));
                }
            }
        }
        let text = if self.active { c(p.text) } else { c(p.text_secondary) };
        let active = self.session.active_tab;
        if self.layout.vertical_tabs{
            cv.fill(rf(self.layout.tab_panel),c(p.strip));
            if self.session.ui.navigation_divider.visible(self.hover==Hit::TabSplitter,self.side_tab_resize.is_some())&&(self.hover==Hit::TabSplitter||self.side_tab_resize.is_some()){cv.fill(rf(self.layout.tab_splitter),c(p.hover));}
            if !self.layout.tab_scroll_thumb.is_empty(){cv.round(rf(self.layout.tab_scroll_thumb),self.sf(4.0),c(if self.hover==Hit::TabScrollbar||self.side_tab_scroll_drag.is_some(){p.text}else{p.text_secondary}));}
            let edge = if self.layout.nav_row.x > 0 { self.layout.tab_panel.right() as f32 - 0.5 } else { self.layout.tab_panel.x as f32 + 0.5 };
            if self.session.ui.navigation_divider.visible(self.hover==Hit::TabSplitter,self.side_tab_resize.is_some()){cv.line(edge,self.layout.tab_panel.y as f32,edge,self.layout.tab_panel.bottom() as f32,c(p.divider),1.0);}
            let title=self.session.current_location().title();
            let title_end=if self.layout.tab_list.is_empty(){self.layout.app_menu.x}else{self.layout.tab_list.x};
            cv.text(&title,RectF::new(self.sf(14.0),strip.y,(title_end as f32-self.sf(24.0)).max(0.0),strip.h),&self.ui_style(),text);
        }
        let style=self.session.ui.tab_style;
        let custom_colors=(style.selected_color.is_some() || style.inactive_color.is_some()) && !zsdesk_windows::theme::high_contrast();
        for (n, slot) in self.layout.tabs.iter().enumerate() {
            let r = rf(slot.rect);
            if self.layout.vertical_tabs { cv.push_clip(r); }
            let is_active = slot.index == active;
            let mut appearance=p.tab_appearance(is_active,self.active,self.session.ui.tab_selection_emphasis);
            if custom_colors {
                if let Some(rgb)=if is_active {style.selected_color} else {style.inactive_color} {
                    appearance=appearance.with_rgb(rgb);
                }
            }
            let text=c(appearance.text);
            let hovered = matches!(self.hover, Hit::Tab(i) | Hit::TabClose(i) if i == slot.index);
            if is_active {
                paint_selected_tab(cv,r,self.layout.vertical_tabs,self.interface_dpi(),appearance,style.radius);
            } else if hovered || appearance.fill.is_some() {
                let face=RectF::new(r.x+self.sf(2.0),r.y+self.sf(2.0),r.w-self.sf(4.0),r.h-self.sf(6.0));
                let radius=self.sf(f32::from(style.radius.unwrap_or(6).min(16))).min(face.h.max(0.0)*0.5);
                if let Some(fill)=appearance.fill {cv.round(face,radius,c(fill));}
                if hovered {cv.round(face,radius,c(p.hover));}
            } else {
                // Separator unless the neighbour is active or hovered.
                let next = self.layout.tabs.get(n + 1).map(|t| t.index);
                let next_busy = next.is_some_and(|i| i == active || matches!(self.hover, Hit::Tab(h) | Hit::TabClose(h) if h == i));
                if !self.layout.vertical_tabs && !next_busy && next.is_some() {
                    let x = r.right() - 0.5;
                    cv.line(x, r.y + self.sf(9.0), x, r.bottom() - self.sf(9.0), c(p.inactive_tab_separator), 1.0);
                }
            }
            let icon_size = self.sf(ICON_DIP as f32);
            let icon_rect = RectF::new(r.x + self.sf(if self.layout.vertical_tabs{12.0}else{8.0}), r.y + (r.h - icon_size) / 2.0, icon_size, icon_size);
            let show_close = slot.show_close || hovered;
            if self.session.tabs[slot.index].locked&&!show_close{cv.glyph("\u{E72E}",icon_rect,self.sf(14.0),text);}
            else if let Some(Some(bitmap)) = icons.get(n) { cv.image(bitmap, pixel_aligned_icon(icon_rect), 1.0); }
            else { cv.glyph(if matches!(self.session.tabs[slot.index].current(),ShellLocation::Search{..}){glyph::SEARCH}else{glyph::FOLDER}, icon_rect, self.sf(14.0), text); }
            let title_right = if show_close { slot.close.x as f32 - self.sf(2.0) } else { r.right() - self.sf(10.0) };
            let title = self.session.tabs[slot.index].current().title();
            let title_x = icon_rect.right() + self.sf(if self.layout.vertical_tabs{8.0}else{5.0});
            cv.text(&title, RectF::new(title_x, r.y, (title_right - title_x).max(0.0), r.h), &self.ui_style().weight(appearance.weight), text);
            if show_close {
                let close = rf(slot.close);
                if self.hover == Hit::TabClose(slot.index) { cv.round(close, self.sf(4.0), c(p.hover)); }
                cv.glyph(if self.session.tabs[slot.index].locked{"\u{E72E}"}else{glyph::CLOSE_SMALL}, close, self.sf(10.0), text);
            }
            if self.layout.vertical_tabs { cv.pop_clip(); }
        }
        // New tab, tab list (count) and app menu buttons.
        if !self.layout.new_tab.is_empty() {
            self.button_fill(cv, self.layout.new_tab, Hit::NewTab, self.sf(4.0));
            let r=rf(self.layout.new_tab);
            if self.layout.vertical_tabs{
                cv.glyph(glyph::ADD,RectF::new(r.x,r.y,self.sf(32.0),r.h),self.sf(12.0),text);
                cv.text(zsdesk_core::i18n::text("新建标签页"),RectF::new(r.x+self.sf(34.0),r.y,(r.w-self.sf(38.0)).max(0.0),r.h),&self.ui_style(),text);
            }else{cv.glyph(glyph::ADD,r,self.sf(12.0),text);}
        }
        if !self.layout.tab_list.is_empty() {
            self.button_fill(cv, self.layout.tab_list, Hit::TabList, self.sf(4.0));
            let r = rf(self.layout.tab_list);
            if self.session.ui.show_tab_count {
                let count=self.session.tabs.len();let label=count.to_string();
                let badge_w=self.sf((label.len()as f32*7.0+8.0).max(18.0)).min(r.w-self.sf(6.0));
                let badge = RectF::new(r.x+(r.w-badge_w)/2.0,r.y+(r.h-self.sf(18.0))/2.0,badge_w,self.sf(18.0));
                cv.stroke_round(badge, self.sf(3.0), text, self.sf(1.2).max(1.0));
                cv.text(&label, badge, &TextStyle::ui(self.sf(if label.len()>4{9.0}else{11.0})).weight(600).align(Align::Center), text);
            } else { cv.glyph("\u{E70D}",r,self.sf(12.0),text); }
        }
        if !self.layout.app_menu.is_empty() {
            self.button_fill(cv, self.layout.app_menu, Hit::AppMenu, self.sf(4.0));
            cv.glyph(glyph::MENU, rf(self.layout.app_menu), self.sf(14.0), text);
        }
        if !native_caption(self.hwnd) { self.paint_caption_buttons(cv, text); }
    }

    /// Windows 11 caption buttons drawn over the opaque strip (DWM still hit-tests them).
    fn paint_caption_buttons(&self, cv: &Canvas, text: Color) {
        let Some(buttons) = self.caption_buttons() else { return };
        let (hover, pressed) = caption_visual(self.hwnd);
        let maximized = unsafe { IsZoomed(self.hwnd) }.as_bool() || window_actions::fullscreen(self.hwnd);
        let glyphs = [("\u{E921}", HTMINBUTTON), (if maximized { "\u{E923}" } else { "\u{E922}" }, HTMAXBUTTON), ("\u{E8BB}", HTCLOSE)];
        for (rect, (g, code)) in buttons.iter().zip(glyphs) {
            let r = rf(*rect);
            let mut color = text;
            if hover == code {
                if code == HTCLOSE {
                    cv.fill(r, if pressed { Color::rgba8(0xC8, 0x47, 0x3A, 0xFF) } else { c(self.palette.danger) });
                    color = Color::rgba8(0xFF, 0xFF, 0xFF, 0xFF);
                } else {
                    cv.fill(r, if pressed { c(self.palette.pressed) } else { c(self.palette.hover) });
                }
            }
            cv.glyph(g, r, self.sf(10.0), color);
        }
    }

    fn paint_nav(&self, cv: &Canvas, address_icon: Option<&ID2D1Bitmap>) {
        let p = &self.palette;
        let l = &self.layout;
        let tab = self.session.active_tab();
        let busy = self.pending.is_some();
        let buttons = [
            (l.back, Hit::Back, glyph::BACK, tab.can_go_back() && !busy),
            (l.forward, Hit::Forward, glyph::FORWARD, tab.can_go_forward() && !busy),
            (l.up, Hit::Up, glyph::UP, !matches!(self.current_location(), ShellLocation::ThisPc) && !busy),
            (l.refresh, Hit::Refresh, glyph::REFRESH, true),
        ];
        for (rect, hit, g, enabled) in buttons {
            if enabled { self.button_fill(cv, rect, hit, self.sf(4.0)); }
            cv.glyph(g, rf(rect), self.sf(14.0), if enabled { c(p.text) } else { c(p.text_disabled) });
        }
        if !l.command_toggle.is_empty(){
            self.button_fill(cv,l.command_toggle,Hit::ToggleCommandBar,self.sf(4.0));
            cv.glyph(if self.session.ui.command_bar.visible{glyph::CHEVRON_UP}else{glyph::CHEVRON_DOWN},rf(l.command_toggle),self.sf(12.0),c(p.text_secondary));
        }
        if l.bookmarks_row.is_empty()&&!l.bookmark_overflow.is_empty(){
            let r=l.bookmark_overflow;self.button_fill(cv,r,Hit::BookmarkOverflow,self.sf(4.0));
            let icon=self.sf(ICON_DIP as f32);let rect=rf(r);
            let area=RectF::new(rect.x+self.sf(8.0),rect.y+(rect.h-icon)/2.0,icon,icon);
            cv.glyph(glyph::FOLDER,area,self.sf(14.0),c(p.text));
            let x=area.right()+self.sf(6.0);
            cv.text(zsdesk_core::i18n::text("收藏夹"),RectF::new(x,rect.y,(rect.right()-x-self.sf(6.0)).max(0.0),rect.h),&self.ui_style(),c(p.text));
        }
        // Address box.
        let address = rf(l.address);
        let focused = self.address_editing;
        self.text_box(cv, address, focused, self.hover == Hit::Address && !focused);
        if !focused {
            let icon = self.sf(ICON_DIP as f32);
            let icon_rect = RectF::new(address.x + self.sf(10.0), address.y + (address.h - icon) / 2.0, icon, icon);
            if let Some(bitmap) = address_icon { cv.image(bitmap, pixel_aligned_icon(icon_rect), 1.0); }
            else { cv.glyph(if matches!(self.current_location(),ShellLocation::Search{..}) {glyph::SEARCH} else {glyph::FOLDER}, icon_rect, self.sf(14.0), c(p.text_secondary)); }
            for slot in &self.crumb_slots {
                let r = rf(slot.rect);
                let hovered = self.hover_crumb == Some(slot.part);
                let open = self.open_chevron == Some(slot.part);
                if open { cv.round(r, self.sf(4.0), c(p.pressed)); } else if hovered { cv.round(r, self.sf(4.0), c(p.hover)); }
                match slot.part {
                    CrumbPart::Crumb(i) => {
                        let title = &self.crumbs[i].title;
                        cv.text(title, r, &self.ui_style().align(Align::Center), c(p.text));
                    }
                    CrumbPart::Chevron(_) => cv.glyph(if open { glyph::CHEVRON_DOWN } else { glyph::CHEVRON_RIGHT }, r, self.sf(9.0), c(p.text_secondary)),
                    CrumbPart::Overflow => cv.text("…", r, &self.ui_style().align(Align::Center), c(p.text)),
                }
            }
        }
        // Search box.
        {
            let search = rf(l.search);
            let search_focused = unsafe { GetFocus() } == self.search_edit;
            self.text_box(cv, search, search_focused, self.hover == Hit::Search && !search_focused);
            if !l.search_panel.apps.is_empty(){
                let count=self.search_controls().app_matches;
                let label=if count==0{zsdesk_core::i18n::text("应用").into()}else{format!("{} ({count})",zsdesk_core::i18n::text("应用"))};
                cv.text(&label,rf(l.search_panel.apps),&TextStyle::ui(self.sf(11.)).align(Align::Center),c(p.text_secondary));
            }
            if !l.search_panel.scope_toggle.is_empty(){
                let local=self.search_controls().scope.is_some();
                cv.glyph(if local{glyph::FOLDER}else{"\u{e7f1}"},rf(l.search_panel.scope_toggle),self.sf(14.0),c(p.text_secondary));
            }
            let glyph_rect = RectF::new(search.right() - self.sf(34.0), search.y, self.sf(30.0), search.h);
            cv.glyph(if self.search_panel.open { glyph::CLOSE_SMALL } else { glyph::SEARCH }, glyph_rect, self.sf(13.0), c(p.text_secondary));
        }
    }

    /// Windows 11 TextBox: rounded fill, hairline border and bottom stroke (accent when focused).
    fn text_box(&self, cv: &Canvas, r: RectF, focused: bool, hovered: bool) {
        let p = &self.palette;
        let radius = self.sf(4.0);
        let fill = if focused { c(p.input_focused) } else if hovered && p.mode == Mode::Light { Color::rgba8(0xF9, 0xF9, 0xF9, 0xFF) } else { c(p.input) };
        cv.round(r, radius, fill);
        cv.stroke_round(r, radius, c(p.input_border), 1.0);
        cv.push_clip(RectF::new(r.x, r.bottom() - radius, r.w, radius));
        if focused {
            cv.push_clip(RectF::new(r.x, r.bottom() - self.sf(2.0), r.w, self.sf(2.0)));
            cv.round(r, radius, c(p.accent));
            cv.pop_clip();
        } else {
            cv.push_clip(RectF::new(r.x, r.bottom() - 1.0, r.w, 1.0));
            cv.round(r, radius, c(p.input_underline).with_alpha(0.55));
            cv.pop_clip();
        }
        cv.pop_clip();
    }

    fn paint_commands(&self, cv: &Canvas) {
        let p = &self.palette;
        let l = &self.layout;
        let row = l.command_row;
        if row.is_empty() { return; }
        cv.line(row.x as f32, row.y as f32 + 0.5, row.right() as f32, row.y as f32 + 0.5, c(p.divider), 1.0);
        let selected = self.view_status.selected > 0;
        let can_paste = clipboard_has_files();
        for (id, rect) in &l.commands {
            let enabled = match id {
                CommandId::Cut | CommandId::Copy | CommandId::Rename | CommandId::Delete | CommandId::Share => selected,
                CommandId::ExtractHere => selected && self.current_location().as_path().is_some(),
                CommandId::Paste => can_paste,
                CommandId::Custom(index) => self.custom_command_enabled(*index as usize, selected),
                _ => true,
            };
            let hit = Hit::Command(*id);
            let toggled = (*id == CommandId::DetailsPane && self.session.ui.show_details) || (*id == CommandId::PreviewPane && (self.session.ui.show_preview || self.columns.active));
            if toggled { cv.round(rf(*rect), self.sf(4.0), c(p.pressed)); }
            if enabled { self.button_fill(cv, *rect, hit, self.sf(4.0)); }
            let color = if enabled { c(p.text) } else { c(p.text_disabled) };
            let r = rf(*rect);
            let draw_icon = |bounds:RectF| {
                let side=self.sf(16.0).min(bounds.h).min(bounds.w);
                let icon=RectF::new((bounds.x+(bounds.w-side)/2.).round(),(bounds.y+(bounds.h-side)/2.).round(),side,side);
                let accent=if enabled {c(p.accent)} else {color};
                match (id, id.preference()) {
                    (CommandId::Custom(index), _) => {
                        let key = self.session.ui.command_bar.custom.get(*index as usize).map_or("", |custom| custom.icon.as_str());
                        zsdesk_windows::shell::menu::paint_custom_command_icon(cv,icon,key,color,accent,c(p.layer));
                    }
                    (_, Some(item)) => zsdesk_windows::shell::menu::paint_command_icon(cv,icon,item,color,accent,c(p.layer)),
                    _ => {}
                }
            };
            if l.compact_commands {
                draw_icon(r);
                continue;
            }
            let label = match id {
                CommandId::Custom(index) => self.session.ui.command_bar.custom.get(*index as usize)
                    .filter(|custom| custom.show_label && !custom.name.trim().is_empty()).map(|custom| custom.name.trim())
                    .filter(|_| rect.width > self.s(40)),
                _ => id.label(),
            };
            match label {
                None => draw_icon(r),
                Some(label) => {
                    let icon = RectF::new(r.x + self.sf(8.0), r.y, self.sf(20.0), r.h);
                    draw_icon(icon);
                    let right = if id.has_dropdown() { r.right() - self.sf(20.0) } else { r.right() - self.sf(6.0) };
                    let x = icon.right() + self.sf(6.0);
                    cv.text(label, RectF::new(x, r.y, right - x, r.h), &self.ui_style(), color);
                    if id.has_dropdown() {
                        cv.glyph(glyph::CHEVRON_DOWN, RectF::new(r.right() - self.sf(20.0), r.y, self.sf(14.0), r.h), self.sf(8.0), color);
                    }
                }
            }
        }
        for sep in &l.separators { cv.fill(rf(*sep), c(p.divider)); }
    }

    fn paint_bookmarks(&self, cv: &Canvas, icons: &[Option<ID2D1Bitmap>]) {
        let p = &self.palette;
        let l = &self.layout;
        if l.bookmarks_row.is_empty() { return; }
        paint_chrome_layer(cv, l.bookmarks_row, c(self.palette.layer), crate::edition::THEMED && self.mica);
        if l.bookmarks_vertical{
            let r=l.bookmarks_row;if self.session.ui.navigation_divider.visible(self.hover==Hit::BookmarkSplitter,self.bookmark_resize.is_some()){cv.line(r.x as f32,r.y as f32,r.x as f32,r.bottom()as f32,c(p.divider),1.0);}
            cv.text(zsdesk_core::i18n::text("收藏夹"),rf(l.bookmarks_title),&self.ui_style(),c(p.text_secondary));
        }
        if self.session.bookmarks.is_empty() {
            let r = rf(l.bookmarks_row);
            let (text,y,h)=if l.bookmarks_vertical{(zsdesk_core::i18n::text("拖入文件夹或按 Ctrl+D"),l.bookmarks_title.bottom()as f32+self.sf(6.0),self.sf(32.0))}else{(zsdesk_core::i18n::text("将文件夹拖到这里，或按 Ctrl+D 收藏当前文件夹"),r.y,r.h)};
            cv.text(text, RectF::new(r.x + self.sf(14.0), y, r.w - self.sf(28.0), h), &self.ui_style(), c(p.text_secondary));
        }
        for (i, rect) in l.bookmarks.iter().enumerate() {
            let Some(index)=self.bookmark_index(i)else{continue;};
            if self.rename_id == Some(self.session.bookmarks[index].id) {
                let width = if l.bookmarks_vertical { rect.width } else { rect.width.max(self.s(140)) };
                self.text_box(cv, rf(LayoutRect::new(rect.x, rect.y, width, rect.height)), true, false);
                continue;
            }
            self.button_fill(cv, *rect, Hit::Bookmark(i), self.sf(4.0));
            if let Some(drag)=self.bookmark_drag.filter(|drag|drag.moved){if self.hover==Hit::Bookmark(i){
                let (at,start,length)=if l.bookmarks_vertical{(drag.point.y,rect.y,rect.height)}else{(drag.point.x,rect.x,rect.width)};
                if self.session.bookmarks[index].is_folder&&at>=start+length/4&&at<start+length-length/4{
                    cv.stroke_round(rf(*rect),self.sf(4.0),c(p.accent),self.sf(2.0));
                }else if l.bookmarks_vertical{let y=if at<start+length/2{rect.y}else{rect.bottom()}as f32;cv.line(rect.x as f32,y,rect.right()as f32,y,c(p.accent),self.sf(2.0));}
                else{let x=if at<start+length/2{rect.x}else{rect.right()}as f32;cv.line(x,rect.y as f32,x,rect.bottom()as f32,c(p.accent),self.sf(2.0));}
            }}
            let r = rf(*rect);
            let icon = self.sf(ICON_DIP as f32);
            let icon_rect = RectF::new(r.x + self.sf(8.0), r.y + (r.h - icon) / 2.0, icon, icon);
            match icons.get(i) {
                Some(Some(icon)) => cv.image(icon, pixel_aligned_icon(icon_rect), 1.0),
                _ => cv.glyph(glyph::FOLDER, icon_rect, self.sf(14.0), c(p.text)),
            }
            let x = icon_rect.right() + self.sf(6.0);
            cv.text(&self.session.bookmarks[index].display_name, RectF::new(x, r.y, r.right() - x - self.sf(6.0), r.h), &self.ui_style(), c(p.text));
        }
        if !l.bookmark_overflow.is_empty() {
            self.button_fill(cv, l.bookmark_overflow, Hit::BookmarkOverflow, self.sf(4.0));
            if l.bookmarks_vertical{cv.text(zsdesk_core::i18n::text("更多收藏…"),rf(l.bookmark_overflow),&self.ui_style(),c(p.text));}
            else{cv.glyph("\u{E76C}", rf(l.bookmark_overflow), self.sf(10.0), c(p.text));}
        }
        if let Some(index)=self.renamed_bookmark_index(){if !self.bookmark_order.iter().take(l.bookmarks.len()).any(|i|*i==index){self.text_box(cv,rf(self.bookmark_rect(index)),true,false);}}
    }

    fn paint_content(&self, cv: &Canvas) {
        let p = &self.palette;
        let l = &self.layout;
        cv.line(l.nav_row.x as f32, l.top as f32 - 0.5, l.nav_row.right() as f32, l.top as f32 - 0.5, c(p.divider), 1.0);
        // Visible only around the native children (splitter, empty tree area while loading).
        let content = LayoutRect::new(l.nav_row.x, l.top, l.nav_row.width, (l.status.y - l.top).max(0));
        cv.fill(rf(content), c(p.content));
        if self.columns.active{
            for (i,x) in [self.columns.bounds.right(),l.browser.right()].into_iter().enumerate(){
                if !self.session.ui.navigation_divider.visible(self.hover==Hit::ColumnDivider(i),false){continue;}
                cv.line(x as f32+0.5,l.browser.y as f32,x as f32+0.5,l.browser.bottom()as f32,c(p.divider),1.0);
            }
        }
        if self.session.ui.dual_pane {
            for (index,header) in l.pane_headers.iter().enumerate() {
                let active=(index==1)==self.active_pane_right;
                cv.fill(rf(*header),c(if active {p.layer}else{p.content}));
                let title=self.pane_title(index==1);
                cv.text(&title,RectF::new((header.x+self.s(10))as f32,header.y as f32,
                    (header.width-self.s(20)).max(0)as f32,header.height as f32),&self.ui_style(),c(if active{p.text}else{p.text_secondary}));
                cv.line(header.x as f32,header.bottom()as f32-1.0,header.right()as f32,header.bottom()as f32-1.0,
                    c(if active{p.accent}else{p.divider}),if active{2.0}else{1.0});
            }
            // A hairline divider like Windows 11 split views; the full gap stays
            // the drag target and shows a grip while hovered or dragged.
            let split=rf(l.pane_splitter);
            cv.fill(split,c(p.content));
            let middle=(split.x+split.w/2.0).floor()+0.5;
            if self.session.ui.navigation_divider.visible(self.hover==Hit::PaneSplitter,self.pane_splitter_drag.is_some()){
            if self.hover==Hit::PaneSplitter || self.pane_splitter_drag.is_some() {
                let grip=self.sf(3.0);
                cv.round(RectF::new(middle-grip/2.0,split.y,grip,split.h),grip/2.0,c(p.text_secondary).with_alpha(0.55));
            } else {
                cv.line(middle,split.y,middle,split.bottom(),c(p.divider),1.0);
            }}
        }
        if let Some(rect)=self.preview_rect{
            let grip_width=self.s(8) as f32;
            let x=rect.x as f32-grip_width/2.0;
            cv.line(x,rect.y as f32,x,rect.bottom() as f32,c(p.divider),1.0);
            let mid=(rect.y+rect.height/2) as f32;
            cv.round(RectF::new(x-self.sf(1.5),mid-self.sf(14.0),self.sf(3.0),self.sf(28.0)),self.sf(1.5),
                c(if self.hover==Hit::PreviewSplitter||self.preview_resize.is_some(){p.accent}else{p.text_secondary}));
        }
        if !l.bookmark_splitter.is_empty()&&self.session.ui.navigation_divider.visible(self.hover==Hit::BookmarkSplitter,self.bookmark_resize.is_some())&&(self.hover==Hit::BookmarkSplitter||self.bookmark_resize.is_some()){cv.fill(rf(l.bookmark_splitter),c(p.hover));}
        if !l.splitter.is_empty() && self.session.ui.navigation_divider.visible(self.hover==Hit::Splitter,self.splitter_drag.is_some()) {
            let x = l.splitter.x as f32 + l.splitter.width as f32 / 2.0;
            cv.line(x, l.splitter.y as f32, x, l.splitter.bottom() as f32, c(p.divider), 1.0);
        }
    }

    fn paint_status(&self, cv: &Canvas) {
        let p = &self.palette;
        let l = &self.layout;
        let folder_progress=self.folder_sizes.progress();
        if l.status.is_empty() {
            // Transient messages sit at the right end of the command bar.
            let message = if self.status.is_empty() {
                self.search_progress.as_deref().or(folder_progress.as_deref()).unwrap_or("")
            } else { &self.status };
            if message.is_empty() || l.command_row.is_empty() { return; }
            let row = rf(l.command_row);
            let panes = [CommandId::PreviewPane, CommandId::DetailsPane];
            let left = l.commands.iter().filter(|(id, _)| !panes.contains(id)).map(|(_, r)| r.right()).max().unwrap_or(0) as f32 + self.sf(16.0);
            let right = l.commands.iter().filter(|(id, _)| panes.contains(id)).map(|(_, r)| r.x).min().map_or(row.right() - self.sf(12.0), |x| x as f32 - self.sf(12.0));
            cv.text(message, RectF::new(left, row.y, (right - left).max(0.0), row.h), &self.ui_style().align(Align::End),
                c(if status_is_error(&self.status) { p.danger } else { p.text_secondary }));
            return;
        }
        let r = rf(l.status);
        cv.fill(r, c(p.content));
        let mut text = zsdesk_core::tr_format!("{} 个项目", self.view_status.items);
        if self.view_status.selected > 0 {
            text.push_str(&zsdesk_core::tr_format!("    选中 {} 个项目", self.view_status.selected));
            if let Some(bytes) = self.view_status.selected_bytes { text.push_str(&format!("  {}", format_size(bytes))); }
        }
        let style = TextStyle::ui(self.sf(UI_TEXT - 0.5));
        let mut left = r.x + self.sf(12.0);
        if let Some((label,[red,green,blue]))=self.selected_color.and_then(file_colors::color) {
            let size=self.sf(10.0);
            cv.round(RectF::new(left,r.y+(r.h-size)/2.0,size,size),size/2.0,Color::rgba8(red,green,blue,255));
            left+=size+self.sf(5.0);
            text=format!("{}   {text}",zsdesk_core::i18n::text(label));
        }
        if let Some(filter)=&self.folder_filter {text.push_str(&format!("    {} {}",zsdesk_core::i18n::text("筛选"),filter.value));}
        let (w, _) = cv.gfx().measure(&text, &style, r.w);
        cv.text(&text, RectF::new(left, r.y, w + 2.0, r.h), &style, c(p.text_secondary));
        if !self.status.is_empty() || self.search_progress.is_some() || folder_progress.is_some() {
            let x = left + w + self.sf(24.0);
            let text=if self.status.is_empty(){self.search_progress.as_deref().or(folder_progress.as_deref()).unwrap_or("")}else{&self.status};
            cv.text(text, RectF::new(x, r.y, (l.status_columns.x as f32 - x - self.sf(8.0)).max(0.0), r.h), &style,
                c(if status_is_error(&self.status) {p.danger} else {p.text_secondary}));
        }
        let (mode, _) = self.view_mode;
        for (rect, hit, g, on) in [(l.status_columns,Hit::StatusColumns,"",self.columns.active),(l.status_dual_pane,Hit::StatusDualPane,glyph::DUAL_PANE,self.session.ui.dual_pane),
            (l.status_details, Hit::StatusDetails, glyph::DETAILS_VIEW, mode == 4), (l.status_tiles, Hit::StatusTiles, glyph::TILES_VIEW, mode == 1)] {
            if on { cv.round(rf(rect), self.sf(4.0), c(p.pressed)); cv.round(RectF::new(rect.x as f32 + self.sf(9.0), rect.bottom() as f32 - self.sf(3.0), rect.width as f32 - self.sf(18.0), self.sf(2.0)), self.sf(1.0), c(p.accent)); }
            self.button_fill(cv, rect, hit, self.sf(4.0));
            if hit==Hit::StatusColumns {
                let w=self.sf(15.0);let h=self.sf(12.0);
                let left=rect.x as f32+(rect.width as f32-w)*0.5;let top=rect.y as f32+(rect.height as f32-h)*0.5;
                cv.stroke_round(RectF::new(left,top,w,h),self.sf(2.0),c(p.text),self.sf(1.0));
                for x in [left+w/3.0,left+2.0*w/3.0]{cv.line(x,top+1.0,x,top+h-1.0,c(p.text),self.sf(1.0));}
            } else {cv.glyph(g, rf(rect), self.sf(12.0), c(p.text));}
        }
    }

    /// Lays out the breadcrumb inside the address box (overflow collapses leading crumbs).
    pub(super) fn layout_crumbs(&mut self) {
        self.crumb_slots.clear();
        let Some(gfx) = self.gfx.as_ref() else { return };
        let a = self.layout.address;
        if a.is_empty() || self.crumbs.is_empty() { return; }
        let style = self.ui_style();
        let pad = self.s(6);
        let widths: Vec<i32> = self.crumbs.iter().map(|c| gfx.measure(&c.title, &style, 2000.0).0 as i32 + pad * 2).collect();
        self.crumb_slots = breadcrumb_geometry(a, &widths, self.interface_dpi());
    }

    pub(super) fn crumb_at(&self, x: i32, y: i32) -> Option<CrumbPart> {
        if self.address_editing || !self.layout.address.contains(x, y) { return None; }
        self.crumb_slots.iter().find(|s| s.rect.contains(x, y)).map(|s| s.part)
    }

    pub(super) fn measure_bookmarks(&mut self) {
        use zsdesk_core::model::explorer::BookmarkDisplay;
        self.bookmark_order=if !self.session.ui.show_bookmarks || self.session.ui.bookmark_display==BookmarkDisplay::Dropdown{Vec::new()}
            else if self.session.ui.bookmark_display==BookmarkDisplay::Categories{self.session.bookmarks.iter().enumerate().filter_map(|(i,b)|b.parent_id.is_none().then_some(i)).collect()}
            else{self.session.visible_bookmarks()};
        let Some(gfx) = &self.gfx else { self.bookmark_widths.clear(); return; };
        let style = self.ui_style();
        let padding = self.s(8) + self.s(ICON_DIP) + self.s(6) + self.s(10);
        let max_width = self.s(220);
        let width = |label: &str| (gfx.measure(label, &style, 600.0).0 as i32 + padding).min(max_width);
        self.bookmark_widths = if self.session.ui.show_bookmarks && self.session.ui.bookmark_display == BookmarkDisplay::Dropdown {
            vec![width(zsdesk_core::i18n::text("收藏夹"))]
        } else {
            self.bookmark_order.iter().map(|&i| width(&self.session.bookmarks[i].display_name)).collect()
        };
        // Custom command buttons: icon (8 + 20 + 6) + label + 10, at most 180 DIP.
        let padding = self.s(8 + 20 + 6 + 10);
        let max_width = self.s(180);
        self.custom_command_widths = self.session.ui.command_bar.custom.iter().map(|custom| {
            let name = custom.name.trim();
            if !custom.show_label || name.is_empty() { 0 } else { (gfx.measure(name, &style, 600.0).0.ceil() as i32 + padding).min(max_width) }
        }).collect();
    }
}

fn breadcrumb_geometry(address: LayoutRect, widths: &[i32], dpi: u32) -> Vec<CrumbSlot> {
    let s = |value| scale(value, dpi);
    let mut slots = Vec::new();
    if address.is_empty() || widths.is_empty() { return slots; }
    let mut x = address.x + s(10 + ICON_DIP + 4);
    let end = address.right() - s(8);
    let y = address.y + s(4);
    let height = (address.height - s(8)).max(0);
    if x >= end || height == 0 { return slots; }
    let chevron = s(18);
    let overflow = s(26);
    let mut first = 0;
    while first + 1 < widths.len()
        && widths[first..].iter().map(|width| i64::from(*width + chevron)).sum::<i64>()
            + if first > 0 { i64::from(overflow) } else { 0 } > i64::from(end - x) {
        first += 1;
    }
    if first > 0 && end - x >= overflow + s(24) {
        slots.push(CrumbSlot { part: CrumbPart::Overflow, rect: LayoutRect::new(x, y, overflow, height) });
        x += overflow;
    }
    for (index, desired) in widths.iter().enumerate().skip(first) {
        let remaining = end - x;
        if remaining <= 0 { break; }
        let arrow = if remaining >= s(24) + chevron { chevron } else { 0 };
        let width = (*desired).max(0).min(remaining - arrow);
        if width == 0 { break; }
        slots.push(CrumbSlot { part: CrumbPart::Crumb(index), rect: LayoutRect::new(x, y, width, height) });
        x += width;
        if arrow > 0 {
            slots.push(CrumbSlot { part: CrumbPart::Chevron(index), rect: LayoutRect::new(x, y, arrow, height) });
            x += arrow;
        }
    }
    slots
}

fn resolve_icon(location: &ShellLocation, px: i32) -> Option<icons::OwnedIcon> {
    if matches!(location,ShellLocation::Search{..}){return None;}
    // Network paths may be offline: resolve them from the name alone.
    if let ShellLocation::Path(path) = location {
        let text = path.to_string_lossy();
        if text.starts_with(r"\\") {
            // The location is a directory even when its final component has a dot.
            // Avoid passing a potentially overlong UNC path to SHGetFileInfoW.
            let index = icons::icon_index_for_name("folder", true)?;
            return icons::system_icon(index, px).map(icons::OwnedIcon);
        }
    }
    let pidl = pidl::location_pidl(location)?;
    icons::pidl_icon(&pidl, px)
}

#[cfg(test)]
#[test]
fn bookmark_presentation_sizes_each_visible_label_at_each_scale() {
    use zsdesk_core::model::explorer::{Bookmark, BookmarkDisplay};
    unsafe { OleInitialize(None) }.unwrap();
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { OleUninitialize(); } } }
    let _apartment = Apartment;
    let mut session = ExplorerSession::default();
    session.ui.show_bookmarks = true;
    session.bookmarks = vec![
        Bookmark::link(1, "扫描".into(), ShellLocation::ThisPc, None),
        Bookmark::folder(2, "工程分类".into(), None),
        Bookmark::link(3, "工程文件".repeat(20), ShellLocation::ThisPc, Some(2)),
    ];
    let mut state = WindowState::new(session, std::env::temp_dir().join("zsdesk-bookmark-test.json"), None, false);
    state.gfx = Some(Gfx::new("Segoe UI").unwrap());
    for dpi in [96, 120, 144, 192] {
        state.dpi = dpi;
        state.session.ui.bookmark_display = BookmarkDisplay::Expanded;
        state.measure_bookmarks();
        let expanded = state.bookmark_widths.clone();
        assert_eq!(expanded.len(), 3);
        assert!(expanded[0] < expanded[1] && expanded[1] < expanded[2]);
        assert_eq!(expanded[2], state.s(220));

        state.session.ui.bookmark_display = BookmarkDisplay::Categories;
        state.measure_bookmarks();
        assert_eq!(state.bookmark_widths, expanded[..2]);

        state.session.ui.bookmark_display = BookmarkDisplay::Dropdown;
        state.measure_bookmarks();
        let label = zsdesk_core::i18n::text("收藏夹");
        let text_width = state.gfx.as_ref().unwrap().measure(label, &state.ui_style(), 600.0).0 as i32;
        let padding = state.s(8) + state.s(16) + state.s(6) + state.s(10);
        assert_eq!(state.bookmark_widths, vec![(text_width + padding).min(state.s(220))]);
    }
}

#[cfg(test)]
#[test]
fn bookmark_presentation_white_folder_retains_shell_shape_and_shading() {
    unsafe { OleInitialize(None) }.unwrap();
    struct Apartment;
    impl Drop for Apartment { fn drop(&mut self) { unsafe { OleUninitialize(); } } }
    let _apartment=Apartment;
    let gfx=Gfx::new("Segoe UI").unwrap();
    let index=icons::icon_index_for_name("folder",true).unwrap();
    for px in [16,24,32] {
        let icon=icons::OwnedIcon(icons::system_icon(index,px).unwrap());
        let source=gfx.wic_from_icon(icon.0).unwrap();
        let white=gfx.white_folder_icon(icon.0).unwrap();
        let (w,h)=Gfx::wic_size(&source);
        assert_eq!(Gfx::wic_size(&white),(w,h));
        let read=|s:&IWICBitmapSource| {
            let mut pixels=vec![0;(w*h*4) as usize];
            unsafe { s.CopyPixels(std::ptr::null(),w*4,&mut pixels) }.unwrap();
            pixels
        };
        let original=read(&source);
        let recolored=read(&white);
        for (a,b) in original.chunks_exact(4).zip(recolored.chunks_exact(4)) {
            assert_eq!(a[3],b[3]);
            assert!(b[0]==b[1] && b[1]==b[2] && b[2]<=b[3]);
            let luminance=(54*u32::from(a[2])+183*u32::from(a[1])+19*u32::from(a[0]))/256;
            assert_eq!(b[0],(luminance*4/3).min(u32::from(a[3])) as u8);
        }
        assert!(recolored.chunks_exact(4).any(|b| b[3] > 0));
    }
}

#[cfg(test)]
#[test]
fn long_dotted_share_directory_uses_the_stock_folder_icon() {
    use std::os::windows::ffi::OsStrExt;
    unsafe{OleInitialize(None)}.unwrap();
    struct Apartment; impl Drop for Apartment{fn drop(&mut self){unsafe{OleUninitialize();}}}
    let _apartment=Apartment;
    let mut path = PathBuf::from(r"\\offline.invalid\share");
    for _ in 0..35 { path.push("1234567890"); }
    path.push("report.v2");
    assert!(path.as_os_str().encode_wide().count()>260);
    let actual=resolve_icon(&ShellLocation::Path(path),16).expect("UNC folder icon");
    let expected=icons::system_icon(icons::icon_index_for_name("folder",true).unwrap(),16).map(icons::OwnedIcon).unwrap();
    // Compare the Shell icon pixels, independently of the handle identities.
    let gfx=Gfx::new("Segoe UI").unwrap();
    let render=|icon: &icons::OwnedIcon| {
        let surface=Surface::new(16,16).unwrap();
        let wic=gfx.wic_from_icon(icon.0).unwrap();
        let image=gfx.upload(&wic).unwrap();
        gfx.draw(&surface, |cv| cv.image(&image, RectF::new(0.,0.,16.,16.),1.)).unwrap();
        unsafe{std::slice::from_raw_parts(surface.bits,16*16*4)}.to_vec()
    };
    let pixels=render(&actual);assert!(pixels.iter().any(|&b| b!=0));assert_eq!(pixels,render(&expected));
}

fn clipboard_has_files() -> bool {
    zsdesk_windows::shell::file_transfer::has_paste_content()
}

#[cfg(test)]
mod icon_geometry_tests {
    use super::*;
    #[test]
    fn bitmap_icons_keep_integer_pixel_edges_at_fractional_scale() {
        let rect = pixel_aligned_icon(RectF::new(12.5, 7.5, 20.0, 20.0));
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (13.0, 8.0, 20.0, 20.0));
    }

    #[test]
    fn long_breadcrumbs_never_escape_narrow_or_offset_address_fields() {
        for dpi in [96, 120, 144, 192] { for offset in [0, 210] { for width in [30, 70, 120, 300] {
            let bounds = LayoutRect::new(scale(offset + 160, dpi), scale(80, dpi), scale(width, dpi), scale(32, dpi));
            let widths = [scale(90, dpi), scale(170, dpi), scale(700, dpi)];
            let slots = breadcrumb_geometry(bounds, &widths, dpi);
            for (index, slot) in slots.iter().enumerate() {
                assert!(slot.rect.x >= bounds.x && slot.rect.right() <= bounds.right());
                assert!(slot.rect.y >= bounds.y && slot.rect.bottom() <= bounds.bottom());
                assert!(!slot.rect.is_empty());
                if index > 0 { assert!(slots[index - 1].rect.right() <= slot.rect.x); }
            }
            if width >= 70 { assert!(slots.iter().any(|slot| slot.part == CrumbPart::Crumb(2))); }
        }}}
    }
}

/// Status text that reports a failure is drawn in the critical color; progress
/// and confirmations ("已复制 3 个路径") stay neutral.
fn status_is_error(text: &str) -> bool {
    let text=text.to_lowercase();
    ["失败","无法","错误","未找到","不支持","未保存","未更新","未启动","异常","超时","需要修复",
        "failed","cannot","error","not found","unsupported","not saved","not updated","not started","timed out","needs repair"]
        .iter().any(|word|text.contains(word))
}

#[cfg(test)]
mod status_tests {
    #[test]
    fn confirmations_are_not_painted_as_errors() {
        assert!(!super::status_is_error("已复制 3 个路径"));
        assert!(!super::status_is_error("下次登录 Windows 时将启动桌面格子"));
        assert!(super::status_is_error("操作失败：拒绝访问"));
        assert!(super::status_is_error("无法预览：文件被占用"));
    }
}
