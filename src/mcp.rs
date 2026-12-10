use crate::model::{
    AgentKind, ConfigFormat, McpServerConfig, SchemaEstimateSource, ZombieMcpEntry,
};
use crate::parsers::normalize_mcp_name;
use crate::tokens::estimate_tokens;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Conservative fallback schema size (tokens/turn) for an unprobed, unrecognized MCP server.
pub const DEFAULT_MCP_SCHEMA_TOKENS: u64 = 3_200;

/// Known popular MCP server approximate `tools/list` schema token footprints.
/// Used only when `--probe-mcp` is not enabled; always labeled `catalog-est`.
const KNOWN_MCP_SCHEMAS: &[(&[&str], u64)] = &[
    (&["github", "server-github"], 14_500),
    (&["jira", "atlassian", "mcp-atlassian"], 13_000),
    (&["chrome_devtools", "chrome-devtools", "devtools"], 12_400),
    (&["playwright", "mcp-playwright"], 11_200),
    (&["supabase", "mcp-server-supabase"], 10_800),
    (&["linear", "linear-mcp"], 9_400),
    (&["stripe", "stripe-mcp"], 9_200),
    (&["notion", "notion-mcp"], 8_600),
    (&["slack", "server-slack"], 7_800),
    (&["figma", "figma-mcp"], 7_200),
    (&["sentry", "sentry-mcp"], 6_500),
    (&["puppeteer", "server-puppeteer"], 6_400),
    (&["docker", "docker-mcp"], 5_800),
    (&["kubernetes", "k8s", "kubectl"], 5_600),
    (&["cloudflare"], 5_400),
    (&["aws", "amazon"], 5_200),
    (&["gitlab"], 8_200),
    (&["datadog"], 6_000),
    (&["browserbase", "stagehand"], 6_200),
    (&["brave", "brave_search", "brave-search"], 3_600),
    (&["fetch", "web_fetch", "server-fetch"], 2_200),
    (&["filesystem", "server-filesystem", "fs"], 3_200),
    (&["postgres", "postgresql", "server-postgres"], 2_800),
    (&["sqlite", "server-sqlite"], 2_400),
    (&["memory", "server-memory", "knowledge_graph"], 2_900),
    (&["git", "server-git"], 3_400),
    (&["context7", "upstash"], 1_800),
    (&["sequential_thinking", "sequential-thinking"], 1_600),
    (&["exa", "exa_search"], 2_600),
    (&["firecrawl"], 4_200),
    (&["tavily"], 2_400),
];

