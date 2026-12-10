use crate::model::{AgentKind, EventKind, ProviderUsage, RawEvent, RawSession};
use crate::parsers::{
    derive_project_name, extract_file_path_arg, extract_tool_target, is_file_edit_tool,
    is_file_read_tool, parse_mcp_tool_name, parse_timestamp, short_preview,
};
use crate::tokens::estimate_block_tokens;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use walkdir::WalkDir;

/// Scans Gemini CLI session chat logs under `~/.gemini/tmp/**/chats/*.json` (or a custom dir).
pub fn scan_dir(root: &Path) -> Vec<RawSession> {
    if !root.exists() {
        return Vec::new();
    }

    let mut sessions = Vec::new();
    let search_root = if root.join("tmp").exists() {
        root.join("tmp")
    } else {
        root.to_path_buf()
    };

    for entry in WalkDir::new(&search_root)
        .max_depth(5)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        // Only inspect chat session files (either under a `chats/` dir or named `session-*.json`).
        let in_chats = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            == Some("chats");
        let is_session_file = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("session-"))
            .unwrap_or(false);
        if !in_chats && !is_session_file {
            continue;
        }
        if let Some(s) = parse_file(path) {
            sessions.push(s);
        }
    }

    sessions
}

/// Parses a single Gemini CLI chat JSON file.
pub fn parse_file(path: &Path) -> Option<RawSession> {
    let raw = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let messages = val.get("messages").and_then(|v| v.as_array())?;

    let id = val
        .get("sessionId")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("gemini-session")
                .to_string()
        });

    let cwd = val
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);

    let project_label = val
        .get("projectName")
        .or_else(|| val.get("cwd"))
        .and_then(|v| v.as_str())
        .map(|s| derive_project_name(Some(s), path))
        .unwrap_or_else(|| {
            val.get("projectHash")
                .and_then(|v| v.as_str())
                .map(|h| {
                    let prefix: String = h.chars().take(8).collect();
                    format!("gemini-{prefix}")
                })
                .unwrap_or_else(|| derive_project_name(None, path))
        });

    let mut started_at = parse_timestamp(val.get("startTime"));
    let mut last_activity = parse_timestamp(val.get("lastUpdated")).or(started_at);
    let mut model: Option<String> = None;
    let mut turns: u64 = 0;
    let mut provider_usage = ProviderUsage::default();
    let mut events = Vec::new();
    let mut mcp_calls: BTreeMap<String, u64> = BTreeMap::new();

    for msg in messages {
        let mtype = msg
            .get("type")
            .or_else(|| msg.get("role"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let ts = parse_timestamp(msg.get("timestamp"));
        if let Some(t) = ts {
            started_at = Some(started_at.map_or(t, |cur| cur.min(t)));
            last_activity = Some(last_activity.map_or(t, |cur| cur.max(t)));
        }
        if let Some(m) = msg.get("model").and_then(|v| v.as_str()) {
            if !m.is_empty() {
                model = Some(m.to_string());
            }
        }
        if mtype == "gemini" || mtype == "model" || mtype == "assistant" {
            turns += 1;
        }

        if let Some(toks) = msg.get("tokens").and_then(|v| v.as_object()) {
            let input = toks.get("input").and_then(|v| v.as_u64()).unwrap_or(0);
            let cached = toks.get("cached").and_then(|v| v.as_u64()).unwrap_or(0);
            let output = toks.get("output").and_then(|v| v.as_u64()).unwrap_or(0);
            let thoughts = toks.get("thoughts").and_then(|v| v.as_u64()).unwrap_or(0);
            provider_usage.add_assign(&ProviderUsage {
                input_tokens: input.saturating_sub(cached),
                output_tokens: output.saturating_add(thoughts),
                cache_read_tokens: cached,
                cache_creation_tokens: 0,
            });
        }

        if let Some(content) = msg.get("content") {
            let text = match content {
                Value::String(s) => s.clone(),
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(|v| {
                        v.as_str()
                            .or_else(|| v.get("text").and_then(|t| t.as_str()))
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            let tokens = estimate_block_tokens(&text, 8);
            if tokens > 0 {
                if mtype == "user" {
                    events.push(RawEvent {
                        kind: EventKind::UserPrompt {
                            preview: short_preview(&text, 120),
                        },
                        tokens,
                        timestamp: ts,
                    });
                } else {
                    events.push(RawEvent {
                        kind: EventKind::AssistantText {
                            preview: short_preview(&text, 120),
                        },
                        tokens,
                        timestamp: ts,
                    });
                }
            }
        }

        if let Some(tool_calls) = msg.get("toolCalls").and_then(|v| v.as_array()) {
            for tc in tool_calls {
                let name = tc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = tc.get("args").unwrap_or(&Value::Null);
                let target = extract_tool_target(&name, args);
                let mcp_info = parse_mcp_tool_name(&name);
                let mcp_server = mcp_info.as_ref().map(|(s, _)| s.clone());

                if let Some((server, tool)) = mcp_info {
                    *mcp_calls.entry(server.clone()).or_insert(0) += 1;
                    let call_tokens = estimate_block_tokens(
                        &serde_json::to_string(args).unwrap_or_default(),
                        12,
                    );
                    events.push(RawEvent {
                        kind: EventKind::McpToolCall { server, tool },
                        tokens: call_tokens,
                        timestamp: ts,
                    });
                }

                let result_text = extract_gemini_tool_result(tc.get("result"));
                let out_tokens = estimate_block_tokens(&result_text, 10);
                if out_tokens > 0 {
                    if is_file_read_tool(&name) {
                        let fp = extract_file_path_arg(args).unwrap_or(target);
                        events.push(RawEvent {
                            kind: EventKind::FileRead {
                                path: fp,
                                tool_name: name,
                            },
                            tokens: out_tokens,
                            timestamp: ts,
                        });
                    } else if is_file_edit_tool(&name) && out_tokens < 180 {
                        let fp = extract_file_path_arg(args).unwrap_or(target);
                        events.push(RawEvent {
                            kind: EventKind::FileEdit {
                                path: fp,
                                tool_name: name,
                            },
                            tokens: out_tokens,
                            timestamp: ts,
                        });
                    } else {
                        let is_error = tc
                            .get("status")
                            .and_then(|v| v.as_str())
                            .map(|s| s == "error")
                            .unwrap_or(false);
                        events.push(RawEvent {
                            kind: EventKind::ToolOutput {
                                tool_name: name,
                                command_or_target: target,
                                mcp_server,
                                is_error,
                            },
                            tokens: out_tokens,
                            timestamp: ts,
                        });
                    }
                }
            }
        }
    }

    if events.is_empty() && !provider_usage.is_nonzero() {
        return None;
    }
    if turns == 0 {
        turns = 1;
    }

    Some(RawSession {
        id,
        agent: AgentKind::GeminiCli,
        project: project_label,
        cwd,
        model,
        source_path: path.to_path_buf(),
        started_at,
        last_activity,
        turns,
        provider_usage,
        events,
        mcp_calls,
        skipped_lines: 0,
    })
}

fn extract_gemini_tool_result(result: Option<&Value>) -> String {
    match result {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => {
            let mut out = String::new();
            for item in items {
                if let Some(resp) = item.pointer("/functionResponse/response") {
                    out.push_str(&serde_json::to_string(resp).unwrap_or_default());
                } else {
                    out.push_str(&serde_json::to_string(item).unwrap_or_default());
                }
                out.push('\n');
            }
            out
        }
        Some(other) if !other.is_null() => serde_json::to_string(other).unwrap_or_default(),
        _ => String::new(),
    }
}
