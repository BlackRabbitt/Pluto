use super::{
    Lookup, egui,
    vm_files::{SAVE_FILE, picker},
};
use anyhow::Result;
#[cfg(unix)]
use anyhow::bail;
#[cfg(unix)]
use pluto::api::{Request, Response};
use pluto::history::ChatHistory;
use serde_json::Value;
use tokio::runtime::Runtime;

const MEMORY_EVENTS: &str = "memory";

#[derive(Default)]
pub(super) struct VmDiagnostics {
    current: Lookup<Snapshot>,
    action: Lookup<Option<String>>,
    selected: Option<usize>,
    include_payloads: bool,
    previous: bool,
    event_filter: Option<String>,
    all_messages: bool,
    expanded: bool,
}

struct Snapshot {
    jsonl: String,
    entries: Vec<Value>,
    previous_available: bool,
    memory: Option<pluto::api::MemoryDiagnostics>,
}

#[derive(Clone)]
pub(super) enum DiagnosticsSource {
    #[cfg(unix)]
    Vm(String),
    Local(std::path::PathBuf),
}

async fn read(source: DiagnosticsSource, chat_id: String, previous: bool) -> Result<Snapshot> {
    let (jsonl, previous_available, memory) = match source {
        #[cfg(unix)]
        DiagnosticsSource::Vm(instance) => {
            let Response::Diagnostics {
                jsonl,
                previous_available,
                memory,
                ..
            } = super::vm_client::query_vm_api(
                instance,
                Request::ReadDiagnostics { chat_id, previous },
            )
            .await?
            else {
                bail!("The VM did not return diagnostics");
            };
            (jsonl, previous_available, memory)
        }
        DiagnosticsSource::Local(current) => {
            let rotated = current.with_extension("previous.jsonl");
            let previous_available = tokio::fs::try_exists(&rotated).await?;
            let path = if previous { rotated } else { current };
            let log = match tokio::fs::read_to_string(path).await {
                Ok(log) => log,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && !previous => {
                    String::new()
                }
                Err(error) => return Err(error.into()),
            };
            let jsonl = log
                .lines()
                .filter(|line| {
                    serde_json::from_str::<Value>(line)
                        .is_ok_and(|entry| entry["chat_id"] == chat_id)
                })
                .map(|line| format!("{line}\n"))
                .collect();
            (jsonl, previous_available, None)
        }
    };
    let entries = jsonl
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    Ok(Snapshot {
        jsonl,
        entries,
        previous_available,
        memory,
    })
}

