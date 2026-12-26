use super::{BoardMemory, BoardScope, Composer, Draft, HISTORY_LIMIT, History, HistoryEntry, LINES, Saved, Staged, TextInput};
use super::super::{Viewer, board_tabs::BoardKey, connect::atomic_private_write};
use gpui::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::{HashMap, HashSet}, fs, io, path::{Path, PathBuf}, sync::Arc};

#[derive(Default)]
pub(super) struct Disk {
    dir: Option<PathBuf>,
    requested: HashSet<BoardScope>,
    loaded: HashMap<BoardScope, [u8; 32]>,
}

impl Disk {
    pub(super) fn new(config: Option<&Path>) -> Self {
        Self { dir: config.map(|path| path.join("prompts")), ..Self::default() }
    }

    pub(super) fn file(&self, scope: &BoardScope) -> Option<PathBuf> {
        let link = scope.0.as_ref()?;
        let key = BoardKey::new(link.clone(), scope.1.clone()).viewport_id();
        Some(self.dir.as_ref()?.join(format!("{key:016x}.json")))
    }
}

#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct Content {
    text: String,
    tokens: Vec<Staged>,
}

impl Content {
    fn is_empty(&self) -> bool { self.text.is_empty() && self.tokens.is_empty() }

    fn digest(&self) -> io::Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(self)?).into())
    }

    fn into_draft(self) -> Draft {
        Draft { input: TextInput::new(self.text, LINES), tokens: self.tokens, ..Draft::default() }
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Archive {
    draft: Content,
    history: HashMap<String, Vec<Content>>,
    targets: Vec<String>,
    targets_chosen: bool,
}

impl Archive {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        Ok(serde_json::from_reader(io::BufReader::new(fs::File::open(path)?))?)
    }

    pub(super) fn baseline(&self) -> io::Result<([u8; 32], u64)> {
        let last_token = self.draft.tokens.iter().chain(self.history.values().flatten().flat_map(|entry| &entry.tokens))
            .map(|token| token.order).max().unwrap_or(0);
        Ok((self.draft.digest()?, last_token))
    }

    fn merge(memory: BoardMemory, previous: Option<Self>, baseline: Option<&[u8; 32]>) -> io::Result<Self> {
        let draft = Content { text: memory.draft.input.into_text(), tokens: memory.draft.tokens };
        let mut displaced = None;
        let mut next = if let Some(mut previous) = previous {
            // Closing a window that never changed its draft must not undo another window's edit.
            let unchanged = match baseline {
                Some(hash) => draft.digest()? == *hash,
                None => draft.is_empty(),
            };
            if unchanged {
                if memory.history.values().flatten().any(|entry| entry.id > HISTORY_LIMIT as u64) {
                    previous.targets = memory.targets;
                    previous.targets_chosen = memory.targets_chosen;
                }
                previous
            } else {
                // When both windows edited the draft, keep the first to close in the other's history.
                if !previous.draft.is_empty() && previous.draft != draft
                    && match baseline {
                        Some(hash) => previous.draft.digest()? != *hash,
                        None => true,
                    }
                {
                    displaced = Some(previous.draft);
                }
                Self { draft, history: previous.history, targets: memory.targets, targets_chosen: memory.targets_chosen }
            }
        } else {
            Self { draft, history: HashMap::new(), targets: memory.targets, targets_chosen: memory.targets_chosen }
        };
        for (target, entries) in memory.history {
            let history = next.history.entry(target).or_default();
            let has_disk_history = !history.is_empty();
            for entry in entries {
                if has_disk_history && entry.id <= HISTORY_LIMIT as u64 { continue; }
                let Saved { text, tokens, .. } = Arc::try_unwrap(entry).map_or_else(|entry| entry.saved.clone(), |entry| entry.saved);
                history.push(Content { text, tokens });
            }
            history.drain(..history.len().saturating_sub(HISTORY_LIMIT));
        }
        if let Some(draft) = displaced {
            let history = next.history.entry(next.targets.first().cloned().unwrap_or_default()).or_default();
            if history.len() == HISTORY_LIMIT { history.remove(0); }
            history.push(draft);
        }
        Ok(next)
    }
}

