use crate::vm_jobs::Jobs;
use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, TimeZone, Timelike, Utc, Weekday};
use chrono_tz::Tz;
use pluto::api::{GoalRun, GoalSchedule};
use pluto::tools::with_deadline;
use std::process::Stdio;
use tokio::{io::AsyncWriteExt, process::Command, sync::Mutex};

const COMMAND: &str = " /usr/local/bin/pluto --vm-submit-scheduled-goal /run/pluto/api.sock ";
const MARKER: &str = " >/dev/null # pluto-managed-schedule";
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
    pub async fn get(&self, goal_id: &str, seconds: u32) -> Result<Option<GoalSchedule>> {
        let _edit = self.edit.lock().await;
        find_schedule(&read_crontab(seconds).await?, goal_id)
    }

    pub async fn save(
        &self,
        goal_id: &str,
        schedule: Option<GoalSchedule>,
        seconds: u32,
    ) -> Result<Option<GoalSchedule>> {
        let _edit = self.edit.lock().await;
        let current = read_crontab(seconds).await?;
        let updated = edit_crontab(&current, goal_id, schedule)?;
        replace_crontab(&current, &updated, seconds).await?;
        find_schedule(&updated, goal_id)
    }

    pub async fn fire_once(
        &self,
        jobs: &Jobs,
        goal_id: String,
        due: i64,
        seconds: u32,
    ) -> Result<Option<GoalRun>> {
        let _edit = self.edit.lock().await;
        let current = read_crontab(seconds).await?;
        if !one_time_is_due(&current, &goal_id, due, Utc::now().timestamp()) {
            return Ok(None);
        }
        // Persist the run before removing the trigger. If removal fails, the next
        // cron tick finds the same run by its due timestamp rather than queuing it again.
        let run = jobs.submit_once(goal_id.clone(), due)?;
        let updated = edit_crontab(&current, &goal_id, None)?;
        replace_crontab(&current, &updated, seconds).await?;
        Ok(Some(run))
    }

    pub async fn fire_recurring(
        &self,
        jobs: &Jobs,
        goal_id: String,
        seconds: u32,
    ) -> Result<Option<GoalRun>> {
        let now = Utc::now();
        let _edit = self.edit.lock().await;
        let current = read_crontab(seconds).await?;
        if !recurring_is_due(find_schedule(&current, &goal_id)?, now)? {
            return Ok(None);
        }
        jobs.submit(goal_id, Some(now.timestamp().div_euclid(60)))
            .map(Some)
    }
}

pub async fn migrate_legacy_schedules() -> Result<()> {
    let seconds = 0;
    let current = read_crontab(seconds).await?;
    let timezone = iana_time_zone::get_timezone().ok().or_else(|| {
        // Alpine uses UTC before a localtime file has been installed.
        (!std::path::Path::new("/etc/localtime").exists()).then(|| "UTC".into())
    });
    let updated = migrate_legacy_entries(&current, timezone.as_deref())?;
    replace_crontab(&current, &updated, seconds).await
}

fn migrate_legacy_entries(current: &str, timezone: Option<&str>) -> Result<String> {
    let mut updated = String::new();
    for line in current.split_inclusive('\n') {
        let entry = line.trim_end_matches('\n');
        if let Some((fields, goal_id)) = entry
            .strip_suffix(MARKER)
            .and_then(|line| line.split_once(COMMAND))
            && pluto::tools::valid_name(goal_id)
            && managed_entry(entry, goal_id) == Some(Entry::LegacyRecurring(fields))
        {
            let timezone =
                timezone.context("Could not identify the VM time zone for existing schedules")?;
            let timezone: Tz = timezone
                .parse()
                .context("Unsupported time zone for existing schedules")?;
            parse_fields(fields, timezone.name())?;
            write_recurring_entry(&mut updated, goal_id, fields, timezone.name());
        } else {
            updated.push_str(line);
        }
    }
    Ok(updated)
}

#[derive(PartialEq, Eq)]
enum Entry<'a> {
    Once(i64),
    Recurring { fields: &'a str, timezone: &'a str },
    LegacyRecurring(&'a str),
}