/// Splits a string into lowercase alphanumeric word tokens so catalog aliases match on
/// clean token boundaries (`server-git` matches `git`, while `digital` or `prefs` do not).
fn tokenize_identifier(text: &str) -> Vec<String> {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn tokens_contain_seq(haystack: &[String], needle: &[String]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Estimates per-turn schema tokens for an MCP server from its name or command/args.
pub fn estimate_server_schema_tokens(
    name: &str,
    command: Option<&str>,
    args: &[String],
) -> (u64, SchemaEstimateSource) {
    let haystack_raw = format!(
        "{} {} {}",
        name,
        command.unwrap_or(""),
        args.join(" ")
    );
    let tokens = tokenize_identifier(&haystack_raw);

    for (aliases, schema_tokens) in KNOWN_MCP_SCHEMAS {
        for alias in *aliases {
            let alias_tokens = tokenize_identifier(alias);
            if tokens_contain_seq(&tokens, &alias_tokens) {
                return (*schema_tokens, SchemaEstimateSource::KnownCatalog);
            }
        }
    }

    (DEFAULT_MCP_SCHEMA_TOKENS, SchemaEstimateSource::DefaultHeuristic)
}

/// Discovers configured MCP servers across standard agent config locations (read-only).
pub fn discover_mcp_configs(workspace: &Path, home: Option<&Path>) -> Vec<McpServerConfig> {
    let mut configs = Vec::new();
    let mut seen: HashSet<(String, PathBuf, Option<String>)> = HashSet::new();

    // 1. Project-local `.mcp.json` (scoped to the workspace directory)
    let project_mcp = workspace.join(".mcp.json");
    if project_mcp.is_file() {
        let workspace_scope = Some(workspace.to_string_lossy().into_owned());
        parse_json_mcp_file(
            &project_mcp,
            None,
            ConfigFormat::JsonMcpServers,
            workspace_scope,
            &mut configs,
            &mut seen,
        );
    }

    if let Some(h) = home {
        // 2. `~/.claude.json` (global mcpServers + per-project mcpServers)
        let claude_json = h.join(".claude.json");
        if claude_json.is_file() {
            parse_claude_json(&claude_json, &mut configs, &mut seen);
        }

        // 3. `~/.claude/settings.json`
        let claude_settings = h.join(".claude").join("settings.json");
        if claude_settings.is_file() {
            parse_json_mcp_file(
                &claude_settings,
                Some(AgentKind::ClaudeCode),
                ConfigFormat::JsonMcpServers,
                None,
                &mut configs,
                &mut seen,
            );
        }

        // 4. `~/.codex/config.toml`
        let codex_toml = h.join(".codex").join("config.toml");
        if codex_toml.is_file() {
            parse_codex_toml(&codex_toml, &mut configs, &mut seen);
        }

        // 5. `~/.gemini/settings.json`
        let gemini_settings = h.join(".gemini").join("settings.json");
        if gemini_settings.is_file() {
            parse_json_mcp_file(
                &gemini_settings,
                Some(AgentKind::GeminiCli),
                ConfigFormat::JsonMcpServers,
                None,
                &mut configs,
                &mut seen,
            );
        }
    }

    configs
}

fn parse_json_mcp_file(
    path: &Path,
    agent_scope: Option<AgentKind>,
    format: ConfigFormat,
    project_scope: Option<String>,
    out: &mut Vec<McpServerConfig>,
    seen: &mut HashSet<(String, PathBuf, Option<String>)>,
) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    if let Some(servers) = val.get("mcpServers").and_then(|v| v.as_object()) {
        extract_json_servers(
            servers,
            path,
            agent_scope,
            format,
            None,
            project_scope,
            out,
            seen,
        );
    }
}

fn parse_claude_json(
    path: &Path,
    out: &mut Vec<McpServerConfig>,
    seen: &mut HashSet<(String, PathBuf, Option<String>)>,
) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };

    if let Some(servers) = val.get("mcpServers").and_then(|v| v.as_object()) {
        extract_json_servers(
            servers,
            path,
            Some(AgentKind::ClaudeCode),
            ConfigFormat::JsonMcpServers,
            None,
            None,
            out,
            seen,
        );
    }

    if let Some(projects) = val.get("projects").and_then(|v| v.as_object()) {
        for (proj_key, proj_val) in projects {
            if let Some(servers) = proj_val.get("mcpServers").and_then(|v| v.as_object()) {
                extract_json_servers(
                    servers,
                    path,
                    Some(AgentKind::ClaudeCode),
                    ConfigFormat::ClaudeJsonProject,
                    Some(proj_key.clone()),
                    Some(proj_key.clone()),
                    out,
                    seen,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn extract_json_servers(
    servers: &serde_json::Map<String, Value>,
    path: &Path,
    agent_scope: Option<AgentKind>,
    format: ConfigFormat,
    project_key: Option<String>,
    project_scope: Option<String>,
    out: &mut Vec<McpServerConfig>,
    seen: &mut HashSet<(String, PathBuf, Option<String>)>,
) {
    for (name, cfg) in servers {
        let key = (name.clone(), path.to_path_buf(), project_key.clone());
        if !seen.insert(key) {
            continue;
        }
        let command = cfg
            .get("command")
            .and_then(|v| v.as_str())
            .map(String::from);
        let args = cfg
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let url = cfg.get("url").and_then(|v| v.as_str()).map(String::from);
        let disabled = cfg
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || cfg
                .get("enabled")
                .and_then(|v| v.as_bool())
                .map(|e| !e)
                .unwrap_or(false);

        let (schema_tokens_per_turn, schema_source) =
            estimate_server_schema_tokens(name, command.as_deref(), &args);

        out.push(McpServerConfig {
            name: name.clone(),
            normalized_name: normalize_mcp_name(name),
            command,
            args,
            url,
            disabled,
            config_path: path.to_path_buf(),
            config_format: format,
            project_key: project_key.clone(),
            project_scope: project_scope.clone(),
            agent_scope,
            schema_tokens_per_turn,
            schema_source,
            probed_tool_count: None,
        });
    }
}

fn parse_codex_toml(
    path: &Path,
    out: &mut Vec<McpServerConfig>,
    seen: &mut HashSet<(String, PathBuf, Option<String>)>,
) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    let Ok(doc) = raw.parse::<toml::Value>() else {
        return;
    };
    let Some(servers) = doc.get("mcp_servers").and_then(|v| v.as_table()) else {
        return;
    };

    for (name, cfg) in servers {
        let key = (name.clone(), path.to_path_buf(), None);
        if !seen.insert(key) {
            continue;
        }
        let command = cfg
            .get("command")
            .and_then(|v| v.as_str())
            .map(String::from);
        let args = cfg
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let url = cfg.get("url").and_then(|v| v.as_str()).map(String::from);
        let disabled = cfg
            .get("enabled")
            .and_then(|v| v.as_bool())
            .map(|e| !e)
            .unwrap_or(false)
            || cfg
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

        let (schema_tokens_per_turn, schema_source) =
            estimate_server_schema_tokens(name, command.as_deref(), &args);

        out.push(McpServerConfig {
            name: name.clone(),
            normalized_name: normalize_mcp_name(name),
            command,
            args,
            url,
            disabled,
            config_path: path.to_path_buf(),
            config_format: ConfigFormat::CodexToml,
            project_key: None,
            project_scope: None,
            agent_scope: Some(AgentKind::CodexCli),
            schema_tokens_per_turn,
            schema_source,
            probed_tool_count: None,
        });
    }
}

/// Opt-in live stdio MCP `tools/list` probe with strict per-server timeout.
/// Only called when the user explicitly passes `--probe-mcp`.
pub fn probe_mcp_servers(servers: &mut [McpServerConfig], timeout: Duration) {
    for server in servers.iter_mut() {
        if server.disabled {
            continue;
        }
        let Some(cmd) = server.command.clone() else {
            continue;
        };
        if let Some((tokens, tool_count)) = probe_stdio_server(&cmd, &server.args, timeout) {
            server.schema_tokens_per_turn = tokens;
            server.schema_source = SchemaEstimateSource::Probed;
            server.probed_tool_count = Some(tool_count);
        }
    }
}

fn probe_stdio_server(cmd: &str, args: &[String], timeout: Duration) -> Option<(u64, usize)> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdin = child.stdin.take()?;
    let stdout = child.stdout.take()?;

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "ctxdu", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    let initialized_notif = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });

    let (tx, rx) = mpsc::channel::<Option<(u64, usize)>>();
    thread::spawn(move || {
        // Strict MCP lifecycle: send `initialize`, wait for id=1 response,
        // then send `notifications/initialized` + `tools/list` and wait for id=2.
        if writeln!(stdin, "{init_req}").is_err() || stdin.flush().is_err() {
            let _ = tx.send(None);
            return;
        }

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut initialized = false;

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if val.get("id").and_then(|v| v.as_i64()) == Some(1) {
                if val.get("error").is_some() {
                    let _ = tx.send(None);
                    return;
                }
                initialized = true;
                break;
            }
        }

        if !initialized {
            let _ = tx.send(None);
            return;
        }

        if writeln!(stdin, "{initialized_notif}").is_err()
            || writeln!(stdin, "{list_req}").is_err()
            || stdin.flush().is_err()
        {
            let _ = tx.send(None);
            return;
        }

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            if val.get("id").and_then(|v| v.as_i64()) == Some(2) {
                if let Some(tools) = val.pointer("/result/tools").and_then(|v| v.as_array()) {
                    let serialized = serde_json::to_string(tools).unwrap_or_default();
                    let tokens = estimate_tokens(&serialized)
                        .saturating_add((tools.len() as u64).saturating_mul(16));
                    let _ = tx.send(Some((tokens.max(1), tools.len())));
                    return;
                }
                let _ = tx.send(None);
                return;
            }
        }
        let _ = tx.send(None);
    });

    let result = rx.recv_timeout(timeout).ok().flatten();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[derive(Debug, Clone)]
