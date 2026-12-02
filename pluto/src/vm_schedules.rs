use crate::vm_jobs::Jobs;
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local, TimeZone, Timelike, Utc, Weekday};
use pluto::api::{GoalRun, GoalSchedule};
use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, sync::Mutex, time::timeout};

const COMMAND: &str = " /usr/local/bin/pluto --vm-submit-scheduled-goal /run/pluto/api.sock ";
const MARKER: &str = " >/dev/null # pluto-managed-schedule";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const CRON_DAYS: [Weekday; 7] = [
    Weekday::Sun,
    Weekday::Mon,
    Weekday::Tue,
    Weekday::Wed,
    Weekday::Thu,
    Weekday::Fri,
    Weekday::Sat,
];

#[derive(Default)]
pub struct Schedules {
    edit: Mutex<()>,
}

impl Schedules {
    pub async fn get(&self, goal_id: &str) -> Result<Option<GoalSchedule>> {
        let _edit = self.edit.lock().await;
        find_schedule(&read_crontab().await?, goal_id)
    }

    pub async fn save(
        &self,
        goal_id: &str,
        schedule: Option<GoalSchedule>,
    ) -> Result<Option<GoalSchedule>> {
        let _edit = self.edit.lock().await;
        let current = read_crontab().await?;
        let updated = edit_crontab(&current, goal_id, schedule)?;
        replace_crontab(&current, &updated).await?;
        find_schedule(&updated, goal_id)
    }

    pub async fn fire_once(
        &self,
        jobs: &Jobs,
        goal_id: String,
        due: i64,
    ) -> Result<Option<GoalRun>> {
        let _edit = self.edit.lock().await;
        let current = read_crontab().await?;
        if !one_time_is_due(&current, &goal_id, due, Utc::now().timestamp()) {
            return Ok(None);
        }
        // Persist the run before removing the trigger. If removal fails, the next
        // cron tick finds the same run by its due timestamp rather than queuing it again.
        let run = jobs.submit_once(goal_id.clone(), due)?;
        let updated = edit_crontab(&current, &goal_id, None)?;
        replace_crontab(&current, &updated).await?;
        Ok(Some(run))
    }
}

#[derive(PartialEq, Eq)]
enum Entry<'a> {
    Once(i64),
    Recurring(&'a str),
}

fn find_schedule(crontab: &str, goal_id: &str) -> Result<Option<GoalSchedule>> {
    crontab
        .lines()
        .find_map(|line| managed_entry(line, goal_id))
        .map(|entry| match entry {
            Entry::Once(due) => {
                let time = DateTime::from_timestamp(due, 0).context("Invalid one-time schedule")?;
                Ok(GoalSchedule::Once {
                    local_at: time.with_timezone(&Local).naive_local(),
                })
            }
            Entry::Recurring(fields) => parse_fields(fields),
        })
        .transpose()
}

fn managed_entry<'a>(line: &'a str, goal_id: &str) -> Option<Entry<'a>> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    let (fields, arguments) = line.strip_suffix(MARKER)?.split_once(COMMAND)?;
    if arguments == goal_id {
        return Some(Entry::Recurring(fields));
    }
    let (scheduled_id, due) = arguments.split_once(' ')?;
    if scheduled_id == goal_id && fields == "* * * * *" {
        return Some(Entry::Once(due.parse().ok()?));
    }
    None
}

fn one_time_is_due(crontab: &str, goal_id: &str, due: i64, now: i64) -> bool {
    due <= now
        && crontab
            .lines()
            .any(|line| managed_entry(line, goal_id) == Some(Entry::Once(due)))
}

fn parse_fields(fields: &str) -> Result<GoalSchedule> {
    let columns: Vec<_> = fields.split_whitespace().collect();
    let [minute, hour, "*", "*", days] = columns.as_slice() else {
        bail!("Invalid Pluto schedule in the VM crontab");
    };
    let weekdays = if *days == "*" {
        Vec::new()
    } else {
        days.split(',')
            .map(|day| {
                CRON_DAYS
                    .get(day.parse::<usize>()?)
                    .copied()
                    .context("Invalid weekday in the VM crontab")
            })
            .collect::<Result<Vec<_>>>()?
    };
    let hour = hour.parse()?;
    let minute = minute.parse()?;
    validate_time(hour, minute)?;
    Ok(GoalSchedule::Recurring {
        hour,
        minute,
        weekdays: normalize_days(weekdays),
    })
}

fn validate_time(hour: u8, minute: u8) -> Result<()> {
    ensure!(
        hour < 24 && minute < 60,
        "Pick a schedule time from 00:00 through 23:59"
    );
    Ok(())
}

fn normalize_days(mut weekdays: Vec<Weekday>) -> Vec<Weekday> {
    weekdays.sort_unstable_by_key(Weekday::num_days_from_sunday);
    weekdays.dedup();
    if weekdays.len() == CRON_DAYS.len() {
        weekdays.clear();
    }
    weekdays
}

