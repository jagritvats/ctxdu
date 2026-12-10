pub mod claude;
pub mod codex;
pub mod gemini;
pub mod opencode;

use crate::model::{AgentKind, RawSession};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration as StdDuration, SystemTime};

/// Pre-filters candidate log files by mtime (`since_days`) and sorts newest first,
/// optionally truncating to `limit` before reading file contents.
pub fn filter_and_sort_files(
    mut files: Vec<PathBuf>,
    since_days: Option<u64>,
    limit: Option<usize>,
) -> Vec<PathBuf> {
    if let Some(days) = since_days {
        let cutoff = SystemTime::now().checked_sub(StdDuration::from_secs(
            days.saturating_add(1).saturating_mul(86_400),
        ));
        if let Some(cut) = cutoff {
            files.retain(|p| {
                p.metadata()
                    .and_then(|m| m.modified())
                    .map(|mt| mt >= cut)
                    .unwrap_or(true)
            });
        }
    }

    if limit.is_some() {
        let mut with_mtime: Vec<(SystemTime, PathBuf)> = files
            .into_iter()
            .map(|p| {
                let mt = p
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                (mt, p)
            })
            .collect();
        with_mtime.sort_by_key(|(mt, _)| std::cmp::Reverse(*mt));
        if let Some(lim) = limit {
            with_mtime.truncate(lim);
        }
        return with_mtime.into_iter().map(|(_, p)| p).collect();
    }

    files
}

#[derive(Debug, Clone, Default)]
pub struct ScanConfig {
    pub home_dir: Option<PathBuf>,
    pub workspace_dir: Option<PathBuf>,
    pub claude_dir: Option<PathBuf>,
    pub codex_dir: Option<PathBuf>,
    pub opencode_dir: Option<PathBuf>,
    pub gemini_dir: Option<PathBuf>,
    pub agents: Option<Vec<AgentKind>>,
    pub since_days: Option<u64>,
    pub limit_sessions: Option<usize>,
}

impl ScanConfig {
    pub fn resolved_home(&self) -> Option<PathBuf> {
        self.home_dir.clone().or_else(default_home_dir)
    }

