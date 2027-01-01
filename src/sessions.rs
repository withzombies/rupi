//! Workspace-filtered SQLite conversation journal. Legacy newline-delimited
//! sessions stay readable and migrate transactionally on first append.
mod activity;
mod capture;
mod database;
mod followup;
mod index;
pub use followup::Followup;
mod playback;
mod recorder;
mod replay;
use activity::{Activity, Checkpoint, Timing};
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
pub use recorder::Recorder;
use rupi::{Message, Mode, Post, Session, Todo, discovery::Choice};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::{Arc, Mutex},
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

/// A model request excludes the slash prefix. Only a recognized one-shot
/// mode command should put it back when the user recalls the prompt.
#[derive(Clone, Copy)]
pub struct Prompt<'a> {
    pub text: &'a str,
    pub mode: Mode,
    pub explicit: bool,
}

impl<'a> Prompt<'a> {
    pub fn plain(text: &'a str, mode: Mode) -> Self {
        Self {
            text,
            mode,
            explicit: false,
        }
    }

    pub fn command(self) -> Option<Mode> {
        self.explicit.then_some(self.mode)
    }
}

fn recalled_mode(mode: Mode, explicit: Option<bool>) -> Option<Mode> {
    // Legacy records only identify the effective mode. Preserve it on recall
    // for non-chat turns without interpreting any user text as a command.
    explicit.unwrap_or(mode != Mode::Chat).then_some(mode)
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Operation {
        #[serde(flatten)]
        operation: crate::operations::Operation,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ns: Option<u64>,
    },
    Plan {
        todos: Vec<Todo>,
    },
    Objective {
        task: Option<(Mode, String)>,
    },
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
        #[serde(default)]
        explicit: Option<bool>,
        images: usize,
    },
    Action {
        summary: String,
        #[serde(default)]
        at: Option<i64>,
        // Keep the v1 line shape. Older viewers can display the summary.
        #[serde(default)]
        kind: Checkpoint,
    },
    Correction {
        text: String,
    },
    Interrupted {
        steering: Vec<String>,
    },
    Complete {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completion: Option<rupi::Completion>,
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
    pub command: Option<Mode>,
    pub kind: AnswerKind,
    pub prompt: String,
    pub images: usize,
    pub answer: Option<String>,
    pub actions: Vec<String>,
    activity: Activity,
    pub steering: Vec<String>,
    active: bool,
}
impl Turn {
    pub fn details(&self) -> impl Iterator<Item = &String> {
        self.actions
            .iter()
            .chain(self.activity.details(self.answer.is_none()))
    }

    pub fn prompts(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.prompt.as_str()).chain(self.steering.iter().map(String::as_str))
    }

    pub fn response(&self) -> std::borrow::Cow<'_, str> {
        if let Some(text) = &self.answer {
            return text.as_str().into();
        }
        let status = if self.active {
            "in progress"
        } else {
            "interrupted"
        };
        format!("[{status}] · {:?}", self.mode).into()
    }
}

pub fn mode_name(mode: Mode) -> String {
    mode.to_possible_value().unwrap().get_name().to_owned()
}

fn dated_action(summary: &str, at: Option<i64>) -> String {
    let Some(time) = at.and_then(|t| time::OffsetDateTime::from_unix_timestamp(t).ok()) else {
        return summary.to_owned();
    };
    let (h, m, s) = time.to_hms();
    format!("{} {h:02}:{m:02}:{s:02} UTC · {summary}", time.date())
}

const RECENT_ACTIONS: usize = 16;

/// Keep a failed turn useful to "continue" without fabricating tool calls,
/// recovering partial responses or treating old actions as new instructions.
pub fn remember_interruption(
    state: &mut Session,
    prompt: &str,
    actions: &[String],
    steering: &[String],
) -> usize {
    if actions.is_empty() && steering.is_empty() {
        return 0;
    }
    let start = state.messages.len();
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
    state.messages.len() - start
}

