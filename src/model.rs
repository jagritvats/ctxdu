use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    ClaudeCode,
    CodexCli,
    OpenCode,
    GeminiCli,
}

impl AgentKind {
    pub fn display_name(self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "Claude Code",
            AgentKind::CodexCli => "Codex CLI",
            AgentKind::OpenCode => "OpenCode",
            AgentKind::GeminiCli => "Gemini CLI",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "claude",
            AgentKind::CodexCli => "codex",
            AgentKind::OpenCode => "opencode",
            AgentKind::GeminiCli => "gemini",
        }
    }

    pub fn default_model(self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "claude-sonnet-4",
            AgentKind::CodexCli => "gpt-5-codex",
            AgentKind::OpenCode => "claude-sonnet-4",
            AgentKind::GeminiCli => "gemini-2.5-pro",
        }
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BucketKind {
    ToolOutputDumps,
    ZombieMcpSchemas,
    RepeatedFileReads,
    ActiveCodeAndPrompts,
}

impl BucketKind {
    pub const ALL: [BucketKind; 4] = [
        BucketKind::ToolOutputDumps,
        BucketKind::ZombieMcpSchemas,
        BucketKind::RepeatedFileReads,
        BucketKind::ActiveCodeAndPrompts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BucketKind::ToolOutputDumps => "Tool Output Dumps",
            BucketKind::ZombieMcpSchemas => "Zombie MCP Schemas",
            BucketKind::RepeatedFileReads => "Repeated File Reads",
            BucketKind::ActiveCodeAndPrompts => "Active Code & Prompts",
        }
    }

    pub fn is_bloat(self) -> bool {
        !matches!(self, BucketKind::ActiveCodeAndPrompts)
    }
}

impl fmt::Display for BucketKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProviderUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
}

