use super::{Lookup, egui, vm_client::query_vm_api};
use anyhow::{Result, bail};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, TimeZone, Timelike, Utc, Weekday};
use pluto::{
    agent::local_timezone,
    api::{GoalSchedule, Request, Response},
};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

const DAYS: [Weekday; 7] = [
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
    Weekday::Sun,
];

#[derive(Default)]
pub(super) struct VmSchedule {
    goal_id: Option<String>,
    saved: Option<ScheduleSnapshot>,
    draft: ScheduleDraft,
    request: Lookup<ScheduleSnapshot>,
    error: Option<String>,
    checked_at: Option<Instant>,
}

pub(super) struct ScheduleSnapshot {
    schedule: Option<GoalSchedule>,
}

pub(super) struct ScheduleUpdate(pub Option<GoalSchedule>);

#[derive(PartialEq, Eq)]
enum Frequency {
    Once,
    Recurring,
}

struct ScheduleDraft {
    enabled: bool,
    frequency: Frequency,
    date: String,
    hour: u8,
    minute: u8,
    days: [bool; 7],
    timezone: Option<String>,
    saved_local_at: Option<DateTime<FixedOffset>>,
}

impl Default for ScheduleDraft {
    fn default() -> Self {
        Self {
            enabled: false,
            frequency: Frequency::Once,
            date: String::new(),
            hour: 9,
            minute: 0,
            days: [true; 7],
            timezone: None,
            saved_local_at: None,
        }
    }
}

impl ScheduleDraft {
    fn from_schedule(schedule: Option<&GoalSchedule>) -> Self {
        match schedule {
            Some(GoalSchedule::Once { utc_at }) => {
                let mut draft = Self {
                    enabled: true,
                    ..Self::default()
                };
                draft.set_once_time(utc_at.with_timezone(&Local).fixed_offset());
                draft
            }
            Some(GoalSchedule::Recurring {
                hour,
                minute,
                weekdays,
                timezone,
            }) => Self {
                enabled: true,
                frequency: Frequency::Recurring,
                hour: *hour,
                minute: *minute,
                days: DAYS.map(|day| weekdays.is_empty() || weekdays.contains(&day)),
                timezone: Some(timezone.clone()),
                ..Self::default()
            },
            None => Self::default(),
        }
    }

    fn set_once_time(&mut self, local: DateTime<FixedOffset>) {
        self.date = local.date_naive().to_string();
        self.hour = local.hour() as u8;
        self.minute = local.minute() as u8;
        self.saved_local_at = Some(local);
    }

    fn refresh_local_time(&mut self) {
        if self.frequency == Frequency::Once
            && let Some(previous) = self.saved_local_at
        {
            let local = previous.with_timezone(&Local).fixed_offset();
            if previous.offset() != local.offset()
                && self.date.trim() == previous.date_naive().to_string()
                && u32::from(self.hour) == previous.hour()
                && u32::from(self.minute) == previous.minute()
            {
                self.set_once_time(local);
            }
        }
    }

    fn recurring_timezone(&self) -> Option<String> {
        self.timezone.clone().or_else(local_timezone)
    }

    fn schedule(&self) -> std::result::Result<Option<GoalSchedule>, &'static str> {
        if !self.enabled {
            return Ok(None);
        }
        let schedule = match self.frequency {
            Frequency::Once => {
                let date = NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d")
                    .map_err(|_| "Enter a date in YYYY-MM-DD format.")?;
                let local_at = date
                    .and_hms_opt(self.hour.into(), self.minute.into(), 0)
                    .ok_or("Choose a valid time.")?;
                let utc_at = if let Some(saved) = self.saved_local_at
                    && saved.naive_local() == local_at
                {
                    saved.to_utc()
                } else {
                    Local
                        .from_local_datetime(&local_at)
                        .single()
                        .ok_or(
                            "This local time is ambiguous or does not exist. Choose another time.",
                        )?
                        .to_utc()
                };
                GoalSchedule::Once { utc_at }
            }
            Frequency::Recurring => {
                if !self.days.contains(&true) {
                    return Err("Choose at least one day.");
                }
                let mut weekdays = Vec::new();
                if !self.days.iter().all(|&checked| checked) {
                    weekdays.extend(
                        DAYS.into_iter()
                            .zip(self.days)
                            .filter_map(|(day, checked)| checked.then_some(day)),
                    );
                    weekdays.sort_unstable_by_key(Weekday::num_days_from_sunday);
                }
                GoalSchedule::Recurring {
                    hour: self.hour,
                    minute: self.minute,
                    weekdays,
                    timezone: self
                        .recurring_timezone()
                        .ok_or("Could not identify this Mac’s time zone.")?,
                }
            }
        };
        Ok(Some(schedule))
    }
}

