//! The version belongs to the conversation that saw the file. A worker
//! does not inherit a sibling's reads or a lead's permission preview.
use super::*;
use std::{
    hash::{BuildHasher, RandomState},
    sync::Mutex,
};

pub(crate) const UNCHANGED: &str = "Unchanged. File already has these contents.";

#[derive(Default, Clone)]
pub struct Observations {
    hash: RandomState,
    seen: Arc<Mutex<BTreeMap<PathBuf, (u64, bool)>>>,
}

impl Observations {
    pub(super) fn remember(&self, path: PathBuf, text: &str, full: bool) {
        let version = self.hash.hash_one(text);
        let mut seen = self.seen.lock().unwrap();
        let complete = full || seen.get(&path) == Some(&(version, true));
        seen.insert(path, (version, complete));
    }

    // Detached reads can finish on the blocking pool after cancellation.
    // Publish their versions only once their results are actually accepted.
    pub(crate) fn pending(&self) -> Self {
        Self {
            hash: self.hash.clone(),
            seen: Default::default(),
        }
    }

    pub(crate) fn publish(&self, pending: Self) {
        let mut seen = self.seen.lock().unwrap();
        for (path, (version, full)) in std::mem::take(&mut *pending.seen.lock().unwrap()) {
            let complete = full || seen.get(&path) == Some(&(version, true));
            seen.insert(path, (version, complete));
        }
    }

    pub(crate) fn mark_partial(&self, path: &Path) {
        if let Some((_, full)) = self.seen.lock().unwrap().get_mut(path) {
            *full = false;
        }
    }

    fn saw_complete(&self, path: &Path, text: &str) -> bool {
        let version = self.hash.hash_one(text);
        self.seen.lock().unwrap().get(path) == Some(&(version, true))
    }

    fn check(&self, path: &Path, before: Option<&str>, approved: bool) -> Result<()> {
        let version_seen = self.seen.lock().unwrap().get(path).copied();
        if let Some((version, full)) = version_seen {
            ensure!(
                before.is_some_and(|s| self.hash.hash_one(s) == version),
                "file changed since read. Read again before replacing"
            );
            ensure!(
                full || approved,
                "partial read. Use edit or read the complete file first"
            );
        } else {
            ensure!(
                approved || before.is_none(),
                "file exists. Read before replacing or use edit"
            );
        }
        Ok(())
    }
}

