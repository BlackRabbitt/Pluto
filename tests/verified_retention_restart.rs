//! Run with Pluto's local memory model server on port 18092:
//! cargo test --test verified_retention_restart verified_retention_survives_restarts -- --ignored --nocapture
use anyhow::{Context, Result, ensure};
use pluto::{
    diagnostics,
    history::{ChatHistory, ChatStore},
    memory::{inference::InferenceCoordinator, long_term::LtmHarness},
    tools::{Config, ToolSet},
};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

struct Fixture {
    first: &'static str,
    correction: &'static str,
    wrong_prior: &'static str,
    query: &'static str,
    topic: &'static str,
    initial_value: &'static str,
    corrected_value: &'static str,
}

const RETENTION: Fixture = Fixture {
    first: "I set Project Fern nightly snapshot retention to 17 days.",
    correction: "Correction: Project Fern nightly snapshot retention is 30 days, not 17.",
    wrong_prior: "Correction: Project Fern nightly snapshot retention is 45 days, not 17.",
    query: "Project Fern nightly snapshot retention",
    topic: "topic:verified-setting-project-fern-nightly-snapshot-retention",
    initial_value: "Project Fern nightly snapshot retention is 17 days.",
    corrected_value: "Project Fern nightly snapshot retention is 30 days.",
};
const DEADLINE: Fixture = Fixture {
    first: "The daily page deadline is 07:30 CET.",
    correction: "Move the daily page deadline to 08:00 CET.",
    wrong_prior: "Move the daily page deadline from 07:30 CET to 09:00 CET.",
    query: "What is the daily page deadline?",
    topic: "topic:verified-setting-daily-page-deadline",
    initial_value: "The daily page deadline is 07:30 CET.",
    corrected_value: "The daily page deadline is 08:00 CET.",
};
const OTHER: &str = "I set Project Birch nightly snapshot retention to 21 days.";

