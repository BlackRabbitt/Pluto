use super::{Lookup, egui, vm_client::lima_command};
use anyhow::{Context, Result, bail, ensure};
use pluto::packages::{PackageOutcome, valid_package_name};
use std::{future::Future, process::Output};
use tokio::runtime::Runtime;

const APK: &str = "/sbin/apk";

pub(super) async fn resolve_chat_install<Approval, Install>(
    package: &str,
    auto_approve: bool,
    skipped: bool,
    approve: impl FnOnce() -> Approval,
    install: impl FnOnce() -> Install,
) -> Result<PackageOutcome>
where
    Approval: Future<Output = Result<bool>>,
    Install: Future<Output = Result<PackageOutcome>>,
{
    if !valid_package_name(package) {
        return Ok(PackageOutcome::Failed(
            "Expected an exact Alpine package name".into(),
        ));
    }
    if skipped || (!auto_approve && !approve().await?) {
        return Ok(PackageOutcome::Skipped);
    }
    Ok(install()
        .await
        .unwrap_or_else(|error| PackageOutcome::Failed(error.to_string())))
}

#[derive(Default)]
pub(super) struct VmPackages {
    query: String,
    search: Lookup<Vec<String>>,
    selected: Option<String>,
    installation: Lookup<PackageOutcome>,
    installing_package: String,
}

impl VmPackages {
    pub(super) fn poll(&mut self) {
        self.installation.poll();
        self.search.poll();
    }

    pub(super) fn is_installing(&self) -> bool {
        matches!(self.installation, Lookup::Loading(_))
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        instance: &str,
        running: bool,
        busy: bool,
        limits: pluto::tools::ExecutionLimits,
    ) {
        let seconds = limits.vm_admin_seconds;
        egui::CollapsingHeader::new("Packages").show(ui, |ui| {
            if !running {
                ui.weak("The VM must be running to search for and install packages.");
            }
            let enabled = running && !busy && !self.is_installing();
            let search = ui
                .horizontal_wrapped(|ui| {
                    let query = ui.add_enabled(
                        enabled,
                        egui::TextEdit::singleline(&mut self.query)
                            .hint_text("Alpine package name")
                            .char_limit(255),
                    );
                    if query.changed() {
                        self.selected = None;
                        self.search = Lookup::Idle;
                    }
                    let can_search = enabled
                        && valid_package_name(self.query.trim())
                        && !matches!(self.search, Lookup::Loading(_));
                    let enter =
                        query.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    ui.add_enabled(can_search, egui::Button::new("Search"))
                        .clicked()
                        || (can_search && enter)
                })
                .inner;
            if search {
                self.selected = None;
                self.search.start(
                    runtime,
                    ui.ctx(),
                    search_packages(instance.to_owned(), self.query.trim().to_owned(), seconds),
                );
            }

            match &self.search {
                Lookup::Loading(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Searching the VM’s repositories…");
                    });
                }
                Lookup::Complete(Ok(names)) if names.is_empty() => {
                    ui.label("No matching packages.");
                }
                Lookup::Complete(Ok(names)) => {
                    let shown = if limits.vm_package_matches == 0 {
                        names.len()
                    } else {
                        names.len().min(limits.vm_package_matches)
                    };
                    ui.add_enabled_ui(enabled, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("package_results")
                            .max_height(160.0)
                            .show(ui, |ui| {
                                for name in &names[..shown] {
                                    if ui
                                        .selectable_label(
                                            self.selected.as_ref() == Some(name),
                                            name,
                                        )
                                        .clicked()
                                    {
                                        self.selected = Some(name.clone());
                                    }
                                }
                            });
                    });
                    if shown < names.len() {
                        ui.weak(format!("Showing {shown} of {} matches", names.len()));
                    }
                    if ui
                        .add_enabled(
                            enabled && self.selected.is_some(),
                            egui::Button::new("Install"),
                        )
                        .clicked()
                        && let Some(package) = &self.selected
                    {
                        self.installing_package = package.clone();
                        self.installation.start(
                            runtime,
                            ui.ctx(),
                            install_package(instance.to_owned(), package.clone(), seconds),
                        );
                    }
                }
                Lookup::Complete(Err(error)) => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Could not search packages: {error:#}"),
                    );
                }
                Lookup::Idle => {}
            }

            match &self.installation {
                Lookup::Loading(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(format!("Installing {}…", self.installing_package));
                    });
                }
                Lookup::Complete(Ok(outcome)) => {
                    ui.label(outcome.message(&self.installing_package));
                }
                Lookup::Complete(Err(error)) => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Could not install {}: {error:#}", self.installing_package),
                    );
                }
                Lookup::Idle => {}
            }
        });
    }
}

async fn search_packages(instance: String, query: String, seconds: u32) -> Result<Vec<String>> {
    ensure!(
        valid_package_name(&query),
        "Enter a package name or part of one"
    );
    let mut names = package_names(&instance, &query, "repositories", false, seconds).await?;
    names.sort_unstable_by(|a, b| {
        b.eq_ignore_ascii_case(&query)
            .cmp(&a.eq_ignore_ascii_case(&query))
            .then_with(|| a.cmp(b))
    });
    names.dedup();
    Ok(names)
}