impl Workspace {
    // Reopen the published path under the same grant and mutation lock.
    // A comparison cannot change the write outcome or grant a read
    // observation for content the worker has never seen.
    pub(super) fn compare_write(&self, path: &Path, expected: &str) -> &'static str {
        match self
            .locate(path)
            .and_then(|(dir, rel)| read_text(dir, &rel))
        {
            Ok(text) if text == expected => {
                "Read-back matched every byte immediately after writing."
            }
            Ok(_) => "Read-back differed. Check the current file with read.",
            Err(_) => "Read-back unavailable. Check the current file with read.",
        }
    }

    pub(super) fn mutate(
        &self,
        path: &Path,
        name: &str,
        args: &Value,
        approved: bool,
        expected: Option<&str>,
    ) -> Result<(String, Option<String>)> {
        let (dir, rel) = self.locate(path)?;
        let leaf = rel.file_name().context("expected file")?;
        let metadata = match dir.metadata(&rel) {
            Ok(m) => {
                ensure!(m.is_file(), "expected regular file");
                Some(m)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let before = metadata
            .as_ref()
            .map(|_| read_text(dir, &rel))
            .transpose()?;
        if let Some(expected) = expected {
            ensure!(
                before.as_deref() == Some(expected),
                "restore conflict. Read again"
            );
        }
        let (content, changes) = if name == "write" {
            let requested = field(args, "content")?;
            // Undo restores the exact bytes of the earlier file.
            let contents = match expected {
                Some(_) => requested.into(),
                None => keep_format(before.as_deref(), requested),
            };
            if before.as_deref() == Some(contents.as_ref()) {
                return Ok((UNCHANGED.into(), None));
            }
            if let Some(seen) = &self.observations {
                seen.check(path, before.as_deref(), approved)?;
            }
            (contents.into_owned(), vec![])
        } else {
            replace(before.as_deref().with_context(|| missing_file(path))?, args)?
        };
        let parent = rel
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        dir.create_dir_all(parent)?;
        let target = dir.open_dir(parent)?;
        if let Some(metadata) = metadata {
            let mut temp = cap_tempfile::TempFile::new(&target)?;
            temp.as_file().set_permissions(metadata.permissions())?;
            temp.as_file_mut().write_all(content.as_bytes())?;
            ensure!(
                read_text(&target, Path::new(leaf))? == before.as_deref().unwrap(),
                "file changed during write. Read again"
            );
            temp.replace(leaf)?;
        } else {
            // Publish a complete file without clobbering a concurrent create.
            let staging = cap_tempfile::tempdir_in(&target)?;
            staging.write("new", &content)?;
            staging.hard_link("new", &target, leaf)?;
        }
        if let Some(seen) = &self.observations {
            let complete = name == "write"
                || before
                    .as_deref()
                    .is_some_and(|s| seen.saw_complete(path, s));
            seen.remember(path.to_owned(), &content, complete);
        }
        let mut result = write_result(&content, changes);
        let adapted = (name == "write" && args["content"] != content.as_str()).then(|| {
            result.push_str("\nKept the file's existing line endings and byte-order mark.");
            content.clone()
        });
        if let Some(history) = &self.history
            && path.starts_with(self.root())
        {
            history.record(path, before, content);
        }
        Ok((result, adapted))
    }
}

#[test]
fn write_comparison_is_byte_exact_and_never_publishes_a_read() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut ws = Workspace::new(dir.path())?;
    let seen = Observations::default();
    ws.observations = Some(seen.clone());
    let path = ws.root().join("module");
    let text = "π\r\n";
    std::fs::write(&path, text)?;
    assert!(ws.compare_write(&path, text).contains("matched every byte"));
    for expected in ["π\n", "π", "", "π\r\nextra"] {
        let note = ws.compare_write(&path, expected);
        assert!(note.contains("differed") && !note.contains('π'), "{note}");
    }
    assert!(!seen.saw_complete(&path, text));
    let outside = tempfile::NamedTempFile::new()?;
    assert!(ws.compare_write(outside.path(), "").contains("unavailable"));
    std::fs::remove_file(&path)?;
    assert!(ws.compare_write(&path, text).contains("unavailable"));
    Ok(())
}

// Leave space for a cursor before clipping, including on one oversized line.
pub(super) fn page(text: &str, a: &Value) -> Result<(String, bool)> {
    const PAGE: usize = MAX - 64;
    let bytes = |start: usize| -> Result<(String, bool)> {
        ensure!(
            text.is_char_boundary(start),
            "byte_offset must be a UTF-8 boundary within the file"
        );
        let end = text.floor_char_boundary((start + PAGE).min(text.len()));
        let mut out = text[start..end].to_owned();
        if end < text.len() {
            out.push_str(&format!("\n[continue with byte_offset={end}]"));
        }
        Ok((out, start == 0 && end == text.len()))
    };
    if a.get("byte_offset").is_some() {
        ensure!(
            a.get("offset").is_none() && a.get("limit").is_none(),
            "use byte_offset alone"
        );
        return bytes(count(a, "byte_offset", 0)?);
    }
    let start = count(a, "offset", 1usize)?;
    ensure!(start > 0, "offset starts at 1");
    let limit = count(a, "limit", 2000usize)?;
    let mut out = String::new();
    for (i, line) in text.lines().skip(start - 1).enumerate() {
        if i == 0 && limit > 0 && line.len() > PAGE {
            return bytes(line.as_ptr() as usize - text.as_ptr() as usize);
        }
        if i >= limit || out.len() + line.len() + usize::from(i > 0) > PAGE {
            out.push_str(&format!("\n[continue with offset={}]", start + i));
            return Ok((out, false));
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    Ok((out, start == 1))
}
