//! Each checkpoint commits independently. A per-session advisory lock spans
//! inference, so a long turn doesn't block other conversations in this DB.
use super::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::time::Duration;

const SCHEMA_VERSION: u32 = 3;
const NAME: &str = "sessions.sqlite3";
const CHANGED: &str =
    "session changed in another terminal · /restart to reload or /new to start fresh";

fn new_id(db: &Connection) -> Result<String> {
    Ok(db.query_row("SELECT lower(hex(randomblob(8)))", [], |row| row.get(0))?)
}

pub(super) fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos()
        .try_into()?)
}

// Optional extension of the v3 journal. Older builds can keep writing it
// while a release is being evaluated. Read-only exports never migrate it.
pub(super) fn has_metrics(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='request_metrics')",
        [],
        |row| row.get(0),
    )?)
}

fn connect(dir: &std::path::Path, write: bool) -> Result<Connection> {
    let path = dir.canonicalize()?.join(NAME);
    if write && !path.try_exists()? {
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected a regular session database"
    );
    let access = if write {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut db = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF;")?;
    let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!(
        version <= SCHEMA_VERSION,
        "unsupported session database version {version}"
    );
    if write && (version < SCHEMA_VERSION || !has_metrics(&db)?) {
        // A brand-new directory can have several first writers. Serialize
        // the journal mode transition only, never a model call.
        let init = File::open(dir)?;
        init.lock()?;
        let current: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if current == SCHEMA_VERSION && has_metrics(&db)? {
            return Ok(db);
        }
        ensure!(
            current <= SCHEMA_VERSION,
            "unsupported session database version {current}"
        );
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if matches!(current, 1 | 2) {
            // Historic usage cannot be matched reliably by completion order
            // when several agents ran concurrently.
            tx.execute_batch("ALTER TABLE inferences ADD COLUMN request_seq INTEGER")?;
        }
        tx.execute_batch(include_str!("schema.sql"))?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }
    Ok(db)
}

pub(super) struct Writer {
    pub(super) db: Connection,
    pub(super) id: String,
    guard: File,
}

impl Drop for Writer {
    fn drop(&mut self) {
        // A concurrently spawning subprocess can briefly hold a duplicate
        // descriptor until exec. Closing ours alone may leave the lock held.
        let _ = self.guard.unlock();
    }
}

fn insert(db: &Connection, id: &str, header: &Header) -> Result<()> {
    db.execute(
        "INSERT INTO sessions(id,workspace,title,label,origin,updated_ns) VALUES(?,?,?,?,?,?)",
        params![
            id,
            header
                .workspace
                .to_str()
                .context("Invalid workspace path")?,
            header.title,
            header.target.label,
            header.target.origin,
            now()?
        ],
    )?;
    Ok(())
}

fn append(db: &Connection, id: &str, record: &Record) -> Result<u64> {
    let target = match record {
        Record::Prompt { target, .. } => target.as_ref(),
        _ => None,
    };
    let (seq, turn): (u64, u64) = db.query_row(
        "UPDATE sessions SET revision=revision+1, turn=turn+?, updated_ns=?,
            label=coalesce(?,label), origin=coalesce(?,origin)
         WHERE id=? RETURNING revision,turn",
        params![
            matches!(record, Record::Prompt { .. }),
            now()?,
            target.map(|t| &t.label),
            target.map(|t| &t.origin),
            id
        ],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let data = serde_json::to_string(record)?;
    db.execute(
        "INSERT INTO events(session_id,seq,turn,kind,data)
         VALUES(?1,?2,?3,json_extract(?4,'$.type'),?4)",
        params![id, seq, turn, data],
    )?;
    Ok(seq)
}

impl Writer {
    pub fn append(&mut self, record: &Record) -> Result<u64> {
        let tx = self.db.transaction()?;
        let seq = append(&tx, &self.id, record)?;
        tx.commit()?;
        Ok(seq)
    }

    pub fn inference(&self, agent: &str, reply: &rupi::Reply) -> Result<()> {
        self.db.execute(
            "INSERT INTO inferences(session_id,turn,agent,request_seq,
                                    input_tokens,output_tokens,reasoning_tokens,reasoning)
             SELECT id,turn,?,?,?,?,?,? FROM sessions WHERE id=?",
            params![
                agent,
                reply.request_seq,
                reply.input_tokens,
                reply.output_tokens,
                reply.reasoning_tokens,
                reply.reasoning,
                self.id
            ],
        )?;
        Ok(())
    }
}

impl Journal {
    pub(super) fn database(&self) -> Result<Option<Connection>> {
        if !self.dir.join(NAME).try_exists()? {
            return Ok(None);
        }
        let db = connect(&self.dir, false)?;
        if db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))? == 0 {
            return Ok(None);
        }
        Ok(Some(db))
    }

    fn guard(&self, id: &str) -> Result<File> {
        ensure!(
            id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid session ID"
        );
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(self.dir.join(format!("{id}.lock")))?;
        ensure!(
            file.metadata()?.is_file(),
            "expected a regular session lock"
        );
        Ok(file)
    }

    pub(super) fn writer(&self, header: Option<&Header>) -> Result<Writer> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let mut db = connect(&self.dir, true)?;
        let id = match &self.cursor {
            Some(c) => c.id.clone(),
            None => new_id(&db)?,
        };
        let guard = self.guard(&id)?;
        guard
            .try_lock()
            .context("session busy in another terminal")?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        match &self.cursor {
            Some(cursor) if cursor.legacy.is_some() => {
                // Migrate only on the first write. Never modify or delete the
                // original, even if it has an unterminated final line.
                let file = self.open(&id, false)?;
                file.try_lock()
                    .context("session busy in another terminal")?;
                ensure!(file.metadata()?.len() == cursor.revision, CHANGED);
                let mut reader = BufReader::new(&file);
                let (original, pos) = self.header(&mut reader)?;
                insert(&tx, &id, &original)?;
                let copied = records(reader, |line| {
                    append(&tx, &id, &serde_json::from_slice(line)?)?;
                    Ok(())
                })?;
                ensure!(Some(pos + copied) == cursor.legacy, CHANGED);
                tx.commit()?;
            }
            Some(cursor) => {
                let version: Option<u64> = tx
                    .query_row(
                        "SELECT revision FROM sessions WHERE id=? AND workspace=?",
                        params![id, self.workspace.to_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                ensure!(version == Some(cursor.revision), CHANGED);
                tx.commit()?;
            }
            None => {
                insert(&tx, &id, header.context("Missing session header")?)?;
                tx.commit()?;
            }
        }
        Ok(Writer { db, id, guard })
    }

    pub(super) fn list_database(&self) -> Result<Vec<Entry>> {
        let Some(db) = self.database()? else {
            return Ok(vec![]);
        };
        let mut q = db.prepare(
            "SELECT id,title,label,origin,updated_ns FROM sessions
             WHERE workspace=? AND turn>0 ORDER BY updated_ns DESC",
        )?;
        let entries = q.query_map([self.workspace.to_str()], |row| {
            Ok(Entry {
                id: row.get(0)?,
                title: row.get(1)?,
                target: Target {
                    label: row.get(2)?,
                    origin: row.get(3)?,
                },
                modified: UNIX_EPOCH + Duration::from_nanos(row.get(4)?),
            })
        })?;
        Ok(entries.collect::<rusqlite::Result<_>>()?)
    }

    pub(super) fn load_database(&self, id: &str) -> Result<Option<Saved>> {
        let Some(mut db) = self.database()? else {
            return Ok(None);
        };
        let tx = db.transaction()?;
        let Some((workspace, target, revision)) = tx
            .query_row(
                "SELECT workspace,label,origin,revision FROM sessions WHERE id=? AND turn>0",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        Target {
                            label: r.get(1)?,
                            origin: r.get(2)?,
                        },
                        r.get(3)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        ensure!(
            self.workspace == std::path::Path::new(&workspace),
            "session belongs to another workspace"
        );
        let mut replay = replay::Replay::default();
        let mut q = tx.prepare("SELECT data FROM events WHERE session_id=? ORDER BY seq")?;
        let mut rows = q.query([id])?;
        while let Some(row) = rows.next()? {
            replay.apply(serde_json::from_str(row.get_ref(0)?.as_str()?)?)?;
        }
        if let Some(turn) = replay.unfinished() {
            let guard = self.guard(id)?;
            match guard.try_lock_shared() {
                Ok(()) => guard.unlock()?,
                Err(fs::TryLockError::WouldBlock) => turn.active = true,
                Err(fs::TryLockError::Error(err)) => return Err(err.into()),
            }
        }
        Ok(Some(replay.finish(
            target,
            Cursor::committed(id.to_owned(), revision),
        )?))
    }

    pub fn reasoning(
        &self,
        saved: &Saved,
    ) -> Result<std::collections::BTreeMap<usize, Vec<String>>> {
        let mut out = std::collections::BTreeMap::<usize, Vec<String>>::new();
        if saved.cursor.legacy.is_some() {
            return Ok(out);
        }
        let db = self.database()?.context("Missing session database")?;
        let mut q = db.prepare(
            "SELECT turn,agent,reasoning_tokens,reasoning FROM inferences
             WHERE session_id=? AND (reasoning<>'' OR reasoning_tokens IS NOT NULL) ORDER BY id",
        )?;
        let mut rows = q.query([&saved.cursor.id])?;
        while let Some(row) = rows.next()? {
            let agent: String = row.get(1)?;
            let count: Option<u64> = row.get(2)?;
            let text: String = row.get(3)?;
            let count = count.map(|n| format!(" · {n} tokens")).unwrap_or_default();
            out.entry(row.get(0)?)
                .or_default()
                .push(format!("[{agent} reasoning{count}]\n{text}"));
        }
        Ok(out)
    }
}

impl Writer {
    pub fn id(&self) -> String {
        self.id.clone()
    }

    pub fn fork(&mut self, workspace: &std::path::Path, title: &str) -> Result<Cursor> {
        let id = new_id(&self.db)?;
        let tx = self.db.transaction()?;
        let revision = tx.query_row(
            "INSERT INTO sessions(id,workspace,title,label,origin,updated_ns,revision,turn)
             SELECT ?,?,?,label,origin,?,revision,turn FROM sessions WHERE id=? RETURNING revision",
            params![id, workspace.to_str(), title, now()?, self.id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO events SELECT ?,seq,turn,kind,
            CASE WHEN kind='prompt' THEN json_remove(data,'$.waiting') ELSE data END
            FROM events WHERE session_id=? AND kind<>'queue'",
            params![id, self.id],
        )?;
        tx.execute(
            "INSERT INTO inferences(session_id,turn,agent,request_seq,
                                    input_tokens,output_tokens,reasoning_tokens,reasoning)
             SELECT ?,turn,agent,request_seq,input_tokens,output_tokens,reasoning_tokens,reasoning
             FROM inferences WHERE session_id=? ORDER BY id",
            params![id, self.id],
        )?;
        tx.execute(
            "INSERT INTO requests(session_id,seq,turn,agent,origin,path,started_ns,body,images_omitted,
              state,status,stream,elapsed_us,truncated,response_zlib)
             SELECT ?,seq,turn,agent,origin,path,started_ns,body,images_omitted,
              state,status,stream,elapsed_us,truncated,response_zlib FROM requests WHERE session_id=?",
            params![id,self.id])?;
        tx.execute(
            "INSERT INTO request_metrics(session_id,seq,queue_us,first_output_us,cached_tokens)
             SELECT ?,seq,queue_us,first_output_us,cached_tokens FROM request_metrics WHERE session_id=?",
            params![id, self.id],
        )?;
        tx.commit()?;
        Ok(Cursor::committed(id, revision))
    }
}

#[test]
fn a_duplicated_descriptor_does_not_keep_a_finished_writer_busy() -> Result<()> {
    let root = tempfile::tempdir()?;
    let workspace = root.path().to_owned();
    let journal = Journal::new(workspace.join("logs"), workspace.clone());
    let writer = journal.writer(Some(&Header {
        version: 1,
        workspace,
        target: Target {
            label: "local".into(),
            origin: "http://localhost".into(),
        },
        title: "work".into(),
    }))?;
    let inherited = writer.guard.try_clone()?;
    let next = journal.guard(&writer.id)?;
    assert!(matches!(
        next.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(writer);
    next.try_lock()?;
    drop(inherited);
    Ok(())
}
