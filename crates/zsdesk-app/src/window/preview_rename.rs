use super::{Duration, Instant, PreviewProcess, ViewSnapshot, TIMER};
use std::path::Path;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsChild, SetTimer};
pub(in crate::window) struct RenamePause {
    selection: ViewSnapshot,
    item: Vec<u8>,
    releases: Vec<std::sync::mpsc::Receiver<()>>,
    started_editor: Option<Instant>,
    saw_editor: bool,
    restore_quick: bool,
}
fn waiting_for_release(receipts: &mut Vec<std::sync::mpsc::Receiver<()>>) -> bool {
    receipts.retain(|r| matches!(r.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
    !receipts.is_empty()
}
fn keep_editor_pause(editing: bool, seen: bool, elapsed: Duration) -> bool {
    editing || (!seen && elapsed < Duration::from_millis(700))
}
impl RenamePause {
    pub(in crate::window) fn begin(
        slot: &crate::window::Slot,
        quick: &mut Option<PreviewProcess>,
        pane: &mut Option<PreviewProcess>,
        worker_path: Option<&Path>,
    ) -> Option<Self> {
        let selection = ViewSnapshot::capture(slot)?;
        if let Some(expected) = worker_path {
            if selection.selected_path(slot).as_deref() != Some(expected) {
                return None;
            }
        }
        let view = selection.view(slot)?;
        use windows::{
            core::Interface,
            Win32::UI::Shell::{IFolderView2, SVGIO_SELECTION},
        };
        if unsafe { view.cast::<IFolderView2>().ok()?.ItemCount(SVGIO_SELECTION) }.ok()? != 1 {
            return None;
        }
        let items = unsafe { view.cast::<IFolderView2>().ok()?.GetSelection(false) }.ok()?;
        let item = zsdesk_windows::shell::pidl::item_pidl(&unsafe { items.GetItemAt(0) }.ok()?)?;
        if !selection.current(slot, true) {
            return None;
        }
        let restore_quick = quick.as_ref().is_some_and(|p| p.is_open() && !p.is_hover());
        let releases = [quick.take(), pane.take()]
            .into_iter()
            .flatten()
            .filter_map(|mut child| child.retire())
            .collect();
        unsafe {
            SetTimer(Some(selection.owner()), TIMER, 40, None);
        }
        Some(Self {
            selection,
            item,
            releases,
            started_editor: None,
            saw_editor: false,
            restore_quick,
        })
    }
    pub(in crate::window) fn reopen_quick(
        &self,
        slot: &crate::window::Slot,
    ) -> Option<(
        std::path::PathBuf,
        zsdesk_core::model::explorer::PreviewProviderPreference,
        bool,
    )> {
        if !self.restore_quick
            || self.started_editor.is_none()
            || !self.selection.current(slot, false)
            || unsafe { GetForegroundWindow() } != self.selection.owner()
        {
            return None;
        }
        super::selected_preview_request(slot)
    }
    pub(in crate::window) fn waiting(&self) -> bool {
        self.started_editor.is_none()
    }
    pub(in crate::window) fn tick(&mut self, slot: &crate::window::Slot) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
        if !self.selection.current(slot, false) {
            return false;
        }
        if let Some(start) = self.started_editor {
            let focus = unsafe { GetFocus() };
            let editing = unsafe { IsChild(self.selection.window(), focus) }.as_bool()
                && crate::window::text_input_window(focus);
            self.saw_editor |= editing;
            return keep_editor_pause(editing, self.saw_editor, start.elapsed());
        }
        if waiting_for_release(&mut self.releases) {
            return true;
        }
        let owner = self.selection.owner();
        if unsafe { GetForegroundWindow() } != owner {
            return false;
        }
        let Some(view) = self.selection.view(slot) else {
            return false;
        };
        let _ = unsafe { SetFocus(Some(self.selection.window())) };
        use windows::{core::Interface, Win32::UI::Shell::IFolderView2};
        let same = (|| {
            let live = unsafe { view.cast::<IFolderView2>().ok()?.GetSelection(false) }.ok()?;
            if unsafe { live.GetCount() }.ok()? != 1 {
                return None;
            }
            let actual =
                zsdesk_windows::shell::pidl::item_pidl(&unsafe { live.GetItemAt(0) }.ok()?)?;
            Some(
                actual == self.item
                    || zsdesk_windows::shell::menu::same_item_identities(
                        std::slice::from_ref(&actual),
                        std::slice::from_ref(&self.item),
                    ),
            )
        })();
        if same != Some(true) || !self.selection.current(slot, false) {
            return false;
        }
        let result = crate::window::keyboard::execute(
            &view,
            owner,
            crate::window::keyboard::FileShortcut::Rename,
        );
        if let Err(error) = result {
            if let Ok(mut slot) = slot.try_borrow_mut() {
                if let Some(state) = slot.as_mut() {
                    state.show_message(error.to_string());
                }
            }
            return false;
        }
        self.started_editor = Some(Instant::now());
        true
    }
}

#[cfg(test)]
mod rename_pause_tests {
    use super::*;
    #[test]
    fn rename_waits_for_all_preview_file_handles_and_finishes_on_editor_exit() -> anyhow::Result<()>
    {
        use std::{fs, os::windows::fs::OpenOptionsExt, sync::mpsc};
        let path = std::env::temp_dir().join(format!("zsdesk-rename-{}.txt", std::process::id()));
        fs::write(&path, "preview")?;
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)?;
        let target = path.with_extension("renamed");
        let (p1, r1) = mpsc::channel();
        let (p2, r2) = mpsc::channel();
        let mut receipts = vec![r1, r2];
        p1.send(())?;
        assert!(waiting_for_release(&mut receipts));
        assert!(fs::rename(&path, &target).is_err());
        drop(locked);
        p2.send(())?;
        assert!(!waiting_for_release(&mut receipts));
        fs::rename(&path, &target)?;
        fs::remove_file(target)?;
        assert!(keep_editor_pause(false, false, Duration::ZERO));
        assert!(keep_editor_pause(true, true, Duration::from_secs(3)));
        assert!(!keep_editor_pause(false, true, Duration::from_millis(10)));
        assert!(!keep_editor_pause(false, false, Duration::from_secs(2)));
        Ok(())
    }
}