impl VmDiagnostics {
    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        source: DiagnosticsSource,
        chat_id: Option<&str>,
        history: &ChatHistory,
    ) {
        ui.heading("Diagnostics");
        let Some(chat_id) = chat_id else {
            ui.label("Open a saved chat to inspect its model requests.");
            return;
        };
        self.current.poll();
        self.action.poll();
        let working = matches!(self.action, Lookup::Loading(_));
        #[cfg(unix)]
        if let DiagnosticsSource::Vm(instance) = &source {
            if ui
                .add_enabled(!working, egui::Button::new("Retry pending LTM source"))
                .clicked()
            {
                let instance = instance.clone();
                let chat_id = chat_id.to_owned();
                self.action.start(runtime, ui.ctx(), async move {
                    match super::vm_client::query_vm_api(instance, Request::CaptureLtmPayload { chat_id }).await? {
                        Response::Complete => Ok(Some("LTM retry requested. Refresh to see the next source’s request and response.".into())),
                        _ => bail!("The VM did not confirm LTM payload capture"),
                    }
                });
            }
            ui.weak("LTM model calls are recorded in the VM’s rotating memory log.");
        }
        if matches!(self.current, Lookup::Idle) {
            self.current.start(
                runtime,
                ui.ctx(),
                read(source.clone(), chat_id.into(), false),
            );
        }
        let previous_available = self.previous
            || matches!(&self.current, Lookup::Complete(Ok(snapshot)) if snapshot.previous_available);
        let previous = self.previous;
        let refresh = ui
            .horizontal(|ui| {
                ui.selectable_value(&mut self.previous, false, "Current log");
                if previous_available {
                    ui.selectable_value(&mut self.previous, true, "Previous log");
                }
                ui.button("Refresh").clicked()
            })
            .inner;
        if refresh || previous != self.previous {
            self.current.start(
                runtime,
                ui.ctx(),
                read(source.clone(), chat_id.into(), self.previous),
            );
        }
        match &self.action {
            Lookup::Complete(Ok(Some(message))) => {
                ui.label(message);
            }
            Lookup::Complete(Err(error)) => {
                ui.label(format!("{error:#}"));
            }
            Lookup::Loading(_) => {
                ui.spinner();
            }
            _ => {}
        }
        let Lookup::Complete(Ok(snapshot)) = &mut self.current else {
            match &self.current {
                Lookup::Complete(Err(error)) => {
                    ui.label(format!("Could not load diagnostics. {error:#}"));
                }
                _ => {
                    ui.spinner();
                }
            }
            return;
        };
        ui.separator();
        if let Some(memory) = &snapshot.memory {
            use pluto::api::MemoryServerStatus;
            let status = match memory.server {
                MemoryServerStatus::Disabled => "Disabled",
                MemoryServerStatus::Starting => "Setting up or starting",
                MemoryServerStatus::Running => "Running",
                MemoryServerStatus::Unavailable => "Unavailable",
            };
            ui.label(format!("Memory server · {status}"));
            egui::CollapsingHeader::new("Current short-term memory")
                .id_salt(("memory-snapshot", chat_id))
                .show(ui, |ui| {
                    if let Some(snapshot) = &memory.snapshot {
                        if snapshot.through_seq > 0 {
                            ui.label(format!(
                                "This chat's bookmark · message {}",
                                snapshot.through_seq
                            ));
                        } else {
                            ui.weak("This chat has no bookmark yet.");
                        }
                        ui.add(egui::Label::new(&snapshot.text).wrap().selectable(true));
                        if !snapshot.through_seq_by_chat.is_empty() {
                            egui::CollapsingHeader::new("Bookmarks by chat")
                                .id_salt(("memory-bookmarks", chat_id))
                                .show(ui, |ui| {
                                    for (id, seq) in &snapshot.through_seq_by_chat {
                                        ui.label(format!("{id} · message {seq}"));
                                    }
                                });
                        }
                    } else {
                        ui.weak("No short-term summary has been published.");
                    }
                });
            ui.separator();
        }
        ui.checkbox(
            &mut self.include_payloads,
            "Include captured payloads in exports",
        );
        for (previous, label) in [(false, "Export current log"), (true, "Export previous log")] {
            if previous && !snapshot.previous_available {
                continue;
            }
            if ui.add_enabled(!working, egui::Button::new(label)).clicked() {
                let source = source.clone();
                let chat_id = chat_id.to_owned();
                let include_payloads = self.include_payloads;
                self.action.start(runtime, ui.ctx(), async move {
                    let snapshot = read(source, chat_id, previous).await?;
                    let jsonl = if include_payloads {
                        snapshot.jsonl
                    } else {
                        snapshot
                            .jsonl
                            .lines()
                            .zip(&snapshot.entries)
                            .filter(|(_, entry)| {
                                !entry["event"]
                                    .as_str()
                                    .is_some_and(|event| event.ends_with("_payload"))
                            })
                            .map(|(line, _)| format!("{line}\n"))
                            .collect()
                    };
                    if jsonl.is_empty() {
                        return Ok(Some(
                            "This log has no exportable events for the selected chat.".into(),
                        ));
                    }
                    let name = if previous {
                        "diagnostics.previous.jsonl"
                    } else {
                        "diagnostics.jsonl"
                    };
                    let Some(path) = picker(SAVE_FILE, Some(name)).await? else {
                        return Ok(None);
                    };
                    tokio::fs::write(&path, jsonl).await?;
                    Ok(Some(format!("Exported to {}", path.display())))
                });
            }
        }

        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.all_messages, "All messages");
            ui.checkbox(&mut self.expanded, "Expand event details");
            egui::ComboBox::from_id_salt(("diagnostics-event", chat_id))
                .selected_text(match self.event_filter.as_deref() {
                    None => "All events".into(),
                    Some(MEMORY_EVENTS) => "Memory diagnostics".into(),
                    Some(event) => event.replace('_', " "),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.event_filter, None, "All events");
                    ui.selectable_value(
                        &mut self.event_filter,
                        Some(MEMORY_EVENTS.into()),
                        "Memory diagnostics",
                    );
                    let events: std::collections::BTreeSet<_> = snapshot
                        .entries
                        .iter()
                        .filter_map(|entry| entry["event"].as_str())
                        .chain(self.event_filter.as_deref())
                        .filter(|event| *event != MEMORY_EVENTS)
                        .map(str::to_owned)
                        .collect();
                    for event in events {
                        let label = event.replace('_', " ");
                        ui.selectable_value(&mut self.event_filter, Some(event), label);
                    }
                });
        });
        let user_messages = history
            .messages()
            .iter()
            .enumerate()
            .filter(|(_, (role, _))| role == "user");
        let selected = self
            .selected
            .get_or_insert_with(|| user_messages.clone().last().map_or(0, |(i, _)| i));
        if !self.all_messages {
            egui::ComboBox::from_id_salt(("diagnostics-message", chat_id))
                .selected_text(format!("Message {}", *selected + 1))
                .show_ui(ui, |ui| {
                    for (i, (_, text)) in user_messages {
                        let preview: String = text
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(85)
                            .collect();
                        ui.selectable_value(selected, i, format!("{} · {preview}", i + 1));
                    }
                });
        }
        let mut turns = Vec::new();
        for entry in &snapshot.entries {
            if entry["details"]["active_user_index"].as_u64() == Some(*selected as u64 + 1) {
                let turn = (&entry["process"], &entry["turn"]);
                if !turns.contains(&turn) {
                    turns.push(turn);
                }
            }
        }
        let ltm_linked = |entry: &Value| {
            let Some(source_ref) = entry["details"]["source_ref"].as_str() else {
                return false;
            };
            source_ref.ends_with(&format!(":message:{}", *selected))
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            if !self.all_messages {
                if let Some((_, text)) = history.messages().get(*selected) {
                    ui.add(egui::Label::new(text).wrap());
                }
                if turns.is_empty() && !snapshot.entries.iter().any(ltm_linked) {
                    ui.weak("No linked events for this message in this log. Use All messages to see unlinked events.");
                    return;
                }
            }
            let mut visible = 0;
            for (index, entry) in snapshot.entries.iter().enumerate() {
                if (!self.all_messages && !turns.contains(&(&entry["process"], &entry["turn"])) && !ltm_linked(entry))
                    || self
                        .event_filter
                        .as_deref()
                        .is_some_and(|event| {
                            let actual = entry["event"].as_str().unwrap_or_default();
                            if event == MEMORY_EVENTS {
                                !pluto::diagnostics::is_memory_event(actual)
                            } else {
                                actual != event
                            }
                        })
                {
                    continue;
                }
                visible += 1;
                let event = match entry["event"].as_str() {
                    Some("model_request_payload") => {
                        "Input payload · prompt, messages, and tools".into()
                    }
                    Some("model_response_payload") => "Model output · reply and tool calls".into(),
                    Some("ltm_model_request_payload") => "LTM input payload · prompt and source chunk".into(),
                    Some("ltm_model_response_payload") => "LTM model output · raw response".into(),
                    event => event.unwrap_or("event").replace('_', " "),
                };
                let details = &entry["details"];
                let title = details["request"]
                    .as_u64()
                    .map_or(event.clone(), |request| {
                        format!("Request {request} · {event}")
                    });
                egui::CollapsingHeader::new(title)
                    .id_salt((
                        chat_id,
                        self.previous,
                        self.expanded,
                        index,
                        entry["unix_ms"].as_u64(),
                    ))
                    .default_open(self.expanded)
                    .show(ui, |ui| {
                        let text = serde_json::to_string_pretty(details).unwrap_or_default();
                        ui.add(
                            egui::TextEdit::multiline(&mut text.as_str())
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY),
                        );
                    });
            }
            if visible == 0 {
                ui.weak("No events match these filters.");
            }
        });
    }
}
