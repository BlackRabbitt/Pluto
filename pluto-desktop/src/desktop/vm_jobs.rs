use super::{
    CommonMarkCache, CommonMarkViewer, Lookup, egui, field,
    vm_client::{command_vm_api, query_vm_api},
    vm_schedule::{ScheduleSnapshot, ScheduleUpdate, VmSchedule, schedule_response},
};
use anyhow::{Context, bail};
use chrono::Local;
use pluto::{
    api::{BackgroundJobs, GoalRun, GoalRunState, Request, Response},
    tools::valid_name,
};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

pub(super) enum JobChat {
    Goal(String),
    Run(String),
}

#[derive(Default)]
pub(super) struct VmJobs {
    overview: Option<BackgroundJobs>,
    query: Lookup<BackgroundJobs>,
    action: Lookup<Action>,
    refresh_at: Option<Instant>,
    query_error: Option<String>,
    action_error: Option<String>,
    notice: Option<&'static str>,
    goal_id: String,
    prompt: String,
    saved_prompt: Option<String>,
    schedule: VmSchedule,
    selected: Option<String>,
    detail: Option<GoalRun>,
    markdown: CommonMarkCache,
}

enum Action {
    Loaded {
        goal_id: String,
        prompt: String,
    },
    Applied {
        goal_id: String,
        prompt: String,
        outcome: anyhow::Result<GoalOutcome>,
    },
    UpdatedRun(GoalRun),
}

enum GoalIntent {
    Save,
    RunNow,
    Schedule(ScheduleUpdate),
}

enum GoalOutcome {
    Saved,
    Started(GoalRun),
    Scheduled(ScheduleSnapshot),
}

impl VmJobs {
    pub(super) fn refresh(&mut self) {
        self.refresh_at = None;
        self.query_error = None;
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        instance: &str,
        ready: bool,
        chat_idle: bool,
        draft_empty: bool,
    ) -> Option<JobChat> {
        self.poll();
        ui.heading("Background jobs");
        ui.label("Jobs keep running on this VM when you close Desktop.");
        if !ready {
            ui.label("Connect to the VM to manage its jobs.");
            return None;
        }
        ui.horizontal(|ui| {
            let loading = matches!(self.query, Lookup::Loading(_));
            if ui
                .add_enabled(!loading, egui::Button::new("Refresh"))
                .clicked()
            {
                self.refresh();
            }
            if self.overview.is_none() && self.query_error.is_none() {
                ui.spinner();
                ui.weak("Loading jobs…");
            }
        });
        if let Some(error) = &self.query_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        if self.query_error.is_none() && !matches!(self.query, Lookup::Loading(_)) {
            let remaining = self
                .refresh_at
                .map(|at| at.saturating_duration_since(Instant::now()));
            if remaining.is_none_or(|delay| delay.is_zero()) {
                self.load_overview(runtime, ui.ctx(), instance);
            } else if let Some(delay) = remaining {
                ui.ctx().request_repaint_after(delay);
            }
        }
        let overview = self.overview.as_ref()?;

        let goal_ids = overview.goal_ids.clone();
        if let Some(time) = overview.vm_time {
            ui.label(format!(
                "Local time · {}",
                time.with_timezone(&Local).format("%Y-%m-%d %H:%M %:z")
            ));
        }
        ui.add_space(12.0);
        let goal_chat = self.goal_ui(ui, runtime, instance, &goal_ids, chat_idle && draft_empty);
        ui.add_space(16.0);
        ui.separator();
        goal_chat.or(self.runs_ui(ui, runtime, instance, chat_idle))
    }

    fn poll(&mut self) {
        self.query.poll();
        if matches!(self.query, Lookup::Complete(_))
            && let Lookup::Complete(result) = std::mem::take(&mut self.query)
        {
            match result {
                Ok(mut overview) => {
                    if let Some(run) = overview.selected_run.take()
                        && self.selected.as_deref() == Some(&run.run_id)
                        && (!run.state.is_active()
                            || self.detail.as_ref().is_none_or(|previous| {
                                previous.run_id != run.run_id || previous.state.is_active()
                            }))
                    {
                        self.detail = Some(run);
                    }
                    self.overview = Some(overview);
                }
                Err(error) => self.query_error = Some(format!("{error:#}")),
            }
        }

        self.action.poll();
        if matches!(self.action, Lookup::Complete(_))
            && let Lookup::Complete(result) = std::mem::take(&mut self.action)
        {
            match result {
                Ok(Action::Loaded { goal_id, prompt }) => {
                    self.goal_id = goal_id;
                    self.saved_prompt = Some(prompt.clone());
                    self.prompt = prompt;
                    self.schedule = VmSchedule::default();
                }
                Ok(Action::Applied {
                    goal_id,
                    prompt,
                    outcome,
                }) => {
                    self.goal_id = goal_id;
                    self.saved_prompt = Some(prompt);
                    self.schedule.remember_goal(&self.goal_id);
                    match outcome {
                        Ok(GoalOutcome::Saved) => self.notice = Some("Goal saved."),
                        Ok(GoalOutcome::Started(run)) => {
                            self.selected = Some(run.run_id.clone());
                            self.detail = Some(run);
                            self.notice = Some("Background run queued.");
                        }
                        Ok(GoalOutcome::Scheduled(snapshot)) => {
                            self.schedule.accept_schedule(snapshot);
                            self.notice = Some("Schedule updated.");
                        }
                        Err(error) => self.action_error = Some(format!("{error:#}")),
                    }
                    self.refresh();
                }
                Ok(Action::UpdatedRun(run)) => {
                    if self.selected.as_deref() == Some(&run.run_id) {
                        self.selected = Some(run.run_id.clone());
                        self.detail = Some(run);
                    }
                    self.refresh();
                }
                Err(error) => self.action_error = Some(format!("{error:#}")),
            }
        }
    }

