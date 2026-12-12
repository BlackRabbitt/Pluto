#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
mod jobs;
#[cfg(unix)]
mod schedules;
#[cfg(unix)]
mod service;
#[cfg(unix)]
#[path = "memory/short_term.rs"]
mod short_term;
#[cfg(target_os = "linux")]
mod tool_process;

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(unix)]
        [mode, state, socket, web @ ..] if mode == "--vm-service" && web.len() <= 1 => {
            service::serve(state.into(), socket.into(), web.first().map(PathBuf::from))
        }
        #[cfg(unix)]
        [mode, socket] if mode == "--vm-connect" => service::connect(socket.into()),
        #[cfg(unix)]
        [mode, socket, goal_id, trigger @ ..]
            if mode == "--vm-submit-scheduled-goal" && trigger.len() <= 1 =>
        {
            service::submit_scheduled_goal(
                socket.into(),
                goal_id,
                trigger.first().map(|value| value.as_os_str()),
            )
        }
        #[cfg(unix)]
        [mode] if mode == "--vm-migrate-schedules" => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(schedules::migrate_legacy_schedules()),
        #[cfg(unix)]
        [mode, executable, args @ ..] if mode == "--vm-run-tool" => {
            service::run_tool(executable, args)
        }
        #[cfg(target_os = "linux")]
        [mode, executable, args @ ..] if mode == "--vm-run-terminal" => {
            tool_process::run(executable, args)
        }
        _ => anyhow::bail!("Use --vm-service STATE_DIR SOCKET or --vm-connect SOCKET"),
    }
}
