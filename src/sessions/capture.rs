//! Record each HTTP attempt at admission, including attempts later retried
//! or interrupted. Keep transport data separate from model-facing history.
use super::*;
use flate2::{Compression, write::ZlibEncoder};
use rupi::http::{Exchange, Finish, Trace};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    io::Write,
    sync::Weak,
};

struct Capture(Weak<Mutex<Progress>>);

impl Journal {
    pub fn trace(&self) -> Option<Arc<dyn Trace>> {
        let pending = self.pending.as_ref()?;
        Some(Arc::new(Capture(Arc::downgrade(&pending.log))))
    }
}

impl Trace for Capture {
    fn begin(&self, agent: &str, origin: &str, path: &str, body: &Value) -> Result<(u64, Finish)> {
        let weak = self.0.clone();
        let seq = {
            let log = weak.upgrade().context("Session closed")?;
            let mut progress = log.lock().unwrap();
            progress
                .writer
                .as_mut()
                .context("Session closed")?
                .start_request(agent, origin, path, body)?
        };
        Ok((
            seq,
            Box::new(move |exchange| {
                if let Some(log) = weak.upgrade()
                    && let Err(e) = save(&log, seq, exchange)
                {
                    eprintln!("Session capture failed: {e:#}");
                }
            }),
        ))
    }
}

fn save(log: &Mutex<Progress>, seq: u64, exchange: Exchange) -> Result<()> {
    // Compress before taking the journal lock so other agents can checkpoint.
    let mut out = ZlibEncoder::new(vec![], Compression::fast());
    out.write_all(&exchange.bytes)?;
    let compressed = out.finish()?;
    let mut progress = log.lock().unwrap();
    if let Some(writer) = &mut progress.writer {
        let tx = writer.db.transaction()?;
        tx.execute(
            "UPDATE requests SET state=?,status=?,stream=?,elapsed_us=?,truncated=?,response_zlib=?
             WHERE session_id=? AND seq=?",
            params![
                exchange.state,
                exchange.status,
                exchange.stream,
                exchange.elapsed.as_micros() as u64,
                exchange.truncated,
                compressed,
                writer.id,
                seq
            ],
        )?;
        let metrics = exchange.metrics;
        tx.execute(
            "INSERT INTO request_metrics(session_id,seq,queue_us,first_output_us,cached_tokens)
             VALUES(?,?,?,?,?)",
            params![
                writer.id,
                seq,
                metrics.queue.as_micros() as u64,
                metrics.first_output.map(|d| d.as_micros() as u64),
                metrics.cached_tokens,
            ],
        )?;
        tx.commit()?;
    }
    Ok(())
}

fn intern(db: &Connection, item: &Value) -> Result<Value> {
    let data = serde_json::to_string(item)?;
    let mut hash = DefaultHasher::new();
    data.hash(&mut hash);
    let lookup = hash.finish() as i64;
    let found = db
        .prepare_cached("SELECT id FROM fragments WHERE lookup=? AND data=?")?
        .query_row(params![lookup, data], |row| row.get::<_, i64>(0))
        .optional()?;
    if let Some(id) = found {
        return Ok(json!(id));
    }
    db.prepare_cached("INSERT INTO fragments(lookup,data) VALUES(?,?)")?
        .execute(params![lookup, data])?;
    Ok(json!(db.last_insert_rowid()))
}

fn message(db: &Connection, item: &Value, omitted: &mut usize) -> Result<Value> {
    let image = |v: &Value| matches!(v["type"].as_str(), Some("image" | "image_url"));
    if item["content"]
        .as_array()
        .is_some_and(|v| v.iter().any(image))
    {
        let mut copy = item.clone();
        for part in copy["content"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .filter(|v| image(v))
        {
            *part = json!({"type":"text","text":"[image omitted from session]"});
            *omitted += 1;
        }
        return intern(db, &copy);
    }
    intern(db, item)
}

impl database::Writer {
    fn start_request(
        &mut self,
        agent: &str,
        origin: &str,
        path: &str,
        body: &Value,
    ) -> Result<u64> {
        // Interning reads before inserting. Reserve the writer now so a
        // concurrent session cannot invalidate our snapshot during upgrade.
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut stored = serde_json::Map::new();
        let mut omitted = 0;
        for (key, value) in body.as_object().context("Expected request object")? {
            let part = match key.as_str() {
                "system" | "tools" => intern(&tx, value)?,
                "messages" => Value::Array(
                    value
                        .as_array()
                        .context("Expected messages")?
                        .iter()
                        .map(|m| message(&tx, m, &mut omitted))
                        .collect::<Result<_>>()?,
                ),
                _ => value.clone(),
            };
            stored.insert(key.clone(), part);
        }
        let seq = tx.query_row(
            "INSERT INTO requests(session_id,seq,turn,agent,origin,path,started_ns,body,images_omitted)
             SELECT id,(SELECT IFNULL(MAX(seq),0)+1 FROM requests WHERE session_id=?1),
                    turn,?2,?3,?4,?5,?6,?7
             FROM sessions WHERE id=?1 RETURNING seq",
            params![self.id, agent, origin, path, database::now()?, serde_json::to_string(&stored)?, omitted],
            |row| row.get(0),
        )?;
        tx.commit()?;
        Ok(seq)
    }
}

pub(super) fn expand(db: &Connection, text: &str) -> Result<Value> {
    let mut body: Value = serde_json::from_str(text)?;
    let mut query = db.prepare_cached("SELECT data FROM fragments WHERE id=?")?;
    let mut read = |id: &mut Value| -> Result<()> {
        let data: String =
            query.query_row([id.as_i64().context("Invalid fragment ID")?], |r| r.get(0))?;
        *id = serde_json::from_str(&data)?;
        Ok(())
    };
    for key in ["system", "tools"] {
        if let Some(id) = body.get_mut(key) {
            read(id)?;
        }
    }
    for id in body["messages"]
        .as_array_mut()
        .context("Invalid message list")?
    {
        read(id)?;
    }
    Ok(body)
}