impl VmSchedule {
    pub(super) fn is_busy(&self) -> bool {
        matches!(self.request, Lookup::Loading(_))
    }

    pub(super) fn remember_goal(&mut self, goal_id: &str) {
        if self.goal_id.is_none() {
            self.goal_id = Some(goal_id.to_owned());
            self.saved = Some(ScheduleSnapshot { schedule: None });
        }
    }

    pub(super) fn accept_schedule(&mut self, snapshot: ScheduleSnapshot) {
        self.draft = ScheduleDraft::from_schedule(snapshot.schedule.as_ref());
        self.saved = Some(snapshot);
        self.error = None;
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        instance: &str,
        goal_id: Option<&str>,
        can_apply: bool,
    ) -> Option<ScheduleUpdate> {
        if self.goal_id.as_deref() != goal_id {
            *self = Self {
                goal_id: goal_id.map(str::to_owned),
                ..Self::default()
            };
        }
        self.poll();
        self.draft.refresh_local_time();
        let now = Utc::now();
        ui.heading("Schedule");
        if let Some(goal_id) = goal_id {
            let initial = self.saved.is_none();
            let elapsed = self
                .checked_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(5));
            let due = self.saved.as_ref().is_some_and(|snapshot| {
                matches!(
                    &snapshot.schedule,
                    Some(GoalSchedule::Once { utc_at }) if now >= *utc_at
                ) && self.draft.schedule().ok().as_ref() == Some(&snapshot.schedule)
            });
            if (initial || due) && elapsed && self.error.is_none() && !self.is_busy() {
                self.load(ui.ctx(), runtime, instance, goal_id);
            }
            if initial {
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                    if ui.button("Retry schedule lookup").clicked() {
                        self.load(ui.ctx(), runtime, instance, goal_id);
                    }
                } else {
                    ui.weak("Loading schedule…");
                }
                return None;
            }
        }
        ui.checkbox(&mut self.draft.enabled, "Schedule runs");
        if self.draft.enabled {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.draft.frequency, Frequency::Once, "One time");
                ui.selectable_value(&mut self.draft.frequency, Frequency::Recurring, "Recurring");
            });
            if self.draft.frequency == Frequency::Once {
                if self.draft.date.is_empty()
                    && let Some(tomorrow) = now.with_timezone(&Local).date_naive().succ_opt()
                {
                    self.draft.date = tomorrow.to_string();
                }
                super::field(ui, "Date", &mut self.draft.date, "YYYY-MM-DD");
            }
            ui.horizontal(|ui| {
                ui.label("Time");
                ui.add(
                    egui::DragValue::new(&mut self.draft.hour)
                        .range(0..=23)
                        .custom_formatter(|value, _| format!("{:02}", value as u8)),
                );
                ui.label(":");
                ui.add(
                    egui::DragValue::new(&mut self.draft.minute)
                        .range(0..=59)
                        .custom_formatter(|value, _| format!("{:02}", value as u8)),
                );
            });
            if self.draft.frequency == Frequency::Recurring {
                ui.horizontal_wrapped(|ui| {
                    for (day, checked) in DAYS.iter().zip(&mut self.draft.days) {
                        if ui.selectable_label(*checked, day.to_string()).clicked() {
                            *checked = !*checked;
                        }
                    }
                });
            }
            match self.draft.frequency {
                Frequency::Once => ui.weak("Time on this Mac"),
                Frequency::Recurring => ui.weak(
                    self.draft
                        .recurring_timezone()
                        .as_deref()
                        .unwrap_or("Time zone unavailable"),
                ),
            };
        }

        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
            if ui.button("Retry schedule lookup").clicked()
                && let Some(goal_id) = goal_id
            {
                self.load(ui.ctx(), runtime, instance, goal_id);
            }
        }
        let schedule = match self.draft.schedule() {
            Ok(schedule) => schedule,
            Err(error) => {
                ui.label(error);
                return None;
            }
        };
        if let Some(GoalSchedule::Once { utc_at }) = &schedule
            && *utc_at <= now
            && self
                .saved
                .as_ref()
                .and_then(|snapshot| snapshot.schedule.as_ref())
                != schedule.as_ref()
        {
            ui.label("Choose a time in the future.");
            return None;
        }
        let changed = self
            .saved
            .as_ref()
            .and_then(|snapshot| snapshot.schedule.as_ref())
            != schedule.as_ref();
        ui.add_enabled(
            can_apply && changed && !self.is_busy(),
            egui::Button::new("Save schedule"),
        )
        .on_disabled_hover_text("Enter a valid goal and choose when it should run.")
        .clicked()
        .then_some(ScheduleUpdate(schedule))
    }

    fn poll(&mut self) {
        self.request.poll();
        if matches!(self.request, Lookup::Complete(_))
            && let Lookup::Complete(result) = std::mem::take(&mut self.request)
        {
            match result {
                Ok(snapshot) => {
                    let unchanged = self.saved.as_ref().is_none_or(|saved| {
                        self.draft.schedule().ok().as_ref() == Some(&saved.schedule)
                    });
                    if unchanged {
                        self.draft = ScheduleDraft::from_schedule(snapshot.schedule.as_ref());
                    }
                    self.saved = Some(snapshot);
                    self.error = None;
                }
                Err(error) => self.error = Some(format!("{error:#}")),
            }
        }
    }

    fn load(&mut self, context: &egui::Context, runtime: &Runtime, instance: &str, goal_id: &str) {
        self.error = None;
        self.checked_at = Some(Instant::now());
        let instance = instance.to_owned();
        let goal_id = goal_id.to_owned();
        self.request.start(runtime, context, async move {
            schedule_response(query_vm_api(instance, Request::GoalSchedule { goal_id }).await?)
        });
    }
}

