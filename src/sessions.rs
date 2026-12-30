//! Local CLI journal. Each record is a newline-terminated commit. A partial
//! final write is ignored on read and repaired only when the owner appends.
use anyhow::{Context, Result, ensure};
use rupi::{Event, Message, Mode, Post, Session, Todo, discovery::Choice};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
pub struct Target {
    pub label: String,
    pub origin: String,
}
impl Target {
    pub fn find<'a>(&self, list: &'a rupi::discovery::Catalog) -> Result<&'a Choice> {
        list.models
            .iter()
            .find(|c| self == &Self::from(*c))
            .with_context(|| {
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
    Complete {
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
    pub prompt: String,
    pub images: usize,
    pub answer: Option<String>,
    pub actions: Vec<String>,
}
const RECENT_ACTIONS: usize = 16;

/// Keep a failed turn useful to "continue" without fabricating tool calls,
/// recovering partial responses or treating old actions as new instructions.
pub fn remember_interruption(state: &mut Session, prompt: &str, actions: &[String]) {
    if actions.is_empty() {
        return;
    }
    let recent = &actions[actions.len().saturating_sub(RECENT_ACTIONS)..];
    state.messages.push(Message::User(prompt.to_owned()));
    state.messages.push(Message::Assistant(rupi::Reply {
        text: format!(
            "[Turn interrupted. Recent recorded actions follow. Check the current files before continuing.]\n{}",
            recent.join("\n")
        ),
        ..Default::default()
    }));
}

fn remember_unfinished(state: &mut Session, turns: &[Turn]) {
    if let Some(turn) = turns.last().filter(|turn| turn.answer.is_none()) {
        remember_interruption(state, &turn.prompt, &turn.actions);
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
struct Progress {
    file: File,
    workspace: PathBuf,
    calls: HashMap<String, String>,
    recent: Vec<String>,
    written: u64,
    closed: bool,
}
/// Observers can journal effects immediately without holding the session lock
/// past cancellation or writing into the following turn.
#[derive(Default)]
pub struct Recorder(Weak<Mutex<Progress>>);
impl Recorder {
    pub fn observe(&self, who: &str, event: &Event<'_>) -> Result<()> {
        if !matches!(event, Event::Tool(_) | Event::Result(_)) {
            return Ok(());
        }
        let Some(log) = self.0.upgrade() else {
            return Ok(());
        };
        let mut log = log.lock().unwrap();
        if log.closed {
            return Ok(());
        }
        match event {
            Event::Tool(c) => {
                let action = crate::ui::summary(c, &log.workspace);
                log.calls.insert(who.into(), action);
            }
            Event::Result(r) => {
                let Some(action) = log.calls.remove(who) else {
                    return Ok(());
                };
                if r.error || matches!(r.name.as_str(), "bash" | "edit" | "write") {
                    let outcome = if r.error {
                        crate::ui::activity::failure(&r.content)
                    } else if r.name == "bash" {
                        "exit 0".into()
                    } else {
                        // Edited source belongs in the transcript, not in the
                        // short action journal used to resume interrupted turns.
                        crate::clean(r.content.lines().next().unwrap_or_default())
                    };
                    let summary = format!("{who} · {action} · {outcome}");
                    if log.recent.len() == RECENT_ACTIONS {
                        log.recent.remove(0);
                    }
                    log.recent.push(summary.clone());
                    let record = Record::Action { summary };
                    match append(&mut log.file, &record) {
                        Ok(len) => log.written = len,
                        Err(err) => {
                            log.closed = true;
                            return Err(err);
                        }
                    }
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
        let (mut header, mut pos) = self.header(&mut source)?;
        header.title = title.into();
        header.workspace = fork.workspace.clone();
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        serde_json::to_writer(&mut file, &header)?;
        file.write_all(b"\n")?;
        let mut line = Vec::new();
        while pos < cursor.complete {
            line.clear();
            pos += source.read_until(b'\n', &mut line)? as u64;
            ensure!(
                pos <= cursor.complete && line.ends_with(b"\n"),
                "source journal changed"
            );
            let mut record: Record = serde_json::from_slice(&line)?;
            match &mut record {
                Record::Queue { .. } => continue,
                Record::Prompt { waiting, .. } => *waiting = None,
                _ => (),
            }
            serde_json::to_writer(&mut file, &record)?;
            file.write_all(b"\n")?;
        }
        file.as_file().sync_data()?;
        let len = file.as_file().metadata()?.len();
        let id = format!(
            "{:016x}",
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        file.persist_noclobber(self.dir.join(format!("{id}.jsonl")))?;
        fork.cursor = Some(Cursor {
            id,
            len,
            complete: len,
        });
        Ok(fork)
    }
    pub fn recorder(&self) -> Recorder {
        self.pending
            .as_ref()
            .map(|p| Recorder(Arc::downgrade(&p.log)))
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
    fn header(&self, file: &mut BufReader<File>) -> Result<(Header, u64)> {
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
            let Ok((h, n)) = self.header(&mut BufReader::new(file)) else {
                continue;
            };
            if meta.len() > n {
                entries.push(Entry {
                    id: id.into(),
                    title: h.title,
                    target: h.target,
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
            let mut line = vec![];
            while reader.read_until(b'\n', &mut line)? != 0 {
                if !line.ends_with(b"\n") {
                    break;
                }
                if line.len() <= 65536
                    && let Ok(Line {
                        prompt: Some(prompt),
                    }) = serde_json::from_slice(&line)
                {
                    recent.push(crate::clean(&prompt));
                }
                line.clear();
            }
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
        let mut reader = BufReader::new(file);
        let (mut header, mut complete) = self.header(&mut reader)?;
        let mut waiting = None;
        let mut state = Session::default();
        let mut turns = vec![];
        let mut line = vec![];
        while reader.read_until(b'\n', &mut line)? != 0 {
            if !line.ends_with(b"\n") {
                break;
            }
            complete += line.len() as u64;
            match serde_json::from_slice(&line).context("corrupt session record")? {
                Record::Queue { items } => waiting = items,
                Record::Prompt {
                    waiting: remaining,
                    prompt,
                    images,
                    target,
                    ..
                } => {
                    if remaining.is_some() {
                        waiting = remaining;
                    }
                    if let Some(t) = target {
                        header.target = t;
                    }
                    remember_unfinished(&mut state, &turns);
                    turns.push(Turn {
                        prompt,
                        images,
                        answer: None,
                        actions: vec![],
                    });
                }
                Record::Action { summary } => turns
                    .last_mut()
                    .context("missing session prompt")?
                    .actions
                    .push(summary),
                Record::Complete {
                    messages,
                    todos,
                    posts,
                    answer,
                } => {
                    let t = turns.last_mut().context("missing session prompt")?;
                    ensure!(t.answer.is_none(), "duplicate session reply");
                    t.answer = Some(answer);
                    state.messages.extend(messages.into_iter().map(|m| match m {
                        Message::UserImages { text, .. } => Message::User(format!(
                            "{text}\n[{} image(s) omitted on resume]",
                            t.images
                        )),
                        other => other,
                    }));
                    state.todos = todos;
                    if let Some(posts) = posts {
                        state.posts = posts;
                    }
                }
            }
            line.clear();
        }
        ensure!(!turns.is_empty(), "no prompts in session");
        remember_unfinished(&mut state, &turns);
        Ok(Saved {
            waiting,
            target: header.target,
            state,
            turns,
            cursor: Cursor { id, len, complete },
        })
    }
    pub fn resume(&mut self, saved: Saved) -> Session {
        self.reset();
        self.cursor = Some(saved.cursor);
        saved.state
    }
    pub fn save_queue(&mut self, items: Option<Vec<(String, Mode)>>) -> Result<()> {
        let record = Record::Queue { items };
        if let Some(pending) = &self.pending {
            let mut log = pending.log.lock().unwrap();
            ensure!(!log.closed, "session closed");
            match append(&mut log.file, &record) {
                Ok(len) => log.written = len,
                Err(err) => {
                    log.closed = true;
                    return Err(err);
                }
            }
        } else {
            let Some(cursor) = &self.cursor else {
                return Ok(());
            };
            let mut file = self.open(&cursor.id, true)?;
            file.try_lock().context("session busy")?;
            ensure!(
                file.metadata()?.len() == cursor.len,
                "session changed · restart to reload"
            );
            file.set_len(cursor.complete)?;
            let len = append(&mut file, &record)?;
            let cursor = self.cursor.as_mut().unwrap();
            cursor.len = len;
            cursor.complete = len;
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
            let file = self.open(&cursor.id, true)?;
            file.try_lock()
                .context("session busy in another terminal")?;
            ensure!(
                file.metadata()?.len() == cursor.len,
                "session changed in another terminal · /restart to reload or /new to start fresh"
            );
            if cursor.len != cursor.complete {
                // A crash can only leave an incomplete final record. Never
                // repair a file changed by another writer since we loaded it.
                file.set_len(cursor.complete)?;
            }
            file
        } else {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)?;
            let id = format!(
                "{:016x}",
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            );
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
            self.cursor = Some(Cursor {
                id,
                len,
                complete: len,
            });
            file
        };
        let len = append(
            &mut file,
            &Record::Prompt {
                waiting,
                target: Some(target.clone()),
                prompt: prompt.into(),
                mode: format!("{mode:?}").to_lowercase(),
                images,
            },
        )?;
        let cursor = self.cursor.as_mut().unwrap();
        cursor.len = len;
        cursor.complete = len;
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
    pub fn interrupt(&mut self) -> Vec<String> {
        if let Some(pending) = self.pending.take()
            && let Some(cursor) = &mut self.cursor
        {
            let mut progress = pending.log.lock().unwrap();
            progress.closed = true;
            cursor.len = progress.written;
            cursor.complete = progress.written;
            return std::mem::take(&mut progress.recent);
        }
        vec![]
    }
    pub fn finish(&mut self, state: &Session, answer: &str) -> Result<()> {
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
                messages: state.messages[pending.start..].to_vec(),
                todos: state.todos.clone(),
                posts: pending.swarm.then(|| state.posts.clone()),
                answer: answer.into(),
            },
        )?;
        let cursor = self.cursor.as_mut().unwrap();
        cursor.len = len;
        cursor.complete = len;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use rupi::{Call, Image, Reply, Status, ToolResult};
    use std::os::unix::fs::PermissionsExt;
    fn store(root: &std::path::Path) -> Journal {
        Journal::new(root.join("logs"), root.to_path_buf())
    }
    fn target() -> Target {
        Target {
            label: "local/coder".into(),
            origin: "http://127.0.0.1:8000".into(),
        }
    }
    #[test]
    fn resume_keeps_last_chosen_model_in_one_journal() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut log = store(temp.path());
        let state = Session::default();
        let mut next = target();
        next.label = "local/new".into();
        for model in [target(), next.clone()] {
            log.begin(&model, "prompt", Mode::Chat, 0, &state)?;
            log.finish(&state, "ok")?;
        }
        assert_eq!(log.list()?.len(), 1);
        let saved = log.load("latest")?;
        assert_eq!(saved.target.label, next.label);
        assert_eq!(saved.turns.len(), 2);
        Ok(())
    }
    #[test]
    fn interrupted_swarm_has_the_same_bounded_history_live_and_after_another_turn() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut log = store(temp.path());
        let mut state = Session::default();
        log.begin(&target(), "make files", Mode::Swarm, 0, &state)?;
        let recorder = log.recorder();
        for n in 0..=RECENT_ACTIONS {
            let call = Call {
                id: n.to_string(),
                name: "write".into(),
                args: serde_json::json!({"path":format!("file-{n}.txt"),"content":"private"}),
            };
            recorder.observe("worker", &Event::Tool(&call))?;
            recorder.observe(
                "worker",
                &Event::Result(&ToolResult::from_call(&call, Ok("Wrote 7 bytes".into()))),
            )?;
        }
        remember_interruption(&mut state, "make files", &log.interrupt());
        let [Message::User(_), Message::Assistant(note)] = &state.messages[..] else {
            panic!()
        };
        assert_eq!(note.text.matches("worker").count(), RECENT_ACTIONS);
        assert!(!note.text.contains("file-0.txt") && !note.text.contains("private"));
        assert_eq!(
            serde_json::to_value(&state.messages)?,
            serde_json::to_value(log.load("latest")?.state.messages)?
        );
        log.begin(&target(), "continue", Mode::Chat, 0, &state)?;
        state.messages.push(Message::User("continue".into()));
        state.messages.push(Message::Assistant(Reply {
            text: "done".into(),
            ..Default::default()
        }));
        log.finish(&state, "done")?;
        let saved = log.load("latest")?;
        assert_eq!(saved.turns[0].actions.len(), RECENT_ACTIONS + 1);
        assert_eq!(
            serde_json::to_value(state.messages)?,
            serde_json::to_value(saved.state.messages)?
        );
        Ok(())
    }

    #[test]
    fn resume_replays_only_complete_exchanges_and_omits_blobs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut log = store(temp.path());
        let mut state = Session::default();
        log.begin(&target(), "review", Mode::Swarm, 1, &state)?;
        state.messages.extend([
            Message::user(
                "review",
                vec![Image::new("image/png", b"secret attachment")?],
            ),
            Message::Assistant(Reply {
                calls: vec![Call {
                    id: "1".into(),
                    name: "read".into(),
                    args: serde_json::json!({"path":"src/lib.rs"}),
                }],
                reasoning: "private thoughts".into(),
                ..Default::default()
            }),
            Message::Results(vec![ToolResult {
                id: "1".into(),
                name: "read".into(),
                content: "code".into(),
                error: false,
            }]),
            Message::Assistant(Reply {
                text: "done".into(),
                ..Default::default()
            }),
        ]);
        state.todos.push(Todo {
            step: "check".into(),
            status: Status::Completed,
        });
        state.posts.push(Post {
            from: "helper".into(),
            to: Some("lead".into()),
            message: "ok".into(),
        });
        log.finish(&state, "done")?;
        let id = log.list()?.remove(0).id;
        let path = temp.path().join("logs").join(format!("{id}.jsonl"));
        let bytes = std::fs::read_to_string(&path)?;
        assert!(!bytes.contains("private thoughts") && !bytes.contains("c2VjcmV0"));
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        let mut other = store(temp.path());
        let saved = other.load("latest")?;
        assert_eq!(saved.state.messages.len(), 4);
        assert!(matches!(&saved.state.messages[0], Message::User(s) if s.contains("omitted")));
        assert_eq!(saved.state.todos.len(), 1);
        assert_eq!(saved.state.posts[0].message, "ok");
        assert_eq!(saved.turns[0].answer.as_deref(), Some("done"));
        let mut state = other.resume(saved);
        other.begin(&target(), "again", Mode::Chat, 0, &state)?;
        state.messages.push(Message::User("again".into()));
        state.messages.push(Message::Assistant(Reply {
            text: "yes".into(),
            ..Default::default()
        }));
        other.finish(&state, "yes")?;
        let saved = log.load(&id)?;
        assert_eq!(saved.state.messages.len(), 6);
        assert_eq!(saved.state.posts.len(), 1);
        assert_eq!(saved.turns.len(), 2);
        assert_eq!(log.prompts()?, ["again", "review"]);
        assert_eq!(log.list()?.len(), 1);
        assert!(log.load("../forbidden").is_err());
        let other_project = Journal::new(temp.path().join("logs"), temp.path().join("other"));
        assert!(other_project.load(&id).is_err());
        assert!(other_project.list()?.is_empty());
        Ok(())
    }
    #[test]
    fn interruption_and_competing_writer_are_recoverable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut a = store(temp.path());
        let mut b = store(temp.path());
        let state = Session::default();
        a.begin(&target(), "in progress", Mode::Chat, 0, &state)?;
        let entry = b.load("latest")?;
        assert!(entry.turns[0].answer.is_none());
        b.resume(entry);
        assert!(b.begin(&target(), "busy", Mode::Chat, 0, &state).is_err());
        a.finish(&state, "finished")?;
        assert!(b.begin(&target(), "stale", Mode::Chat, 0, &state).is_err());
        a.begin(&target(), "interrupted", Mode::Chat, 0, &state)?;
        drop(a);
        let id = b.list()?.remove(0).id;
        let path = temp.path().join("logs").join(format!("{id}.jsonl"));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)?
            .write_all(b"{\"type\":")?;
        let saved = b.load("latest")?;
        assert_eq!(saved.turns.len(), 2);
        assert_eq!(saved.turns[1].prompt, "interrupted");
        b.resume(saved);
        b.begin(&target(), "recovered", Mode::Chat, 0, &state)?;
        b.finish(&state, "done")?;
        assert_eq!(b.load(&id)?.turns.len(), 3);
        b.reset();
        b.begin(&target(), "new conversation", Mode::Chat, 0, &state)?;
        assert_eq!(b.list()?.len(), 2);
        Ok(())
    }
}
