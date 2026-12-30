use anyhow::{Context, Result, bail, ensure};
use cap_std::fs::Dir;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::io::AsyncReadExt;

pub use crate::Tool;
pub fn definitions(writable: bool) -> Vec<Tool> {
    let string = json!({"type":"string"});
    let number = json!({"type":"number"});
    let boolean = json!({"type":"boolean"});
    let path = json!({"type":"string","description":"Path relative to the workspace or absolute inside it"});
    let mut tools = vec![Tool::new(
        "read",
        "Read a text file. offset is a 1-based line number. Defaults to 2000 lines, up to 50 KiB.",
        json!({"path":path,"offset":number,"limit":number}),
        &["path"],
    )];
    if writable {
        let replacement = json!({
            "type":"object",
            "properties":{"oldText":string,"newText":string},
            "required":["oldText","newText"]
        });
        tools.push(Tool::new(
            "bash",
            "Run commands, builds and checks in the workspace. Create files with write and change them with edit. Timeout in seconds (default 120).",
            json!({"command":string,"timeout":number}),
            &["command"],
        ));
        tools.push(Tool::new(
            "edit",
            "Replace unique, non-overlapping exact matches against the original file.",
            json!({
                "path":path,
                "edits":{"type":"array","items":replacement,"minItems":1}
            }),
            &["path", "edits"],
        ));
        tools.push(Tool::new(
            "write",
            "Create or overwrite a file, creating parent directories. Use $TMPDIR/name for temporary files shared with bash during this assignment.",
            json!({"path":path,"content":string}),
            &["path", "content"],
        ));
    }
    tools.push(Tool::new(
        "grep",
        "Search files by regex or literal. Optional glob, context and limit (100 matches).",
        json!({
            "pattern":string,"path":path,"glob":string,
            "ignoreCase":boolean,"literal":boolean,"context":number,"limit":number
        }),
        &["pattern"],
    ));
    tools.push(Tool::new(
        "find",
        "Find paths by glob, e.g. src/**/*.rs or *.rs at any depth. Limit defaults to 1000.",
        json!({"pattern":string,"path":path,"limit":number}),
        &["pattern"],
    ));
    tools.push(Tool::new(
        "ls",
        "List a directory including hidden entries. Directories end in /. Default limit 500.",
        json!({"path":path,"limit":number}),
        &[],
    ));
    tools
}
pub(crate) fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .with_context(|| format!("expected string {k}"))
}
fn count(v: &Value, k: &str, default: usize) -> Result<usize> {
    match v.get(k) {
        None => Ok(default),
        Some(n) => n
            .as_u64()
            .map(|n| n as usize)
            .with_context(|| format!("expected nonnegative integer {k}")),
    }
}
pub(crate) use crate::{MAX, clip};
#[derive(PartialEq, Eq)]
pub enum Preview {
    Shell {
        cwd: PathBuf,
        command: String,
        timeout: usize,
    },
    File {
        path: PathBuf,
        before: Option<String>,
        after: String,
    },
}
#[derive(Clone)]
pub struct Workspace {
    roots: Vec<PathBuf>,
    dirs: Vec<Arc<Dir>>,
    scratch: Option<Arc<tempfile::TempDir>>,
    mutations: Arc<std::sync::Mutex<()>>,
}
impl Workspace {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let mut ws = Self {
            roots: vec![],
            dirs: vec![],
            scratch: None,
            mutations: Default::default(),
        };
        ws.grant(root)?;
        Ok(ws)
    }
    /// Explicitly grant a directory to file tools and future sandboxed shells.
    pub fn grant(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref().canonicalize()?;
        ensure!(
            path.parent().is_some() && path.is_dir(),
            "expected a directory other than /"
        );
        if !self.roots.contains(&path) {
            let dir = Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
            self.roots.push(path);
            self.dirs.push(Arc::new(dir));
        }
        Ok(())
    }
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }
    pub fn root(&self) -> &Path {
        &self.roots[0]
    }
    /// Small, non-recursive map for the lead's first swarm decision. Only
    /// inspect names within the granted workspace. Skip hidden entries,
    /// symlinks and generated trees, and bound work even for a huge directory.
    pub(crate) fn overview(&self) -> Result<Vec<String>> {
        let dir = &self.dirs[0];
        let mut names = Vec::new();
        for prefix in [".", "src", "include", "test", "tests"] {
            if prefix != "." && !dir.symlink_metadata(prefix).is_ok_and(|m| m.is_dir()) {
                continue;
            }
            let Ok(entries) = dir.read_dir(prefix) else {
                continue;
            };
            let mut level = Vec::new();
            for entry in entries.take(256).flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.starts_with('.')
                    || name.len() > 96
                    || name.chars().any(char::is_control)
                    || matches!(
                        name.as_str(),
                        "target" | "build" | "dist" | "vendor" | "node_modules" | "out"
                    )
                    || name.starts_with("build-")
                {
                    continue;
                }
                let kind = entry.file_type()?;
                if kind.is_file() || kind.is_dir() {
                    let base = if prefix == "." {
                        String::new()
                    } else {
                        format!("{prefix}/")
                    };
                    let suffix = if kind.is_dir() { "/" } else { "" };
                    level.push(format!("{base}{name}{suffix}"));
                }
            }
            level.sort_unstable();
            names.extend(level.into_iter().take(24));
        }
        names.truncate(64);
        Ok(names)
    }
    pub fn reset_grants(&mut self) {
        self.roots.truncate(1);
        self.dirs.truncate(1);
        self.scratch = None
    }
    fn locate(&self, path: &Path) -> Result<(&Dir, PathBuf)> {
        for (root, dir) in self.roots.iter().zip(&self.dirs) {
            if let Ok(relative) = path.strip_prefix(root) {
                return Ok((
                    dir,
                    if relative.as_os_str().is_empty() {
                        ".".into()
                    } else {
                        relative.into()
                    },
                ));
            }
        }
        bail!("outside granted directories")
    }
    // Only assignment-local clones get this grant. Keep HOME per command.
    // File tools never expand environment variables or resolve the host /tmp.
    pub(crate) fn prepare_scratch(&mut self) -> Result<()> {
        if self.scratch.is_none() {
            let dir = tempfile::Builder::new().prefix("rupi-").tempdir()?;
            self.grant(dir.path())?;
            self.scratch = Some(Arc::new(dir));
        }
        Ok(())
    }
    pub(crate) fn resolve(&self, s: &str) -> Result<PathBuf> {
        let path = if self.scratch.is_some()
            && let Ok(rel) = Path::new(s).strip_prefix("$TMPDIR")
        {
            self.roots.last().unwrap().join(rel)
        } else {
            self.root().join(s)
        };
        ensure!(
            !path.components().any(|p| p == Component::ParentDir),
            "parent traversal is not allowed"
        );
        let (dir, rel) = self.locate(&path)?;
        let mut resolved = PathBuf::new();
        for part in rel.components() {
            if let Component::Normal(name) = part {
                resolved.push(name);
                match dir.symlink_metadata(&resolved) {
                    Ok(_) => resolved = dir.canonicalize(&resolved)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let base = self
            .roots
            .iter()
            .find(|r| path.starts_with(r))
            .context("outside workspace")?;
        Ok(base.join(resolved))
    }
    pub fn preview(&self, name: &str, a: &Value) -> Result<Preview> {
        if name == "bash" {
            return Ok(Preview::Shell {
                cwd: self.root().into(),
                command: field(a, "command")?.into(),
                timeout: count(a, "timeout", 120)?.clamp(1, 86400),
            });
        }
        let path = self.resolve(field(a, "path")?)?;
        let (dir, rel) = self.locate(&path)?;
        let before = match dir.metadata(&rel) {
            Ok(_) => Some(read_text(dir, &rel)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let after = match name {
            "write" => field(a, "content")?.to_owned(),
            "edit" => replace(before.clone().context("file missing")?, a)?,
            _ => bail!("unknown mutation"),
        };
        Ok(Preview::File {
            path,
            before,
            after,
        })
    }
    /// Executes directly, including sandboxed shell access. Apply permissions before calling.
    pub async fn execute(&self, name: &str, args: &Value) -> Result<String> {
        self.execute_checked(name, args, None).await
    }
    pub(crate) async fn execute_checked(
        &self,
        name: &str,
        args: &Value,
        preview: Option<Preview>,
    ) -> Result<String> {
        if name == "bash" {
            return shell(
                &self.roots,
                self.scratch
                    .as_ref()
                    .map(|_| self.roots.last().unwrap().as_path()),
                args,
            )
            .await;
        }
        let (w, n, a) = (self.clone(), name.to_owned(), args.clone());
        tokio::task::spawn_blocking(move || w.file_tool(&n, &a, preview).map(clip)).await?
    }
    fn file_tool(&self, name: &str, a: &Value, preview: Option<Preview>) -> Result<String> {
        let _lock = if matches!(name, "edit" | "write") {
            Some(
                self.mutations
                    .lock()
                    .map_err(|_| anyhow::anyhow!("mutation interrupted"))?,
            )
        } else {
            None
        };
        let path = self.resolve(
            if a.get("path").is_none() && matches!(name, "ls" | "find" | "grep") {
                "."
            } else {
                field(a, "path")?
            },
        )?;
        if let Some(checked) = preview {
            ensure!(
                self.preview(name, a)? == checked,
                "file changed during approval; read again and retry"
            );
        }
        let (dir, path) = self.locate(&path)?;
        match name {
            "read" => {
                let start = count(a, "offset", 1)?;
                ensure!(start > 0, "offset starts at 1");
                let limit = count(a, "limit", 2000)?;
                let text = read_text(dir, &path)?;
                let lines = text.lines().skip(start - 1);
                let mut out = String::new();
                for (i, line) in lines.enumerate() {
                    if i >= limit || out.len() >= MAX {
                        out.push_str(&format!("\n[continue with offset={}]", start + i));
                        break;
                    }
                    if i > 0 {
                        out.push('\n')
                    }
                    out.push_str(line);
                }
                Ok(out)
            }
            "write" | "edit" => {
                ensure!(path.file_name().is_some(), "expected file");
                let content = if name == "write" {
                    field(a, "content")?.to_owned()
                } else {
                    replace(read_text(dir, &path)?, a)?
                };
                let parent = path.parent().context("missing parent")?;
                let parent = if parent.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    parent
                };
                dir.create_dir_all(parent)?;
                let target = dir.open_dir(parent)?;
                let mut temp = cap_tempfile::TempFile::new(&target)?;
                if let Ok(m) = dir.metadata(&path) {
                    ensure!(m.is_file(), "expected regular file");
                    temp.as_file().set_permissions(m.permissions())?
                }
                temp.as_file_mut().write_all(content.as_bytes())?;
                temp.replace(path.file_name().context("expected file")?)?;
                Ok(format!("Wrote {} bytes", content.len()))
            }
            "ls" => {
                let mut entries = dir
                    .read_dir(path)?
                    .map(|entry| {
                        let e = entry?;
                        Ok(format!(
                            "{}{}",
                            e.file_name().to_string_lossy(),
                            if e.file_type()?.is_dir() { "/" } else { "" }
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                entries.sort();
                entries.truncate(count(a, "limit", 500)?);
                Ok(entries.join("\n"))
            }
            "grep" | "find" => search(dir, &path, name, a),
            _ => bail!("unknown tool {name}"),
        }
    }
}
fn read_text(dir: &Dir, path: &Path) -> Result<String> {
    ensure!(
        dir.metadata(path)?.is_file(),
        "not a regular file: {}",
        path.display()
    );
    let mut s = String::new();
    const LIMIT: u64 = 32 * 1024 * 1024;
    dir.open(path)?.take(LIMIT + 1).read_to_string(&mut s)?;
    ensure!(s.len() <= LIMIT as usize, "file exceeds 32 MiB");
    Ok(s)
}
fn replace(mut text: String, a: &Value) -> Result<String> {
    let edits = match a.get("edits") {
        Some(v) => v.as_array().context("expected edits array")?.as_slice(),
        None => std::slice::from_ref(a),
    };
    ensure!(!edits.is_empty(), "no edits");
    let mut changes = vec![];
    for e in edits {
        let old = field(e, "oldText")?;
        ensure!(!old.is_empty(), "empty oldText");
        let i = text
            .find(old)
            .context("oldText missing; read the file again")?;
        ensure!(Some(i) == text.rfind(old), "oldText not unique");
        changes.push((i, i + old.len(), field(e, "newText")?));
    }
    changes.sort_unstable();
    let mut boundary = text.len();
    for (start, end, new) in changes.into_iter().rev() {
        ensure!(end <= boundary, "overlapping edits");
        text.replace_range(start..end, new);
        boundary = start
    }
    Ok(text)
}
fn search(dir: &Dir, root: &Path, name: &str, a: &Value) -> Result<String> {
    let pattern = field(a, "pattern")?;
    let find = name == "find";
    let glob = if find {
        Some(pattern)
    } else {
        a["glob"].as_str()
    }
    .map(|p| {
        globset::GlobBuilder::new(&if p.contains('/') {
            p.into()
        } else {
            format!("**/{p}")
        })
        .literal_separator(true)
        .build()
        .map(|g| g.compile_matcher())
    })
    .transpose()?;
    let re = if find {
        None
    } else {
        let source = if a["literal"] == true {
            regex::escape(pattern)
        } else {
            pattern.into()
        };
        Some(
            regex::RegexBuilder::new(&source)
                .case_insensitive(a["ignoreCase"] == true)
                .build()?,
        )
    };
    let mut left = count(a, "limit", if find { 1000 } else { 100 })?;
    let context = count(a, "context", 0)?.min(100);
    let mut output = String::new();
    let mut stack = vec![root.to_owned()];
    let mut ignores = Vec::new();
    while let Some(path) = stack.pop() {
        if left == 0 || output.len() >= MAX {
            break;
        }
        let path = path.as_path();
        let meta = dir.symlink_metadata(path)?;
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let mut builder = ignore::gitignore::GitignoreBuilder::new(path);
            for file in [".gitignore", ".ignore"] {
                if let Ok(text) = read_text(dir, &path.join(file)) {
                    for line in text.lines() {
                        let _ = builder.add_line(None, line);
                    }
                }
            }
            ignores.retain(|(p, _): &(PathBuf, ignore::gitignore::Gitignore)| path.starts_with(p));
            ignores.push((path.to_owned(), builder.build()?));
            let mut entries = vec![];
            for entry in dir.read_dir(path)? {
                let entry = entry?;
                if entry.file_name() == ".git" {
                    continue;
                }
                let child = path.join(entry.file_name());
                let is_dir = entry.file_type()?.is_dir();
                let skip = ignores
                    .iter()
                    .rev()
                    .map(|(_, g)| g.matched(&child, is_dir))
                    .find(|m| !m.is_none())
                    .is_some_and(|m| m.is_ignore());
                if !skip {
                    entries.push(child)
                }
            }
            entries.sort();
            stack.extend(entries.into_iter().rev());
            if path == root {
                continue;
            }
        }
        let rel = if root == path {
            Path::new(path.file_name().context("missing filename")?)
        } else {
            path.strip_prefix(root)?
        };
        if glob.as_ref().is_some_and(|g| !g.is_match(rel)) {
            continue;
        }
        if let Some(re) = &re {
            if !meta.is_file() {
                continue;
            }
            let Ok(text) = read_text(dir, path) else {
                continue;
            };
            if text.contains('\0') {
                continue;
            }
            let lines: Vec<_> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                if !re.is_match(line) {
                    continue;
                }
                for (j, line) in lines
                    .iter()
                    .enumerate()
                    .take(i + context + 1)
                    .skip(i.saturating_sub(context))
                {
                    let sep = if i == j { ":" } else { "-" };
                    output.push_str(&format!("{}{sep}{}{sep} {}\n", rel.display(), j + 1, line));
                    if output.len() >= MAX {
                        break;
                    }
                }
                left -= 1;
                if left == 0 || output.len() >= MAX {
                    break;
                }
            }
        } else {
            output.push_str(&format!("{}\n", rel.display()));
            left -= 1
        }
    }
    Ok(output.trim_end_matches('\n').into())
}
struct ProcessGroup(nix::unistd::Pid);
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        let _ = nix::sys::signal::killpg(self.0, nix::sys::signal::Signal::SIGKILL);
    }
}
async fn shell(roots: &[PathBuf], tmp: Option<&Path>, a: &Value) -> Result<String> {
    let timeout = count(a, "timeout", 120)?.clamp(1, 86400);
    let scratch = tempfile::tempdir()?;
    let mut launcher = crate::sandbox::shell(roots, &scratch.path().canonicalize()?)?;
    if let Some(tmp) = tmp {
        launcher.env("TMPDIR", tmp);
    }
    let mut child = launcher
        .arg(crate::sandbox::script(field(a, "command")?))
        .process_group(0)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context(
            "sandbox launch failed (requires sandbox-exec on macOS or /usr/bin/bwrap on Linux)",
        )?;
    let _group = ProcessGroup(nix::unistd::Pid::from_raw(
        child.id().context("no pid")? as i32
    ));
    let output = child.stdout.take().context("no stdout")?;
    let (status, s) = tokio::time::timeout(Duration::from_secs(timeout as u64), async {
        let text = shell_output(output).await?;
        child.wait().await.map(|status| (status, text))
    })
    .await
    .context("bash timed out")??;
    ensure!(status.success(), "{status}\n{s}");
    Ok(s)
}

/// Keep the command's context and final diagnostic even when a build emits
/// megabytes of progress. Reserve space for the exit status and error prefix.
async fn shell_output(mut output: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<String> {
    const HEAD: usize = MAX / 3;
    const TAIL: usize = MAX - HEAD - 160;
    let mut first = Vec::new();
    let mut last = std::collections::VecDeque::<u8>::new();
    let mut omitted = false;
    let mut buf = [0; 8192];
    loop {
        let n = output.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let split = n.min(HEAD - first.len());
        first.extend_from_slice(&buf[..split]);
        let chunk = &buf[split..n];
        let extra = (last.len() + chunk.len()).saturating_sub(TAIL);
        if extra > 0 {
            omitted = true;
            last.drain(..extra);
        }
        last.extend(chunk);
    }
    if omitted {
        first.extend_from_slice(b"\n[output truncated, showing beginning and end]\n");
    }
    first.extend(last);
    Ok(String::from_utf8_lossy(&first).into_owned())
}
