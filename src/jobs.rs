use anyhow::{Context, Result, bail, ensure};
use pluto::{
    api::{BackgroundJobs, GoalRun, GoalRunState, GoalRunSummary},
    history::{ChatHistory, ToolRun, valid_run_id},
    tools::valid_name,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};
use tokio::sync::{Notify, oneshot};

const RECENT_RUN_LIMIT: usize = 30;

#[derive(Serialize, Deserialize)]
pub struct Job {
    #[serde(flatten)]
    pub run: GoalRun,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tool_runs: Vec<ToolRun>,
    created_at: chrono::DateTime<chrono::Utc>,
}

impl Job {
    pub fn from_path(path: &Path) -> Result<Self> {
        read(path).context("Could not read the saved goal run")
    }

    pub fn chat_id(&self) -> String {
        format!("job-{}", self.run.run_id)
    }

    pub fn chat_history(&self) -> Result<ChatHistory> {
        let status = match self.run.state {
            GoalRunState::Complete => None,
            GoalRunState::Failed => Some("The background run failed."),
            GoalRunState::Cancelled => Some("The background run was cancelled."),
            GoalRunState::Interrupted => Some("The background run was interrupted."),
            GoalRunState::Skipped => Some("The background run was skipped."),
            GoalRunState::Queued | GoalRunState::Running => {
                bail!("Wait for the background run to finish before continuing it in Chat")
            }
        };
        let result = match (status, &self.run.outcome) {
            (None, outcome) => outcome.clone().context("Run result is missing")?,
            (Some(status), None) => status.into(),
            (Some(status), Some(outcome)) => format!("{status}\n\n{outcome}"),
        };
        let mut history = ChatHistory::default();
        history.push("user", self.prompt.clone());
        history.remember_tool_runs(self.tool_runs.clone());
        history.push("assistant", result);
        Ok(history)
    }
}

pub struct Jobs {
    directory: PathBuf,
    state: Mutex<State>,
    pub ready: Notify,
}

#[derive(Default)]
struct State {
    pending: VecDeque<String>,
    outstanding: BTreeMap<String, String>,
    active: BTreeMap<String, oneshot::Sender<()>>,
    sequence: u64,
}

enum Trigger {
    Manual,
    Recurring(i64),
    Once(i64),
}