fn restore_history(scope: &BoardScope, history: &mut History, archive: HashMap<String, Vec<Content>>) {
    for (target, mut saved) in archive {
        let entries = history.entry(target).or_default();
        // History already recorded in this window stays newer than anything read from disk.
        let remove = (saved.len() + entries.len()).saturating_sub(HISTORY_LIMIT);
        saved.drain(..remove.min(saved.len()));
        if saved.is_empty() { continue; }
        let mut restored = Vec::with_capacity(saved.len() + entries.len());
        for (index, Content { text, tokens }) in saved.into_iter().enumerate() {
            restored.push(Arc::new(HistoryEntry { id: index as u64 + 1, saved: Saved { text, tokens, board: scope.clone() } }));
        }
        restored.append(entries);
        *entries = restored;
    }
}

impl Composer {
    pub(in super::super) fn read_archive(&mut self, cx: &mut Context<Viewer>) {
        if self.disk.dir.is_none() || self.disk.requested.contains(&self.board) { return; }
        let Some(path) = self.disk.file(&self.board) else { return };
        let scope = self.board.clone();
        self.disk.requested.insert(scope.clone());
        cx.spawn(async move |viewer, cx| {
            let loaded = smol::unblock(move || {
                let archive = Archive::read(&path)?;
                let baseline = archive.baseline()?;
                Ok::<_, io::Error>((archive, baseline))
            }).await;
            let (archive, baseline) = match loaded {
                Ok(saved) => saved,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return,
                Err(error) => {
                    eprintln!("easl: couldn't read the saved Prompt: {error}");
                    return;
                }
            };
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.composer.restore_archive(scope, archive, baseline);
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn restore_archive(&mut self, scope: BoardScope, archive: Archive, (digest, last_token): ([u8; 32], u64)) {
        self.seq = self.seq.max(last_token);
        self.disk.loaded.insert(scope.clone(), digest);
        if self.board == scope {
            if self.input.text().is_empty() && self.tokens.is_empty() && self.history.is_empty() && self.recall.is_none() {
                self.put_draft(archive.draft.into_draft());
            }
            restore_history(&scope, &mut self.history, archive.history);
            if !self.targets_chosen && !archive.targets.is_empty() {
                self.targets = archive.targets;
                self.targets_chosen = archive.targets_chosen;
            }
            if self.focused { self.sync_picker(); }
        } else {
            let memory = self.boards.entry(scope.clone()).or_default();
            if memory.draft.input.text().is_empty() && memory.draft.tokens.is_empty() && memory.history.is_empty() {
                memory.draft = archive.draft.into_draft();
            }
            restore_history(&scope, &mut memory.history, archive.history);
            if !memory.targets_chosen && !archive.targets.is_empty() {
                memory.targets = archive.targets;
                memory.targets_chosen = archive.targets_chosen;
            }
        }
    }

    pub(in super::super) fn save_archives(&mut self) -> impl Future<Output = ()> + use<> {
        let disk = std::mem::take(&mut self.disk);
        let boards = if disk.dir.is_some() {
            if self.board.0.is_some() { self.stash(); }
            std::mem::take(&mut self.boards)
        } else {
            HashMap::new()
        };
        async move {
            if boards.is_empty() { return; }
            if let Err(error) = smol::unblock(move || disk.write(boards)).await {
                eprintln!("easl: couldn't save Prompt drafts and history: {error}");
            }
        }
    }
}

impl Disk {
    fn write(self, mut boards: HashMap<BoardScope, BoardMemory>) -> io::Result<()> {
        let Some(dir) = self.dir.as_deref() else { return Ok(()) };
        boards.retain(|key, memory| {
            self.loaded.contains_key(key) || !memory.draft.input.text().is_empty()
                || !memory.draft.tokens.is_empty() || !memory.history.is_empty()
        });
        if boards.is_empty() { return Ok(()); }
        let mut directories = fs::DirBuilder::new();
        directories.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directories.mode(0o700);
        }
        directories.create(dir)?;
        let mut options = fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lock = options.open(dir.join(".lock"))?;
        lock.lock()?;
        let mut error = Ok(());
        for (key, memory) in boards {
            let Some(file) = self.file(&key) else { continue };
            let result = (|| {
                let previous = Archive::read(&file).ok();
                let archive = Archive::merge(memory, previous, self.loaded.get(&key))?;
                atomic_private_write(&file, dir, &serde_json::to_vec(&archive)?)
            })();
            if result.is_err() { error = result; }
        }
        error
    }
}
