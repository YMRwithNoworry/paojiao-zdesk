//! Shell enumeration is serialized off the fence input thread. Jobs carry data only.
use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
};
use zsdesk_windows::desktop::{self, ShellEntry};

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Source {
    Desktop(Vec<String>),
    Folder(u64, PathBuf),
}
impl Source {
    fn key(&self) -> Option<u64> {
        match self {
            Self::Desktop(_) => None,
            Self::Folder(id, _) => Some(*id),
        }
    }
}
type Snapshot = Result<Vec<ShellEntry>, ()>;
struct Running {
    source: Source,
    receive: Receiver<Snapshot>,
    valid: bool,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Running {
    fn cancel(&mut self) {
        if self.valid {
            self.valid = false;
            if let Some(thread) = self.thread.as_ref().filter(|t| !t.is_finished()) {
                use std::os::windows::io::AsRawHandle;
                use windows::Win32::{Foundation::HANDLE, System::IO::CancelSynchronousIo};
                let _ = unsafe { CancelSynchronousIo(HANDLE(thread.as_raw_handle())) };
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Source>,
    running: Option<Running>,
}
impl Drop for Queue {
    fn drop(&mut self) {
        if let Some(run) = &mut self.running {
            run.cancel();
        }
    }
}
impl Queue {
    pub fn idle(&self) -> bool {
        self.pending.is_empty() && self.running.is_none()
    }
    pub fn contains(&self, key: Option<u64>) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| r.valid && r.source.key() == key)
            || self.pending.iter().any(|s| s.key() == key)
    }
    pub fn invalidate(&mut self, key: Option<u64>) {
        if let Some(run) = self.running.as_mut().filter(|r| r.source.key() == key) {
            run.cancel();
        }
        self.pending.retain(|s| s.key() != key);
    }
    pub fn request(&mut self, source: Source) {
        let key = source.key();
        self.pending.retain(|job| job.key() != key);
        if let Some(run) = self
            .running
            .as_mut()
            .filter(|run| run.source.key() == key && run.source != source)
        {
            run.cancel();
        }
        self.pending.push_back(source);
        self.start();
    }
    fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(source) = self.pending.pop_front() else {
            return;
        };
        let (tx, receive) = mpsc::channel();
        let task = source.clone();
        // A spawn failure disconnects the channel and is reported as a failed scan.
        let thread = std::thread::Builder::new()
            .name("zsdesk-fence-inventory".into())
            .spawn(move || {
                use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
                if unsafe { OleInitialize(None) }.is_err() {
                    return;
                }
                struct Apartment;
                impl Drop for Apartment {
                    fn drop(&mut self) {
                        unsafe {
                            OleUninitialize();
                        }
                    }
                }
                let _apartment = Apartment;
                let result = match task {
                    Source::Desktop(keys) => {
                        let mut entries = desktop::enumerate_desktop();
                        restore_members(&mut entries, &keys);
                        Ok(entries)
                    }
                    Source::Folder(_, path) => desktop::enumerate_folder(&path).map_err(|_| ()),
                };
                let _ = tx.send(result);
            });
        self.running = Some(Running {
            source,
            receive,
            valid: true,
            thread: thread.ok(),
        });
    }
    pub fn poll(&mut self) -> Option<(Source, Snapshot)> {
        let result = match self.running.as_ref()?.receive.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(()),
        };
        let run = self.running.take()?;
        self.start();
        run.valid.then_some((run.source, result))
    }
}
pub(super) fn restore_members<'a>(
    entries: &mut Vec<ShellEntry>,
    keys: impl IntoIterator<Item = &'a String>,
) {
    let mut known: HashSet<String> = entries.iter().map(|e| e.key.to_lowercase()).collect();
    for key in keys {
        if known.contains(&key.to_lowercase()) {
            continue;
        }
        if let Some(entry) = desktop::entry_from_parsing_name(key) {
            if let Some(existing) = entries.iter_mut().find(|e| e.pidl == entry.pidl) {
                known.remove(&existing.key.to_lowercase());
                existing.key = key.clone();
                known.insert(key.to_lowercase());
            } else if known.insert(entry.key.to_lowercase()) {
                entries.push(entry);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_scan_returns_real_entries_without_running_shell_on_the_caller() -> anyhow::Result<()>
    {
        let dir =
            std::env::temp_dir().join(format!("zsdesk-folder-snapshot-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _fixture = Fixture(dir.clone());
        let fixture_file = dir.join("test.txt");
        std::fs::write(&fixture_file, b"snapshot")?;
        let expected = fixture_file.canonicalize()?;
        let mut queue = Queue::default();
        queue.request(Source::Folder(8, dir.clone()));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
        loop {
            if let Some((source, result)) = queue.poll() {
                assert!(matches!(source,Source::Folder(8,path) if path==dir));
                assert!(result
                    .unwrap()
                    .iter()
                    .filter_map(|e| e.path.as_ref())
                    .filter_map(|path| path.canonicalize().ok())
                    .any(|path| path == expected), "missing fixture {expected:?}");
                assert!(queue.idle());
                break;
            }
            anyhow::ensure!(std::time::Instant::now() < deadline, "inventory timeout");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Ok(())
    }
    #[test]
    fn replacement_jobs_never_publish_a_superseded_directory() {
        let (tx, receive) = mpsc::channel();
        let mut queue = Queue {
            running: Some(Running {
                source: Source::Folder(1, "old".into()),
                receive,
                valid: true,
                thread: None,
            }),
            pending: VecDeque::new(),
        };
        queue.request(Source::Folder(1, "next".into()));
        queue.request(Source::Folder(1, "newest".into()));
        assert_eq!(queue.pending.len(), 1);
        assert!(queue.poll().is_none());
        queue.invalidate(Some(1));
        tx.send(Ok(Vec::new())).unwrap();
        assert!(queue.poll().is_none() && queue.idle());
    }
}