pub struct PrunePlan {
    pub server_name: String,
    pub config_path: PathBuf,
    pub config_format: ConfigFormat,
    pub project_key: Option<String>,
    pub backup_path: PathBuf,
    pub wasted_tokens: u64,
    pub wasted_cost_usd: f64,
}

impl PrunePlan {
    pub fn from_zombie(entry: &ZombieMcpEntry) -> Self {
        let backup_path = next_backup_path(&entry.config_path);
        Self {
            server_name: entry.name.clone(),
            config_path: entry.config_path.clone(),
            config_format: entry.config_format,
            project_key: entry.project_key.clone(),
            backup_path,
            wasted_tokens: entry.wasted_tokens,
            wasted_cost_usd: entry.wasted_cost_usd,
        }
    }

    pub fn action_summary(&self) -> String {
        match self.config_format {
            ConfigFormat::CodexToml => format!(
                "Set [mcp_servers.{}].enabled = false in {} (backup: {})",
                self.server_name,
                self.config_path.display(),
                self.backup_path.display()
            ),
            ConfigFormat::JsonMcpServers => format!(
                "Remove '{}' from mcpServers in {} (backup: {})",
                self.server_name,
                self.config_path.display(),
                self.backup_path.display()
            ),
            ConfigFormat::ClaudeJsonProject => format!(
                "Remove '{}' from project mcpServers in {} (backup: {})",
                self.server_name,
                self.config_path.display(),
                self.backup_path.display()
            ),
        }
    }
}