    pub fn resolved_workspace(&self) -> PathBuf {
        self.workspace_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub fn includes_agent(&self, agent: AgentKind) -> bool {
        match &self.agents {
            None => true,
            Some(list) if list.is_empty() => true,
            Some(list) => list.contains(&agent),
        }
    }
}

pub fn default_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Discovers and parses sessions across all enabled coding agents.
/// Missing directories and unreadable/malformed lines are skipped cleanly without panicking.
pub fn scan_all_sessions(config: &ScanConfig) -> Vec<RawSession> {
    let home = config.resolved_home();
    let mut sessions = Vec::new();

    if config.includes_agent(AgentKind::ClaudeCode) {
        let dir = config
            .claude_dir
            .clone()
            .or_else(|| home.as_ref().map(|h| h.join(".claude").join("projects")));
        if let Some(d) = dir {
            sessions.extend(claude::scan_dir_filtered(
                &d,
                config.since_days,
                config.limit_sessions,
            ));
        }
    }

    if config.includes_agent(AgentKind::CodexCli) {
        let dir = config
            .codex_dir
            .clone()
            .or_else(|| home.as_ref().map(|h| h.join(".codex").join("sessions")));
        if let Some(d) = dir {
            sessions.extend(codex::scan_dir_filtered(
                &d,
                config.since_days,
                config.limit_sessions,
            ));
        }
    }

    if config.includes_agent(AgentKind::OpenCode) {
        let mut dirs = Vec::new();
        if let Some(custom) = &config.opencode_dir {
            dirs.push(custom.clone());
        } else if let Some(h) = &home {
            dirs.push(h.join(".local").join("share").join("opencode"));
            if config.home_dir.is_none() {
                if let Ok(appdata) = std::env::var("APPDATA") {
                    dirs.push(PathBuf::from(appdata).join("opencode"));
                }
            }
        }
        for d in dirs {
            sessions.extend(opencode::scan_dir(&d));
        }
    }

    if config.includes_agent(AgentKind::GeminiCli) {
        let dir = config
            .gemini_dir
            .clone()
            .or_else(|| home.as_ref().map(|h| h.join(".gemini")));
        if let Some(d) = dir {
            sessions.extend(gemini::scan_dir(&d));
        }
    }

    // Apply optional recency filter.
    if let Some(days) = config.since_days {
        let cutoff = Utc::now() - Duration::days(days as i64);
        sessions.retain(|s| {
            s.last_activity
                .or(s.started_at)
                .map(|ts| ts >= cutoff)
                .unwrap_or(true)
        });
    }

    // Sort newest first by default before applying limit.
    sessions.sort_by(|a, b| {
        b.last_activity
            .or(b.started_at)
            .cmp(&a.last_activity.or(a.started_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    if let Some(limit) = config.limit_sessions {
        sessions.truncate(limit);
    }

    sessions
}

/// Normalizes an MCP server name for case/separator-insensitive matching.
pub fn normalize_mcp_name(name: &str) -> String {
    name.trim()
        .to_ascii_lowercase()
        .replace(['-', ' ', '.'], "_")
}

/// Extracts `(server_name, tool_name)` from MCP-prefixed tool names such as:
/// - `mcp__github__list_issues`
/// - `mcp__brave-search__web_search`
/// - `mcp__context7__get-library-docs`
pub fn parse_mcp_tool_name(tool_name: &str) -> Option<(String, String)> {
    let trimmed = tool_name.trim();
    if let Some(rest) = trimmed.strip_prefix("mcp__") {
        if let Some((server, tool)) = rest.split_once("__") {
            if !server.is_empty() && !tool.is_empty() {
                return Some((server.to_string(), tool.to_string()));
            }
        }
    }
    None
}

/// Normalizes a file path for consistent repeated-read detection across OS separators.
pub fn normalize_file_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    let replaced = trimmed.replace('\\', "/");
    let stripped = replaced.strip_prefix("./").unwrap_or(&replaced);
    // Collapse redundant slashes while preserving UNC or drive prefixes cleanly.
    let mut out = String::with_capacity(stripped.len());
    let mut prev_slash = false;
    for ch in stripped.chars() {
        if ch == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(ch);
            prev_slash = false;
        }
    }
    out
}

/// Normalizes a directory path for project/workspace scope matching.
pub fn normalize_scope_path(raw: &str) -> String {
    let mut norm = normalize_file_path(raw);
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    if cfg!(windows) || is_windows_drive_path(&norm) {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

fn is_windows_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Checks whether a session's `cwd` falls inside a project/workspace scope directory.
pub fn session_matches_project_scope(session_cwd: Option<&str>, scope_path: &str) -> bool {
    let Some(cwd) = session_cwd else {
        return false;
    };
    let norm_cwd = normalize_scope_path(cwd);
    let norm_scope = normalize_scope_path(scope_path);
    if norm_cwd.is_empty() || norm_scope.is_empty() {
        return false;
    }
    if norm_cwd == norm_scope {
        return true;
    }
    if norm_scope == "/" {
        return norm_cwd.starts_with('/');
    }
    norm_cwd
        .strip_prefix(&norm_scope)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Returns a display-friendly path (shortened to last 3 segments so private prefixes stay tidy).
pub fn display_file_path(normalized: &str) -> String {
    let parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 3 {
        normalized.to_string()
    } else {
        parts[parts.len() - 3..].join("/")
    }
}

/// Extracts a concise single-line preview safely bounded by Unicode characters.
pub fn short_preview(text: &str, max_chars: usize) -> String {
    let collapsed: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut iter = collapsed.chars();
    let taken: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{taken}...")
    } else {
        taken
    }
}

/// Parses an RFC3339 timestamp string or Unix epoch seconds/milliseconds into UTC.
pub fn parse_timestamp(val: Option<&Value>) -> Option<DateTime<Utc>> {
    let v = val?;
    if let Some(s) = v.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return Some(dt.with_timezone(&Utc));
        }
        if let Ok(ts) = s.parse::<i64>() {
            return timestamp_from_i64(ts);
        }
    } else if let Some(n) = v.as_i64() {
        return timestamp_from_i64(n);
    } else if let Some(f) = v.as_f64() {
        return timestamp_from_i64(f as i64);
    }
    None
}

fn timestamp_from_i64(ts: i64) -> Option<DateTime<Utc>> {
    if ts > 1_000_000_000_000 {
        Utc.timestamp_millis_opt(ts).single()
    } else if ts > 1_000_000_000 {
        Utc.timestamp_opt(ts, 0).single()
    } else {
        None
    }
}

/// Derives a concise project label from a working directory or transcript path.
pub fn derive_project_name(cwd: Option<&str>, source_path: &Path) -> String {
    if let Some(c) = cwd {
        let norm = normalize_file_path(c);
        if let Some(last) = norm.split('/').rfind(|s| !s.is_empty()) {
            return last.to_string();
        }
    }
    source_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Checks if a tool name represents a file-reading tool across coding agents.
pub fn is_file_read_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "read" | "read_file" | "view_file" | "file_read" | "open_file" | "readfile"
    )
}

/// Checks if a tool name represents a file-editing/writing tool.
pub fn is_file_edit_tool(tool_name: &str) -> bool {
    matches!(
        tool_name.to_ascii_lowercase().as_str(),
        "edit"
            | "multiedit"
            | "write"
            | "write_file"
            | "edit_file"
            | "apply_patch"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "write_to_file"
            | "notebookedit"
    )
}

/// Best-effort detection of simple read-only shell commands like `cat Cargo.lock` or `Get-Content src/main.rs`.
pub fn extract_shell_read_path(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    // Skip piped/chained commands since those are usually filtered transforms, not raw file dumps.
    if trimmed.contains('|') || trimmed.contains("&&") || trimmed.contains(';') || trimmed.contains('>') {
        return None;
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let bin = tokens[0].to_ascii_lowercase();
    let candidate = match bin.as_str() {
        "cat" | "bat" | "type" | "get-content" | "gc" | "nl" => {
            tokens.iter().skip(1).find(|t| !t.starts_with('-')).copied()
        }
        "head" | "tail" => {
            // Skip flags and optional numeric arg after -n
            let mut skip_next = false;
            let mut found = None;
            for &t in &tokens[1..] {
                if skip_next {
                    skip_next = false;
                    continue;
                }
                if t == "-n" || t == "-c" {
                    skip_next = true;
                    continue;
                }
                if t.starts_with('-') {
                    continue;
                }
                found = Some(t);
                break;
            }
            found
        }
        "sed" => {
            // Match `sed -n '1,200p' file`
            if tokens.len() >= 4 && tokens[1] == "-n" {
                tokens.last().copied().filter(|t| !t.starts_with('-'))
            } else {
                None
            }
        }
        _ => None,
    }?;

    if candidate.contains('/') || candidate.contains('\\') || candidate.contains('.') {
        Some(normalize_file_path(candidate))
    } else {
        None
    }
}

/// Extracts a target path or command preview from a tool's JSON input object.
pub fn extract_tool_target(tool_name: &str, input: &Value) -> String {
    if let Some(obj) = input.as_object() {
        for key in &[
            "file_path",
            "path",
            "Path",
            "TargetFile",
            "command",
            "cmd",
            "CommandLine",
            "pattern",
            "query",
            "url",
        ] {
            if let Some(val) = obj.get(*key).and_then(|v| v.as_str()) {
                if !val.trim().is_empty() {
                    return short_preview(val, 96);
                }
            }
        }
        // Handle `command: ["bash", "-lc", "..."]` array format (Codex shell tool)
        if let Some(arr) = obj.get("command").and_then(|v| v.as_array()) {
            let parts: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
            if !parts.is_empty() {
                if parts.len() >= 3 && (parts[1] == "-lc" || parts[1] == "-c") {
                    return short_preview(parts[2], 96);
                }
                return short_preview(&parts.join(" "), 96);
            }
        }
    } else if let Some(s) = input.as_str() {
        if !s.trim().is_empty() {
            return short_preview(s, 96);
        }
    }
    tool_name.to_string()
}

/// Extracts raw file path from a file-read/edit tool's JSON input object.
pub fn extract_file_path_arg(input: &Value) -> Option<String> {
    let obj = input.as_object()?;
    for key in &["file_path", "path", "Path", "TargetFile", "AbsolutePath", "notebook_path"] {
        if let Some(s) = obj.get(*key).and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                return Some(normalize_file_path(s));
            }
        }
    }
    None
}
