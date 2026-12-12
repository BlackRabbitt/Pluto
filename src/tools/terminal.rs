use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{path::Path, process::Stdio};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Deserialize)]
pub(super) struct TerminalInvocation {
    pub(super) command: String,
    pub(super) args: Vec<String>,
}

pub(super) fn vm_command(executable: &str, workspace: &Path, launcher: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.env_clear().current_dir(workspace).args([
        "-n",
        "-u",
        "pluto-tool",
        "--",
        "/usr/local/bin/pluto",
        launcher,
        executable,
    ]);
    command
}

pub(super) fn validate_terminal_invocation(invocation: &TerminalInvocation) -> Result<()> {
    ensure!(
        !invocation.command.trim().is_empty(),
        "Terminal command is empty. Set command to one executable and pass its arguments in args."
    );
    ensure!(
        invocation.command == invocation.command.trim()
            && !invocation.command.chars().any(char::is_whitespace),
        "Terminal command must be one executable only. Pass flags and operands in args; for shell syntax, use command \"/bin/sh\" with args [\"-c\", \"...\"]."
    );
    Ok(())
}

pub(super) async fn read_vm_workspace_skill(workspace: &Path, path: &Path) -> Result<String> {
    // Workspace files can be replaced by terminal tools, so read them under the same account.
    let output = vm_command("/bin/sh", workspace, "--vm-run-tool")
        .args(["-ec", r#"test -f "$1"; exec cat -- "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .context("Could not read the workspace skill file")?;
    ensure!(
        output.status.success(),
        "Could not read the workspace skill file: {}",
        path.display()
    );
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(super) async fn run_process(
    workspace: &Path,
    vm_tools: bool,
    executable: &str,
    args: &[String],
) -> Result<String> {
    let supervised = cfg!(target_os = "linux") && vm_tools;
    let mut command = if vm_tools {
        let launcher = if supervised {
            "--vm-run-terminal"
        } else {
            "--vm-run-tool"
        };
        vm_command(executable, workspace, launcher)
    } else {
        Command::new(executable)
    };
    let stdin = if supervised {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    command
        .args(args)
        .current_dir(workspace)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(!supervised);
    let mut child = command.spawn().with_context(|| format!("Could not run {executable:?} in {}. Check that the command is installed on PATH and the workspace exists", workspace.display()))?;
    // child.wait() closes stdin automatically. Hold the pipe separately for the whole call.
    // Closing it tells the Linux wrapper to stop the process group under the tool account.
    let _terminal_control = child.stdin.take();
    let stdout = child.stdout.take().context("Could not capture stdout")?;
    let stderr = child.stderr.take().context("Could not capture stderr")?;
    let mut stdout = stdout;
    let mut stderr = stderr;
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    let (status, _, _) = tokio::try_join!(
        child.wait(),
        stdout.read_to_end(&mut stdout_bytes),
        stderr.read_to_end(&mut stderr_bytes),
    )?;
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    Ok(json!({"exit_code":status.code(),"stdout":stdout,"stderr":stderr}).to_string())
}
