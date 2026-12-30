//! Local CLI journal. Each record is a newline-terminated commit. A partial
//! final write is ignored on read and repaired only when the owner appends.
mod index;
mod replay;
use crate::{activity::Action, changes::ShellSnapshot};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use rupi::{Call, Event, Message, Mode, Post, Session, ShellPhase, Todo, discovery::Choice};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Hash)]
pub struct Target {
    pub label: String,
    pub origin: String,
}
impl Target {
    pub fn index(&self, list: &rupi::discovery::Catalog) -> Option<usize> {
        list.models
            .iter()
            .position(|choice| self == &Self::from(choice))
    }
    pub fn find<'a>(&self, list: &'a rupi::discovery::Catalog) -> Result<&'a Choice> {
        self.index(list).map(|i| &list.models[i]).with_context(|| {
            format!(
                "session requires {} at {} · check the provider and refresh /models",
                crate::clean(&self.label),
                crate::clean(&self.origin)
            )
        })
    }
}
impl From<&Choice> for Target {
    fn from(c: &Choice) -> Self {
        Self {
            label: c.label(),
            origin: c.endpoint.origin(),
        }
    }
}
#[derive(Serialize, Deserialize)]
struct Header {
    version: u8,
    workspace: PathBuf,
    target: Target,
    title: String,
}
/// Only a completed interactive proposal can be offered for implementation.
/// Older journals and diff reviews share Plan mode, so mode alone isn't enough.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerKind {
    #[default]
    Reply,
    Proposal,
}

