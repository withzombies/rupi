//! Explicit, project-local text skills. Never follow links or load scripts.
use super::*;
const BASE: &str = ".agents/skills";

impl Workspace {
    fn skill_path(&self, name: &str) -> Result<String> {
        ensure!(
            !name.is_empty()
                && name.len() <= 80
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "Invalid skill name"
        );
        let dir = &self.dirs[0];
        let parent = format!("{BASE}/{name}");
        for p in [".agents", BASE, &parent] {
            ensure!(
                dir.symlink_metadata(p)?.is_dir(),
                "Expected a local skill directory"
            );
        }
        let path = format!("{parent}/SKILL.md");
        ensure!(
            dir.symlink_metadata(&path)?.is_file(),
            "Expected a local SKILL.md"
        );
        Ok(path)
    }
    pub fn skills(&self) -> Result<Vec<String>> {
        let mut names = vec![];
        let dir = &self.dirs[0];
        for path in [".agents", BASE] {
            if !dir.symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
                return Ok(names);
            }
        }
        for entry in dir.read_dir(BASE)? {
            if let Some(name) = entry?.file_name().to_str()
                && self.skill_path(name).is_ok()
            {
                names.push(name.into());
            }
        }
        names.sort();
        Ok(names)
    }

    /// Returns a copy with the selected instructions for the next run.
    pub fn with_skill(&self, name: &str) -> Result<Self> {
        let path = self.skill_path(name)?;
        let (text, total) = self
            .project_document(&path, 16384)
            .context("Expected a UTF-8 project skill")?;
        ensure!(
            total == text.len() && !text.trim().is_empty(),
            "Skill must contain 1–16384 bytes"
        );
        let mut copy = self.clone();
        copy.skill = Some((path, text));
        Ok(copy)
    }
}
