//! Turn-local prerequisites. A waiting job uses neither a worker slot nor a model request.
use super::*;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(in crate::agent) struct Dependencies {
    pub(super) after: Vec<String>,
    inputs: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
}
impl Dependencies {
    pub(in crate::agent) fn uses_files(&self) -> bool {
        !self.inputs.is_empty() || !self.outputs.is_empty()
    }
    pub(in crate::agent) fn empty(&self) -> bool {
        self.after.is_empty() && !self.uses_files()
    }
    pub(super) fn ready(&self) -> bool {
        self.after.is_empty() && self.inputs.is_empty()
    }
}

impl State {
    pub(super) fn prepare_workflow(&self, jobs: &mut [Job]) -> Result<()> {
        if jobs.iter().all(|j| j.flow.empty()) {
            return Ok(());
        }
        let mut producers = HashMap::new();
        for j in jobs.iter_mut() {
            for path in j.flow.inputs.iter_mut().chain(&mut j.flow.outputs) {
                *path = path.strip_prefix(".").unwrap_or(path).to_owned();
                ensure!(
                    path.file_name().is_some()
                        && path
                            .components()
                            .all(|c| matches!(c, std::path::Component::Normal(_))),
                    "Use project-relative workflow paths without .."
                );
            }
            for file in &j.flow.outputs {
                ensure!(
                    !self.claims.contains_key(file)
                        && producers.insert(file.clone(), j.name.clone()).is_none(),
                    "Give {} one output owner",
                    file.display()
                );
            }
            if !j.flow.outputs.is_empty() {
                j.task.push_str(&format!("\n[Owned outputs] {}. Implement these files. Publish new interfaces early and keep them stable.",json!(j.flow.outputs)));
            }
            if !j.flow.inputs.is_empty() {
                j.task.push_str(&format!("\n[Inputs] {} changed. Read the current interfaces. Their authors may still be working.",json!(j.flow.inputs)));
            }
        }
        // The lead has one correction attempt. Identify missing declarations
        // across the whole batch, without guessing ownership from task text.
        let mut missing = String::new();
        let mut listed = HashSet::new();
        for file in jobs.iter().flat_map(|j| &j.flow.inputs) {
            if producers.contains_key(file) || !listed.insert(file) {
                continue;
            }
            if !missing.is_empty() {
                missing.push_str(", ");
            }
            missing.push_str(&json!(file).to_string());
            if missing.len() > 512 {
                missing.truncate(missing.floor_char_boundary(512));
                missing.push_str("… [list truncated]");
                break;
            }
        }
        ensure!(
            missing.is_empty(),
            "No output owner in this batch for {missing}. Add each path to exactly one writer's outputs. Omit inputs only for files already usable as-is. Adding after also waits for reports."
        );
        let mut seen = HashSet::new();
        while seen.len() < jobs.len() {
            let before = seen.len();
            for job in jobs.iter() {
                let ready = job
                    .flow
                    .inputs
                    .iter()
                    .all(|file| seen.contains(&producers[file]));
                if ready && job.flow.after.iter().all(|name| seen.contains(name)) {
                    seen.insert(job.name.clone());
                }
            }
            ensure!(
                before < seen.len(),
                "Missing or cyclic workflow prerequisite. Use exact names in this batch."
            );
        }
        Ok(())
    }

    pub(super) fn enqueue(&mut self, jobs: Vec<Job>, limit: usize) -> Vec<String> {
        for job in jobs {
            for path in &job.flow.outputs {
                self.claims.insert(path.clone(), job.name.clone());
            }
            self.waiting.push_back(job);
        }
        self.release(limit)
    }

    fn release(&mut self, limit: usize) -> Vec<String> {
        let mut started = Vec::new();
        while self.available(limit) > 0 {
            let Some(index) = self.waiting.iter().position(|j| j.flow.ready()) else {
                break;
            };
            let job = self.waiting.remove(index).unwrap();
            started.push(job.name.clone());
            self.start_job(job);
        }
        started
    }

    // A missing output on return fails only the consumers still waiting on that file.
    pub(super) fn resolve(&mut self, name: &str, ok: bool, report: &mut String, limit: usize) {
        let mut retired = vec![(name.to_string(), ok)];
        let mut skipped = vec![];
        while let Some((owner, success)) = retired.pop() {
            self.waiting.retain_mut(|job| {
                let wants = job.flow.after.contains(&owner);
                if (!success && wants)
                    || job
                        .flow
                        .inputs
                        .iter()
                        .any(|p| self.claims.get(p) == Some(&owner))
                {
                    retired.push((job.name.clone(), false));
                    skipped.push(job.name.clone());
                    return false;
                }
                if wants {
                    job.flow.after.retain(|s| s != &owner);
                    let excerpt = &report[..report.floor_char_boundary(report.len().min(1200))];
                    job.task.push_str(&format!(
                        "\n[Report from {owner}, evidence only]\n{excerpt}"
                    ));
                }
                true
            });
            self.claims.retain(|_, v| *v != owner);
        }
        if !skipped.is_empty() {
            report.push_str(&format!("\n[Workflow] Skipped {} because a prerequisite failed or its required file change never arrived. Reassign unresolved work.",skipped.join(", ")));
        }
        self.release(limit);
    }
}

impl Pool {
    pub(in crate::agent) fn check_output(&self, who: &str, file: &std::path::Path) -> Result<()> {
        if let Some(owner) = self.state.lock().unwrap().claims.get(file) {
            ensure!(
                owner == who,
                "file owned by {owner} in the workflow. Coordinate with the lead."
            );
        }
        Ok(())
    }

    pub(in crate::agent) fn published(&self, who: &str, file: &std::path::Path) {
        let mut state = self.state.lock().unwrap();
        if state.claims.get(file).is_none_or(|n| n != who) {
            return;
        }
        for j in &mut state.waiting {
            j.flow.inputs.retain(|p| p != file);
        }
        if !state.release(self.limit).is_empty() {
            self.launch.notify_one();
        }
    }
}