fn next_backup_path(config_path: &Path) -> PathBuf {
    let fname = config_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config");
    let primary = config_path.with_file_name(format!("{fname}.bak"));
    if !primary.exists() {
        return primary;
    }
    let ts = chrono::Utc::now().format("%Y%m%d%H%M%S");
    let stamped = config_path.with_file_name(format!("{fname}.{ts}.bak"));
    if !stamped.exists() {
        return stamped;
    }
    for n in 1..1000u32 {
        let candidate = config_path.with_file_name(format!("{fname}.{ts}.{n}.bak"));
        if !candidate.exists() {
            return candidate;
        }
    }
    stamped
}

/// Applies or simulates disabling a Zombie MCP server in its config file.
/// Validates and prepares the edit first, creates a `.bak` backup, and writes atomically.
pub fn execute_prune_plan(plan: &PrunePlan, dry_run: bool) -> Result<String, String> {
    if dry_run {
        return Ok(format!("[dry-run] {}", plan.action_summary()));
    }
    if !plan.config_path.is_file() {
        return Err(format!(
            "config file not found: {}",
            plan.config_path.display()
        ));
    }

    let raw = fs::read_to_string(&plan.config_path)
        .map_err(|e| format!("failed to read {}: {e}", plan.config_path.display()))?;

    // 1. Compute and verify the edited content BEFORE writing backups or touching disk.
    let rendered = match plan.config_format {
        ConfigFormat::CodexToml => render_disabled_codex_toml(&raw, &plan.server_name, &plan.config_path)?,
        ConfigFormat::JsonMcpServers => {
            let mut doc: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse JSON {}: {e}", plan.config_path.display()))?;
            let servers = doc
                .get_mut("mcpServers")
                .and_then(|v| v.as_object_mut())
                .ok_or_else(|| {
                    format!("missing mcpServers object in {}", plan.config_path.display())
                })?;
            if servers.remove(&plan.server_name).is_none() {
                return Err(format!(
                    "server '{}' not found in mcpServers of {}",
                    plan.server_name,
                    plan.config_path.display()
                ));
            }
            let out = serde_json::to_string_pretty(&doc)
                .map_err(|e| format!("failed to serialize JSON: {e}"))?;
            let formatted = format!("{out}\n");
            serde_json::from_str::<Value>(&formatted)
                .map_err(|e| format!("JSON self-check failed: {e}"))?;
            formatted
        }
        ConfigFormat::ClaudeJsonProject => {
            let mut doc: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse JSON {}: {e}", plan.config_path.display()))?;
            let pkey = plan
                .project_key
                .as_deref()
                .ok_or_else(|| "missing project key for ~/.claude.json entry".to_string())?;
            let servers = doc
                .get_mut("projects")
                .and_then(|v| v.as_object_mut())
                .and_then(|p| p.get_mut(pkey))
                .and_then(|v| v.as_object_mut())
                .and_then(|p| p.get_mut("mcpServers"))
                .and_then(|v| v.as_object_mut())
                .ok_or_else(|| {
                    format!(
                        "missing projects.{pkey}.mcpServers in {}",
                        plan.config_path.display()
                    )
                })?;
            if servers.remove(&plan.server_name).is_none() {
                return Err(format!(
                    "server '{}' not found in project mcpServers",
                    plan.server_name
                ));
            }
            let out = serde_json::to_string_pretty(&doc)
                .map_err(|e| format!("failed to serialize JSON: {e}"))?;
            let formatted = format!("{out}\n");
            serde_json::from_str::<Value>(&formatted)
                .map_err(|e| format!("JSON self-check failed: {e}"))?;
            formatted
        }
    };

    // 2. Write unique `.bak` backup first before mutating original file.
    let backup_path = if plan.backup_path.exists() {
        next_backup_path(&plan.config_path)
    } else {
        plan.backup_path.clone()
    };
    fs::copy(&plan.config_path, &backup_path)
        .map_err(|e| format!("failed to write backup {}: {e}", backup_path.display()))?;

    // 3. Atomic write via sibling temp file + sync + rename.
    write_file_atomic(&plan.config_path, rendered.as_bytes(), &backup_path)?;

    let mut applied_plan = plan.clone();
    applied_plan.backup_path = backup_path;
    Ok(format!("[applied] {}", applied_plan.action_summary()))
}