fn find_schedule(crontab: &str, goal_id: &str) -> Result<Option<GoalSchedule>> {
    crontab
        .lines()
        .find_map(|line| managed_entry(line, goal_id))
        .map(|entry| match entry {
            Entry::Once(due) => Ok(GoalSchedule::Once {
                utc_at: DateTime::from_timestamp(due, 0).context("Invalid one-time schedule")?,
            }),
            Entry::Recurring { fields, timezone } => parse_fields(fields, timezone),
            Entry::LegacyRecurring(fields) => parse_fields(fields, "UTC"),
        })
        .transpose()
}

fn managed_entry<'a>(line: &'a str, goal_id: &str) -> Option<Entry<'a>> {
    if line.trim_start().starts_with('#') {
        return None;
    }
    let (command, metadata) = line.split_once(MARKER)?;
    let (fields, arguments) = command.split_once(COMMAND)?;
    if arguments == goal_id && metadata.is_empty() {
        return Some(Entry::LegacyRecurring(fields));
    }
    let (scheduled_id, trigger) = arguments.split_once(' ')?;
    if scheduled_id != goal_id || fields != "* * * * *" {
        return None;
    }
    if trigger == "recurring" {
        let (fields, timezone) = metadata.strip_prefix(' ')?.rsplit_once(' ')?;
        return Some(Entry::Recurring { fields, timezone });
    }
    metadata
        .is_empty()
        .then_some(Entry::Once(trigger.parse().ok()?))
}

fn one_time_is_due(crontab: &str, goal_id: &str, due: i64, now: i64) -> bool {
    due <= now
        && crontab
            .lines()
            .any(|line| managed_entry(line, goal_id) == Some(Entry::Once(due)))
}

fn recurring_is_due(schedule: Option<GoalSchedule>, now: DateTime<Utc>) -> Result<bool> {
    let Some(GoalSchedule::Recurring {
        hour,
        minute,
        weekdays,
        timezone,
    }) = schedule
    else {
        return Ok(false);
    };
    let zone: Tz = timezone.parse().context("Invalid recurring time zone")?;
    let local = now.with_timezone(&zone);
    Ok(local.hour() == u32::from(hour)
        && local.minute() == u32::from(minute)
        && (weekdays.is_empty() || weekdays.contains(&local.weekday()))
        // A repeated wall-clock minute fires on its first occurrence.
        && zone.from_local_datetime(&local.naive_local()).earliest() == Some(local))
}

