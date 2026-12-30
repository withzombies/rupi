use anyhow::{Context, Result, bail, ensure};
use cap_std::fs::Dir;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{Read, Seek, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    sync::atomic::AtomicU64,
};
mod git;
mod jobs;
pub use jobs::ShellJobs;
mod shell;
pub use shell::ShellControl;

pub use crate::Tool;
pub fn definitions(writable: bool) -> Vec<Tool> {
    definitions_for(writable, shell::DEFAULT_LIMITS)
}
pub(crate) fn definitions_for(writable: bool, (default, max): (u64, u64)) -> Vec<Tool> {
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
            &format!("Run commands, builds and checks in the workspace. Timeout in seconds (default {default}, max {max})."),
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
// Some local models emit e.g. " offset", silently restarting a read at
// line one. Only clean unambiguous inspection keys. Never touch literal
// values, mutation arguments, or user-defined SDK tools.
pub(crate) fn normalize_inspection_keys(call: &mut crate::Call) {
    if !matches!(call.name.as_str(), "read" | "grep" | "find" | "ls") {
        return;
    }
    let Some(args) = call.args.as_object_mut() else {
        return;
    };
    if args.keys().all(|key| key.trim() == key) {
        return;
    }
    let mut seen = std::collections::HashSet::new();
    if args.keys().any(|key| !seen.insert(key.trim())) {
        return;
    }
    *args = std::mem::take(args)
        .into_iter()
        .map(|(k, v)| (k.trim().to_owned(), v))
        .collect();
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
        sandboxed: bool,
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
    read_only: Vec<PathBuf>,
    read_files: BTreeMap<PathBuf, Arc<std::sync::Mutex<std::fs::File>>>,
    pub(crate) home_links: BTreeMap<PathBuf, PathBuf>,
    toolchains: Vec<PathBuf>,
    repo_scope: Option<PathBuf>,
    pub full_documents: bool,
    shell_sandbox: bool,
    loopback: bool,
    scratch: Option<Arc<tempfile::TempDir>>,
    timeout: Arc<AtomicU64>,
    mutations: Arc<std::sync::Mutex<()>>,
}
impl Workspace {
    pub fn new(root: impl AsRef<Path>) -> Result<Self> {
        let mut ws = Self {
            roots: vec![],
            dirs: vec![],
            read_only: vec![],
            read_files: BTreeMap::new(),
            home_links: BTreeMap::new(),
            toolchains: vec![],
            repo_scope: None,
            full_documents: false,
            shell_sandbox: true,
            loopback: false,
            scratch: None,
            timeout: Default::default(),
            mutations: Default::default(),
        };
        ws.grant(root)?;
        Ok(ws)
    }
    /// Explicitly grant a directory to file tools and future sandboxed shells.
    pub fn grant(&mut self, path: impl AsRef<Path>) -> Result<()> {
        self.grant_dir(path.as_ref(), false)
    }
    /// Grant read access for project dependencies without making them writable.
    pub fn grant_read(&mut self, path: impl AsRef<Path>) -> Result<()> {
        if path.as_ref().is_file() {
            self.grant_read_file(path)
        } else {
            self.grant_dir(path.as_ref(), true)
        }
    }
    /// A file grant must never expand to a directory, even if the path changes.
    pub fn grant_read_file(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let original = path.as_ref();
        let path = original.canonicalize()?;
        ensure!(path.is_file(), "expected file: {}", path.display());
        ensure!(
            !self
                .roots
                .iter()
                .any(|root| path.starts_with(root) && !self.is_read_only(root)),
            "file already inside a writable directory"
        );
        let file = std::fs::File::open(&path)?;
        ensure!(file.metadata()?.is_file(), "expected regular file");
        // Retain only the granted file handle, never its parent directory.
        self.read_files
            .insert(path.clone(), Arc::new(std::sync::Mutex::new(file)));
        if let Some(home) = std::env::home_dir()
            && let Ok(relative) = original.strip_prefix(home)
            && relative.as_os_str().as_encoded_bytes().starts_with(b".")
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            self.home_links.insert(relative.into(), path);
        }
        Ok(())
    }
    pub fn read_files(&self) -> impl Iterator<Item = &PathBuf> {
        self.read_files.keys()
    }
    /// Explicitly trust a read-only SDK tree and put its bin directory on PATH.
    pub fn grant_toolchain(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref().canonicalize()?;
        let bin = path.join("bin");
        ensure!(
            bin.is_dir() && bin.canonicalize()?.starts_with(&path),
            "expected a toolchain containing bin/"
        );
        std::env::join_paths([&bin])?;
        self.grant_read(&path)?;
        if !self.toolchains.contains(&path) {
            self.toolchains.push(path);
        }
        Ok(())
    }
    fn grant_dir(&mut self, path: &Path, read_only: bool) -> Result<()> {
        let path = path.canonicalize()?;
        ensure!(
            path.parent().is_some() && path.is_dir(),
            "expected a directory other than /"
        );
        // A writable parent would undo a read-only grant on macOS, and
        // overlapping bind mounts have order-dependent semantics on Linux.
        ensure!(
            read_only || !self.read_files().any(|file| file.starts_with(&path)),
            "writable directory overlaps a read-only file"
        );
        for root in &self.roots {
            if path.starts_with(root) || root.starts_with(&path) {
                ensure!(
                    self.is_read_only(root) == read_only,
                    "writable and read-only directory grants cannot overlap"
                );
            }
        }
        if !self.roots.contains(&path) {
            let dir = Dir::open_ambient_dir(&path, cap_std::ambient_authority())?;
            if read_only {
                self.read_only.push(path.clone());
            }
            self.roots.push(path);
            self.dirs.push(Arc::new(dir));
        }
        Ok(())
    }
    pub fn is_read_only(&self, path: &Path) -> bool {
        self.read_files.contains_key(path) || self.read_only.iter().any(|dir| path.starts_with(dir))
    }
    fn require_writable(&self, path: &Path) -> Result<()> {
        ensure!(!self.is_read_only(path), "read-only grant");
        Ok(())
    }
    pub fn toolchains(&self) -> &[PathBuf] {
        &self.toolchains
    }
    /// Library workspaces start isolated. The CLI explicitly chooses host Bash
    /// unless launched with --sandbox. File tool grants are independent.
    pub fn set_shell_sandbox(&mut self, enabled: bool) {
        self.shell_sandbox = enabled;
    }
    pub fn shell_sandbox(&self) -> bool {
        self.shell_sandbox
    }
    /// On macOS, grant future shells access to host loopback services.
    /// Linux always uses a private network namespace per command.
    pub fn allow_loopback(&mut self, enabled: bool) {
        self.loopback = enabled;
    }
    pub fn loopback(&self) -> bool {
        self.loopback
    }
    /// Network scope for commands only. The inference client runs separately.
    pub fn network_scope(&self) -> &'static str {
        if !self.shell_sandbox {
            "host shell and network"
        } else if cfg!(target_os = "linux") {
            "private loopback within one command"
        } else if self.loopback {
            "host loopback only"
        } else {
            "offline"
        }
    }
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }
    pub fn root(&self) -> &Path {
        &self.roots[0]
    }
    pub fn repository_scope(&mut self, choice: &str) -> Result<String> {
        if choice == "local" {
            self.repo_scope = None;
        }
        ensure!(
            matches!(choice, "" | "repo" | "local"),
            "Use /scope [repo|local]"
        );
        let Some(repo) = self
            .root()
            .ancestors()
            .find(|dir| dir.join(".git").symlink_metadata().is_ok())
            .map(Path::to_path_buf)
        else {
            self.repo_scope = None;
            return Ok(format!(
                "No repository detected · workspace {}",
                self.root().display()
            ));
        };
        if choice == "repo" {
            ensure!(
                Self::git_metadata(&repo).is_some(),
                "Repository requires a local .git directory"
            );
            self.repo_scope = Some(repo.clone());
        }
        let mut paths = self
            .root()
            .ancestors()
            .take_while(|d| d.starts_with(&repo))
            .map(|d| d.join("AGENTS.md"))
            .filter(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))
            .collect::<Vec<_>>();
        paths.reverse();
        Ok(format!(
            "Scope {} · /scope repo to include parent instructions and repo-wide Git reads · /scope local to reset\nRepository {} · Git reads {} · file tool write root {} (unchanged)\nInstruction candidates in order\n{}",
            if self.repo_scope.is_some() {
                "repo"
            } else {
                "local"
            },
            repo.display(),
            if self.git_root() {
                self.git_base().display().to_string()
            } else {
                "unavailable".into()
            },
            self.root().display(),
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        ))
    }
    pub(crate) fn git_base(&self) -> &Path {
        self.repo_scope.as_deref().unwrap_or(self.root())
    }
    /// Build the prompt and its user-facing inventory from the same reads.
    pub fn project_context(&self) -> (String, String) {
        let mut sections = vec![];
        let mut inventory = vec![];
        if let Some(repo) = &self.repo_scope {
            let parents = self
                .root()
                .ancestors()
                .skip(1)
                .take_while(|d| d.starts_with(repo))
                .collect::<Vec<_>>();
            for parent in parents.into_iter().rev() {
                if let Ok(mut ws) = Self::new(parent) {
                    ws.full_documents = self.full_documents;
                    ws.include_document(
                        "AGENTS.md",
                        "inherited instructions",
                        16384,
                        &mut sections,
                        &mut inventory,
                    );
                }
            }
        }
        for (name, label, excerpt) in [
            ("AGENTS.md", "project instructions", 16384),
            ("README.md", "background reference only", 2048),
        ] {
            self.include_document(name, label, excerpt, &mut sections, &mut inventory);
        }
        (sections.join("\n\n"), inventory.join("\n"))
    }
    fn include_document(
        &self,
        name: &str,
        label: &str,
        excerpt: usize,
        sections: &mut Vec<String>,
        inventory: &mut Vec<String>,
    ) {
        const MAX_DOC: usize = 256 * 1024;
        let path = self.root().join(name);
        let Some((raw, total)) = self.project_document(name, MAX_DOC) else {
            inventory.push(format!(
                "{} · skipped (missing, linked or unreadable text)",
                path.display()
            ));
            return;
        };
        let limit = if self.full_documents {
            MAX_DOC
        } else {
            excerpt
        };
        let cut = raw.floor_char_boundary(limit.min(raw.len()));
        let text = raw[..cut].trim_start_matches('\u{feff}').trim();
        let mut info = format!(
            "{} · {} of {total} bytes included",
            path.display(),
            text.len()
        );
        let mut content = text.to_owned();
        if cut < total {
            let headings = raw[cut..]
                .lines()
                .map(str::trim)
                .filter(|line| {
                    line.starts_with('#') && line.trim_start_matches('#').starts_with(' ')
                })
                .collect::<Vec<_>>();
            info.push_str(" · truncated");
            if !headings.is_empty() {
                info.push_str(&format!(" · omitted headings {}", headings.join(", ")));
            }
            if raw.len() < total {
                info.push_str(" · scan capped at 256 KiB");
            }
            if !content.is_empty() {
                content.push_str(&format!("\n[Excerpt ends here. Read {name} for the rest.]"));
            }
        }
        if !content.is_empty() {
            sections.push(format!("{name} ({label})\n{content}"));
        }
        inventory.push(info);
    }
    fn project_document(&self, name: &str, limit: usize) -> Option<(String, usize)> {
        let dir = &self.dirs[0];
        if !dir.symlink_metadata(name).ok()?.is_file() {
            return None;
        }
        let file = dir.open(name).ok()?;
        let total = file.metadata().ok()?.len() as usize;
        let mut bytes = Vec::new();
        file.take(limit as u64).read_to_end(&mut bytes).ok()?;
        if bytes.contains(&0) {
            return None;
        }
        if let Err(e) = std::str::from_utf8(&bytes) {
            if total <= limit || e.error_len().is_some() {
                return None;
            }
            bytes.truncate(e.valid_up_to());
        }
        Some((String::from_utf8(bytes).ok()?, total))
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
        self.repo_scope = None;
        self.roots.truncate(1);
        self.dirs.truncate(1);
        self.read_only.clear();
        self.read_files.clear();
        self.home_links.clear();
        self.toolchains.clear();
        self.loopback = false;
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
        if self.read_files.contains_key(&path) {
            return Ok(path);
        }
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
                sandboxed: self.shell_sandbox,
                cwd: self.root().into(),
                command: field(a, "command")?.into(),
                timeout: self.bash_timeout(a)?,
            });
        }
        let path = self.resolve(field(a, "path")?)?;
        self.require_writable(&path)?;
        let (dir, rel) = self.locate(&path)?;
        let before = match dir.metadata(&rel) {
            Ok(_) => Some(read_text(dir, &rel)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let after = match name {
            "write" => field(a, "content")?.to_owned(),
            "edit" => replace(before.as_deref().with_context(|| missing_file(&path))?, a)?.0,
            _ => bail!("unknown mutation"),
        };
        Ok(Preview::File {
            path,
            before,
            after,
        })
    }
    /// Executes directly, including the configured shell. Apply permissions before calling.
    pub async fn execute(&self, name: &str, args: &Value) -> Result<String> {
        self.execute_checked(name, args, None, |_| {}).await
    }
    pub(crate) async fn execute_checked(
        &self,
        name: &str,
        args: &Value,
        preview: Option<Preview>,
        started: impl FnOnce(ShellControl),
    ) -> Result<String> {
        if name == "bash" {
            let timeout = match preview {
                Some(Preview::Shell { timeout, .. }) => timeout,
                _ => self.bash_timeout(args)?,
            };
            return shell::run(self, field(args, "command")?, timeout, started).await;
        }
        let (w, n, a) = (self.clone(), name.to_owned(), args.clone());
        tokio::task::spawn_blocking(move || w.file_tool(&n, &a, preview).map(clip)).await?
    }
    fn file_tool(&self, name: &str, a: &Value, preview: Option<Preview>) -> Result<String> {
        if matches!(name, "git_status" | "git_diff") {
            return self.git_read(name, a);
        }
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
        if matches!(name, "write" | "edit") {
            self.require_writable(&path)?;
        }
        if let Some(checked) = preview {
            ensure!(
                self.preview(name, a)? == checked,
                "file changed during approval; read again and retry"
            );
        }
        if name == "read" {
            let text = if let Some(handle) = self.read_files.get(&path) {
                let mut file = handle.lock().unwrap();
                file.rewind()?;
                read_bounded(&*file)?
            } else {
                let (dir, rel) = self.locate(&path)?;
                read_text(dir, &rel)?
            };
            let start = count(a, "offset", 1)?;
            ensure!(start > 0, "offset starts at 1");
            let limit = count(a, "limit", 2000)?;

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
            return Ok(out);
        }
        let (dir, path) = self.locate(&path)?;
        match name {
            "write" | "edit" => {
                ensure!(path.file_name().is_some(), "expected file");
                let (content, changes) = if name == "write" {
                    (field(a, "content")?.to_owned(), vec![])
                } else {
                    replace(&read_text(dir, &path)?, a)?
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
                Ok(write_result(&content, changes))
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
fn missing_file(path: &Path) -> String {
    format!(
        "{} does not exist. Check the path or use write to create it.",
        path.display()
    )
}
fn read_text(dir: &Dir, path: &Path) -> Result<String> {
    let metadata = match dir.metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(std::io::Error::new(e.kind(), missing_file(path)).into());
        }
        other => other?,
    };
    ensure!(metadata.is_file(), "not a regular file: {}", path.display());
    read_bounded(dir.open(path)?)
}
fn read_bounded(file: impl Read) -> Result<String> {
    let mut s = String::new();
    const LIMIT: u64 = 32 * 1024 * 1024;
    file.take(LIMIT + 1).read_to_string(&mut s)?;
    ensure!(s.len() <= LIMIT as usize, "file exceeds 32 MiB");
    Ok(s)
}
// Match everything against the original. Build the new file once, retaining
// positions in its coordinate space even when earlier edits add lines.
fn replace(text: &str, a: &Value) -> Result<(String, Vec<usize>)> {
    let edits = match a.get("edits") {
        Some(v) => v.as_array().context("expected edits array")?.as_slice(),
        None => std::slice::from_ref(a),
    };
    ensure!(!edits.is_empty(), "no edits");
    let mut changes = vec![];
    for (index, e) in edits.iter().enumerate() {
        let n = index + 1;
        let old = field(e, "oldText")?;
        ensure!(!old.is_empty(), "edit {n} has empty oldText");
        let i = text.find(old).with_context(|| {
            format!("edit {n} oldText missing. Read the current file and match it exactly.")
        })?;
        // Looking from both ends catches overlapping matches (AA in AAA).
        // Report original line numbers so a retry can read just those regions.
        if let Some(last) = text.rfind(old)
            && last != i
        {
            let lines = |s: &str| s.bytes().filter(|&b| b == b'\n').count();
            let first = 1 + lines(&text[..i]);
            let last = first + lines(&text[i..last]);
            let location = if first == last {
                format!("multiple matches on line {first}")
            } else {
                format!("first on line {first}, last on line {last}")
            };
            bail!(
                "edit {n} oldText is not unique ({location}). Include surrounding lines in oldText and newText."
            );
        }
        changes.push((i, i + old.len(), field(e, "newText")?));
    }
    changes.sort_unstable();
    let mut after = String::with_capacity(text.len());
    let mut positions = Vec::new();
    let mut cursor = 0;
    for (start, end, new) in changes {
        ensure!(cursor <= start, "overlapping edits");
        after.push_str(&text[cursor..start]);
        let old = &text[start..end];
        if old != new && positions.len() < 6 {
            let same = old
                .bytes()
                .zip(new.bytes())
                .take_while(|(a, b)| a == b)
                .count();
            positions.push(after.len() + new.floor_char_boundary(same));
        }
        after.push_str(new);
        cursor = end;
    }
    after.push_str(&text[cursor..]);
    ensure!(
        after != text,
        "file unchanged. Check oldText and newText before retrying."
    );
    Ok((after, positions))
}

// A replacement may cover only an operator or a prefix of a number. Return
// the resulting line so the model can check the actual value it changed.
fn write_result(text: &str, positions: Vec<usize>) -> String {
    let mut result = format!("Wrote {} bytes", text.len());
    let mut offset = 0;
    let mut number = 1;
    for pos in positions {
        if pos < offset {
            continue;
        }
        let prefix = &text[offset..pos];
        number += prefix.bytes().filter(|&b| b == b'\n').count();
        let start = prefix.rfind('\n').map_or(offset, |i| offset + i + 1);
        let end = text[pos..].find('\n').map_or(text.len(), |i| pos + i);
        let left = text.ceil_char_boundary(start.max(pos.saturating_sub(120)));
        let right = text.floor_char_boundary(end.min(pos + 160));
        let before = if left > start { "…" } else { "" };
        let after = if right < end { "…" } else { "" };
        result.push_str(&format!(
            "\n{number} | {before}{}{after}",
            &text[left..right]
        ));
        offset = end + 1;
        number += 1;
    }
    result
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