    fn load_overview(&mut self, runtime: &Runtime, context: &egui::Context, instance: &str) {
        let instance = instance.to_owned();
        let run_id = self.selected.clone().filter(|id| {
            self.detail
                .as_ref()
                .is_none_or(|run| &run.run_id != id || run.state.is_active())
        });
        self.refresh_at = Some(Instant::now() + REFRESH_INTERVAL);
        self.query.start(runtime, context, async move {
            match query_vm_api(instance, Request::BackgroundJobs { run_id }).await? {
                Response::BackgroundJobs(overview) => Ok(overview),
                _ => bail!("The VM returned an unexpected jobs response"),
            }
        });
    }

    fn goal_ui(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        instance: &str,
        goal_ids: &[String],
        can_draft: bool,
    ) -> Option<JobChat> {
        let busy = matches!(self.action, Lookup::Loading(_)) || self.schedule.is_busy();
        let mut choice = None;
        let mut new_goal = false;
        ui.heading(if self.saved_prompt.is_some() {
            "Saved goal"
        } else {
            "New run"
        });
        ui.weak("Runs use this VM’s model and tool approvals.");
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                let selected_name = if self.saved_prompt.is_some() {
                    self.goal_id.as_str()
                } else {
                    "Choose a saved goal"
                };
                egui::ComboBox::from_id_salt("saved_goal")
                    .selected_text(selected_name)
                    .show_ui(ui, |ui| {
                        for id in goal_ids {
                            let selected = self.saved_prompt.is_some() && id == &self.goal_id;
                            if ui.selectable_label(selected, id).clicked() && !selected {
                                choice = Some(id.clone());
                            }
                        }
                    });
                new_goal = ui.button("New run").clicked();
            });
            if self.saved_prompt.is_some() {
                ui.label(format!("Goal ID · {}", self.goal_id));
            } else {
                field(ui, "Goal ID", &mut self.goal_id, "weekly-notes");
            }
            ui.label("Goal");
            ui.add(
                egui::TextEdit::multiline(&mut self.prompt)
                    .hint_text("Describe what Pluto should do")
                    .desired_width(f32::INFINITY)
                    .desired_rows(4),
            );
        });

        if new_goal {
            self.goal_id.clear();
            self.prompt.clear();
            self.saved_prompt = None;
            self.schedule = VmSchedule::default();
            self.notice = None;
            self.action_error = None;
        }
        if let Some(goal_id) = choice {
            let instance = instance.to_owned();
            self.start_action(runtime, ui.ctx(), async move {
                match query_vm_api(instance, Request::SavedGoal { goal_id }).await? {
                    Response::SavedGoal { goal_id, prompt } => {
                        Ok(Action::Loaded { goal_id, prompt })
                    }
                    _ => bail!("The VM returned an unexpected saved goal response"),
                }
            });
        }

        let id = self.goal_id.trim().to_owned();
        let prompt = self.prompt.trim().to_owned();
        let edited = self.saved_prompt.as_deref().map(str::trim) != Some(prompt.as_str());
        let id_taken = self.saved_prompt.is_none() && goal_ids.contains(&id);
        let idle = !matches!(self.action, Lookup::Loading(_));
        let can_submit = idle && !id_taken && valid_name(&id) && !prompt.is_empty();
        let mut intent = None;
        let mut open_goal = false;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(can_submit && edited, egui::Button::new("Save goal"))
                .clicked()
            {
                intent = Some(GoalIntent::Save);
            } else if ui
                .add_enabled(can_submit, egui::Button::new("Run now in background"))
                .on_disabled_hover_text("Enter a valid goal ID and goal.")
                .clicked()
            {
                intent = Some(GoalIntent::RunNow);
            }
            open_goal = ui
                .add_enabled(
                    !busy && can_draft && !prompt.is_empty(),
                    egui::Button::new("Open goal in Chat"),
                )
                .on_hover_text("Start a new chat with this goal as a draft.")
                .on_disabled_hover_text("Enter a goal and finish any current chat draft or turn.")
                .clicked();
        });
        if let Some(error) = &self.action_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        } else if matches!(self.action, Lookup::Loading(_)) {
            ui.spinner();
        } else if let Some(notice) = self.notice {
            ui.weak(notice);
        } else if id_taken {
            ui.label("Choose the existing goal to edit it, or use a different ID.");
        } else if !self.goal_id.trim().is_empty() && !valid_name(self.goal_id.trim()) {
            ui.label("Use up to 64 letters, numbers, hyphens, or underscores.");
        }
        ui.add_space(12.0);
        let saved_id = self.saved_prompt.as_ref().map(|_| self.goal_id.as_str());
        let schedule = ui
            .add_enabled_ui(idle, |ui| {
                self.schedule
                    .show(ui, runtime, instance, saved_id, can_submit)
            })
            .inner;
        if let Some(intent) = intent.or_else(|| schedule.map(GoalIntent::Schedule)) {
            let instance = instance.to_owned();
            self.start_action(
                runtime,
                ui.ctx(),
                apply_goal(instance, id, prompt, edited, intent),
            );
            return None;
        }
        open_goal.then_some(JobChat::Goal(prompt))
    }

    fn runs_ui(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        instance: &str,
        chat_idle: bool,
    ) -> Option<JobChat> {
        ui.heading("Recent runs");
        let runs = &self
            .overview
            .as_ref()
            .expect("Jobs overview is loaded")
            .runs;
        if runs.is_empty() {
            ui.weak("Runs appear here as soon as they’re queued.");
        }
        let mut selection = None;
        egui::ScrollArea::vertical()
            .id_salt("recent_goal_runs")
            .max_height(180.0)
            .show(ui, |ui| {
                for run in runs {
                    ui.horizontal_wrapped(|ui| {
                        let selected = self.selected.as_deref() == Some(&run.run_id);
                        let label = format!("{} · {}", run.goal_id, state_label(run.state));
                        if ui.selectable_label(selected, label).clicked() && !selected {
                            selection = Some(run.run_id.clone());
                        }
                        ui.weak(
                            run.created_at
                                .with_timezone(&chrono::Local)
                                .format("%b %-d, %H:%M")
                                .to_string(),
                        )
                        .on_hover_text("Run creation time on this Mac");
                    });
                }
            });
        if let Some(run_id) = selection.take() {
            self.selected = Some(run_id);
            self.detail = None;
            self.refresh();
            ui.ctx().request_repaint();
        }
        let Some(run) = self.detail.as_ref() else {
            if self.selected.is_some() && self.query_error.is_none() {
                ui.weak("Loading run…");
            }
            return None;
        };
        ui.separator();
        let mut open_run = false;
        ui.horizontal_wrapped(|ui| {
            ui.strong(state_label(run.state));
            if ui.button("Copy run ID").clicked() {
                ui.ctx().copy_text(run.run_id.clone());
            }
            if run.state.is_active()
                && ui
                    .add_enabled(
                        !matches!(self.action, Lookup::Loading(_)),
                        egui::Button::new("Stop run"),
                    )
                    .clicked()
            {
                selection = Some(run.run_id.clone());
            }
            if !run.state.is_active() {
                open_run = ui
                    .add_enabled(chat_idle, egui::Button::new("Continue in Chat"))
                    .on_disabled_hover_text("Wait for the current chat turn to finish.")
                    .clicked();
            }
        });
        let chat = open_run.then(|| JobChat::Run(run.run_id.clone()));
        match (run.state, &run.outcome) {
            (GoalRunState::Complete, Some(answer)) => {
                CommonMarkViewer::new().show(ui, &mut self.markdown, answer);
            }
            (_, Some(outcome)) => {
                ui.label(outcome);
            }
            (GoalRunState::Queued, None) => {
                ui.weak("Waiting for a worker.");
            }
            (GoalRunState::Running, None) => {
                ui.weak("Pluto is working on this goal.");
            }
            _ => {}
        }
        if let Some(run_id) = selection {
            self.run_action(
                runtime,
                ui.ctx(),
                instance,
                Request::CancelGoalRun { run_id },
            );
        }
        chat
    }

    fn start_action(
        &mut self,
        runtime: &Runtime,
        context: &egui::Context,
        action: impl Future<Output = anyhow::Result<Action>> + Send + 'static,
    ) {
        self.notice = None;
        self.action_error = None;
        self.action.start(runtime, context, action);
    }

    fn run_action(
        &mut self,
        runtime: &Runtime,
        context: &egui::Context,
        instance: &str,
        request: Request,
    ) {
        let instance = instance.to_owned();
        self.start_action(runtime, context, async move {
            match query_vm_api(instance, request)
                .await
                .context("Could not update the run")?
            {
                Response::GoalRun(run) => Ok(Action::UpdatedRun(run)),
                _ => bail!("The VM returned an unexpected run response"),
            }
        });
    }
}

