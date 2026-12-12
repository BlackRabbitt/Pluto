use crate::{
    agent::{TokenUsage, ToolPhase, ToolResult, TurnSelection},
    history::ChatHistory,
    model_fallback::FallbackModel,
    providers::{FallbackMetadata, Provider, ThinkingLevel, ThinkingSetting},
    tools::{
        ApprovalRule, Mcp, McpToolId, ModelMode, ModelProfile, ModelSettings, Skill, ToolActivity,
        VmSettings,
    },
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    History,
    ReadDiagnostics {
        chat_id: String,
        previous: bool,
    },
    CaptureDiagnostics {
        chat_id: String,
        enabled: bool,
    },
    CaptureLtmPayload {
        chat_id: String,
    },
    OpenChat {
        chat_id: String,
    },
    MoveChat {
        chat_id: String,
        archive: bool,
    },
    ListSkillsAndMcpTools,
    PickerCatalog,
    ModelCapabilities,
    SavedApprovals,
    ForgetApproval {
        rule: ApprovalRule,
    },
    ModelSettings,
    SaveModelSettings {
        previous: Box<ModelSettings>,
        models: Box<ModelSettings>,
    },
    VmSettings,
    SaveVmSettings {
        previous: Box<VmSettings>,
        settings: Box<VmSettings>,
    },
    ClearLongTermMemory,
    ListModels {
        mode: ModelMode,
        profile: ModelProfile,
    },
    CheckFallbackModel {
        model: FallbackModel,
    },
    TestMcp {
        server: Mcp,
    },
    InspectSkill {
        path: String,
    },
    ImportSkill {
        text: String,
    },
    Send {
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    SendChat {
        chat_id: Option<String>,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<TurnSelection>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<ThinkingSetting>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
        #[serde(default)]
        desktop_packages: bool,
    },
    SaveGoal {
        goal_id: String,
        prompt: String,
    },
    SubmitGoal {
        goal_id: String,
        #[serde(default)]
        scheduled_minute: Option<i64>,
    },
    GoalRun {
        run_id: String,
    },
    ContinueGoalRun {
        run_id: String,
    },
    CancelGoalRun {
        run_id: String,
    },
    BackgroundJobs {
        #[serde(default)]
        run_id: Option<String>,
    },
    SavedGoal {
        goal_id: String,
    },
    GoalSchedule {
        goal_id: String,
    },
    SaveGoalSchedule {
        goal_id: String,
        schedule: Option<GoalSchedule>,
    },
    FireOneTimeGoal {
        goal_id: String,
        due: i64,
    },
    FireRecurringGoal {
        goal_id: String,
    },
    Decision {
        id: u64,
        accept: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remember: Option<ApprovalScope>,
    },
    PackageResult {
        id: u64,
        outcome: crate::packages::PackageOutcome,
    },
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryServerStatus {
    Disabled,
    Starting,
    Running,
    Unavailable,
}

#[derive(Deserialize, Serialize)]
pub struct MemoryDiagnostics {
    pub server: MemoryServerStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<MemorySnapshot>,
}

#[derive(Deserialize, Serialize)]
pub struct MemorySnapshot {
    pub through_seq: usize,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub through_seq_by_chat: std::collections::BTreeMap<String, usize>,
    pub text: String,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Diagnostics {
        jsonl: String,
        previous_available: bool,
        capture_enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory: Option<MemoryDiagnostics>,
    },
    PackageInstall {
        id: u64,
        package: String,
        auto_approve: bool,
    },
    History {
        history: ChatHistory,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chat_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chats: Option<Vec<ChatSummary>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archived: Option<Vec<ChatSummary>>,
    },
    ModelSettings {
        models: ModelSettings,
    },
    VmSettings {
        settings: Box<VmSettings>,
    },
    LongTermMemoryCleared {
        settings: Box<VmSettings>,
    },
    SkillsAndMcpTools {
        skills: Vec<String>,
        tools: Vec<McpToolId>,
        warnings: Vec<String>,
    },
    PickerCatalog {
        skills: Vec<String>,
        tools: Vec<McpToolId>,
        warnings: Vec<String>,
    },
    ModelCapabilities {
        mode: ModelMode,
        provider: Option<Provider>,
        context_window: Option<u64>,
        thinking: std::result::Result<Vec<ThinkingLevel>, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    SavedApprovals {
        rules: Vec<ApprovalRule>,
    },
    Models {
        names: Vec<String>,
    },
    FallbackModelMetadata {
        metadata: Option<FallbackMetadata>,
    },
    McpTools {
        names: Vec<String>,
    },
    Skill {
        name: String,
        skill: Skill,
    },
    Status {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update: Option<ChatUpdate>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activity: Option<ChatActivityUpdate>,
    },
    Warning {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        update: Option<ChatUpdate>,
    },
    Approval {
        id: u64,
        description: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<ApprovalRule>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Retry {
        id: u64,
        description: String,
    },
    GoalRun(GoalRun),
    BackgroundJobs(BackgroundJobs),
    SavedGoal {
        goal_id: String,
        prompt: String,
    },
    GoalSchedule {
        schedule: Option<GoalSchedule>,
        timezone: Option<String>,
    },
    Complete,
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub enum GoalSchedule {
    Once {
        utc_at: chrono::DateTime<chrono::Utc>,
    },
    Recurring {
        hour: u8,
        minute: u8,
        /// An empty list means every day.
        #[serde(default)]
        weekdays: Vec<chrono::Weekday>,
        /// IANA zone for the recurring wall-clock time.
        #[serde(default = "utc_timezone")]
        timezone: String,
    },
}

fn utc_timezone() -> String {
    "UTC".into()
}

#[derive(Debug, Deserialize, Serialize)]
pub struct BackgroundJobs {
    pub goal_ids: Vec<String>,
    pub runs: Vec<GoalRunSummary>,
    pub selected_run: Option<GoalRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_time: Option<chrono::DateTime<chrono::FixedOffset>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GoalRunSummary {
    pub run_id: String,
    pub goal_id: String,
    pub state: GoalRunState,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GoalRun {
    pub run_id: String,
    pub goal_id: String,
    pub state: GoalRunState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalRunState {
    Queued,
    Running,
    Complete,
    Failed,
    Cancelled,
    Interrupted,
    Skipped,
}

impl GoalRunState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Deserialize, Serialize)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalScope {
    Exact,
    OtherOperands,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatUpdate {
    Tool {
        activity: ToolActivity,
        phase: ToolPhase,
    },
    Skill {
        name: String,
    },
    Usage {
        tokens: Option<TokenUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<Provider>,
    },
    ModelSwitch {
        provider: Provider,
        context_window: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ChatActivityUpdate {
    ToolResult { result: ToolResult },
    ReviewingToolResults,
}

pub async fn read_message<T: DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<Option<T>> {
    let mut line = Vec::new();
    if reader.read_until(b'\n', &mut line).await? == 0 {
        return Ok(None);
    }
    ensure!(line.ends_with(b"\n"), "Incomplete API frame");
    Ok(Some(
        serde_json::from_slice(&line).context("Invalid API message")?,
    ))
}

pub async fn write_message(
    writer: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
) -> Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    frame.push(b'\n');
    writer.write_all(&frame).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{ToolRun, ToolRunStatus};

    #[test]
    fn chat_usage_keeps_optional_model_details_on_the_wire() -> Result<()> {
        let legacy = serde_json::json!({"kind":"usage","tokens":{"input":10,"output":2}});
        let update: ChatUpdate = serde_json::from_value(legacy.clone())?;
        assert_eq!(serde_json::to_value(update)?, legacy);

        let status = Response::Status {
            message: String::new(),
            update: Some(ChatUpdate::Usage {
                tokens: Some(TokenUsage {
                    input: 10,
                    output: 2,
                }),
                model: Some("example".into()),
                provider: Some(Provider::LlamaCpp),
            }),
            activity: None,
        };
        let status: Response = serde_json::from_slice(&serde_json::to_vec(&status)?)?;
        let wire = serde_json::to_value(status)?;
        assert_eq!(wire["update"]["model"], "example");
        assert_eq!(wire["update"]["provider"], "llama_cpp");
        Ok(())
    }

    #[tokio::test]
    async fn history_response_preserves_tool_runs() -> Result<()> {
        let mut history = ChatHistory::default();
        history.push("user", "Check the VM".into());
        let run = ToolRun {
            call_id: "call_1".into(),
            tool: "terminal".into(),
            action: "pwd".into(),
            purpose: None,
            args: serde_json::json!({}),
            status: ToolRunStatus::Succeeded,
            result: serde_json::json!("/workspace"),
        };
        history.remember_tool_runs(vec![run.clone()]);
        let response = Response::History {
            history,
            chat_id: Some("example".into()),
            chats: None,
            archived: None,
        };
        let mut frame = Vec::new();
        write_message(&mut frame, &response).await?;
        let Some(Response::History { mut history, .. }) =
            read_message::<Response>(&mut frame.as_slice()).await?
        else {
            panic!("expected a history response");
        };
        history.push("user", "Continue".into());
        assert_eq!(history.turn_memory().previous, vec![run]);
        Ok(())
    }
}
