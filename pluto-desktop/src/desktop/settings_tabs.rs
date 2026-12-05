use super::egui;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SettingsPage {
    #[default]
    Model,
    Skills,
    Mcp,
    Approvals,
    Limits,
}

impl SettingsPage {
    pub(super) fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for (page, label) in [
                (Self::Model, "Model"),
                (Self::Skills, "Skills"),
                (Self::Mcp, "MCP servers"),
                (Self::Approvals, "Tool approvals"),
                (Self::Limits, "Limits"),
            ] {
                ui.selectable_value(self, page, label);
            }
        });
        ui.separator();
    }
}

pub(super) fn limits_ui(ui: &mut egui::Ui, limits: &mut pluto::tools::ExecutionLimits) {
    ui.label("Use 0 for no limit.");
    egui::Grid::new("execution_limits").show(ui, |ui| {
        for (label, value) in [
            ("Terminal command (seconds)", &mut limits.terminal_seconds),
            ("Model request (seconds)", &mut limits.model_seconds),
            ("MCP discovery (seconds)", &mut limits.mcp_discovery_seconds),
            ("MCP call (seconds)", &mut limits.mcp_call_seconds),
            (
                "VM administration command (seconds)",
                &mut limits.vm_admin_seconds,
            ),
            (
                "VM workspace skill read (seconds)",
                &mut limits.skill_read_seconds,
            ),
        ] {
            ui.label(label);
            ui.add(egui::DragValue::new(value));
            ui.end_row();
        }
        for (label, value) in [
            ("VM workspace skill bytes", &mut limits.vm_skill_bytes),
            ("VM package search matches", &mut limits.vm_package_matches),
            ("Fallback model candidates", &mut limits.fallback_candidates),
            ("Tool calls per message", &mut limits.calls_per_turn),
            ("Tool calls per batch", &mut limits.calls_per_batch),
            (
                "Terminal output bytes per stream",
                &mut limits.terminal_output_bytes,
            ),
            (
                "Tool argument retries per message",
                &mut limits.argument_retries,
            ),
        ] {
            ui.label(label);
            ui.add(egui::DragValue::new(value));
            ui.end_row();
        }
    });
}
