//! File-tool reservations for concurrent assignments. Never hold the claims
//! lock while reading the roster, waiting for approval or performing I/O.
use super::*;

pub(super) enum Claim {
    Unchanged,
    First(PathBuf),
    ReadIdle(PathBuf),
    Integrate(PathBuf),
}

impl Run<'_> {
    pub(super) fn claim(&self, files: &Workspace, call: &Call) -> Result<Claim> {
        let Some(owners) = self.owners else {
            return Ok(Claim::Unchanged);
        };
        let edit = call.name == "edit";
        let read = self.lead() && call.name == "read";
        if !read && !edit && call.name != "write" || self.lead() && !self.board.pool.active() {
            return Ok(Claim::Unchanged);
        }

        let path = files.resolve(tools::file_path(&call.name, &call.args)?)?;
        if read {
            // Check before the read. The writer could finish during the read,
            // leaving us with a stale copy. Only the lead can restart a worker.
            let owner = owners.lock().unwrap().get(&path).cloned();
            if owner.is_some_and(|o| o != self.who && !self.board.pool.is_active(&o)) {
                return Ok(Claim::ReadIdle(path));
            }
            return Ok(Claim::Unchanged);
        }

        // A named output can belong to a worker that has not run yet.
        // Check it before acquiring the lock for in-flight file operations.
        if self.mode.is_swarm()
            && let Ok(file) = path.strip_prefix(files.root())
        {
            self.board.pool.check_output(self.who, file)?;
        }
        let mut claims = owners.lock().unwrap();
        let Some(owner) = claims.get(&path) else {
            // Reserve before dispatch so two concurrent first writes cannot win.
            claims.insert(path.clone(), self.who.to_owned());
            return Ok(Claim::First(path));
        };
        if owner == self.who {
            return Ok(Claim::Unchanged);
        }
        ensure!(
            self.lead(),
            "file owned by {owner} in this batch. Coordinate with the lead."
        );
        ensure!(
            edit && self.handoffs.contains(&path),
            "file owned by {owner}. Once idle, read the file again and use edit to integrate."
        );
        Ok(Claim::Integrate(path))
    }
}

impl Claim {
    pub(super) fn finish(self, run: &mut Run<'_>, success: bool) {
        let Some(owners) = run.owners else { return };
        match self {
            Self::First(path) if !success => {
                owners.lock().unwrap().remove(&path);
            }
            Self::ReadIdle(path) if success => {
                run.handoffs.insert(path);
            }
            Self::Integrate(path) if success => {
                // The last worker may have finished and released all claims.
                if let Some(owner) = owners.lock().unwrap().get_mut(&path) {
                    *owner = run.who.to_owned();
                }
            }
            _ => (),
        }
    }
}