async fn package_names(
    instance: &str,
    query: &str,
    source: &str,
    exact: bool,
    seconds: u32,
) -> Result<Vec<String>> {
    let mut arguments = vec![
        APK,
        "--no-cache",
        "search",
        "--quiet",
        "--all",
        "--from",
        source,
    ];
    if exact {
        arguments.push("--exact");
    }
    arguments.extend(["--", query]);
    let output = guest_command(instance, &arguments, seconds).await?;
    let lines = std::str::from_utf8(&output.stdout)?;
    let query_folded = query.to_ascii_lowercase();
    let names = lines
        .lines()
        .filter(|name| valid_package_name(name))
        .filter(|name| {
            if exact {
                *name == query
            } else {
                name.to_ascii_lowercase().contains(&query_folded)
            }
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    // apk search --exact exits with 1 and prints nothing when there is no match.
    if output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() {
        return Ok(Vec::new());
    }
    // apk can return an empty result with a success status when an index fetch failed.
    if !output.status.success() || (names.is_empty() && !output.stderr.is_empty()) {
        bail!("{}", command_error(&output));
    }
    Ok(names)
}

pub(super) async fn install_package(
    instance: String,
    package: String,
    seconds: u32,
) -> Result<PackageOutcome> {
    ensure!(
        valid_package_name(&package),
        "Expected an exact Alpine package name"
    );
    if package_is_installed(&instance, &package, seconds).await? {
        return Ok(PackageOutcome::AlreadyInstalled);
    }
    ensure!(
        !package_names(&instance, &package, "repositories", true, seconds)
            .await
            .context("Could not read the VM’s package repositories")?
            .is_empty(),
        "{package} was not found in the VM’s configured repositories"
    );
    let output = guest_command(
        &instance,
        &[
            "sudo",
            "-n",
            "--",
            APK,
            "--no-cache",
            "--no-interactive",
            "add",
            "--no-progress",
            "--",
            &package,
        ],
        seconds,
    )
    .await
    .context("The VM did not confirm the package installation")?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(command_error(&output))).context("apk add failed");
    }
    ensure!(
        package_is_installed(&instance, &package, seconds).await?,
        "apk did not confirm that {package} is installed"
    );
    Ok(PackageOutcome::Installed)
}

async fn package_is_installed(instance: &str, package: &str, seconds: u32) -> Result<bool> {
    Ok(
        !package_names(instance, package, "installed", true, seconds)
            .await
            .context("Could not verify the VM’s installed packages")?
            .is_empty(),
    )
}

async fn guest_command(instance: &str, arguments: &[&str], seconds: u32) -> Result<Output> {
    // apk add treats a dotted operand as a local package file if it exists in the working directory.
    // Use procfs, whose entries cannot be created by a guest user or by a package.
    pluto::tools::with_deadline(seconds, "VM package command", async {
        lima_command()?
            .args(["shell", "--tty=false", "--workdir=/proc", instance])
            .args(arguments)
            .kill_on_drop(true)
            .output()
            .await
            .context("Could not run the VM package command")
    })
    .await
}

fn command_error(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    [stderr.trim(), stdout.trim()]
        .into_iter()
        .find(|message| !message.is_empty())
        .map(|message| message.chars().take(2_000).collect())
        .unwrap_or_else(|| format!("Package command exited with {}", output.status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn vm_package_approval_and_skip_control_installation() -> Result<()> {
        let approvals = Cell::new(0);
        let installs = Cell::new(0);
        let cases = [
            (
                "tree",
                false,
                false,
                true,
                PackageOutcome::Installed,
                (1, 1),
            ),
            ("tree", false, false, false, PackageOutcome::Skipped, (2, 1)),
            ("tree", true, true, true, PackageOutcome::Skipped, (2, 1)),
            ("tree", true, false, true, PackageOutcome::Installed, (2, 2)),
            (
                "./tree.apk",
                true,
                false,
                true,
                PackageOutcome::Failed("Expected an exact Alpine package name".into()),
                (2, 2),
            ),
        ];
        for (package, auto_approve, skipped, accepted, expected, counts) in cases {
            let outcome = resolve_chat_install(
                package,
                auto_approve,
                skipped,
                || async {
                    approvals.set(approvals.get() + 1);
                    Ok(accepted)
                },
                || async {
                    installs.set(installs.get() + 1);
                    Ok(PackageOutcome::Installed)
                },
            )
            .await?;
            assert_eq!(outcome, expected);
            assert_eq!((approvals.get(), installs.get()), counts);
        }
        Ok(())
    }

    #[tokio::test]
    async fn vm_package_install_failure_is_returned_to_chat() -> Result<()> {
        let outcome = resolve_chat_install(
            "tree",
            true,
            false,
            || async { panic!("Auto-approved package installs do not prompt") },
            || async { bail!("Repository unavailable") },
        )
        .await?;
        assert_eq!(
            outcome,
            PackageOutcome::Failed("Repository unavailable".into())
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "installs tree on the disposable VM named by PLUTO_PACKAGE_SMOKE_VM"]
    async fn vm_package_disposable_smoke() -> Result<()> {
        let instance = std::env::var("PLUTO_PACKAGE_SMOKE_VM")?;
        let package = "tree".to_owned();
        let boot_id = ["/bin/cat", "/proc/sys/kernel/random/boot_id"];
        let before = guest_command(&instance, &boot_id, 0).await?;
        assert!(before.status.success());
        assert!(
            search_packages(instance.clone(), package.clone(), 0)
                .await?
                .contains(&package)
        );
        assert_eq!(
            install_package(instance.clone(), package.clone(), 0).await?,
            PackageOutcome::Installed
        );
        assert_eq!(
            install_package(instance.clone(), package, 0).await?,
            PackageOutcome::AlreadyInstalled
        );
        let error = install_package(instance.clone(), "pluto-fixture-no-such-package".into(), 0)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("was not found in the VM’s configured repositories")
        );
        let after = guest_command(&instance, &boot_id, 0).await?;
        assert!(after.status.success());
        assert_eq!(before.stdout, after.stdout);
        Ok(())
    }
}
