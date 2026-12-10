use crate::model::{AgentKind, EventKind, ProviderUsage, RawEvent, RawSession};
use crate::parsers::{
    derive_project_name, extract_file_path_arg, extract_shell_read_path, extract_tool_target,
    filter_and_sort_files, is_file_edit_tool, is_file_read_tool, parse_mcp_tool_name,
    parse_timestamp, short_preview,
};
use crate::tokens::estimate_block_tokens;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
struct PendingCodexCall {
    tool_name: String,
    target: String,
    file_path: Option<String>,
    mcp_server: Option<String>,
}

/// Scans `~/.codex/sessions/**/*.jsonl` for OpenAI Codex CLI session logs.
pub fn scan_dir(root: &Path) -> Vec<RawSession> {
    scan_dir_filtered(root, None, None)
}

/// Scans Codex CLI session logs with optional pre-parse mtime and session limit filtering.
pub fn scan_dir_filtered(
    root: &Path,
    since_days: Option<u64>,
    limit: Option<usize>,
) -> Vec<RawSession> {
    if !root.exists() {
        return Vec::new();
    }

    let files: Vec<_> = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();

    let selected = filter_and_sort_files(files, since_days, limit);
    selected.iter().filter_map(|p| parse_file(p)).collect()
}

/// Parses a single OpenAI Codex CLI JSONL session file.
pub fn parse_file(path: &Path) -> Option<RawSession> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);

    let fallback_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("codex-session")
        .to_string();

    let mut session_id = fallback_id;
    let mut cwd: Option<String> = None;
    let mut model: Option<String> = None;
    let mut started_at = None;
    let mut last_activity = None;
    let mut turns: u64 = 0;
    let mut in_tool_call_batch = false;
    let mut provider_usage = ProviderUsage::default();
    let mut saw_cumulative_usage = false;
    let mut events = Vec::new();
    let mut mcp_calls: BTreeMap<String, u64> = BTreeMap::new();
    let mut pending_calls: HashMap<String, PendingCodexCall> = HashMap::new();
    let mut skipped_lines: u64 = 0;

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            skipped_lines += 1;
            continue;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            skipped_lines += 1;
            continue;
        };

        let ts = parse_timestamp(val.get("timestamp"));
        if let Some(t) = ts {
            started_at = Some(started_at.map_or(t, |cur: chrono::DateTime<chrono::Utc>| cur.min(t)));
            last_activity = Some(last_activity.map_or(t, |cur: chrono::DateTime<chrono::Utc>| cur.max(t)));
        }

        let top_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = val.get("payload").unwrap_or(&val);

        match top_type {
            "session_meta" => {
                if let Some(id) = payload.get("id").and_then(|v| v.as_str()) {
                    if !id.is_empty() {
                        session_id = id.to_string();
                    }
                }
                if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
                    if !c.is_empty() {
                        cwd = Some(c.to_string());
                    }
                }
                if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                    if !m.is_empty() {
                        model = Some(m.to_string());
                    }
                }
            }
            "turn_context" => {
                if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
                    if !c.is_empty() {
                        cwd = Some(c.to_string());
                    }
                }
                if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                    if !m.is_empty() {
                        model = Some(m.to_string());
                    }
                }
            }
            "event_msg" => {
                let ev_type = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if ev_type == "token_count" {
                    if let Some(info) = payload.get("info").and_then(|v| v.as_object()) {
                        if let Some(total) =
                            info.get("total_token_usage").and_then(|v| v.as_object())
                        {
                            // Codex emits running cumulative totals; take the max/latest snapshot.
                            let snap = parse_codex_usage(total);
                            if snap.total() >= provider_usage.total() {
                                provider_usage = snap;
                            }
                            saw_cumulative_usage = true;
                        } else if !saw_cumulative_usage {
                            if let Some(last) =
                                info.get("last_token_usage").and_then(|v| v.as_object())
                            {
                                provider_usage.add_assign(&parse_codex_usage(last));
                            }
                        }
                    }
                }
            }
            "response_item" => {
                process_response_item(
                    payload,
                    ts,
                    &mut turns,
                    &mut in_tool_call_batch,
                    &mut events,
                    &mut mcp_calls,
                    &mut pending_calls,
                );
            }
            // Handle flat Codex rollout formats where item types appear at top level.
            "message"
            | "function_call"
            | "function_call_output"
            | "custom_tool_call"
            | "custom_tool_call_output"
            | "reasoning" => {
                process_response_item(
                    &val,
                    ts,
                    &mut turns,
                    &mut in_tool_call_batch,
                    &mut events,
                    &mut mcp_calls,
                    &mut pending_calls,
                );
            }
            _ => {}
        }
    }

    if events.is_empty() && !provider_usage.is_nonzero() {
        return None;
    }
    if turns == 0 && !events.is_empty() {
        turns = 1;
    }

    let project = derive_project_name(cwd.as_deref(), path);

    Some(RawSession {
        id: session_id,
        agent: AgentKind::CodexCli,
        project,
        cwd,
        model,
        source_path: path.to_path_buf(),
        started_at,
        last_activity,
        turns,
        provider_usage,
        events,
        mcp_calls,
        skipped_lines,
    })
}

