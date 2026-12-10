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
struct PendingToolUse {
    tool_name: String,
    target: String,
    file_path: Option<String>,
    mcp_server: Option<String>,
}

/// Scans `~/.claude/projects/**/*.jsonl` (or any custom directory) for Claude Code transcripts.
pub fn scan_dir(root: &Path) -> Vec<RawSession> {
    scan_dir_filtered(root, None, None)
}

/// Scans Claude Code transcripts with optional pre-parse mtime and session limit filtering.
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

/// Parses a single Claude Code JSONL transcript file.
pub fn parse_file(path: &Path) -> Option<RawSession> {
    let file = File::open(path).ok()?;
    let reader = BufReader::new(file);

    let fallback_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("claude-session")
        .to_string();

    let mut session_id = fallback_id;
    let mut cwd: Option<String> = None;
    let mut model: Option<String> = None;
    let mut started_at = None;
    let mut last_activity = None;
    let mut turns: u64 = 0;
    let mut provider_usage = ProviderUsage::default();
    let mut events = Vec::new();
    let mut mcp_calls: BTreeMap<String, u64> = BTreeMap::new();
    let mut pending_tools: HashMap<String, PendingToolUse> = HashMap::new();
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

        if let Some(sid) = val.get("sessionId").and_then(|v| v.as_str()) {
            if !sid.is_empty() {
                session_id = sid.to_string();
            }
        }
        if cwd.is_none() {
            if let Some(c) = val.get("cwd").and_then(|v| v.as_str()) {
                if !c.is_empty() {
                    cwd = Some(c.to_string());
                }
            }
        }

        let ts = parse_timestamp(val.get("timestamp"));
        if let Some(t) = ts {
            started_at = Some(started_at.map_or(t, |cur: chrono::DateTime<chrono::Utc>| cur.min(t)));
            last_activity = Some(last_activity.map_or(t, |cur: chrono::DateTime<chrono::Utc>| cur.max(t)));
        }

        let entry_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let Some(message) = val.get("message") else {
            continue;
        };

        if let Some(m) = message.get("model").and_then(|v| v.as_str()) {
            if !m.is_empty() && m != "<synthetic>" {
                model = Some(m.to_string());
            }
        }

        // Exact provider-reported usage on assistant turns
        if let Some(usage) = message.get("usage").and_then(|v| v.as_object()) {
            let turn_usage = ProviderUsage {
                input_tokens: usage
                    .get("input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                output_tokens: usage
                    .get("output_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                cache_read_tokens: usage
                    .get("cache_read_input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
                cache_creation_tokens: usage
                    .get("cache_creation_input_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0),
            };
            provider_usage.add_assign(&turn_usage);
        }

        let role = message
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or(entry_type);

        if role == "assistant" {
            turns += 1;
        }

        let Some(content) = message.get("content") else {
            continue;
        };

        match content {
            Value::String(text) => {
                let tokens = estimate_block_tokens(text, 8);
                if tokens == 0 {
                    continue;
                }
                if role == "user" {
                    events.push(RawEvent {
                        kind: EventKind::UserPrompt {
                            preview: short_preview(text, 120),
                        },
                        tokens,
                        timestamp: ts,
                    });
                } else if role == "assistant" {
                    events.push(RawEvent {
                        kind: EventKind::AssistantText {
                            preview: short_preview(text, 120),
                        },
                        tokens,
                        timestamp: ts,
                    });
                }
            }
            Value::Array(blocks) => {
                for block in blocks {
                    let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match btype {
                        "text" => {
                            let text = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
                            let tokens = estimate_block_tokens(text, 6);
                            if tokens == 0 {
                                continue;
                            }
                            if role == "user" {
                                events.push(RawEvent {
                                    kind: EventKind::UserPrompt {
                                        preview: short_preview(text, 120),
                                    },
                                    tokens,
                                    timestamp: ts,
                                });
                            } else {
                                events.push(RawEvent {
                                    kind: EventKind::AssistantText {
                                        preview: short_preview(text, 120),
                                    },
                                    tokens,
                                    timestamp: ts,
                                });
                            }
                        }
                        "thinking" => {
                            let text = block.get("thinking").and_then(|v| v.as_str()).unwrap_or("");
                            let tokens = estimate_block_tokens(text, 6);
                            if tokens > 0 {
                                events.push(RawEvent {
                                    kind: EventKind::AssistantText {
                                        preview: format!("[thinking] {}", short_preview(text, 96)),
                                    },
                                    tokens,
                                    timestamp: ts,
                                });
                            }
                        }
                        "tool_use" => {
                            let tool_name = block
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let id = block
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let input = block.get("input").unwrap_or(&Value::Null);
                            let input_json = serde_json::to_string(input).unwrap_or_default();
                            let call_tokens = estimate_block_tokens(&input_json, 16);

                            let target = extract_tool_target(&tool_name, input);
                            let mut file_path = if is_file_read_tool(&tool_name)
                                || is_file_edit_tool(&tool_name)
                            {
                                extract_file_path_arg(input)
                            } else {
                                None
                            };

                            // Detect simple `cat <file>` style reads inside Bash tool calls.
                            if file_path.is_none()
                                && matches!(
                                    tool_name.to_ascii_lowercase().as_str(),
                                    "bash" | "shell" | "execute" | "run_command"
                                )
                            {
                                if let Some(cmd) =
                                    input.get("command").and_then(|v| v.as_str())
                                {
                                    file_path = extract_shell_read_path(cmd);
                                }
                            }

                            let mcp_info = parse_mcp_tool_name(&tool_name);
                            let mcp_server = mcp_info.as_ref().map(|(s, _)| s.clone());

                            if let Some((server, tool)) = mcp_info {
                                *mcp_calls.entry(server.clone()).or_insert(0) += 1;
                                events.push(RawEvent {
                                    kind: EventKind::McpToolCall { server, tool },
                                    tokens: call_tokens,
                                    timestamp: ts,
                                });
                            } else if is_file_edit_tool(&tool_name) {
                                events.push(RawEvent {
                                    kind: EventKind::FileEdit {
                                        path: file_path.clone().unwrap_or_else(|| target.clone()),
                                        tool_name: tool_name.clone(),
                                    },
                                    tokens: call_tokens,
                                    timestamp: ts,
                                });
                            } else if call_tokens > 0 {
                                events.push(RawEvent {
                                    kind: EventKind::AssistantText {
                                        preview: format!("{tool_name}({target})"),
                                    },
                                    tokens: call_tokens,
                                    timestamp: ts,
                                });
                            }

                            if !id.is_empty() {
                                pending_tools.insert(
                                    id,
                                    PendingToolUse {
                                        tool_name,
                                        target,
                                        file_path,
                                        mcp_server,
                                    },
                                );
                            }
                        }
                        "tool_result" => {
                            let use_id = block
                                .get("tool_use_id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let is_error = block
                                .get("is_error")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false);
                            let result_text = extract_tool_result_text(block.get("content"));
                            let tokens = estimate_block_tokens(&result_text, 12);
                            if tokens == 0 {
                                continue;
                            }

                            let pending = pending_tools.get(use_id).cloned();
                            if let Some(p) = pending {
                                if is_file_read_tool(&p.tool_name)
                                    || (p.file_path.is_some()
                                        && !is_file_edit_tool(&p.tool_name)
                                        && !is_error)
                                {
                                    let fp = p.file_path.unwrap_or(p.target);
                                    events.push(RawEvent {
                                        kind: EventKind::FileRead {
                                            path: fp,
                                            tool_name: p.tool_name,
                                        },
                                        tokens,
                                        timestamp: ts,
                                    });
                                } else if is_file_edit_tool(&p.tool_name) && tokens < 180 && !is_error
                                {
                                    // Short edit confirmation stays in Active Code & Prompts.
                                    events.push(RawEvent {
                                        kind: EventKind::FileEdit {
                                            path: p.file_path.unwrap_or(p.target),
                                            tool_name: p.tool_name,
                                        },
                                        tokens,
                                        timestamp: ts,
                                    });
                                } else {
                                    events.push(RawEvent {
                                        kind: EventKind::ToolOutput {
                                            tool_name: p.tool_name,
                                            command_or_target: p.target,
                                            mcp_server: p.mcp_server,
                                            is_error,
                                        },
                                        tokens,
                                        timestamp: ts,
                                    });
                                }
                            } else {
                                events.push(RawEvent {
                                    kind: EventKind::ToolOutput {
                                        tool_name: "tool_result".to_string(),
                                        command_or_target: short_preview(&result_text, 64),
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
            }
            _ => {}
        }
    }

    if events.is_empty() && !provider_usage.is_nonzero() {
        return None;
    }

    // Ensure at least 1 turn when events exist so Zombie MCP math is well-defined.
    if turns == 0 && !events.is_empty() {
        turns = 1;
    }

    let project = derive_project_name(cwd.as_deref(), path);

    Some(RawSession {
        id: session_id,
        agent: AgentKind::ClaudeCode,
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

fn extract_tool_result_text(content: Option<&Value>) -> String {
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
                } else if let Some(s) = item.as_str() {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(s);
                }
            }
            out
        }
        Some(other) if !other.is_null() => serde_json::to_string(other).unwrap_or_default(),
        _ => String::new(),
    }
}