fn write_file_atomic(target: &Path, bytes: &[u8], backup_path: &Path) -> Result<(), String> {
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("config");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = target.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to stage {}: {e}", tmp_path.display()));
    }

    #[cfg(not(windows))]
    {
        let _ = backup_path;
        if let Err(e) = fs::rename(&tmp_path, target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("failed to replace {}: {e}", target.display()));
        }
    }

    #[cfg(windows)]
    {
        if fs::rename(&tmp_path, target).is_err() {
            // Windows fs::rename fails when destination exists; remove destination and retry,
            // restoring from backup if the final rename fails.
            let _ = fs::remove_file(target);
            if let Err(e) = fs::rename(&tmp_path, target) {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::copy(backup_path, target);
                return Err(format!("failed to replace {}: {e}", target.display()));
            }
        }
    }

    Ok(())
}

/// Surgically sets `enabled = false` inside `[mcp_servers.<server_name>]` while preserving
/// comments, formatting, and section order in `~/.codex/config.toml`.
/// Re-parses the result with `toml::Value` to guarantee valid TOML before returning.
pub fn render_disabled_codex_toml(
    raw: &str,
    server_name: &str,
    config_path: &Path,
) -> Result<String, String> {
    let mut doc: toml::Value = raw
        .parse()
        .map_err(|e| format!("failed to parse TOML {}: {e}", config_path.display()))?;
    let exists = doc
        .get("mcp_servers")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get(server_name))
        .and_then(|v| v.as_table())
        .is_some();
    if !exists {
        return Err(format!(
            "server '{}' not found under [mcp_servers] in {}",
            server_name,
            config_path.display()
        ));
    }

    // Attempt comment- and format-preserving surgical edit first.
    if let Some(edited) = surgical_disable_toml_section(raw, server_name) {
        if verify_codex_server_disabled(&edited, server_name) {
            return Ok(edited);
        }
    }

    // Fallback for inline-table or dotted-key definitions: update AST and serialize.
    if let Some(table) = doc
        .get_mut("mcp_servers")
        .and_then(|v| v.as_table_mut())
        .and_then(|t| t.get_mut(server_name))
        .and_then(|v| v.as_table_mut())
    {
        table.insert("enabled".to_string(), toml::Value::Boolean(false));
    }
    let rendered = toml::to_string_pretty(&doc)
        .map_err(|e| format!("failed to serialize TOML: {e}"))?;
    if !verify_codex_server_disabled(&rendered, server_name) {
        return Err(format!(
            "TOML self-check failed after disabling '{}'",
            server_name
        ));
    }
    Ok(rendered)
}

fn verify_codex_server_disabled(toml_str: &str, server_name: &str) -> bool {
    let Ok(doc) = toml_str.parse::<toml::Value>() else {
        return false;
    };
    doc.get("mcp_servers")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get(server_name))
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("enabled"))
        .and_then(|v| v.as_bool())
        == Some(false)
}