async fn apply_goal(
    instance: String,
    goal_id: String,
    prompt: String,
    edited: bool,
    intent: GoalIntent,
) -> anyhow::Result<Action> {
    if edited {
        command_vm_api(
            &instance,
            Request::SaveGoal {
                goal_id: goal_id.clone(),
                prompt: prompt.clone(),
            },
        )
        .await?;
    }
    let outcome = match intent {
        GoalIntent::Save => Ok(GoalOutcome::Saved),
        GoalIntent::RunNow => query_vm_api(
            instance,
            Request::SubmitGoal {
                goal_id: goal_id.clone(),
                scheduled_minute: None,
            },
        )
        .await
        .and_then(|response| match response {
            Response::GoalRun(run) => Ok(GoalOutcome::Started(run)),
            _ => bail!("The VM returned an unexpected run response"),
        }),
        GoalIntent::Schedule(ScheduleUpdate(schedule)) => query_vm_api(
            instance,
            Request::SaveGoalSchedule {
                goal_id: goal_id.clone(),
                schedule,
            },
        )
        .await
        .and_then(schedule_response)
        .map(GoalOutcome::Scheduled),
    };
    Ok(Action::Applied {
        goal_id,
        prompt,
        outcome,
    })
}

fn state_label(state: GoalRunState) -> &'static str {
    match state {
        GoalRunState::Queued => "Queued",
        GoalRunState::Running => "Running",
        GoalRunState::Complete => "Complete",
        GoalRunState::Failed => "Failed",
        GoalRunState::Cancelled => "Cancelled",
        GoalRunState::Interrupted => "Interrupted",
        GoalRunState::Skipped => "Skipped",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pluto::api::GoalRunSummary;

    #[test]
    fn vm_jobs_shows_stop_for_active_runs_and_result_after_completion() -> anyhow::Result<()> {
        let context = egui::Context::default();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let run = GoalRun {
            run_id: "active-run".into(),
            goal_id: "weekly-notes".into(),
            state: GoalRunState::Running,
            outcome: None,
        };
        let mut page = VmJobs {
            overview: Some(BackgroundJobs {
                goal_ids: vec![run.goal_id.clone()],
                runs: vec![GoalRunSummary {
                    run_id: run.run_id.clone(),
                    goal_id: run.goal_id.clone(),
                    state: run.state,
                    created_at: chrono::Utc::now(),
                }],
                selected_run: None,
                vm_time: Some("2026-11-28T14:30:00+00:00".parse()?),
            }),
            refresh_at: Some(Instant::now() + REFRESH_INTERVAL),
            selected: Some(run.run_id.clone()),
            detail: Some(run),
            ..Default::default()
        };
        let render = |page: &mut VmJobs| {
            context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 720.0),
                    )),
                    ..Default::default()
                },
                |context| {
                    egui::CentralPanel::default().show(context, |ui| {
                        page.show(ui, &runtime, "test-vm", true, true, true);
                    });
                },
            )
        };
        let visible = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)
            })
        };
        let active = render(&mut page);
        assert!(visible(&active, "Background jobs"));
        let local = page
            .overview
            .as_ref()
            .unwrap()
            .vm_time
            .unwrap()
            .with_timezone(&Local);
        assert!(visible(
            &active,
            &format!("Local time · {}", local.format("%Y-%m-%d %H:%M %:z"))
        ));
        assert!(visible(&active, "Run now in background"));
        assert!(visible(&active, "Open goal in Chat"));
        assert!(visible(&active, "Schedule runs"));
        assert!(visible(&active, "Stop run"));
        assert!(!visible(&active, "Continue in Chat"));

        let finished = page.detail.as_mut().context("Run details disappeared")?;
        let stale = finished.clone();
        finished.state = GoalRunState::Complete;
        finished.outcome = Some("Saved the weekly notes.".into());
        page.query = Lookup::Complete(Ok(BackgroundJobs {
            goal_ids: vec!["weekly-notes".into()],
            runs: Vec::new(),
            selected_run: Some(stale),
            vm_time: None,
        }));
        let completed = render(&mut page);
        assert!(!visible(&completed, "Stop run"));
        assert!(visible(&completed, "Continue in Chat"));
        assert!(visible(&completed, "Saved the weekly notes."));
        Ok(())
    }
}
