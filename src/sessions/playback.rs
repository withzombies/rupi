//! Reproduce the model inputs, never dispatch the resulting tool calls.
//! Read one frame at a time and release the DB before any network wait.
use super::*;
use flate2::read::ZlibDecoder;
use reqwest::{Client, Url};
use rupi::http::{ANTHROPIC_VERSION, MAX_CAPTURE_BYTES};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::io::Write;
use std::time::Duration;

struct LocalServer {
    client: Client,
    base: String,
}
impl LocalServer {
    fn new(base: &str) -> Result<Self> {
        let url = Url::parse(base)?;
        let local = url
            .host_str()
            .and_then(|s| s.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        ensure!(
            url.scheme() == "http"
                && local
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Use a local inference base URL such as http://127.0.0.1:8080/v1"
        );
        let mut base = base.trim_end_matches('/').to_string();
        if url.path() == "/" {
            base.push_str("/v1");
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(300))
            .build()?;
        Ok(Self { client, base })
    }
    async fn compare(&self, frame: &mut Value) -> Result<()> {
        ensure!(
            frame["images_omitted"] == 0,
            "Cannot replay a request with omitted images"
        );
        let path = frame["path"].as_str().context("Missing inference route")?;
        ensure!(
            matches!(path, "chat/completions" | "messages"),
            "Unexpected inference route"
        );
        let start = std::time::Instant::now();
        let mut request = self.client.post(format!("{}/{path}", self.base));
        if path == "messages" {
            request = request.header("anthropic-version", ANTHROPIC_VERSION);
        }
        let mut res = request.json(&frame["request"]).send().await?;
        let mut bytes = vec![];
        while let Some(chunk) = res.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= MAX_CAPTURE_BYTES,
                "Replay response exceeds 16 MiB"
            );
            bytes.extend_from_slice(&chunk);
        }
        frame["candidate"] = json!({
            "status": res.status().as_u16(),
            "elapsed_us": start.elapsed().as_micros(),
            "response": String::from_utf8_lossy(&bytes)
        });
        Ok(())
    }
}

impl Journal {
    pub async fn playback(
        &self,
        id: &str,
        selected: Option<u64>,
        target: Option<&str>,
        system: Option<&std::path::Path>,
    ) -> Result<()> {
        // Long sessions can have thousands of events. Only resolve the ID
        // here, leaving the recovery transcript out of the export path.
        let id = self.resolve_id(id)?;
        let db = self
            .database()?
            .context("No recorded requests for this session")?;
        let version: u32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
        ensure!(version >= 2, "This session predates request capture");
        let server = target.map(LocalServer::new).transpose()?;
        let replacement = system.map(fs::read_to_string).transpose()?;
        // Freeze the range once. An active writer can keep recording while we export.
        let last: u64 = db.query_row(
            "SELECT IFNULL(MAX(seq),0) FROM requests WHERE session_id=?1
             AND EXISTS (SELECT 1 FROM sessions WHERE id=?1 AND workspace=?2)",
            params![id, self.workspace.to_str()],
            |r| r.get(0),
        )?;
        let start = selected.unwrap_or(1);
        ensure!(
            start <= last,
            "No matching recorded request in this workspace. Only requests made with capture enabled are available."
        );
        let end = selected.unwrap_or(last);
        if server.is_some() {
            let omitted: bool = db.query_row(
                "SELECT EXISTS (SELECT 1 FROM requests WHERE session_id=?
                 AND seq BETWEEN ? AND ? AND images_omitted>0)",
                params![id, start, end],
                |r| r.get(0),
            )?;
            ensure!(!omitted, "Cannot replay a recording with omitted images");
        }
        let measured = database::has_metrics(&db)?;
        for seq in start..=end {
            let mut frame = frame(&db, &id, seq)?.context("Missing request in replay")?;
            if version >= 3 {
                frame["usage"] = usage(&db, &id, seq)?.unwrap_or(Value::Null);
            }
            if measured {
                frame["metrics"] = metrics(&db, &id, seq, &frame)?.unwrap_or(Value::Null);
            }
            if let Some(text) = &replacement {
                let body = &mut frame["request"];
                if body.get("system").is_some() {
                    body["system"] = json!(text);
                } else {
                    ensure!(
                        body["messages"][0]["role"] == "system",
                        "Missing system prompt"
                    );
                    body["messages"][0]["content"] = json!(text);
                }
            }
            if let Some(server) = &server {
                server.compare(&mut frame).await?;
            } else if selected.is_some() {
                ensure!(
                    frame["images_omitted"] == 0,
                    "Cannot export exact request with omitted images"
                );
                frame = frame.take()["request"].take();
            }
            if let Err(error) = writeln!(std::io::stdout().lock(), "{frame}") {
                if error.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(());
                }
                return Err(error.into());
            }
        }
        Ok(())
    }
}