pub struct Saved {
    pub followup: Followup,
    pub recovery: usize,
    pub waiting: Option<Vec<(String, Mode)>>,
    pub target: Target,
    pub state: Session,
    pub turns: Vec<Turn>,
    cursor: Cursor,
}
struct Cursor {
    id: String,
    // For a legacy journal, revision is its byte length and legacy is the
    // end of the last valid line. Otherwise revision is the event sequence.
    revision: u64,
    legacy: Option<u64>,
}
impl Cursor {
    fn committed(id: String, revision: u64) -> Self {
        Self {
            id,
            revision,
            legacy: None,
        }
    }
    fn advance(&mut self, revision: u64) {
        self.revision = revision;
        self.legacy = None;
    }
}
struct Progress {
    // A callback can retain the log past the end of a turn. Take the writer
    // when the turn closes so its lock never waits on that callback.
    writer: Option<database::Writer>,
    timing: Timing,
    recent: Vec<String>,
    written: u64,
}
impl Progress {
    fn checkpoint(&mut self, record: &Record) -> Result<()> {
        let writer = self.writer.as_mut().context("session closed")?;
        match writer.append(record) {
            Ok(len) => self.written = len,
            Err(err) => {
                self.writer = None;
                return Err(err);
            }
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
        if self.cursor.is_some() {
            fork.cursor = Some(self.writer(None)?.fork(&fork.workspace, title)?);
        }
        Ok(fork)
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
        let mut entries = self.list_database()?;
        for f in fs::read_dir(&self.dir)? {
            let name = f?.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".jsonl")) else {
                continue;
            };
            if entries.iter().any(|e| e.id == id) {
                continue;
            }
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
    pub fn prompts(&self) -> Result<Vec<(String, Option<Mode>)>> {
        #[derive(Deserialize)]
        struct Line {
            prompt: String,
            mode: Option<String>,
            explicit: Option<bool>,
        }
        let db = self.database()?;
        let mut prompts = vec![];
        for entry in self.list()?.into_iter().take(32) {
            let mut recent = vec![];
            let mut visit = |line: &[u8]| -> Result<()> {
                if !index::is_payload(line)
                    && let Ok(Line {
                        prompt,
                        mode,
                        explicit,
                    }) = serde_json::from_slice(line)
                    && prompt.len() <= 65536
                {
                    let command = mode
                        .and_then(|mode| Mode::from_str(&mode, true).ok())
                        .and_then(|mode| recalled_mode(mode, explicit));
                    recent.push((crate::clean(&prompt), command));
                }
                Ok(())
            };
            let mut found = false;
            if let Some(db) = &db {
                let mut q = db.prepare_cached(
                    "SELECT data FROM events WHERE session_id=? AND kind='prompt' ORDER BY seq",
                )?;
                let mut rows = q.query([&entry.id])?;
                while let Some(row) = rows.next()? {
                    found = true;
                    visit(row.get_ref(0)?.as_str()?.as_bytes())?;
                }
            }
            if !found && self.dir.join(format!("{}.jsonl", entry.id)).try_exists()? {
                let mut reader = BufReader::new(self.open(&entry.id, false)?);
                self.header(&mut reader)?;
                records(reader, visit)?;
            }
            prompts.extend(recent.into_iter().rev());
            if prompts.len() >= 500 {
                break;
            }
        }
        prompts.truncate(500);
        Ok(prompts)
    }
    /// Local, bounded output. Never put journal search hits in a prompt.
    pub fn search(&self, query: &str) -> Result<String> {
        ensure!(!query.trim().is_empty(), "Use /search TEXT");
        let query = query.to_lowercase();
        let mut hits = vec![];
        for entry in self.list()? {
            let Ok(saved) = self.load(&entry.id) else {
                continue;
            };
            for turn in saved.turns.iter().rev() {
                let texts = std::iter::once(&turn.prompt)
                    .chain(turn.steering.iter())
                    .chain(turn.answer.iter());
                if let Some(line) = texts
                    .flat_map(|s| s.lines())
                    .find(|s| s.to_lowercase().contains(&query))
                {
                    hits.push(format!(
                        "{} · {}",
                        entry.id,
                        crate::activity::short(line, 160)
                    ));
                    if hits.len() == 20 {
                        return Ok(hits.join("\n"));
                    }
                }
            }
        }
        if hits.is_empty() {
            return Ok("No matching saved conversations".into());
        }
        Ok(hits.join("\n"))
    }

    fn resolve_id(&self, id: &str) -> Result<String> {
        Ok(if id == "latest" {
            self.list()?
                .into_iter()
                .next()
                .context("no saved sessions in this workspace")?
                .id
        } else {
            id.to_owned()
        })
    }

    pub fn load(&self, id: &str) -> Result<Saved> {
        let id = self.resolve_id(id)?;
        if let Some(saved) = self.load_database(&id)? {
            return Ok(saved);
        }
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
        replay.finish(
            header.target,
            Cursor {
                id,
                revision: len,
                legacy: Some(complete),
            },
        )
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
        self.save_record(Record::Queue { items })
    }
    pub fn save_objective(&mut self, task: Option<(Mode, String)>) -> Result<()> {
        self.save_record(Record::Objective { task })
    }
    fn save_record(&mut self, record: Record) -> Result<()> {
        if let Some(pending) = &self.pending {
            pending.log.lock().unwrap().checkpoint(&record)?;
        } else {
            if self.cursor.is_none() {
                return Ok(());
            }
            let len = self.writer(None)?.append(&record)?;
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
        self.begin_with_queue(target, Prompt::plain(prompt, mode), images, state, None)
    }
    pub fn begin_with_queue(
        &mut self,
        target: &Target,
        input: Prompt<'_>,
        images: usize,
        state: &Session,
        waiting: Option<Vec<(String, Mode)>>,
    ) -> Result<()> {
        let Prompt {
            text: prompt,
            mode,
            explicit,
        } = input;
        ensure!(self.pending.is_none(), "a turn is already being logged");
        let header = Header {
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
        };
        let mut writer = self.writer(Some(&header))?;
        let len = writer.append(&Record::Prompt {
            waiting,
            target: Some(target.clone()),
            prompt: prompt.into(),
            mode: mode_name(mode),
            explicit: Some(explicit),
            images,
        })?;
        self.cursor = Some(Cursor::committed(writer.id(), len));
        self.pending = Some(Pending {
            log: Arc::new(Mutex::new(Progress {
                writer: Some(writer),
                timing: Timing::default(),
                recent: Vec::new(),
                written: len,
            })),
            start: state.messages.len(),
            swarm: mode.is_swarm(),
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
            progress.writer = None;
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
        let mut writer = progress
            .writer
            .take()
            .context("session checkpoint failed · /restart to recover")?;
        let len = writer.append(&Record::Complete {
            completion: state.completion,
            steering: Some(steering),
            kind,
            messages: state.messages[pending.start..].to_vec(),
            todos: state.todos.clone(),
            posts: pending.swarm.then(|| state.posts.clone()),
            answer: answer.into(),
        })?;
        self.cursor.as_mut().unwrap().advance(len);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
