use anyhow::{Context, Result, ensure};
use pluto::memory::inference::MEMORY_CONTEXT_TOKENS;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::process::Child;

pub(super) const SETUP: &str = "/usr/local/libexec/pluto-setup-memory";
const CHECKPOINT: &str = "/var/lib/pluto/memory/LFM2.5-1.2B-Instruct-QAD-Q4_0.gguf";
pub(super) const ENDPOINT: &str = "http://127.0.0.1:18092";

struct Starting<'a>(&'a AtomicBool);
impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

pub(super) async fn runtime_ready(client: &reqwest::Client) -> bool {
    client
        .get(format!("{ENDPOINT}/health"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

pub(super) async fn ensure_runtime(
    client: &reqwest::Client,
    server: &mut Option<Child>,
    starting: &AtomicBool,
) -> Result<()> {
    if let Some(child) = server
        && child.try_wait()?.is_none()
    {
        return Ok(());
    }
    starting.store(true, Ordering::Relaxed);
    let _starting = Starting(starting);
    let status = tokio::time::timeout(
        Duration::from_secs(1_200),
        tokio::process::Command::new(SETUP)
            .kill_on_drop(true)
            .status(),
    )
    .await
    .context("Timed out provisioning the memory model")?
    .context("Could not run memory model setup")?;
    ensure!(status.success(), "Memory model setup returned {status}");
    ensure!(
        tokio::net::TcpStream::connect("127.0.0.1:18092")
            .await
            .is_err(),
        "The guest memory endpoint port is already in use"
    );

    let mut command = tokio::process::Command::new("/usr/bin/llama-server");
    command
        .args([
            "-m",
            CHECKPOINT,
            "--host",
            "127.0.0.1",
            "--port",
            "18092",
            "-ngl",
            "0",
            "-t",
            "1",
            "-tb",
            "1",
            "-c",
            &MEMORY_CONTEXT_TOKENS.to_string(),
            "-np",
            "1",
            "--no-warmup",
            "--no-context-shift",
            "--cache-ram",
            "0",
        ])
        .kill_on_drop(true);
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // Keep a server started by OpenRC's Pluto service from surviving a service restart.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() as u32 != parent {
                    return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn().context("Could not start llama-server")?;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(status) = child.try_wait()? {
                anyhow::bail!("llama-server exited during startup with {status}");
            }
            if runtime_ready(client).await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .context("Timed out waiting for llama-server to load the memory model")??;
    *server = Some(child);
    Ok(())
}