fn metrics(db: &rusqlite::Connection, id: &str, seq: u64, frame: &Value) -> Result<Option<Value>> {
    let mut statement = db.prepare_cached(
        "SELECT queue_us,first_output_us,cached_tokens
         FROM request_metrics WHERE session_id=? AND seq=?",
    )?;
    let rate = frame["usage"]["output_tokens"]
        .as_f64()
        .zip(frame["elapsed_us"].as_f64().filter(|n| *n > 0.0))
        .map(|(tokens, us)| tokens * 1e6 / us);
    Ok(statement
        .query_row(params![id, seq], |row| {
            Ok(json!({
                "queue_us": row.get::<_, u64>(0)?,
                "first_output_us": row.get::<_, Option<u64>>(1)?,
                "cached_tokens": row.get::<_, Option<u64>>(2)?,
                "output_tokens_per_second": rate
            }))
        })
        .optional()?)
}

fn usage(db: &rusqlite::Connection, id: &str, seq: u64) -> Result<Option<Value>> {
    let mut statement = db.prepare_cached(
        "SELECT input_tokens,output_tokens,reasoning_tokens
         FROM inferences WHERE session_id=? AND request_seq=?",
    )?;
    Ok(statement
        .query_row(params![id, seq], |row| {
            Ok(json!({
                "input_tokens": row.get::<_,Option<u64>>(0)?,
                "output_tokens": row.get::<_,Option<u64>>(1)?,
                "reasoning_tokens": row.get::<_,Option<u64>>(2)?
            }))
        })
        .optional()?)
}

fn frame(db: &rusqlite::Connection, id: &str, seq: u64) -> Result<Option<Value>> {
    let row = db
        .query_row(
            "SELECT turn,agent,origin,path,started_ns,body,images_omitted,state,
                status,stream,elapsed_us,truncated,response_zlib
         FROM requests WHERE session_id=? AND seq=?",
            params![id, seq],
            |r| {
                let fields = json!({
                    "version": 1, "session_id": id, "seq": seq,
                    "turn": r.get::<_,u64>(0)?,
                    "agent": r.get::<_,String>(1)?,
                    "origin": r.get::<_,String>(2)?,
                    "path": r.get::<_,String>(3)?,
                    "started_ns": r.get::<_,u64>(4)?,
                    "images_omitted": r.get::<_,u64>(6)?,
                    "state": r.get::<_,String>(7)?,
                    "status": r.get::<_,Option<u16>>(8)?,
                    "stream": r.get::<_,Option<bool>>(9)?,
                    "elapsed_us": r.get::<_,Option<u64>>(10)?,
                    "truncated": r.get::<_,Option<bool>>(11)?
                });
                Ok((
                    fields,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<Vec<u8>>>(12)?,
                ))
            },
        )
        .optional()?;
    let Some((mut output, body, data)) = row else {
        return Ok(None);
    };
    output["request"] = capture::expand(db, &body)?;
    if let Some(bytes) = data {
        let mut raw = vec![];
        ZlibDecoder::new(bytes.as_slice())
            .take(MAX_CAPTURE_BYTES as u64)
            .read_to_end(&mut raw)?;
        output["response"] = json!(String::from_utf8_lossy(&raw));
    }
    Ok(Some(output))
}