impl ProviderUsage {
    pub fn total(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_creation_tokens)
    }

    pub fn is_nonzero(&self) -> bool {
        self.total() > 0
    }

    pub fn add_assign(&mut self, other: &ProviderUsage) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(other.cache_read_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(other.cache_creation_tokens);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum EventKind {
    UserPrompt {
        preview: String,
    },
    AssistantText {
        preview: String,
    },
    FileRead {
        path: String,
        tool_name: String,
    },
    FileEdit {
        path: String,
        tool_name: String,
    },
    ToolOutput {
        tool_name: String,
        command_or_target: String,
        mcp_server: Option<String>,
        is_error: bool,
    },
    McpToolCall {
        server: String,
        tool: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawEvent {
    pub kind: EventKind,
    pub tokens: u64,
    pub timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawSession {
    pub id: String,
    pub agent: AgentKind,
    pub project: String,
    #[serde(default)]
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub source_path: PathBuf,
    pub started_at: Option<DateTime<Utc>>,
    pub last_activity: Option<DateTime<Utc>>,
    pub turns: u64,
    pub provider_usage: ProviderUsage,
    pub events: Vec<RawEvent>,
    pub mcp_calls: BTreeMap<String, u64>,
    pub skipped_lines: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigFormat {
    JsonMcpServers,
    ClaudeJsonProject,
    CodexToml,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaEstimateSource {
    Probed,
    KnownCatalog,
    DefaultHeuristic,
}

impl SchemaEstimateSource {
    pub fn label(self) -> &'static str {
        match self {
            SchemaEstimateSource::Probed => "probed",
            SchemaEstimateSource::KnownCatalog => "catalog-est",
            SchemaEstimateSource::DefaultHeuristic => "default-est",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub normalized_name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub disabled: bool,
    pub config_path: PathBuf,
    pub config_format: ConfigFormat,
    /// When `config_format == ClaudeJsonProject`, holds the project key inside `~/.claude.json`.
    pub project_key: Option<String>,
    /// Optional project/workspace directory scope (`None` means global for `agent_scope`).
    #[serde(default)]
    pub project_scope: Option<String>,
    /// Agent scope this MCP server applies to (`None` means workspace/global across agents).
    pub agent_scope: Option<AgentKind>,
    pub schema_tokens_per_turn: u64,
    pub schema_source: SchemaEstimateSource,
    pub probed_tool_count: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketItem {
    pub label: String,
    pub detail: String,
    pub tokens: u64,
    pub cost_usd: f64,
    pub count: u64,
    pub session_id: Option<String>,
    pub agent: Option<AgentKind>,
    pub bucket: BucketKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BucketSummary {
    pub kind: BucketKind,
    pub tokens: u64,
    pub pct: f64,
    pub cost_usd: f64,
    pub item_count: usize,
    pub top_items: Vec<BucketItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileReadOffender {
    pub path: String,
    pub read_count: u64,
    pub first_read_tokens: u64,
    pub wasted_tokens: u64,
    pub cost_usd: f64,
    pub session_id: String,
    pub agent: AgentKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDumpOffender {
    pub tool_name: String,
    pub target: String,
    pub tokens: u64,
    pub cost_usd: f64,
    pub is_error: bool,
    pub session_id: String,
    pub agent: AgentKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZombieMcpEntry {
    pub name: String,
    pub config_path: PathBuf,
    pub config_format: ConfigFormat,
    pub project_key: Option<String>,
    #[serde(default)]
    pub project_scope: Option<String>,
    pub agent_scope: Option<AgentKind>,
    pub calls_observed: u64,
    pub is_zombie: bool,
    pub disabled: bool,
    pub eligible_turns: u64,
    pub schema_tokens_per_turn: u64,
    pub schema_source: SchemaEstimateSource,
    pub probed_tool_count: Option<usize>,
    pub wasted_tokens: u64,
    pub wasted_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyzedSession {
    pub id: String,
    pub agent: AgentKind,
    pub project: String,
    pub model: String,
    pub source_path: PathBuf,
    pub started_at: Option<DateTime<Utc>>,
    pub last_activity: Option<DateTime<Utc>>,
    pub turns: u64,
    pub total_tokens: u64,
    pub bloat_tokens: u64,
    pub waste_pct: f64,
    pub estimated_cost_usd: f64,
    pub provider_usage: ProviderUsage,
    pub buckets: Vec<BucketSummary>,
    pub repeated_files: Vec<FileReadOffender>,
    pub tool_dumps: Vec<ToolDumpOffender>,
    pub zombie_mcp_tokens: u64,
    pub active_files: Vec<String>,
    pub recent_prompts: Vec<String>,
    pub mcp_calls: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentBreakdown {
    pub agent: AgentKind,
    pub sessions: usize,
    pub turns: u64,
    pub total_tokens: u64,
    pub bloat_tokens: u64,
    pub cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisReport {
    pub generated_at: DateTime<Utc>,
    pub is_demo: bool,
    pub total_sessions: usize,
    pub total_turns: u64,
    pub total_tokens: u64,
    pub bloat_tokens: u64,
    pub waste_pct: f64,
    pub total_cost_usd: f64,
    pub provider_usage: ProviderUsage,
    pub skipped_lines: u64,
    pub buckets: Vec<BucketSummary>,
    pub agents: Vec<AgentBreakdown>,
    pub sessions: Vec<AnalyzedSession>,
    pub mcp_servers: Vec<ZombieMcpEntry>,
    pub top_offenders: Vec<BucketItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Tokens,
    Cost,
    WastePct,
    Recency,
}

impl SortKey {
    pub fn next(self) -> Self {
        match self {
            SortKey::Tokens => SortKey::Cost,
            SortKey::Cost => SortKey::WastePct,
            SortKey::WastePct => SortKey::Recency,
            SortKey::Recency => SortKey::Tokens,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Tokens => "tokens",
            SortKey::Cost => "cost",
            SortKey::WastePct => "waste%",
            SortKey::Recency => "recent",
        }
    }
}
