use anyhow::{Context, Result};
use std::{
    ffi::{OsStr, OsString},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::{CommandExt, ExitStatusExt},
    },
    process::{Command, Stdio},
};

pub fn run(executable: &OsStr, args: &[OsString]) -> Result<()> {
    let mut child = Command::new(executable)
        .args(args)
        .env_clear()
        .env("HOME", super::service::VM_WORKSPACE)
        .env("PATH", "/usr/local/bin:/usr/bin:/bin")
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("Could not run {executable:?} in Pluto VM"))?;
    let pid = child.id() as libc::pid_t;
    let ready = wait_for_exit_or_cancel(pid);
    // The child has not been reaped, so its PID still identifies this process group.
    // The wrapper runs as the tool account and can signal the command and its children.
    let signalled = unsafe { libc::killpg(pid, libc::SIGKILL) };
    if signalled < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error).context("Could not stop the VM terminal process group");
        }
    }
    let status = child.wait()?;
    ready?;
    std::process::exit(
        status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
    );
}

fn wait_for_exit_or_cancel(pid: libc::pid_t) -> io::Result<()> {
    // The PID belongs to the unreaped child. A pidfd becomes readable when it exits.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // pidfd_open returned a new descriptor owned by this process.
    let fd = unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) };
    let mut fds = [
        libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        // Both descriptors remain live. stdin hangs up when the service drops the control pipe.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) } >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
