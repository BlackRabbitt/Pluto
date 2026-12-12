#[cfg(unix)]
mod vm;
#[cfg(unix)]
mod vm_jobs;
#[cfg(unix)]
mod vm_memory;
#[cfg(target_os = "linux")]
mod vm_process;
#[cfg(unix)]
mod vm_schedules;

fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(unix)]
        [mode, state, socket] if mode == "--vm-service" => vm::serve(state.into(), socket.into()),
        #[cfg(unix)]
        [mode, socket] if mode == "--vm-connect" => vm::connect(socket.into()),
        #[cfg(unix)]
        [mode, socket, goal_id, trigger @ ..]
            if mode == "--vm-submit-scheduled-goal" && trigger.len() <= 1 =>
        {
            vm::submit_scheduled_goal(
                socket.into(),
                goal_id,
                trigger.first().map(|value| value.as_os_str()),
            )
        }
        #[cfg(unix)]
        [mode] if mode == "--vm-migrate-schedules" => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(vm_schedules::migrate_legacy_schedules()),
        #[cfg(unix)]
        [mode, executable, args @ ..] if mode == "--vm-run-tool" => vm::run_tool(executable, args),
        #[cfg(target_os = "linux")]
        [mode, executable, args @ ..] if mode == "--vm-run-terminal" => {
            vm_process::run(executable, args)
        }
        _ => anyhow::bail!("Use --vm-service STATE_DIR SOCKET or --vm-connect SOCKET"),
    }
}