fn surgical_disable_toml_section(raw: &str, server_name: &str) -> Option<String> {
    let line_ending = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let had_trailing_newline = raw.ends_with('\n');
    let mut lines: Vec<String> = raw.lines().map(String::from).collect();

    let mut target_header_idx: Option<usize> = None;
    let mut section_end_idx = lines.len();

    for (idx, line) in lines.iter().enumerate() {
        if let Some(keys) = parse_toml_table_header(line) {
            if target_header_idx.is_some() {
                section_end_idx = idx;
                break;
            }
            if keys.len() == 2 && keys[0] == "mcp_servers" && keys[1] == server_name {
                target_header_idx = Some(idx);
            }
        }
    }

    let start = target_header_idx?;

    // Check if an `enabled = ...` key already exists directly inside this section.
    for line in &mut lines[(start + 1)..section_end_idx] {
        if let Some(updated) = replace_enabled_assignment(line) {
            *line = updated;
            return Some(join_toml_lines(&lines, line_ending, had_trailing_newline));
        }
    }

    // Otherwise insert `enabled = false` after the last non-blank, non-comment line in this section.
    let mut insert_at = start + 1;
    let mut indent = String::new();
    for (offset, line) in lines[(start + 1)..section_end_idx].iter().enumerate() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            insert_at = start + 1 + offset + 1;
            if indent.is_empty() {
                indent = line
                    .chars()
                    .take_while(|c| *c == ' ' || *c == '\t')
                    .collect();
            }
        }
    }

    lines.insert(insert_at, format!("{indent}enabled = false"));
    Some(join_toml_lines(&lines, line_ending, had_trailing_newline))
}

fn join_toml_lines(lines: &[String], line_ending: &str, trailing_newline: bool) -> String {
    let mut out = lines.join(line_ending);
    if trailing_newline || !out.is_empty() {
        out.push_str(line_ending);
    }
    out
}

/// Parses a standard TOML `[a.b]` table header (ignoring `[[array]]` headers and comments).
fn parse_toml_table_header(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    // Find matching closing `]` outside quotes.
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut close_idx = None;
    for (i, ch) in trimmed.char_indices().skip(1) {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else if ch == '"' {
            in_double = true;
        } else if ch == '\'' {
            in_single = true;
        } else if ch == ']' {
            close_idx = Some(i);
            break;
        }
    }
    let end = close_idx?;
    let trailing = trimmed[end + 1..].trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return None;
    }
    let inner = &trimmed[1..end];
    parse_toml_dotted_keys(inner)
}

fn parse_toml_dotted_keys(input: &str) -> Option<Vec<String>> {
    let mut keys = Vec::new();
    let mut chars = input.chars().peekable();

    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek().copied() {
            None => break,
            Some('"') => {
                chars.next();
                let mut key = String::new();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        let esc = chars.next()?;
                        match esc {
                            '"' => key.push('"'),
                            '\\' => key.push('\\'),
                            'n' => key.push('\n'),
                            't' => key.push('\t'),
                            'r' => key.push('\r'),
                            other => key.push(other),
                        }
                    } else if c == '"' {
                        closed = true;
                        break;
                    } else {
                        key.push(c);
                    }
                }
                if !closed {
                    return None;
                }
                keys.push(key);
            }
            Some('\'') => {
                chars.next();
                let mut key = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '\'' {
                        closed = true;
                        break;
                    }
                    key.push(c);
                }
                if !closed {
                    return None;
                }
                keys.push(key);
            }
            Some(_) => {
                let mut key = String::new();
                while let Some(&c) = chars.peek() {
                    if c == '.' || c.is_whitespace() {
                        break;
                    }
                    key.push(c);
                    chars.next();
                }
                if key.is_empty() {
                    return None;
                }
                keys.push(key);
            }
        }

        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.peek().copied() {
            None => break,
            Some('.') => {
                chars.next();
            }
            Some(_) => return None,
        }
    }

    if keys.is_empty() {
        None
    } else {
        Some(keys)
    }
}

fn replace_enabled_assignment(line: &str) -> Option<String> {
    let indent: String = line
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let trimmed = line[indent.len()..].trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let (lhs, rhs) = trimmed.split_once('=')?;
    let lhs_key = lhs.trim().trim_matches('"').trim_matches('\'');
    if lhs_key != "enabled" {
        return None;
    }
    let comment = rhs
        .find('#')
        .map(|idx| format!(" {}", rhs[idx..].trim_end()))
        .unwrap_or_default();
    Some(format!("{indent}enabled = false{comment}"))
}
