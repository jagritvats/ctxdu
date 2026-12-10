use crate::analyzer::analyze;
use crate::model::{
    AgentKind, AnalysisReport, ConfigFormat, EventKind, McpServerConfig, ProviderUsage, RawEvent,
    RawSession, SchemaEstimateSource,
};
use chrono::{Duration, Utc};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Builds a rich, realistic, 100% synthetic dataset for `ctxdu demo`.
pub fn build_demo_report() -> AnalysisReport {
    let now = Utc::now();

    let s1 = RawSession {
        id: "claude-a1f8c2d0".to_string(),
        agent: AgentKind::ClaudeCode,
        project: "billing-api".to_string(),
        cwd: Some("/workspace/billing-api".to_string()),
        model: Some("claude-sonnet-4-20250514".to_string()),
        source_path: PathBuf::from("~/.claude/projects/billing-api/claude-a1f8c2d0.jsonl"),
        started_at: Some(now - Duration::hours(4)),
        last_activity: Some(now - Duration::hours(2)),
        turns: 24,
        provider_usage: ProviderUsage {
            input_tokens: 184_200,
            output_tokens: 28_600,
            cache_read_tokens: 612_000,
            cache_creation_tokens: 46_400,
        },
        mcp_calls: BTreeMap::from([("postgres".to_string(), 5)]),
        skipped_lines: 0,
        events: vec![
            ev_prompt("Fix idempotency key race condition in Stripe webhook handler", 420, now - Duration::hours(4)),
            ev_read("Cargo.lock", 14_800, now - Duration::hours(4)),
            ev_read("Cargo.lock", 14_800, now - Duration::hours(3)),
            ev_read("Cargo.lock", 14_800, now - Duration::hours(3)),
            ev_read("Cargo.lock", 14_800, now - Duration::hours(3)),
            ev_read("Cargo.lock", 14_800, now - Duration::hours(2)),
            ev_read("Cargo.lock", 14_800, now - Duration::hours(2)),
            ev_read("src/webhooks/stripe.rs", 3_600, now - Duration::hours(4)),
            ev_read("src/webhooks/stripe.rs", 3_600, now - Duration::hours(3)),
            ev_read("src/webhooks/stripe.rs", 3_600, now - Duration::hours(2)),
            ev_read("src/db/invoices.rs", 2_900, now - Duration::hours(3)),
            ev_tool("Bash", "git status -s", 85, false, now - Duration::hours(4)),
            ev_tool("Bash", "cargo test --workspace -- --nocapture", 48_600, true, now - Duration::hours(3)),
            ev_tool("Bash", "cargo test --workspace -- --nocapture", 44_200, false, now - Duration::hours(2)),
            ev_tool("Grep", "pattern: idempotency_key across workspace", 18_400, false, now - Duration::hours(3)),
            ev_tool("Bash", "cargo clippy --all-targets", 11_800, false, now - Duration::hours(2)),
            ev_edit("src/webhooks/stripe.rs", "Edit", 8_400, now - Duration::hours(2)),
            ev_edit("src/db/invoices.rs", "Edit", 5_650, now - Duration::hours(2)),
            ev_mcp("postgres", "query", 980, now - Duration::hours(3)),
            ev_assistant("Wrapped webhook ingestion in a SERIALIZABLE upsert with ON CONFLICT DO NOTHING.", 18_400, now - Duration::hours(2)),
            ev_prompt("Add regression test for duplicate webhook replay", 620, now - Duration::hours(2)),
            ev_assistant("Added replay test in tests/webhook_idempotency.rs and verified green.", 14_100, now - Duration::hours(2)),
        ],
    };

    let s2 = RawSession {
        id: "codex-99b4e102".to_string(),
        agent: AgentKind::CodexCli,
        project: "web-dashboard".to_string(),
        cwd: Some("/workspace/web-dashboard".to_string()),
        model: Some("gpt-5-codex".to_string()),
        source_path: PathBuf::from("~/.codex/sessions/2026/04/rollout-99b4e102.jsonl"),
        started_at: Some(now - Duration::hours(9)),
        last_activity: Some(now - Duration::hours(6)),
        turns: 18,
        provider_usage: ProviderUsage {
            input_tokens: 132_000,
            output_tokens: 19_400,
            cache_read_tokens: 348_000,
            cache_creation_tokens: 0,
        },
        mcp_calls: BTreeMap::from([("filesystem".to_string(), 7)]),
        skipped_lines: 0,
        events: vec![
            ev_prompt("Migrate table filters to URL search params and fix hydration warning", 310, now - Duration::hours(9)),
            ev_read("package-lock.json", 19_200, now - Duration::hours(9)),
            ev_read("package-lock.json", 19_200, now - Duration::hours(8)),
            ev_read("package-lock.json", 19_200, now - Duration::hours(7)),
            ev_read("package-lock.json", 19_200, now - Duration::hours(6)),
            ev_read("src/components/DataTable.tsx", 4_200, now - Duration::hours(8)),
            ev_read("src/components/DataTable.tsx", 4_200, now - Duration::hours(7)),
            ev_tool("shell", "git diff --stat", 110, false, now - Duration::hours(8)),
            ev_tool("shell", "npm run test -- --verbose", 39_500, true, now - Duration::hours(8)),
            ev_tool("shell", "npm run build", 26_100, false, now - Duration::hours(7)),
            ev_tool("shell", "npx tsc --noEmit", 9_400, true, now - Duration::hours(7)),
            ev_edit("src/components/DataTable.tsx", "apply_patch", 9_100, now - Duration::hours(7)),
            ev_mcp("filesystem", "list_directory", 640, now - Duration::hours(8)),
            ev_assistant("Synced filter state through useSearchParams and deferred client locale formatting.", 16_800, now - Duration::hours(6)),
        ],
    };

    let s3 = RawSession {
        id: "gemini-4c02d711".to_string(),
        agent: AgentKind::GeminiCli,
        project: "ml-eval-harness".to_string(),
        cwd: Some("/workspace/ml-eval-harness".to_string()),
        model: Some("gemini-2.5-pro".to_string()),
        source_path: PathBuf::from("~/.gemini/tmp/ml-eval/chats/session-4c02d711.json"),
        started_at: Some(now - Duration::days(1)),
        last_activity: Some(now - Duration::hours(18)),
        turns: 12,
        provider_usage: ProviderUsage {
            input_tokens: 76_400,
            output_tokens: 14_200,
            cache_read_tokens: 122_000,
            cache_creation_tokens: 0,
        },
        mcp_calls: BTreeMap::new(),
        skipped_lines: 0,
        events: vec![
            ev_prompt("Profile pytest fixture setup overhead in eval suite", 220, now - Duration::days(1)),
            ev_tool("run_shell_command", "pytest -vv --durations=0 tests/", 54_800, true, now - Duration::hours(22)),
            ev_read("tests/conftest.py", 2_800, now - Duration::hours(22)),
            ev_read("tests/conftest.py", 2_800, now - Duration::hours(20)),
            ev_read("tests/conftest.py", 2_800, now - Duration::hours(19)),
            ev_edit("tests/conftest.py", "write_file", 4_900, now - Duration::hours(19)),
            ev_assistant("Switched dataset loader fixture to session scope; suite dropped from 94s to 11s.", 12_200, now - Duration::hours(18)),
        ],
    };

    let s4 = RawSession {
        id: "opencode-7e31ab04".to_string(),
        agent: AgentKind::OpenCode,
        project: "cli-tools".to_string(),
        cwd: Some("/workspace/cli-tools".to_string()),
        model: Some("claude-sonnet-4".to_string()),
        source_path: PathBuf::from("~/.local/share/opencode/storage/session/7e31ab04.json"),
        started_at: Some(now - Duration::days(2)),
        last_activity: Some(now - Duration::days(2) + Duration::hours(1)),
        turns: 8,
        provider_usage: ProviderUsage {
            input_tokens: 41_200,
            output_tokens: 7_900,
            cache_read_tokens: 68_000,
            cache_creation_tokens: 0,
        },
        mcp_calls: BTreeMap::new(),
        skipped_lines: 0,
        events: vec![
            ev_prompt("Add --json output flag and snapshot tests", 180, now - Duration::days(2)),
            ev_read("src/cli.rs", 2_100, now - Duration::days(2)),
            ev_tool("bash", "cargo test -- --nocapture", 16_200, false, now - Duration::days(2)),
            ev_edit("src/cli.rs", "edit", 4_400, now - Duration::days(2)),
            ev_assistant("Implemented --json output and added integration tests.", 9_200, now - Duration::days(2)),
        ],
    };

    let mcp_configs = vec![
        McpServerConfig {
            name: "github".to_string(),
            normalized_name: "github".to_string(),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-github".to_string()],
            url: None,
            disabled: false,
            config_path: PathBuf::from("~/.claude.json"),
            config_format: ConfigFormat::JsonMcpServers,
            project_key: None,
            project_scope: None,
            agent_scope: Some(AgentKind::ClaudeCode),
            schema_tokens_per_turn: 14_500,
            schema_source: SchemaEstimateSource::KnownCatalog,
            probed_tool_count: None,
        },
        McpServerConfig {
            name: "playwright".to_string(),
            normalized_name: "playwright".to_string(),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@playwright/mcp@latest".to_string()],
            url: None,
            disabled: false,
            config_path: PathBuf::from(".mcp.json"),
            config_format: ConfigFormat::JsonMcpServers,
            project_key: None,
            project_scope: Some("/workspace/billing-api".to_string()),
            agent_scope: None,
            schema_tokens_per_turn: 11_200,
            schema_source: SchemaEstimateSource::KnownCatalog,
            probed_tool_count: None,
        },
        McpServerConfig {
            name: "sentry".to_string(),
            normalized_name: "sentry".to_string(),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@sentry/mcp-server".to_string()],
            url: None,
            disabled: false,
            config_path: PathBuf::from("~/.codex/config.toml"),
            config_format: ConfigFormat::CodexToml,
            project_key: None,
            project_scope: None,
            agent_scope: Some(AgentKind::CodexCli),
            schema_tokens_per_turn: 6_500,
            schema_source: SchemaEstimateSource::KnownCatalog,
            probed_tool_count: None,
        },
        McpServerConfig {
            name: "postgres".to_string(),
            normalized_name: "postgres".to_string(),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-postgres".to_string()],
            url: None,
            disabled: false,
            config_path: PathBuf::from("~/.claude.json"),
            config_format: ConfigFormat::JsonMcpServers,
            project_key: None,
            project_scope: None,
            agent_scope: Some(AgentKind::ClaudeCode),
            schema_tokens_per_turn: 2_800,
            schema_source: SchemaEstimateSource::KnownCatalog,
            probed_tool_count: None,
        },
        McpServerConfig {
            name: "filesystem".to_string(),
            normalized_name: "filesystem".to_string(),
            command: Some("npx".to_string()),
            args: vec!["-y".to_string(), "@modelcontextprotocol/server-filesystem".to_string()],
            url: None,
            disabled: false,
            config_path: PathBuf::from("~/.codex/config.toml"),
            config_format: ConfigFormat::CodexToml,
            project_key: None,
            project_scope: None,
            agent_scope: Some(AgentKind::CodexCli),
            schema_tokens_per_turn: 3_200,
            schema_source: SchemaEstimateSource::KnownCatalog,
            probed_tool_count: None,
        },
    ];

    analyze(&[s1, s2, s3, s4], &mcp_configs, true)
}

