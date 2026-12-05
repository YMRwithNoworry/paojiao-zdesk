use super::*;
use zsdesk_ui::menus;

const COLORS: [(&str, [u8; 3]); 6] = [
    ("红色", [221, 68, 64]),
    ("橙色", [226, 132, 36]),
    ("黄色", [191, 155, 26]),
    ("绿色", [49, 151, 74]),
    ("蓝色", [48, 120, 206]),
    ("紫色", [151, 84, 185]),
];
pub(super) fn color(id: u8) -> Option<(&'static str, [u8; 3])> {
    COLORS.get(id as usize).copied()
}

impl WindowState {
    pub(super) fn refresh_color(&mut self) {
        let color = if self.session.ui.hide_file_colors || self.session.ui.file_colors.is_empty() {
            None
        } else {
            self.browser.as_ref().and_then(|browser| {
                let paths = browser.selection_paths_limit(2);
                if let [path] = paths.as_slice() {
                    self.session
                        .ui
                        .file_colors
                        .get(std::path::Path::new(path))
                        .copied()
                } else {
                    None
                }
            })
        };
        if color != self.selected_color {
            self.selected_color = color;
            self.invalidate_rect(self.layout.status);
        }
    }
    pub(super) fn colors_menu(&mut self) -> anyhow::Result<()> {
        let paths = self
            .browser
            .as_ref()
            .map(|browser| browser.selection_paths_limit(8193))
            .unwrap_or_default();
        let assign = !paths.is_empty()
            && paths.len() <= 8192
            && paths.iter().all(|p| std::path::Path::new(p).is_absolute());
        let mut menu = Vec::new();
        let mut browse = Vec::new();
        for (id, (label, _)) in COLORS.iter().enumerate() {
            menu.push(menus::entry(
                zsdesk_core::i18n::text(label),
                &format!("set-{id}"),
                assign,
                self.selected_color == Some(id as u8),
            ));
            let files = self
                .session
                .ui
                .file_colors
                .iter()
                .filter(|(_, v)| **v == id as u8)
                .map(|(path, _)| {
                    let index = browse.len();
                    browse.push(path.clone());
                    menus::submenu(
                        &path.to_string_lossy(),
                        vec![
                            menus::item(
                                zsdesk_core::i18n::text("打开文件所在位置"),
                                &format!("jump-{index}"),
                            ),
                            menus::item(
                                zsdesk_core::i18n::text("移除颜色标签"),
                                &format!("clear-{index}"),
                            ),
                        ],
                    )
                })
                .collect::<Vec<_>>();
            if !files.is_empty() {
                menu.push(menus::submenu(
                    &format!("{} · {}", zsdesk_core::i18n::text(label), files.len()),
                    files,
                ));
            }
        }
        menu.push(menus::entry(
            zsdesk_core::i18n::text("移除颜色标签"),
            "remove",
            assign,
            false,
        ));
        menu.push(menus::entry(
            zsdesk_core::i18n::text("显示颜色标签"),
            "visible",
            true,
            !self.session.ui.hide_file_colors,
        ));
        let Some(choice) = super::input::popup(self.hwnd, &menus::menu(menu), None) else {
            return Ok(());
        };
        if let Some(path) = choice
            .strip_prefix("clear-")
            .and_then(|v| v.parse::<usize>().ok())
            .and_then(|i| browse.get(i))
        {
            self.session.ui.file_colors = storage::update_shared_ui(&self.config_path, |ui| {
                ui.file_colors.remove(path);
                ui.file_colors.clone()
            })?;
            self.refresh_color();
            return Ok(());
        }
        if let Some(i) = choice
            .strip_prefix("jump-")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if let Some(path) = browse.get(i) {
                if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                    unsafe {
                        self.open_requested(crate::instance::OpenRequest {
                            location: ShellLocation::Path(parent.into()),
                            selection: Some(name.into()),
                            selections: Vec::new(),
                        });
                    }
                }
            }
            return Ok(());
        }
        let selected = choice
            .strip_prefix("set-")
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|v| color(*v).is_some());
        let (colors, hidden) = storage::update_shared_ui(&self.config_path, |ui| {
            if choice == "visible" {
                ui.hide_file_colors = !ui.hide_file_colors;
            } else if assign {
                for path in &paths {
                    if let Some(id) = selected {
                        ui.file_colors.insert(PathBuf::from(path), id);
                    } else if choice == "remove" {
                        ui.file_colors.remove(std::path::Path::new(path));
                    }
                }
            }
            (ui.file_colors.clone(), ui.hide_file_colors)
        })?;
        self.session.ui.file_colors = colors;
        self.session.ui.hide_file_colors = hidden;
        self.refresh_color();
        Ok(())
    }
}