pub(super) fn schedule_response(response: Response) -> Result<ScheduleSnapshot> {
    match response {
        Response::GoalSchedule { schedule, .. } => Ok(ScheduleSnapshot { schedule }),
        _ => bail!("The VM returned an unexpected schedule response"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_schedule_draft_preserves_weekdays_and_daily_recurrence() -> Result<()> {
        let daily = GoalSchedule::Recurring {
            hour: 9,
            minute: 0,
            weekdays: Vec::new(),
            timezone: "Europe/Berlin".into(),
        };
        let mut draft = ScheduleDraft::from_schedule(Some(&daily));
        assert_eq!(draft.schedule().unwrap(), Some(daily));
        draft.days = [true, false, false, false, true, false, false];
        let weekly = GoalSchedule::Recurring {
            hour: 9,
            minute: 0,
            weekdays: vec![Weekday::Mon, Weekday::Fri],
            timezone: "Europe/Berlin".into(),
        };
        assert_eq!(draft.schedule().unwrap(), Some(weekly.clone()));
        assert_eq!(ScheduleDraft::from_schedule(Some(&weekly)).days, draft.days);
        draft.enabled = false;
        assert_eq!(draft.schedule().unwrap(), None);

        let utc_at = "2030-07-16T08:30:00Z".parse::<DateTime<Utc>>()?;
        let once = GoalSchedule::Once { utc_at };
        let draft = ScheduleDraft::from_schedule(Some(&once));
        assert_eq!(draft.hour, utc_at.with_timezone(&Local).hour() as u8);
        assert_eq!(
            ScheduleDraft {
                saved_local_at: None,
                ..draft
            }
            .schedule()
            .unwrap(),
            Some(once)
        );
        Ok(())
    }
}