fn ev_prompt(preview: &str, tokens: u64, ts: chrono::DateTime<Utc>) -> RawEvent {
    RawEvent {
        kind: EventKind::UserPrompt {
            preview: preview.to_string(),
        },
        tokens,
        timestamp: Some(ts),
    }
}

fn ev_assistant(preview: &str, tokens: u64, ts: chrono::DateTime<Utc>) -> RawEvent {
    RawEvent {
        kind: EventKind::AssistantText {
            preview: preview.to_string(),
        },
        tokens,
        timestamp: Some(ts),
    }
}

fn ev_read(path: &str, tokens: u64, ts: chrono::DateTime<Utc>) -> RawEvent {
    RawEvent {
        kind: EventKind::FileRead {
            path: path.to_string(),
            tool_name: "Read".to_string(),
        },
        tokens,
        timestamp: Some(ts),
    }
}

fn ev_edit(path: &str, tool_name: &str, tokens: u64, ts: chrono::DateTime<Utc>) -> RawEvent {
    RawEvent {
        kind: EventKind::FileEdit {
            path: path.to_string(),
            tool_name: tool_name.to_string(),
        },
        tokens,
        timestamp: Some(ts),
    }
}

fn ev_tool(
    tool_name: &str,
    cmd: &str,
    tokens: u64,
    is_error: bool,
    ts: chrono::DateTime<Utc>,
) -> RawEvent {
    RawEvent {
        kind: EventKind::ToolOutput {
            tool_name: tool_name.to_string(),
            command_or_target: cmd.to_string(),
            mcp_server: None,
            is_error,
        },
        tokens,
        timestamp: Some(ts),
    }
}

fn ev_mcp(server: &str, tool: &str, tokens: u64, ts: chrono::DateTime<Utc>) -> RawEvent {
    RawEvent {
        kind: EventKind::McpToolCall {
            server: server.to_string(),
            tool: tool.to_string(),
        },
        tokens,
        timestamp: Some(ts),
    }
}