fn parse_fields(fields: &str, timezone: &str) -> Result<GoalSchedule> {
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
        timezone: timezone.into(),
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
        Some(GoalSchedule::Once { utc_at }) => {
            ensure!(
                utc_at.second() == 0 && utc_at.nanosecond() == 0,
                "Pick a whole minute for the schedule"
            );
            ensure!(utc_at > Utc::now(), "Pick a time in the future");
            let due = utc_at.timestamp();
            updated.push_str(&format!("* * * * *{COMMAND}{goal_id} {due}{MARKER}\n"));
        }
        Some(GoalSchedule::Recurring {
            hour,
            minute,
            weekdays,
            timezone,
        }) => {
            validate_time(hour, minute)?;
            let timezone: Tz = timezone.parse().context("Choose a valid IANA time zone")?;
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
            let fields = format!("{minute} {hour} * * {days}");
            write_recurring_entry(&mut updated, goal_id, &fields, timezone.name());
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

fn write_recurring_entry(updated: &mut String, goal_id: &str, fields: &str, timezone: &str) {
    updated.push_str(&format!(
        "* * * * *{COMMAND}{goal_id} recurring{MARKER} {fields} {timezone}\n"
    ));
}

async fn replace_crontab(current: &str, updated: &str, seconds: u32) -> Result<()> {
    if current != updated {
        install_crontab(updated, seconds).await?;
        ensure!(
            read_crontab(seconds).await? == updated,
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

async fn read_crontab(seconds: u32) -> Result<String> {
    let output = with_deadline(seconds, "Reading the VM crontab", async {
        Ok(crontab_command().arg("-l").output().await?)
    })
    .await?;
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

async fn install_crontab(contents: &str, seconds: u32) -> Result<()> {
    with_deadline(seconds, "Updating the VM crontab", async {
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
            timezone: "Europe/Berlin".into(),
        };
        let installed = edit_crontab(&manual, "notes", Some(first))?;
        let canonical = GoalSchedule::Recurring {
            hour: 9,
            minute: 15,
            weekdays: vec![Weekday::Mon, Weekday::Fri],
            timezone: "Europe/Berlin".into(),
        };
        assert_eq!(find_schedule(&installed, "notes")?, Some(canonical));
        assert!(installed.ends_with(&manual));

        let daily = GoalSchedule::Recurring {
            hour: 8,
            minute: 0,
            weekdays: Vec::new(),
            timezone: "UTC".into(),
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
                    weekdays: Vec::new(),
                    timezone: "UTC".into(),
                }),
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn one_time_schedule_is_due_once_and_replaces_its_recurring_entry() -> Result<()> {
        let utc_at = Utc::now()
            .date_naive()
            .succ_opt()
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_utc();
        let due = utc_at.timestamp();
        let recurring = edit_crontab(
            "# manual\n",
            "notes",
            Some(GoalSchedule::Recurring {
                hour: 8,
                minute: 0,
                weekdays: Vec::new(),
                timezone: "UTC".into(),
            }),
        )?;
        let pending = edit_crontab(&recurring, "notes", Some(GoalSchedule::Once { utc_at }))?;
        assert_eq!(
            find_schedule(&pending, "notes")?,
            Some(GoalSchedule::Once { utc_at })
        );
        assert!(!one_time_is_due(&pending, "notes", due, due - 1));
        assert!(one_time_is_due(&pending, "notes", due, due + 3600));
        assert!(!one_time_is_due(&pending, "notes", due + 60, due + 3600));
        let consumed = edit_crontab(&pending, "notes", None)?;
        assert_eq!(consumed, "# manual\n");
        assert!(!one_time_is_due(&consumed, "notes", due, due + 3600));
        Ok(())
    }

    #[test]
    fn recurring_schedule_follows_its_zone_and_fires_once_in_a_repeated_hour() -> Result<()> {
        let schedule = |hour, minute, weekdays| {
            Some(GoalSchedule::Recurring {
                hour,
                minute,
                weekdays,
                timezone: "Europe/Berlin".into(),
            })
        };
        for (now, hour, minute, day, due) in [
            ("2026-01-05T08:00:00Z", 9, 0, Weekday::Mon, true),
            ("2026-07-06T07:00:00Z", 9, 0, Weekday::Mon, true),
            ("2026-07-05T22:30:00Z", 0, 30, Weekday::Mon, true),
            ("2026-03-29T01:30:00Z", 2, 30, Weekday::Sun, false),
            ("2026-10-25T00:30:00Z", 2, 30, Weekday::Sun, true),
            ("2026-10-25T01:30:00Z", 2, 30, Weekday::Sun, false),
        ] {
            assert_eq!(
                recurring_is_due(schedule(hour, minute, vec![day]), now.parse()?)?,
                due,
                "{now}"
            );
        }
        Ok(())
    }

    #[test]
    fn upgrade_preserves_the_previous_zone_for_legacy_recurring_entries() -> Result<()> {
        let preserved =
            format!("# manual\n0 0 * * * /bin/true\n* * * * *{COMMAND}once 2000000000{MARKER}\n");
        let legacy = format!("15 9 * * 1,5{COMMAND}notes{MARKER}\n{preserved}");
        let updated = migrate_legacy_entries(&legacy, Some("Europe/Berlin"))?;
        assert_eq!(
            find_schedule(&legacy, "once")?,
            find_schedule(&updated, "once")?
        );
        assert_eq!(
            find_schedule(&updated, "notes")?,
            Some(GoalSchedule::Recurring {
                hour: 9,
                minute: 15,
                weekdays: vec![Weekday::Mon, Weekday::Fri],
                timezone: "Europe/Berlin".into(),
            })
        );
        assert!(updated.ends_with(&preserved));
        assert_eq!(migrate_legacy_entries(&updated, Some("UTC"))?, updated);
        Ok(())
    }
}
