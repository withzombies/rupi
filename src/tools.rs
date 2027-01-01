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
mod edit;
mod files;
mod history;
mod references;
mod skills;
use edit::{keep_format, replace, write_result};
pub use files::Observations;
pub(crate) use files::UNCHANGED;
pub use history::FileHistory;
mod git;
mod jobs;
pub(crate) use jobs::Foreground;
pub use jobs::{JobSnapshot, ShellJobs};
mod shell;
pub use shell::ShellControl;
pub(crate) use shell::ShellInterrupted;

pub use crate::Tool;
pub fn definitions(writable: bool) -> Vec<Tool> {
    definitions_for(writable, shell::DEFAULT_LIMITS)
}
pub(crate) fn definitions_for(writable: bool, (default, max): (u64, u64)) -> Vec<Tool> {
    let string = json!({"type":"string"});
    let number = json!({"type":"integer","minimum":0});
    let boolean = json!({"type":"boolean"});
    let path = json!({"type":"string","description":"Path relative to the workspace or absolute inside it"});
    let mut tools = vec![Tool::new(
        "read",
        "Read targeted text (up to 50 KiB). Include path on every call. Use offset and limit for lines, or byte_offset for exact bytes including trailing newlines.",
        json!({
            "path":path,
            "offset":{"type":"integer","minimum":1,"description":"First line to read (default 1)."},
            "limit":{"type":"integer","minimum":0,"description":"Number of lines (default 2000)."},
            "byte_offset":{"type":"integer","minimum":0,"description":"Start at this UTF-8 byte boundary (zero-based). With byte_offset, omit offset and limit."}
        }),
        &["path"],
    )];
    if writable {
        let replacement = json!({
            "type":"object",
            "properties":{"oldText":string,"newText":string},
            "required":["oldText","newText"]
        });
        let timer = if default == 0 {
            "No default timeout. Omit timeout for long builds and tests.".to_owned()
        } else {
            format!("Timeout in seconds (default {default}, max {max}).")
        };
        tools.push(Tool::new(
            "bash",
            &format!("Run commands in the workspace. Keep source and tests in the project, including reproductions. {timer} Bound fuzzers and probes explicitly. \
                A bare wait also waits for servers started with &, so wait for specific PIDs. \
                For checks, wait for dependencies to be ready. Assert the expected HTTP status and body. Exit nonzero on any mismatch. \
                Use set -o pipefail for checks. A trailing echo masks failures, so save and exit with the failing status. \
                Verify counts of tests discovered and how many actually ran. Report only configurations and dependency paths exercised. Check the full log for warnings before claiming a clean build. \
                Commit style rules alone grant no permission. If authorized, commit only requested hunks. Preserve earlier staged changes even in the same file. Verify and report commit scope."),
            json!({"command":string,
                "supersedes":{"type":"string","description":"If this foreground check replaces a different failed check, give that earlier command verbatim. Use only for equivalent verification."},
                "timeout":{
                "type":"integer", "minimum":0, "maximum":max,
                "description":"Optional wall-clock limit in seconds. Omit or use zero for the workspace default."
            }}),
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
            "Create a file in the active project or replace one after reading it completely. Prefer edit for targeted changes. Creates parent directories. Use project-relative paths. Add regression tests to the project's test suite.",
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
// Validate a read the same way before checking a concurrent file claim
// and when the workspace performs the read itself.
pub(crate) fn file_path<'a>(name: &str, args: &'a Value) -> Result<&'a str> {
    match name {
        "ls" | "find" | "grep" if args.get("path").is_none() => Ok("."),
        "read" => args["path"].as_str().filter(|p| !p.is_empty()).context(
            "expected string path. Include the file path on every read, even when only the offset changes.",
        ),
        _ => field(args, "path"),
    }
}
pub(crate) fn optional_field<'a>(v: &'a Value, k: &str) -> Result<Option<&'a str>> {
    v.get(k).map(|_| field(v, k)).transpose()
}
pub(crate) fn flag(v: &Value, k: &str) -> Result<bool> {
    match v.get(k) {
        None => Ok(false),
        Some(value) => value
            .as_bool()
            .with_context(|| format!("expected boolean {k}")),
    }
}
pub(crate) fn count<T: TryFrom<u64>>(v: &Value, k: &str, default: T) -> Result<T> {
    match v.get(k) {
        None => Ok(default),
        Some(n) => n
            .as_u64()
            .and_then(|n| T::try_from(n).ok())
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
        /// Approved duration in seconds, or zero for no deadline.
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
    pub(crate) observations: Option<Observations>,
    pub(crate) history: Option<FileHistory>,
    skill: Option<(String, String)>,
    nested: BTreeMap<PathBuf, String>,
    unseen: Vec<PathBuf>,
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
            observations: None,
            history: None,
            skill: None,
            nested: Default::default(),
            unseen: vec![],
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
        if Self::git_metadata(self.root()).is_some_and(|p| p != self.root().join(".git")) {
            sections.push("Isolated worktree created from HEAD only. Inherited paths and file contents may refer to the parent checkout. Use this workspace and reread files before editing.".into());
            inventory.push("Isolated worktree · check inherited paths".into());
        }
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
        if let Some((path, text)) = &self.skill {
            sections.push(format!("{path} (selected project skill)\n{text}"));
            inventory.push(format!("{path} · selected skill · {} bytes", text.len()));
        }
        (sections.join("\n\n"), inventory.join("\n"))
    }
    pub(crate) fn excerpt_marker(name: &str) -> String {
        format!("\n[Excerpt ends here. Read {name} for the rest.]")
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
                content.push_str(&Self::excerpt_marker(name));
            }
        }
        if !content.is_empty() {
            sections.push(format!("{name} ({label})\n{content}"));
        }
        inventory.push(info);
    }
    pub(crate) fn instructions_sent(&mut self) {
        self.unseen.clear();
    }

    pub(crate) fn needs_review(&self, name: &str) -> bool {
        !self.unseen.is_empty()
            && self
                .resolve(name)
                .is_ok_and(|path| self.unseen.iter().any(|dir| path.starts_with(dir)))
    }

    pub(crate) fn nested_context(&self) -> String {
        self.nested
            .iter()
            .map(|(path, text)| {
                format!(
                    "\nNested instructions for {} ({} bytes)\n{text}",
                    path.display(),
                    text.len()
                )
            })
            .collect()
    }

    /// Only descend inside the original project. Directory grants do not
    /// grant authority to add instructions. Load each scope once per assignment.
    pub(crate) fn discover(&mut self, name: &str) -> bool {
        let Ok(path) = self.resolve(name) else {
            return false;
        };
        let Ok(rel) = path.strip_prefix(self.root()) else {
            return false;
        };
        let Some(parent) = rel.parent() else {
            return false;
        };
        let mut changed = false;
        let mut budget = 16384usize.saturating_sub(self.nested.values().map(String::len).sum());
        for dir in parent.ancestors().take_while(|p| !p.as_os_str().is_empty()) {
            if budget == 0 || self.nested.len() >= 16 {
                break;
            }
            let file = dir.join("AGENTS.md");
            if !self.nested.contains_key(&file)
                && let Some(file_name) = file.to_str()
                && let Some((text, _)) = self.project_document(file_name, budget)
                && !text.trim().is_empty()
            {
                budget -= text.len();
                self.unseen.push(self.root().join(dir));
                self.nested.insert(file, text);
                changed = true;
            }
        }
        changed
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
    /// The overview filters entries and cannot establish that the root is
    /// empty. A hidden file, unreadable entry or open error rules this out.
    pub(crate) fn root_is_empty(&self) -> bool {
        self.dirs[0]
            .read_dir(".")
            .is_ok_and(|mut entries| entries.next().is_none())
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
    // Commands share compiler scratch for one assignment. It is never a
    // file-tool grant, even when a model learns its absolute path from Bash.
    pub(crate) fn prepare_shell_scratch(&mut self) -> Result<()> {
        if self.scratch.is_none() {
            let dir = tempfile::Builder::new()
                .prefix("rupi-")
                .tempdir_in(std::env::temp_dir().canonicalize()?)?;
            self.scratch = Some(Arc::new(dir));
        }
        Ok(())
    }
    fn scratch_root(&self) -> Option<&Path> {
        self.scratch.as_ref().map(|dir| dir.path())
    }
    pub(crate) fn resolve(&self, s: &str) -> Result<PathBuf> {
        let path = self.root().join(s);
        let relative = path.strip_prefix(self.root()).unwrap_or(&path);
        ensure!(
            !relative.starts_with("$TMPDIR")
                && !relative.starts_with("${TMPDIR}")
                && !self
                    .scratch_root()
                    .is_some_and(|root| path.starts_with(root)),
            "Shell scratch is private. Retry with a path in the active project. Put regression tests in the project test suite."
        );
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
            let (command, timeout) = self.bash_request(a, None)?;
            return Ok(Preview::Shell {
                sandboxed: self.shell_sandbox,
                cwd: self.root().into(),
                command: command.into(),
                timeout,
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
            "write" => edit::keep_format(before.as_deref(), field(a, "content")?).into_owned(),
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
            let (command, timeout) = self.bash_request(args, preview.as_ref())?;
            return shell::Supervision::new(timeout, command)?
                .run(self, command, started)
                .await;
        }
        self.execute_file(name, args, preview, false).await
    }

    pub(crate) async fn write_with_readback(
        &self,
        args: &Value,
        preview: Option<Preview>,
    ) -> Result<String> {
        self.execute_file("write", args, preview, true).await
    }

    async fn execute_file(
        &self,
        name: &str,
        args: &Value,
        preview: Option<Preview>,
        readback: bool,
    ) -> Result<String> {
        let (mut w, n, a) = (self.clone(), name.to_owned(), args.clone());
        let pending = if name == "read" {
            self.observations.as_ref().map(Observations::pending)
        } else {
            None
        };
        if pending.is_some() {
            w.observations = pending.clone();
        }
        let result =
            tokio::task::spawn_blocking(move || w.file_tool(&n, &a, preview, readback).map(clip))
                .await??;
        if let (Some(seen), Some(observed)) = (&self.observations, pending) {
            seen.publish(observed);
        }
        Ok(result)
    }
    fn file_tool(
        &self,
        name: &str,
        a: &Value,
        preview: Option<Preview>,
        readback: bool,
    ) -> Result<String> {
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
        let path = self.resolve(file_path(name, a)?)?;
        if matches!(name, "write" | "edit") {
            self.require_writable(&path)?;
        }
        let approved = preview.is_some();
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
            let (page, full) = files::page(&text, a)?;
            if let Some(seen) = &self.observations {
                seen.remember(path, &text, full);
            }
            return Ok(page);
        }
        if matches!(name, "write" | "edit") {
            let (mut result, adapted) = self.mutate(&path, name, a, approved, None)?;
            if readback
                && name == "write"
                && result != UNCHANGED
                && let Some(expected) = adapted.as_deref().or(a["content"].as_str())
            {
                result.push('\n');
                result.push_str(self.compare_write(&path, expected));
            }
            return Ok(result);
        }
        let (dir, path) = self.locate(&path)?;
        match name {
            "ls" => {
                let mut entries = dir
                    .read_dir(path)?
                    .map(|entry| {
                        let e = entry?;
                        // An entry can vanish before we ask for its type.
                        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                        Ok(format!(
                            "{}{}",
                            e.file_name().to_string_lossy(),
                            if is_dir { "/" } else { "" }
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                entries.sort();
                let (total, limit) = (entries.len(), count(a, "limit", 500)?);
                entries.truncate(limit);
                if total > limit {
                    entries.push(format!("[showing {limit} of {total} entries, raise limit]"));
                }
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
const FILE_LIMIT: u64 = 32 * 1024 * 1024;
fn read_bounded(file: impl Read) -> Result<String> {
    let mut s = String::new();
    file.take(FILE_LIMIT + 1).read_to_string(&mut s)?;
    ensure!(s.len() <= FILE_LIMIT as usize, "file exceeds 32 MiB");
    Ok(s)
}
/// Search results are only for display, so an odd byte need not hide a match.
fn read_searchable(dir: &Dir, path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    dir.open(path)?.take(FILE_LIMIT).read_to_end(&mut bytes)?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}
/// What a search could not look at. Silence would read as "no matches".
#[derive(Default)]
struct Skipped {
    unreadable: usize,
    large: usize,
}
impl Skipped {
    /// Files come and go during a search. Other errors leave a gap.
    fn or_skip<T>(&mut self, result: std::io::Result<T>, root: bool) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(e) if root => Err(e.into()),
            Err(e) => {
                self.unreadable += usize::from(e.kind() != std::io::ErrorKind::NotFound);
                Ok(None)
            }
        }
    }
    fn note(&self) -> Option<String> {
        let parts: Vec<_> = [(self.unreadable, "unreadable"), (self.large, "over 32 MiB")]
            .into_iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, why)| format!("{n} {why}"))
            .collect();
        (!parts.is_empty()).then(|| format!("[incomplete, skipped paths: {}]", parts.join(", ")))
    }
}
fn search(dir: &Dir, root: &Path, name: &str, a: &Value) -> Result<String> {
    let pattern = field(a, "pattern")?;
    let find = name == "find";
    let glob = if find {
        Some(pattern)
    } else {
        optional_field(a, "glob")?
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
        let source = if flag(a, "literal")? {
            regex::escape(pattern)
        } else {
            pattern.into()
        };
        Some(
            regex::RegexBuilder::new(&source)
                .case_insensitive(flag(a, "ignoreCase")?)
                .build()?,
        )
    };
    let mut left = count(a, "limit", if find { 1000 } else { 100 })?;
    let context = count(a, "context", 0)?.min(100);
    let mut output = String::new();
    let mut stack = vec![root.to_owned()];
    let mut ignores = Vec::new();
    let mut skipped = Skipped::default();
    while let Some(path) = stack.pop() {
        if left == 0 || output.len() >= MAX {
            break;
        }
        let path = path.as_path();
        let Some(meta) = skipped.or_skip(dir.symlink_metadata(path), path == root)? else {
            continue;
        };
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
            let listing = skipped.or_skip(dir.read_dir(path), path == root)?;
            for entry in listing.into_iter().flatten() {
                let Some(entry) = skipped.or_skip(entry, false)? else {
                    continue;
                };
                if entry.file_name() == ".git" {
                    continue;
                }
                let child = path.join(entry.file_name());
                let Some(kind) = skipped.or_skip(entry.file_type(), false)? else {
                    continue;
                };
                let is_dir = kind.is_dir();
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
            if meta.len() > FILE_LIMIT {
                skipped.large += 1;
                continue;
            }
            let Some(text) = skipped.or_skip(read_searchable(dir, path), path == root)? else {
                continue;
            };
            if text.contains('\0') {
                continue;
            }
            let lines: Vec<_> = text.lines().collect();
            // Delay trailing context until each line has been tested. Nearby
            // matches can share context, and a hit must keep its ':' marker.
            let mut next = 0;
            let mut end = 0;
            for (i, line) in lines.iter().enumerate() {
                let hit = left > 0 && re.is_match(line);
                if hit {
                    left -= 1;
                    end = i + context + 1;
                    next = next.max(i.saturating_sub(context));
                } else if i >= end {
                    if left == 0 {
                        break;
                    }
                    continue;
                }
                for (j, line) in lines.iter().enumerate().take(i + 1).skip(next) {
                    let sep = if hit && i == j { ":" } else { "-" };
                    output.push_str(&format!("{}{sep}{}{sep} {}\n", rel.display(), j + 1, line));
                    if output.len() >= MAX {
                        break;
                    }
                }
                next = i + 1;
                if output.len() >= MAX {
                    break;
                }
            }
        } else {
            output.push_str(&format!("{}\n", rel.display()));
            left -= 1
        }
    }
    let limited = (left == 0 || output.len() >= MAX)
        .then(|| "[result limit reached, narrow the search or raise limit]".to_owned());
    for note in limited.into_iter().chain(skipped.note()) {
        // Leave room for both notes.
        output.truncate(output.floor_char_boundary((MAX - 128).min(output.len())));
        output.push('\n');
        output.push_str(&note);
    }
    Ok(output.trim_matches('\n').into())
}