impl Jobs {
    pub fn open(directory: PathBuf) -> Result<Self> {
        fs::create_dir_all(directory.join("goals"))?;
        fs::create_dir_all(directory.join("runs"))?;
        let jobs = Self {
            directory,
            state: Mutex::new(State::default()),
            ready: Notify::new(),
        };
        let mut queued = Vec::new();
        for entry in fs::read_dir(jobs.directory.join("runs"))? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let mut job: Job = read(&path)?;
            match job.run.state {
                GoalRunState::Queued => queued.push(job),
                GoalRunState::Running => {
                    job.run.state = GoalRunState::Interrupted;
                    job.run.outcome =
                        Some("The service stopped during the run. Check any tool effects before retrying.".into());
                    write(&path, &job)?;
                }
                _ => {}
            }
        }
        queued.sort_by_key(|job| job.created_at);
        {
            let mut state = jobs.state()?;
            for job in queued {
                state.pending.push_back(job.run.run_id.clone());
                state.outstanding.insert(job.run.run_id, job.run.goal_id);
            }
        }
        Ok(jobs)
    }

    pub fn save_goal(&self, goal_id: &str, prompt: &str) -> Result<()> {
        ensure!(valid_name(goal_id), "Invalid goal ID");
        ensure!(!prompt.trim().is_empty(), "Enter a goal prompt");
        let _state = self.state()?;
        write(
            &self.directory.join("goals").join(format!("{goal_id}.json")),
            &prompt,
        )
    }

    pub fn goal(&self, goal_id: &str) -> Result<String> {
        ensure!(valid_name(goal_id), "Invalid goal ID");
        read(&self.directory.join("goals").join(format!("{goal_id}.json")))
            .with_context(|| format!("Could not load saved goal {goal_id}"))
    }

    pub fn overview(&self, selected_id: Option<&str>) -> Result<BackgroundJobs> {
        let selected_run = selected_id.map(|id| self.status(id)).transpose()?;
        let active_ids: Vec<_> = self.state()?.outstanding.keys().cloned().collect();
        let mut goal_ids = Vec::new();
        for entry in fs::read_dir(self.directory.join("goals"))? {
            if let Some(id) = json_id(&entry?.path()) {
                goal_ids.push(id);
            }
        }
        goal_ids.sort_unstable();

        let mut recent = Vec::new();
        for entry in fs::read_dir(self.directory.join("runs"))? {
            let entry = entry?;
            if let Some(id) = json_id(&entry.path())
                && active_ids.binary_search(&id).is_err()
            {
                recent.push((entry.metadata()?.modified()?, id));
            }
        }
        recent.sort_unstable_by(|left, right| right.cmp(left));
        let mut runs = active_ids
            .into_iter()
            .chain(recent.into_iter().take(RECENT_RUN_LIMIT).map(|(_, id)| id))
            .map(|id| {
                let job = self.load_job(&id)?;
                Ok(GoalRunSummary {
                    run_id: job.run.run_id,
                    goal_id: job.run.goal_id,
                    state: job.run.state,
                    created_at: job.created_at,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        runs.sort_by(|left, right| {
            right
                .state
                .is_active()
                .cmp(&left.state.is_active())
                .then_with(|| right.created_at.cmp(&left.created_at))
        });
        Ok(BackgroundJobs {
            goal_ids,
            runs,
            selected_run,
            vm_time: Some(chrono::Utc::now().fixed_offset()),
        })
    }

    pub fn submit(&self, goal_id: String, scheduled_minute: Option<i64>) -> Result<GoalRun> {
        self.enqueue(
            goal_id,
            scheduled_minute.map_or(Trigger::Manual, Trigger::Recurring),
        )
    }

    pub fn submit_once(&self, goal_id: String, due: i64) -> Result<GoalRun> {
        self.enqueue(goal_id, Trigger::Once(due))
    }

    fn enqueue(&self, goal_id: String, trigger: Trigger) -> Result<GoalRun> {
        ensure!(valid_name(&goal_id), "Invalid goal ID");
        let mut state = self.state()?;
        let created_at = chrono::Utc::now();
        let run_id = match trigger {
            Trigger::Recurring(minute) => {
                ensure!(minute >= 0, "Invalid scheduled minute");
                format!("cron-{goal_id}-{minute}")
            }
            Trigger::Once(due) => format!("once-{goal_id}-{due}"),
            Trigger::Manual => {
                state.sequence += 1;
                format!(
                    "run-{}-{}-{}",
                    created_at.timestamp_nanos_opt().context("Invalid clock")?,
                    std::process::id(),
                    state.sequence
                )
            }
        };
        if !matches!(trigger, Trigger::Manual)
            && let Some(job) = self.read_job(&run_id)?
        {
            return Ok(job.run);
        }
        let prompt = self.goal(&goal_id)?;
        let overlap = matches!(trigger, Trigger::Recurring(_))
            && state.outstanding.values().any(|id| id == &goal_id);
        let job = Job {
            run: GoalRun {
                run_id: run_id.clone(),
                goal_id: goal_id.clone(),
                state: if overlap {
                    GoalRunState::Skipped
                } else {
                    GoalRunState::Queued
                },
                outcome: overlap
                    .then(|| "A run for this goal is already queued or running.".into()),
            },
            prompt,
            created_at,
            tool_runs: Vec::new(),
        };
        self.write_job(&job)?;
        if !overlap {
            state.pending.push_back(run_id.clone());
            state.outstanding.insert(run_id, goal_id);
            self.ready.notify_one();
        }
        Ok(job.run)
    }

    pub fn status(&self, run_id: &str) -> Result<GoalRun> {
        Ok(self.load_job(run_id)?.run)
    }

    pub fn claim(&self) -> Result<Option<(Job, oneshot::Receiver<()>)>> {
        let mut state = self.state()?;
        let Some(run_id) = state.pending.front().cloned() else {
            return Ok(None);
        };
        let mut job = self.load_job(&run_id)?;
        job.run.state = GoalRunState::Running;
        self.write_job(&job)?;
        state.pending.pop_front();
        let (cancel, receiver) = oneshot::channel();
        state.active.insert(run_id, cancel);
        if !state.pending.is_empty() {
            self.ready.notify_one();
        }
        Ok(Some((job, receiver)))
    }

    pub fn cancel(&self, run_id: &str) -> Result<GoalRun> {
        let mut state = self.state()?;
        let mut job = self.load_job(run_id)?;
        if job.run.state.is_active() {
            job.run.state = GoalRunState::Cancelled;
            self.write_job(&job)?;
            state.pending.retain(|id| id != run_id);
            if let Some(cancel) = state.active.remove(run_id) {
                let _ = cancel.send(());
            } else {
                state.outstanding.remove(run_id);
            }
        }
        Ok(job.run)
    }

    pub fn finish(
        &self,
        job: &mut Job,
        result: Result<String>,
        tool_runs: Vec<ToolRun>,
    ) -> Result<bool> {
        let mut state = self.state()?;
        let run_id = job.run.run_id.clone();
        let stored = self.load_job(&run_id)?;
        let should_ingest = stored.run.state == GoalRunState::Running
            || (stored.run.state == GoalRunState::Cancelled && !tool_runs.is_empty());
        if should_ingest {
            if stored.run.state == GoalRunState::Running {
                (job.run.state, job.run.outcome) = match result {
                    Ok(answer) => (GoalRunState::Complete, Some(answer)),
                    Err(error) => (GoalRunState::Failed, Some(format!("{error:#}"))),
                };
            } else {
                // Cancellation wins the user-visible state, but completed tool
                // effects still belong in the persisted run and memory transcript.
                job.run = stored.run;
            }
            job.tool_runs = tool_runs;
            self.write_job(job)?;
        }
        state.active.remove(&run_id);
        state.outstanding.remove(&run_id);
        Ok(should_ingest)
    }

    fn state(&self) -> Result<MutexGuard<'_, State>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("Goal store lock poisoned"))
    }

    pub fn load_job(&self, run_id: &str) -> Result<Job> {
        self.read_job(run_id)?.context("Goal run was not found")
    }

    fn read_job(&self, run_id: &str) -> Result<Option<Job>> {
        match File::open(self.run_path(run_id)?) {
            Ok(file) => Ok(Some(serde_json::from_reader(io::BufReader::new(file))?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write_job(&self, job: &Job) -> Result<()> {
        write(&self.run_path(&job.run.run_id)?, job)
    }

    pub(crate) fn run_path(&self, run_id: &str) -> Result<PathBuf> {
        ensure!(valid_run_id(run_id), "Invalid run ID");
        Ok(self.directory.join("runs").join(format!("{run_id}.json")))
    }
}

fn json_id(path: &Path) -> Option<String> {
    if path.extension()? == "json" {
        return Some(path.file_stem()?.to_str()?.to_owned());
    }
    None
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(io::BufReader::new(File::open(
        path,
    )?))?)
}

// Callers serialize writers. A temporary name can be reused after an interrupted write.
fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    File::open(path.parent().context("Missing state directory")?)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_recovers_pending_jobs_and_preserves_occurrence_identity() -> Result<()> {
        let directory = std::env::temp_dir().join(format!(
            "pluto-jobs-{}-{}",
            std::process::id(),
            chrono::Utc::now()
                .timestamp_nanos_opt()
                .context("Invalid clock")?
        ));
        let result = (|| {
            let jobs = Jobs::open(directory.clone())?;
            jobs.save_goal("first", "Original brief")?;
            let first = jobs.submit("first".into(), Some(1))?;
            assert_eq!(jobs.submit("first".into(), Some(1))?.run_id, first.run_id);
            assert_eq!(
                jobs.submit("first".into(), Some(2))?.state,
                GoalRunState::Skipped
            );
            jobs.save_goal("first", "Edited brief")?;
            let (executing, _) = jobs.claim()?.context("Expected a queued run")?;
            assert_eq!(executing.prompt, "Original brief");

            let queued = jobs.submit("first".into(), None)?;
            let cancelled = jobs.submit("first".into(), None)?;
            jobs.cancel(&cancelled.run_id)?;
            drop(jobs);

            let jobs = Jobs::open(directory.clone())?;
            assert_eq!(jobs.goal("first")?, "Edited brief");
            let overview = jobs.overview(Some(&first.run_id))?;
            assert_eq!(overview.goal_ids, ["first"]);
            assert_eq!(overview.runs[0].run_id, queued.run_id);
            assert_eq!(
                overview
                    .selected_run
                    .context("Expected selected run")?
                    .state,
                GoalRunState::Interrupted
            );
            assert_eq!(jobs.status(&first.run_id)?.state, GoalRunState::Interrupted);
            assert_eq!(
                jobs.status(&cancelled.run_id)?.state,
                GoalRunState::Cancelled
            );
            let (mut job, mut cancellation) = jobs.claim()?.context("Expected recovered work")?;
            assert_eq!(job.run.run_id, queued.run_id);
            assert_eq!(job.prompt, "Edited brief");
            jobs.cancel(&queued.run_id)?;
            cancellation.try_recv()?;
            assert!(!jobs.finish(&mut job, Ok("late answer".into()), Vec::new())?);
            assert_eq!(jobs.status(&queued.run_id)?.state, GoalRunState::Cancelled);
            assert!(jobs.claim()?.is_none());

            let with_effects = jobs.submit("first".into(), None)?;
            let (mut job, _) = jobs.claim()?.context("Expected run with effects")?;
            jobs.cancel(&with_effects.run_id)?;
            let effect = ToolRun {
                call_id: "effect".into(),
                tool: "terminal".into(),
                action: "printf".into(),
                purpose: None,
                args: serde_json::json!({}),
                status: pluto::history::ToolRunStatus::Succeeded,
                result: serde_json::json!({"stdout": "already completed"}),
            };
            assert!(jobs.finish(&mut job, Ok("late answer".into()), vec![effect.clone()])?);
            let stored = jobs.load_job(&with_effects.run_id)?;
            assert_eq!(stored.run.state, GoalRunState::Cancelled);
            assert!(stored.run.outcome.is_none());
            assert_eq!(stored.tool_runs, vec![effect]);
            let pending = jobs.submit("first".into(), None)?;
            let one_time = jobs.submit_once("first".into(), 120)?;
            assert_eq!(one_time.state, GoalRunState::Queued);
            assert_ne!(pending.run_id, one_time.run_id);
            assert_eq!(
                jobs.submit_once("first".into(), 120)?.run_id,
                one_time.run_id
            );
            Ok(())
        })();
        fs::remove_dir_all(directory)?;
        result
    }
}