impl AnswerKind {
    /// The same guard applies when completing a turn and reading it back.
    pub fn checked(self, mode: Mode, answer: &str) -> Self {
        match (self, mode) {
            (Self::Proposal, Mode::Plan)
                if answer
                    .chars()
                    .any(|c| !c.is_whitespace() && !c.is_control()) =>
            {
                Self::Proposal
            }
            _ => Self::Reply,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Queue {
        items: Option<Vec<(String, Mode)>>,
    },
    Prompt {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waiting: Option<Vec<(String, Mode)>>,
        #[serde(default)]
        target: Option<Target>,
        prompt: String,
        mode: String,
        images: usize,
    },
    Action {
        summary: String,
    },
    Interrupted {
        steering: Vec<String>,
    },
    Complete {
        // None identifies a legacy turn. An explicit empty list means that
        // all extra user-role messages came from the harness.
        #[serde(default)]
        steering: Option<Vec<String>>,
        #[serde(default)]
        kind: AnswerKind,
        messages: Vec<Message>,
        todos: Vec<Todo>,
        #[serde(skip_serializing_if = "Option::is_none")]
        posts: Option<Vec<Post>>,
        answer: String,
    },
}
pub struct Entry {
    pub id: String,
    pub title: String,
    pub target: Target,
    modified: SystemTime,
}
impl Entry {
    pub fn age(&self) -> String {
        let secs = self.modified.elapsed().unwrap_or_default().as_secs();
        match secs {
            0..60 => "now".into(),
            60..3600 => format!("{}m", secs / 60),
            3600..86400 => format!("{}h", secs / 3600),
            _ => format!("{}d", secs / 86400),
        }
    }
}
pub struct Turn {
    pub mode: Mode,
    pub kind: AnswerKind,
    pub prompt: String,
    pub images: usize,
    pub answer: Option<String>,
    pub actions: Vec<String>,
    pub steering: Vec<String>,
    active: bool,
}
impl Turn {
    pub fn response(&self) -> &str {
        self.answer.as_deref().unwrap_or(if self.active {
            "[in progress]"
        } else {
            "[interrupted]"
        })
    }
}

const RECENT_ACTIONS: usize = 16;

/// Keep a failed turn useful to "continue" without fabricating tool calls,
/// recovering partial responses or treating old actions as new instructions.
pub fn remember_interruption(
    state: &mut Session,
    prompt: &str,
    actions: &[String],
    steering: &[String],
) {
    if actions.is_empty() && steering.is_empty() {
        return;
    }
    let recent = &actions[actions.len().saturating_sub(RECENT_ACTIONS)..];
    state.messages.push(Message::User(prompt.to_owned()));
    state
        .messages
        .extend(steering.iter().cloned().map(Message::User));
    state.messages.push(Message::Assistant(rupi::Reply {
        text: if recent.is_empty() {
            "[Turn interrupted. Check the current files before continuing.]".into()
        } else {
            format!(
                "[Turn interrupted. Recent recorded actions follow. Check the current files before continuing.]\n{}",
                recent.join("\n")
            )
        },
        ..Default::default()
    }));
}

fn remember_unfinished(state: &mut Session, turns: &[Turn]) {
    if let Some(turn) = turns
        .last()
        .filter(|turn| !turn.active && turn.answer.is_none())
    {
        remember_interruption(state, &turn.prompt, &turn.actions, &turn.steering);
    }
}

pub struct Saved {
    pub waiting: Option<Vec<(String, Mode)>>,
    pub target: Target,
    pub state: Session,
    pub turns: Vec<Turn>,
    cursor: Cursor,
}
struct Cursor {
    id: String,
    len: u64,
    complete: u64,
}
impl Cursor {
    fn committed(id: String, len: u64) -> Self {
        Self {
            id,
            len,
            complete: len,
        }
    }
    fn advance(&mut self, len: u64) {
        self.len = len;
        self.complete = len;
    }
}
struct Progress {
    file: File,
    workspace: PathBuf,
    calls: HashMap<(String, String), Action>,
    recent: Vec<String>,
    written: u64,
    closed: bool,
}
impl Drop for Progress {
    fn drop(&mut self) {
        // Release the lock here even if a concurrent process launch still
        // holds an inherited descriptor until exec.
        let _ = self.file.unlock();
    }
}
impl Progress {
    fn checkpoint(&mut self, record: &Record) -> Result<()> {
        ensure!(!self.closed, "session closed");
        match append(&mut self.file, record) {
            Ok(len) => self.written = len,
            Err(err) => {
                self.closed = true;
                return Err(err);
            }
        }
        Ok(())
    }
}
/// Observers can journal effects immediately without holding the session lock
/// past cancellation or writing into the following turn.
#[derive(Default)]
pub struct Recorder {
    log: Weak<Mutex<Progress>>,
    // Even when logging is disabled the terminal can show observed paths.
    shells: Mutex<HashMap<(String, String), ShellObservation>>,
}

enum ShellObservation {
    Before(ShellSnapshot),
    Recap(String),
}
impl Recorder {
    pub async fn shell_boundary(
        &self,
        who: &str,
        call: &Call,
        phase: ShellPhase,
        root: &std::path::Path,
    ) {
        let key = (who.to_owned(), call.id.clone());
        let root = root.to_owned();
        let observed = match phase {
            ShellPhase::Before => tokio::task::spawn_blocking(move || {
                ShellObservation::Before(ShellSnapshot::capture(&root))
            })
            .await
            .ok(),
            ShellPhase::After => {
                let Some(ShellObservation::Before(before)) =
                    self.shells.lock().unwrap().remove(&key)
                else {
                    return;
                };
                tokio::task::spawn_blocking(move || {
                    before
                        .recap(&ShellSnapshot::capture(&root))
                        .map(ShellObservation::Recap)
                })
                .await
                .ok()
                .flatten()
            }
        };
        if let Some(observed) = observed {
            self.shells.lock().unwrap().insert(key, observed);
        }
    }

    pub fn observe(&self, who: &str, event: &Event<'_>) -> Result<Option<String>> {
        let recap = if let Event::Result(r) = event
            && r.name == "bash"
            && let Some(ShellObservation::Recap(summary)) = self
                .shells
                .lock()
                .unwrap()
                .remove(&(who.into(), r.id.clone()))
        {
            Some(summary)
        } else {
            None
        };
        self.journal(who, event, recap.as_deref())?;
        Ok(recap)
    }

    fn journal(&self, who: &str, event: &Event<'_>, recap: Option<&str>) -> Result<()> {
        if !matches!(event, Event::Tool(_) | Event::Result(_)) {
            return Ok(());
        }
        let Some(log) = self.log.upgrade() else {
            return Ok(());
        };
        let mut log = log.lock().unwrap();
        if log.closed {
            return Ok(());
        }
        match event {
            Event::Tool(c) => {
                let action = Action::begin(c, &log.workspace);
                log.calls.insert((who.into(), c.id.clone()), action);
            }
            Event::Result(r) => {
                if let Some(mut summary) = log
                    .calls
                    .remove(&(who.into(), r.id.clone()))
                    .and_then(|action| action.finish(who, r))
                {
                    if let Some(recap) = recap {
                        summary.push_str(" · ");
                        summary.push_str(recap);
                    }
                    if log.recent.len() == RECENT_ACTIONS {
                        log.recent.remove(0);
                    }
                    log.recent.push(summary.clone());
                    log.checkpoint(&Record::Action { summary })?;
                }
            }
            _ => (),
        }
        Ok(())
    }
}
struct Pending {
    log: Arc<Mutex<Progress>>,
    start: usize,
    swarm: bool,
}
pub struct Journal {
    dir: PathBuf,
    workspace: PathBuf,
    cursor: Option<Cursor>,
    pending: Option<Pending>,
}
fn new_id() -> Result<String> {
    Ok(format!(
        "{:016x}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ))
}

/// All forward readers use the same commit boundary. Ignore an unterminated
/// tail even if its JSON is valid. Return only the bytes safe to append after.
fn records(mut reader: impl BufRead, mut visit: impl FnMut(&[u8]) -> Result<()>) -> Result<u64> {
    let mut line = Vec::new();
    let mut committed = 0;
    while reader.read_until(b'\n', &mut line)? != 0 && line.ends_with(b"\n") {
        visit(&line)?;
        committed += line.len() as u64;
        line.clear();
    }
    Ok(committed)
}

fn append(file: &mut File, value: &impl Serialize) -> Result<u64> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    file.write_all(&line)?;
    file.sync_data()?;
    Ok(file.metadata()?.len())
}
impl Journal {
    pub fn new(dir: PathBuf, workspace: PathBuf) -> Self {
        Self {
            dir,
            workspace,
            cursor: None,
            pending: None,
        }
    }
    /// Give the child its own append-only history. Do not copy any earlier
    /// pending queue contents, including items that have since been removed.
    pub fn fork(&self, root: PathBuf, title: &str) -> Result<Self> {
        let mut fork = Self::new(self.dir.clone(), root);
        let Some(cursor) = &self.cursor else {
            return Ok(fork);
        };
        let mut source = BufReader::new(self.open(&cursor.id, false)?);
        let (mut header, pos) = self.header(&mut source)?;
        header.title = title.into();
        header.workspace = fork.workspace.clone();
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(&mut file, &header)?;
        file.write_all(b"\n")?;
        let remaining = cursor
            .complete
            .checked_sub(pos)
            .context("source journal changed")?;
        let copied = records(source.take(remaining), |line| {
            let mut record: Record = serde_json::from_slice(line)?;
            match &mut record {
                Record::Queue { .. } => return Ok(()),
                Record::Prompt { waiting, .. } => *waiting = None,
                _ => (),
            }
            serde_json::to_writer(&mut file, &record)?;
            file.write_all(b"\n")?;
            Ok(())
        })?;
        ensure!(copied == remaining, "source journal changed");
        file.as_file().sync_data()?;
        let len = file.as_file().metadata()?.len();
        let id = new_id()?;
        file.persist_noclobber(self.dir.join(format!("{id}.jsonl")))?;
        fork.cursor = Some(Cursor::committed(id, len));
        Ok(fork)
    }
    pub fn recorder(&self) -> Recorder {
        self.pending
            .as_ref()
            .map(|p| Recorder {
                log: Arc::downgrade(&p.log),
                ..Default::default()
            })
            .unwrap_or_default()
    }
    pub fn id(&self) -> Option<&str> {
        self.cursor.as_ref().map(|c| c.id.as_str())
    }
    pub fn reset(&mut self) {
        self.interrupt();
        self.cursor = None;
    }
    fn open(&self, id: &str, writable: bool) -> Result<File> {
        ensure!(
            id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid session ID"
        );
        let f = OpenOptions::new()
            .read(true)
            .append(writable)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.dir.join(format!("{id}.jsonl")))
            .context("open session log")?;
        ensure!(f.metadata()?.is_file(), "expected regular log file");
        Ok(f)
    }
    fn open_append(&self, cursor: &Cursor) -> Result<File> {
        let file = self.open(&cursor.id, true)?;
        file.try_lock()
            .context("session busy in another terminal")?;
        ensure!(
            file.metadata()?.len() == cursor.len,
            "session changed in another terminal · /restart to reload or /new to start fresh"
        );
        if cursor.len != cursor.complete {
            // Repair a torn append only after locking the unchanged journal.
            file.set_len(cursor.complete)?;
        }
        Ok(file)
    }

    fn header(&self, file: &mut impl BufRead) -> Result<(Header, u64)> {
        let mut line = String::new();
        let n = file.read_line(&mut line)?;
        ensure!(line.ends_with('\n'), "incomplete session header");
        let header: Header = serde_json::from_str(&line)?;
        ensure!(
            header.workspace == self.workspace,
            "session belongs to another workspace"
        );
        ensure!(header.version == 1, "unsupported session format");
        Ok((header, n as u64))
    }
    pub fn list(&self) -> Result<Vec<Entry>> {
        if !self.dir.try_exists()? {
            return Ok(vec![]);
        }
        let mut entries = vec![];
        for f in fs::read_dir(&self.dir)? {
            let name = f?.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".jsonl")) else {
                continue;
            };
            let Ok(file) = self.open(id, false) else {
                continue;
            };
            let meta = file.metadata()?;
            let mut reader = BufReader::new(file);
            let Ok((h, n)) = self.header(&mut reader) else {
                continue;
            };
            if let Some(target) = index::latest_target(&mut reader, n, meta.len(), h.target)? {
                entries.push(Entry {
                    id: id.into(),
                    title: h.title,
                    target,
                    modified: meta.modified()?,
                });
            }
        }
        entries.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.id.cmp(&a.id)));
        Ok(entries)
    }
    /// Prompt recall is lazy and never deserializes tool responses or images.
    pub fn prompts(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Line {
            prompt: Option<String>,
        }
        let mut prompts = vec![];
        for entry in self.list()?.into_iter().take(32) {
            let mut recent = vec![];
            let mut reader = BufReader::new(self.open(&entry.id, false)?);
            self.header(&mut reader)?;
            records(reader, |line| {
                if !index::is_payload(line)
                    && let Ok(Line {
                        prompt: Some(prompt),
                    }) = serde_json::from_slice(line)
                    && prompt.len() <= 65536
                {
                    recent.push(crate::clean(&prompt));
                }
                Ok(())
            })?;
            prompts.extend(recent.into_iter().rev());
            if prompts.len() >= 500 {
                break;
            }
        }
        prompts.truncate(500);
        Ok(prompts)
    }
    pub fn load(&self, id: &str) -> Result<Saved> {
        let id = if id == "latest" {
            self.list()?
                .into_iter()
                .next()
                .context("no saved sessions in this workspace")?
                .id
        } else {
            id.to_owned()
        };
        let file = self.open(&id, false)?;
        let len = file.metadata()?.len();
        let mut reader = BufReader::new((&file).take(len));
        let (header, start) = self.header(&mut reader)?;
        let mut replay = replay::Replay::default();
        let complete = start
            + records(reader, |line| {
                replay.apply(serde_json::from_slice(line).context("corrupt session record")?)
            })?;
        // An exclusive writer holds the lock through inference. Inspect an
        // open tail without waiting, repairing it or retaining a reader lock.
        if let Some(turn) = replay.unfinished() {
            match file.try_lock_shared() {
                Ok(()) => file.unlock()?,
                Err(fs::TryLockError::WouldBlock) => turn.active = true,
                Err(fs::TryLockError::Error(err)) => return Err(err.into()),
            }
        }
        replay.finish(header.target, Cursor { id, len, complete })
    }

    pub fn load_for_resume(&self, id: &str) -> Result<Saved> {
        let saved = self.load(id)?;
        ensure!(
            !saved.turns.last().is_some_and(|turn| turn.active),
            "session busy in another terminal · use --show-session {} to check progress",
            saved.cursor.id
        );
        Ok(saved)
    }
    pub fn resume(&mut self, saved: Saved) -> Session {
        self.reset();
        self.cursor = Some(saved.cursor);
        saved.state
    }
    pub fn save_queue(&mut self, items: Option<Vec<(String, Mode)>>) -> Result<()> {
        let record = Record::Queue { items };
        if let Some(pending) = &self.pending {
            pending.log.lock().unwrap().checkpoint(&record)?;
        } else {
            let Some(cursor) = &self.cursor else {
                return Ok(());
            };
            let mut file = self.open_append(cursor)?;
            let len = append(&mut file, &record)?;
            self.cursor.as_mut().unwrap().advance(len);
        }
        Ok(())
    }
    pub fn begin(
        &mut self,
        target: &Target,
        prompt: &str,
        mode: Mode,
        images: usize,
        state: &Session,
    ) -> Result<()> {
        self.begin_with_queue(target, prompt, mode, images, state, None)
    }
    pub fn begin_with_queue(
        &mut self,
        target: &Target,
        prompt: &str,
        mode: Mode,
        images: usize,
        state: &Session,
        waiting: Option<Vec<(String, Mode)>>,
    ) -> Result<()> {
        ensure!(self.pending.is_none(), "a turn is already being logged");
        let mut file = if let Some(cursor) = &self.cursor {
            self.open_append(cursor)?
        } else {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)?;
            let id = new_id()?;
            let mut file = OpenOptions::new()
                .create_new(true)
                .append(true)
                .mode(0o600)
                .open(self.dir.join(format!("{id}.jsonl")))?;
            file.try_lock()?;
            let len = append(
                &mut file,
                &Header {
                    version: 1,
                    workspace: self.workspace.clone(),
                    target: target.clone(),
                    title: crate::clean(prompt)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(100)
                        .collect(),
                },
            )?;
            self.cursor = Some(Cursor::committed(id, len));
            file
        };
        let len = append(
            &mut file,
            &Record::Prompt {
                waiting,
                target: Some(target.clone()),
                prompt: prompt.into(),
                mode: mode.to_possible_value().unwrap().get_name().to_owned(),
                images,
            },
        )?;
        self.cursor.as_mut().unwrap().advance(len);
        self.pending = Some(Pending {
            log: Arc::new(Mutex::new(Progress {
                file,
                workspace: self.workspace.clone(),
                calls: HashMap::new(),
                recent: Vec::new(),
                written: len,
                closed: false,
            })),
            start: state.messages.len(),
            swarm: mode == Mode::Swarm,
        });
        Ok(())
    }
    /// A successful turn already contains corrections in its transcript.
    /// Save only delivered text when that transcript would be lost.
    pub fn interrupted_input(&self, steering: &[String]) -> Result<()> {
        if !steering.is_empty()
            && let Some(pending) = &self.pending
        {
            pending
                .log
                .lock()
                .unwrap()
                .checkpoint(&Record::Interrupted {
                    steering: steering.to_owned(),
                })?;
        }
        Ok(())
    }
    pub fn interrupt(&mut self) -> Vec<String> {
        if let Some(pending) = self.pending.take()
            && let Some(cursor) = &mut self.cursor
        {
            let mut progress = pending.log.lock().unwrap();
            progress.closed = true;
            cursor.advance(progress.written);
            return std::mem::take(&mut progress.recent);
        }
        vec![]
    }
    pub fn finish(
        &mut self,
        state: &Session,
        answer: &str,
        kind: AnswerKind,
        steering: Vec<String>,
    ) -> Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        let mut progress = pending.log.lock().unwrap();
        ensure!(
            !progress.closed,
            "session checkpoint failed · /restart to recover"
        );
        progress.closed = true;
        let len = append(
            &mut progress.file,
            &Record::Complete {
                steering: Some(steering),
                kind,
                messages: state.messages[pending.start..].to_vec(),
                todos: state.todos.clone(),
                posts: pending.swarm.then(|| state.posts.clone()),
                answer: answer.into(),
            },
        )?;
        self.cursor.as_mut().unwrap().advance(len);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