async fn write(d: &Path, message: &str, append: bool) -> Result<()> {
    let settings = d.join("tools.toml");
    if !settings.exists() {
        fs::write(&settings, "long_term_memory = true\n")?;
    }
    let store = ChatStore::beside(&settings);
    let path_file = d.join("setting-path.txt");
    let path = append.then(|| fs::read_to_string(&path_file)).transpose()?;
    let path = path.as_deref().map(Path::new);
    let mut history = path
        .map(|path| store.read(path))
        .transpose()?
        .unwrap_or_else(ChatHistory::default);
    history.push("user", message.into());
    let saved = store.save(path, &history)?;
    if !append && !path_file.exists() {
        fs::write(
            path_file,
            saved.path.to_str().context("chat path encoding")?,
        )?;
    }
    let ltm = LtmHarness::start(
        settings,
        Arc::new(InferenceCoordinator::new()),
        diagnostics::start(d.join("memory.jsonl"))?,
    )?;
    let db = ltm.database_path();
    let id = ChatStore::chat_id(&saved.path).context("valid chat id")?;
    let at = Instant::now();
    ltm.ingest(&saved.path, history.messages().len());
    loop {
        let c = rusqlite::Connection::open(&db)?;
        c.busy_timeout(Duration::from_millis(100))?;
        let (archive, facts) = c.query_row(
            "SELECT COALESCE((SELECT indexed_seq FROM ltm_source_bookmarks WHERE chat_id=?1),0),
                    COALESCE((SELECT indexed_seq FROM ltm_bookmarks WHERE chat_id=?1),0)",
            [id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        let target = i64::try_from(history.messages().len())?;
        if archive >= target && facts >= target {
            println!(
                "WRITE {}",
                json!({"pid":std::process::id(),"message":message,"index_ms":at.elapsed().as_secs_f64()*1000.})
            );
            return Ok(());
        }
        ensure!(
            at.elapsed() < Duration::from_secs(8),
            "bookmark didn't reach {target}: archive={archive}, facts={facts}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn read(d: &Path, case: &Fixture, corrected: bool) -> Result<()> {
    let count = if corrected { 2 } else { 1 };
    let settings = d.join("ltm_store.sqlite");
    let config = Config {
        long_term_memory: true,
        ltm_store_path: Some(settings.clone()),
        ..Config::default()
    };
    let tools = ToolSet::connect(&config, |_| {}).await;
    let at = Instant::now();
    let raw = tools
        .call("recall_memory", json!({"query":case.query}))
        .await?;
    let elapsed = at.elapsed().as_secs_f64() * 1000.;
    let results: Value = serde_json::from_str(&raw)?;
    let matched: Vec<_> = results["memories"]
        .as_array()
        .context("recall facts")?
        .iter()
        .filter(|f| f["recall_reference"] == case.topic)
        .collect();
    assert_eq!(matched.len(), 1, "{results}");
    assert_eq!(
        matched[0]["content"],
        if corrected {
            case.corrected_value
        } else {
            case.initial_value
        }
    );
    assert_eq!(matched[0]["stage"], "standing");
    let source_ref = matched[0]["source_reference"]
        .as_str()
        .context("source reference")?;
    let source: Value = serde_json::from_str(
        &tools
            .call("recall_memory", json!({"reference":source_ref}))
            .await?,
    )?;
    assert_eq!(
        source["source"]["content"],
        if corrected {
            case.correction
        } else {
            case.first
        }
    );
    let topic: Value = serde_json::from_str(
        &tools
            .call("recall_memory", json!({"reference":case.topic}))
            .await?,
    )?;
    let versions = topic["topic_history"].as_array().context("clock history")?;
    assert_eq!(versions.len(), count);
    assert_eq!(versions.iter().filter(|v| v["current"] == true).count(), 1);
    if count == 2 {
        let old = versions
            .iter()
            .find(|f| f["current"] == false)
            .context("old value in history")?;
        assert_eq!(old["content"], case.initial_value);
        let old_source: Value = serde_json::from_str(
            &tools
                .call(
                    "recall_memory",
                    json!({"reference":old["source_reference"]}),
                )
                .await?,
        )?;
        assert_eq!(old_source["source"]["content"], case.first);
    }
    if env::var("PLUTO_VERIFIED_PHASE").as_deref() == Ok("guarded") {
        let source_archive = rusqlite::Connection::open(settings)?;
        let wrong_count: i64 = source_archive.query_row(
            "SELECT count(*) FROM ltm_sources WHERE content=?1",
            [case.wrong_prior],
            |r| r.get(0),
        )?;
        assert_eq!(wrong_count, 1);
        let b: Value = serde_json::from_str(
            &tools
                .call(
                    "recall_memory",
                    json!({"query":"Project Birch nightly snapshot retention"}),
                )
                .await?,
        )?;
        assert!(
            b["memories"]
                .as_array()
                .context("Birch results")?
                .iter()
                .any(|f| f["content"] == "Project Birch nightly snapshot retention is 21 days.")
        );
    }
    println!(
        "READ {}",
        json!({"pid":std::process::id(),"current":matched[0]["content"],"versions":count,"recall_ms":elapsed,"source_quote":source["source"]["content"]})
    );
    Ok(())
}

// Each write, correction, and lookup runs in a fresh process. The second
// conversation deliberately starts with the same number in another unit.
async fn task_phase(d: &Path, phase: &str) -> Result<()> {
    match phase {
        "write" => write(d, "90 words", false).await,
        "correct" => write(d, "Actually, 90 characters.", true).await,
        "other" => write(d, "90 hashtags", false).await,
        "read" | "again" | "guarded" => {
            let config = Config {
                long_term_memory: true,
                ltm_store_path: Some(d.join("ltm_store.sqlite")),
                ..Config::default()
            };
            let tools = ToolSet::connect(&config, |_| {}).await;
            let response: Value = serde_json::from_str(
                &tools
                    .call("recall_memory", json!({"query":"90 words"}))
                    .await?,
            )?;
            let facts = response["memories"]
                .as_array()
                .context("missing task limit")?;
            assert_eq!(facts.len(), 1);
            let f = &facts[0];
            assert_eq!(f["stage"], "intent");
            assert_eq!(f["category"], "context");
            let expected = if phase == "read" {
                "90 words"
            } else {
                "90 characters"
            };
            assert!(f["content"].as_str().unwrap().contains(expected));
            let history: Value = serde_json::from_str(
                &tools
                    .call("recall_memory", json!({"reference":f["recall_reference"]}))
                    .await?,
            )?;
            let versions = history["topic_history"].as_array().unwrap();
            assert_eq!(versions.len(), if phase == "read" { 1 } else { 2 });
            assert_eq!(versions[0]["current"], true);
            if phase != "read" {
                assert_eq!(versions[1]["current"], false);
                assert!(
                    versions[1]["content"]
                        .as_str()
                        .unwrap()
                        .contains("90 words")
                );
            }
            if phase == "guarded" {
                let other: Value = serde_json::from_str(
                    &tools
                        .call("recall_memory", json!({"query":"90 hashtags"}))
                        .await?,
                )?;
                let g = &other["memories"][0];
                assert_ne!(f["source_chat_id"], g["source_chat_id"]);
                assert!(g["content"].as_str().unwrap().contains("90 hashtags"));
            }
            Ok(())
        }
        _ => anyhow::bail!("unknown task phase"),
    }
}

#[test]
#[ignore = "requires a healthy local llama.cpp server and model"]
fn task_limit_survives_restarts() -> Result<()> {
    run_fixture("task")
}

#[tokio::test]
#[ignore = "child of the explicit restart benchmark"]
async fn verified_retention_child() -> Result<()> {
    let d = env::var_os("PLUTO_VERIFIED_DIR").context("workspace required")?;
    let d = Path::new(&d);
    let case = match env::var("PLUTO_VERIFIED_CASE")?.as_str() {
        "retention" => &RETENTION,
        "deadline" => &DEADLINE,
        "task" => return task_phase(d, &env::var("PLUTO_VERIFIED_PHASE")?).await,
        _ => anyhow::bail!("unknown fixture"),
    };
    match env::var("PLUTO_VERIFIED_PHASE")?.as_str() {
        "write" => write(d, case.first, false).await,
        "read" => read(d, case, false).await,
        "correct" => write(d, case.correction, true).await,
        "again" => read(d, case, true).await,
        "mismatch" => write(d, case.wrong_prior, true).await,
        "other" => write(d, OTHER, false).await,
        "guarded" => read(d, case, true).await,
        _ => anyhow::bail!("unknown phase"),
    }
}

#[test]
#[ignore = "requires a healthy local llama.cpp server and model"]
fn verified_retention_survives_restarts() -> Result<()> {
    run_fixture("retention")
}

#[test]
#[ignore = "requires a healthy local llama.cpp server and model"]
fn verified_deadline_survives_restarts() -> Result<()> {
    run_fixture("deadline")
}

fn run_fixture(case: &str) -> Result<()> {
    let d = std::env::temp_dir().join(format!("pluto-verified-{case}-{}", std::process::id()));
    fs::create_dir(&d)?;
    for phase in [
        "write", "read", "correct", "again", "mismatch", "other", "guarded",
    ] {
        if case == "task" && phase == "mismatch" {
            continue;
        }
        let out = Command::new(env::current_exe()?)
            .args([
                "--exact",
                "verified_retention_child",
                "--ignored",
                "--nocapture",
            ])
            .env("PLUTO_VERIFIED_DIR", &d)
            .env("PLUTO_VERIFIED_CASE", case)
            .env("PLUTO_VERIFIED_PHASE", phase)
            .output()?;
        print!("{}", String::from_utf8_lossy(&out.stdout));
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
        ensure!(out.status.success(), "phase {phase} failed");
    }
    fs::remove_dir_all(d)?;
    Ok(())
}