fn edit_crontab(current: &str, goal_id: &str, schedule: Option<GoalSchedule>) -> Result<String> {
    ensure!(pluto::tools::valid_name(goal_id), "Invalid goal ID");
    // Insert managed entries first so manual SHELL or other settings keep their original scope.
    let mut updated = String::new();
    match schedule {
        Some(GoalSchedule::Once { local_at }) => {
            ensure!(
                local_at.second() == 0 && local_at.nanosecond() == 0,
                "Pick a whole minute for the schedule"
            );
            let due = Local.from_local_datetime(&local_at).single().context(
                "This VM local time is ambiguous or does not exist. Choose another time.",
            )?;
            ensure!(due > Local::now(), "Pick a VM local time in the future");
            let due = due.timestamp();
            updated.push_str(&format!("* * * * *{COMMAND}{goal_id} {due}{MARKER}\n"));
        }
        Some(GoalSchedule::Recurring {
            hour,
            minute,
            weekdays,
        }) => {
            validate_time(hour, minute)?;
            let weekdays = normalize_days(weekdays);
            let days = if weekdays.is_empty() {
                "*".to_owned()
            } else {
                weekdays
                    .iter()
                    .map(|day| day.num_days_from_sunday().to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            updated.push_str(&format!(
                "{minute} {hour} * * {days}{COMMAND}{goal_id}{MARKER}\n"
            ));
        }
        None => {}
    }
    for line in current.split_inclusive('\n') {
        if managed_entry(line.trim_end_matches('\n'), goal_id).is_none() {
            updated.push_str(line);
        }
    }
    Ok(updated)
}

async fn replace_crontab(current: &str, updated: &str) -> Result<()> {
    if current != updated {
        install_crontab(updated).await?;
        ensure!(
            read_crontab().await? == updated,
            "The VM crontab did not retain the written schedule"
        );
    }
    Ok(())
}

fn crontab_command() -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .env_clear()
        .env("LC_ALL", "C")
        .args(["-n", "/usr/bin/crontab", "-u", "pluto-api"])
        .kill_on_drop(true);
    command
}

async fn read_crontab() -> Result<String> {
    let output = timeout(COMMAND_TIMEOUT, crontab_command().arg("-l").output())
        .await
        .context("Reading the VM crontab timed out")??;
    if output.status.success() {
        return String::from_utf8(output.stdout).context("The VM crontab is not valid UTF-8");
    }
    let error = String::from_utf8_lossy(&output.stderr);
    if error
        .trim()
        .ends_with("'pluto-api': No such file or directory")
    {
        return Ok(String::new());
    }
    bail!("Could not read the VM crontab: {}", error.trim())
}

async fn install_crontab(contents: &str) -> Result<()> {
    timeout(COMMAND_TIMEOUT, async {
        let mut child = crontab_command()
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("Missing crontab input")?;
        stdin.write_all(contents.as_bytes()).await?;
        drop(stdin);
        let output = child.wait_with_output().await?;
        ensure!(
            output.status.success() && output.stderr.is_empty(),
            "Could not update the VM crontab: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    })
    .await
    .context("Updating the VM crontab timed out")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_edit_only_the_managed_goal() -> Result<()> {
        let manual = format!("# keep this\nSHELL=/bin/ash\n5 2 * * *{COMMAND}notes\n");
        let first = GoalSchedule::Recurring {
            hour: 9,
            minute: 15,
            weekdays: vec![Weekday::Fri, Weekday::Mon, Weekday::Fri],
        };
        let installed = edit_crontab(&manual, "notes", Some(first))?;
        let canonical = GoalSchedule::Recurring {
            hour: 9,
            minute: 15,
            weekdays: vec![Weekday::Mon, Weekday::Fri],
        };
        assert_eq!(find_schedule(&installed, "notes")?, Some(canonical));
        assert!(installed.ends_with(&manual));

        let daily = GoalSchedule::Recurring {
            hour: 8,
            minute: 0,
            weekdays: Vec::new(),
        };
        let two_goals = edit_crontab(&installed, "another", Some(daily.clone()))?;
        let edited = edit_crontab(&two_goals, "notes", Some(daily.clone()))?;
        assert_eq!(find_schedule(&edited, "notes")?, Some(daily.clone()));
        let removed = edit_crontab(&edited, "notes", None)?;
        assert_eq!(find_schedule(&removed, "notes")?, None);
        assert_eq!(find_schedule(&removed, "another")?, Some(daily));
        assert!(removed.ends_with(&manual));
        assert!(edit_crontab(&manual, "notes;echo", None).is_err());
        assert!(
            edit_crontab(
                &manual,
                "notes",
                Some(GoalSchedule::Recurring {
                    hour: 24,
                    minute: 0,
                    weekdays: Vec::new()
                }),
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn one_time_schedule_is_due_once_and_replaces_its_recurring_entry() -> Result<()> {
        let local_at = Local::now()
            .date_naive()
            .succ_opt()
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        let due = Local
            .from_local_datetime(&local_at)
            .single()
            .context("Invalid fixture date")?
            .timestamp();
        let recurring = edit_crontab(
            "# manual\n",
            "notes",
            Some(GoalSchedule::Recurring {
                hour: 8,
                minute: 0,
                weekdays: Vec::new(),
            }),
        )?;
        let pending = edit_crontab(&recurring, "notes", Some(GoalSchedule::Once { local_at }))?;
        assert_eq!(
            find_schedule(&pending, "notes")?,
            Some(GoalSchedule::Once { local_at })
        );
        assert!(!one_time_is_due(&pending, "notes", due, due - 1));
        assert!(one_time_is_due(&pending, "notes", due, due + 3600));
        assert!(!one_time_is_due(&pending, "notes", due + 60, due + 3600));
        let consumed = edit_crontab(&pending, "notes", None)?;
        assert_eq!(consumed, "# manual\n");
        assert!(!one_time_is_due(&consumed, "notes", due, due + 3600));
        Ok(())
    }
}