fn parse_codex_usage(map: &serde_json::Map<String, Value>) -> ProviderUsage {
    let input_raw = map.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let cached = map
        .get("cached_input_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output = map
        .get("output_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let reasoning = map
        .get("reasoning_output_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    ProviderUsage {
        // OpenAI reports cached_input_tokens as a subset of input_tokens.
        input_tokens: input_raw.saturating_sub(cached),
        output_tokens: output.saturating_add(reasoning),
        cache_read_tokens: cached,
        cache_creation_tokens: 0,
    }
}

fn process_response_item(
    item: &Value,
    ts: Option<chrono::DateTime<chrono::Utc>>,
    turns: &mut u64,
    in_tool_call_batch: &mut bool,
    events: &mut Vec<RawEvent>,
    mcp_calls: &mut BTreeMap<String, u64>,
    pending_calls: &mut HashMap<String, PendingCodexCall>,
) {
    let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match item_type {
        "message" => {
            *in_tool_call_batch = false;
            let role = item.get("role").and_then(|v| v.as_str()).unwrap_or("");
            if role == "developer" || role == "system" {
                return;
            }
            if role == "assistant" {
                *turns += 1;
            }
            let text = extract_message_content(item.get("content"));
            let tokens = estimate_block_tokens(&text, 8);
            if tokens == 0 {
                return;
            }
            if role == "user" {
                events.push(RawEvent {
                    kind: EventKind::UserPrompt {
                        preview: short_preview(&text, 120),
                    },
                    tokens,
                    timestamp: ts,
                });
            } else if role == "assistant" {
                events.push(RawEvent {
                    kind: EventKind::AssistantText {
                        preview: short_preview(&text, 120),
                    },
                    tokens,
                    timestamp: ts,
                });
            }
        }
        "reasoning" => {
            let mut combined = String::new();
            if let Some(arr) = item.get("summary").and_then(|v| v.as_array()) {
                for s in arr {
                    if let Some(t) = s.get("text").and_then(|v| v.as_str()) {
                        if !combined.is_empty() {
                            combined.push(' ');
                        }
                        combined.push_str(t);
                    }
                }
            }
            let tokens = estimate_block_tokens(&combined, 6);
            if tokens > 0 {
                events.push(RawEvent {
                    kind: EventKind::AssistantText {
                        preview: format!("[reasoning] {}", short_preview(&combined, 96)),
                    },
                    tokens,
                    timestamp: ts,
                });
            }
        }
        "function_call" | "custom_tool_call" => {
            // Parallel tool calls emitted in the same LLM response belong to one turn.
            if !*in_tool_call_batch {
                *turns += 1;
                *in_tool_call_batch = true;
            }
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let raw_args = item
                .get("arguments")
                .or_else(|| item.get("input"))
                .cloned()
                .unwrap_or(Value::Null);

            let parsed_args = match &raw_args {
                Value::String(s) => serde_json::from_str::<Value>(s).unwrap_or(Value::String(s.clone())),
                other => other.clone(),
            };
            let args_str = match &raw_args {
                Value::String(s) => s.clone(),
                other => serde_json::to_string(other).unwrap_or_default(),
            };
            let call_tokens = estimate_block_tokens(&args_str, 14);
            let target = extract_tool_target(&name, &parsed_args);

            let mut file_path = if is_file_read_tool(&name) || is_file_edit_tool(&name) {
                extract_file_path_arg(&parsed_args)
            } else {
                None
            };

            if file_path.is_none()
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "shell" | "shell_command" | "exec_command" | "bash"
                )
            {
                file_path = extract_shell_read_path(&target);
            }

            let mcp_info = parse_mcp_tool_name(&name);
            let mcp_server = mcp_info.as_ref().map(|(s, _)| s.clone());

            if let Some((server, tool)) = mcp_info {
                *mcp_calls.entry(server.clone()).or_insert(0) += 1;
                events.push(RawEvent {
                    kind: EventKind::McpToolCall { server, tool },
                    tokens: call_tokens,
                    timestamp: ts,
                });
            } else if is_file_edit_tool(&name) {
                events.push(RawEvent {
                    kind: EventKind::FileEdit {
                        path: file_path.clone().unwrap_or_else(|| target.clone()),
                        tool_name: name.clone(),
                    },
                    tokens: call_tokens,
                    timestamp: ts,
                });
            } else if call_tokens > 0 {
                events.push(RawEvent {
                    kind: EventKind::AssistantText {
                        preview: format!("{name}({target})"),
                    },
                    tokens: call_tokens,
                    timestamp: ts,
                });
            }

            if !call_id.is_empty() {
                pending_calls.insert(
                    call_id,
                    PendingCodexCall {
                        tool_name: name,
                        target,
                        file_path,
                        mcp_server,
                    },
                );
            }
        }
        "function_call_output" | "custom_tool_call_output" => {
            *in_tool_call_batch = false;
            let call_id = item
                .get("call_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let output_text = match item.get("output") {
                Some(Value::String(s)) => s.clone(),
                Some(other) if !other.is_null() => serde_json::to_string(other).unwrap_or_default(),
                _ => String::new(),
            };
            let tokens = estimate_block_tokens(&output_text, 12);
            if tokens == 0 {
                return;
            }
            let is_error = output_text.contains("Exit code: 1")
                || output_text.contains("exit_code\":1")
                || output_text.starts_with("Error:");

            if let Some(pending) = pending_calls.get(call_id).cloned() {
                if is_file_read_tool(&pending.tool_name)
                    || (pending.file_path.is_some()
                        && !is_file_edit_tool(&pending.tool_name)
                        && !is_error)
                {
                    events.push(RawEvent {
                        kind: EventKind::FileRead {
                            path: pending.file_path.unwrap_or(pending.target),
                            tool_name: pending.tool_name,
                        },
                        tokens,
                        timestamp: ts,
                    });
                } else if is_file_edit_tool(&pending.tool_name) && tokens < 180 && !is_error {
                    events.push(RawEvent {
                        kind: EventKind::FileEdit {
                            path: pending.file_path.unwrap_or(pending.target),
                            tool_name: pending.tool_name,
                        },
                        tokens,
                        timestamp: ts,
                    });
                } else {
                    events.push(RawEvent {
                        kind: EventKind::ToolOutput {
                            tool_name: pending.tool_name,
                            command_or_target: pending.target,
                            mcp_server: pending.mcp_server,
                            is_error,
                        },
                        tokens,
                        timestamp: ts,
                    });
                }
            } else {
                events.push(RawEvent {
                    kind: EventKind::ToolOutput {
                        tool_name: "tool_output".to_string(),
                        command_or_target: short_preview(&output_text, 64),
                        mcp_server: None,
                        is_error,
                    },
                    tokens,
                    timestamp: ts,
                });
            }
        }
        _ => {}
    }
}

fn extract_message_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => {
            let mut out = String::new();
            for item in items {
                if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(t);
                }
            }
            out
        }
        _ => String::new(),
    }
}
