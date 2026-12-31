//! One read-only LSP exchange with a user-selected local server. No executable
//! discovery, edit handling, arbitrary RPC forwarding or shell startup.
use super::*;
use reqwest::Url;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::{Duration, timeout},
};

struct Client(BufReader<UnixStream>);
impl Client {
    async fn send(&mut self, mut body: Value) -> Result<()> {
        body["jsonrpc"] = json!("2.0");
        let text = body.to_string();
        let socket = self.0.get_mut();
        socket
            .write_all(format!("Content-Length: {}\r\n\r\n", text.len()).as_bytes())
            .await?;
        socket.write_all(text.as_bytes()).await?;
        Ok(())
    }
    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        let mut remaining = 4 * 1024 * 1024;
        for _ in 0..128 {
            let mut header = vec![];
            while !header.ends_with(b"\r\n\r\n") {
                ensure!(header.len() < 8192, "Language server header too large");
                header.push(self.0.read_u8().await?);
            }
            let size: usize = std::str::from_utf8(&header)?
                .lines()
                .filter_map(|s| s.split_once(':'))
                .find(|(key, _)| key.eq_ignore_ascii_case("Content-Length"))
                .context("Missing LSP content length")?
                .1
                .trim()
                .parse()?;
            ensure!(size <= remaining, "Language server response too large");
            remaining -= size;
            let mut bytes = vec![0; size];
            self.0.read_exact(&mut bytes).await?;
            let msg: Value = serde_json::from_slice(&bytes)?;
            if msg.get("method").is_some() {
                if let Some(server_id) = msg.get("id") {
                    self.send(json!({"id":server_id,"error":{"code":-32601,"message":"Unsupported client request"}})).await?;
                }
                continue;
            }
            ensure!(
                msg["id"] == id && msg.get("result").is_some(),
                "Language server rejected {method}"
            );
            return Ok(msg["result"].clone());
        }
        bail!("Too many language server notifications")
    }
}

impl Workspace {
    pub(crate) async fn references(&self, socket: &Path, a: &Value) -> Result<String> {
        let path = self.resolve(field(a, "path")?)?;
        let relative = path
            .strip_prefix(self.root())
            .context("References need a project file")?;
        let name = relative.to_str().context("Expected a UTF-8 path")?;
        let line = count(a, "line", 0u32)?;
        let column = count(a, "column", 0u32)?;
        ensure!(line > 0 && column > 0, "Line and column start at 1");
        let (text, size) = self
            .project_document(name, 1024 * 1024)
            .context("Expected a text file")?;
        ensure!(text.len() == size, "File exceeds 1 MiB");
        let root = Url::from_directory_path(self.root())
            .ok()
            .context("Invalid workspace path")?;
        let uri = Url::from_file_path(&path)
            .ok()
            .context("Invalid file path")?;
        let language = match path.extension().and_then(|ext| ext.to_str()).unwrap_or("") {
            "rs" => "rust",
            "js" => "javascript",
            "ts" => "typescript",
            "py" => "python",
            "cpp" | "hpp" => "cpp",
            ext => ext,
        };
        let results=timeout(Duration::from_secs(10),async{
            let mut client=Client(BufReader::new(UnixStream::connect(socket).await?));
            client.request(1,"initialize",json!({"processId":null,"rootUri":root.as_str(),"capabilities":{}})).await?;
            client.send(json!({"method":"initialized","params":{}})).await?;
            client.send(json!({"method":"textDocument/didOpen","params":{"textDocument":{"uri":uri.as_str(),"text":text,"languageId":language,"version":1}}})).await?;
            let results=client.request(2,"textDocument/references",json!({
                "textDocument":{"uri":uri.as_str()},"position":{"line":line-1,"character":column-1},
                "context":{"includeDeclaration":true}
            })).await?;
            client.request(3,"shutdown",Value::Null).await?;
            client.send(json!({"method":"exit"})).await?;
            Ok::<_,anyhow::Error>(results)
        }).await.context("Language server timed out")??;
        let mut lines = vec![];
        for item in results.as_array().into_iter().flatten() {
            let Some(path) = item["uri"]
                .as_str()
                .and_then(|s| Url::parse(s).ok())
                .and_then(|url| url.to_file_path().ok())
            else {
                continue;
            };
            let Ok(relative) = path.strip_prefix(self.root()) else {
                continue;
            };
            if relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                continue;
            }
            let pos = &item["range"]["start"];
            if let (Some(line), Some(col)) = (pos["line"].as_u64(), pos["character"].as_u64()) {
                lines.push(format!(
                    "{}:{}:{}",
                    relative.display(),
                    line.saturating_add(1),
                    col.saturating_add(1)
                ));
            }
            if lines.len() == 200 {
                lines.push("[result limit reached]".into());
                break;
            }
        }
        if lines.is_empty() {
            return Ok("No project references returned".into());
        }
        Ok(lines.join("\n"))
    }
}
