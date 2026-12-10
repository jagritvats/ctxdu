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

/// Scans OpenCode session stores cleanly when present (both split `storage/` JSON files
/// and flat JSON/JSONL session exports). Skips missing dirs and binary/SQLite files.
pub fn scan_dir(root: &Path) -> Vec<RawSession> {
    if !root.exists() {
        return Vec::new();
    }

    let mut sessions = Vec::new();
    let storage = root.join("storage");
    if storage.join("session").exists() && storage.join("message").exists() {
        sessions.extend(scan_split_storage(&storage));
    }

    // Also support flat *.json / *.jsonl session transcripts dropped into an OpenCode dir.
    for entry in WalkDir::new(root)
        .max_depth(3)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.starts_with(&storage) {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext == "json" {
            if let Some(s) = parse_flat_json(path) {
                sessions.push(s);
            }
        } else if ext == "jsonl" {
            if let Some(s) = parse_flat_jsonl(path) {
                sessions.push(s);
            }
        }
    }

    sessions
}

fn scan_split_storage(storage: &Path) -> Vec<RawSession> {
    let mut sessions = Vec::new();
    let session_dir = storage.join("session");
    let msg_root = storage.join("message");
    let part_root = storage.join("part");

    for entry in WalkDir::new(&session_dir)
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
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(sid) = meta.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let dir = meta.get("directory").and_then(|v| v.as_str());
        let project = derive_project_name(dir, path);
        let started_at = parse_timestamp(meta.pointer("/time/created"));
        let last_activity = parse_timestamp(meta.pointer("/time/updated")).or(started_at);

        let mut model: Option<String> = None;
        let mut turns: u64 = 0;
        let mut provider_usage = ProviderUsage::default();
        let mut events = Vec::new();
        let mut mcp_calls: BTreeMap<String, u64> = BTreeMap::new();

        let sess_msg_dir = msg_root.join(sid);
        if sess_msg_dir.exists() {
            for m_entry in WalkDir::new(&sess_msg_dir)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
            {
                if !m_entry.file_type().is_file() {
                    continue;
                }
                let Ok(m_raw) = fs::read_to_string(m_entry.path()) else {
                    continue;
                };
                let Ok(msg) = serde_json::from_str::<Value>(&m_raw) else {
                    continue;
                };
                ingest_message(
                    &msg,
                    Some(&part_root),
                    &mut model,
                    &mut turns,
                    &mut provider_usage,
                    &mut events,
                    &mut mcp_calls,
                );
            }
        }

        if events.is_empty() && !provider_usage.is_nonzero() {
            continue;
        }
        if turns == 0 {
            turns = 1;
        }
        sessions.push(RawSession {
            id: sid.to_string(),
            agent: AgentKind::OpenCode,
            project,
            cwd: dir.map(String::from),
            model,
            source_path: path.to_path_buf(),
            started_at,
            last_activity,
            turns,
            provider_usage,
            events,
            mcp_calls,
            skipped_lines: 0,
        });
    }

    sessions
}

fn parse_flat_json(path: &Path) -> Option<RawSession> {
    let raw = fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    let messages = val.get("messages").and_then(|v| v.as_array())?;

    let id = val
        .get("id")
        .or_else(|| val.get("sessionId"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("opencode-session")
                .to_string()
        });
    let cwd = val
        .get("directory")
        .or_else(|| val.get("cwd"))
        .and_then(|v| v.as_str());
    let project = derive_project_name(cwd, path);
    let started_at = parse_timestamp(val.pointer("/time/created").or_else(|| val.get("createdAt")));
    let last_activity =
        parse_timestamp(val.pointer("/time/updated").or_else(|| val.get("updatedAt")))
            .or(started_at);

    let mut model = None;
    let mut turns = 0;
    let mut provider_usage = ProviderUsage::default();
    let mut events = Vec::new();
    let mut mcp_calls = BTreeMap::new();

    for msg in messages {
        ingest_message(
            msg,
            None,
            &mut model,
            &mut turns,
            &mut provider_usage,
            &mut events,
            &mut mcp_calls,
        );
    }

    if events.is_empty() && !provider_usage.is_nonzero() {
        return None;
    }
    if turns == 0 {
        turns = 1;
    }

    Some(RawSession {
        id,
        agent: AgentKind::OpenCode,
        project,
        cwd: cwd.map(String::from),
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

fn parse_flat_jsonl(path: &Path) -> Option<RawSession> {
    let raw = fs::read_to_string(path).ok()?;
    let id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("opencode-session")
        .to_string();
    let project = derive_project_name(None, path);

    let mut model = None;
    let mut turns = 0;
    let mut provider_usage = ProviderUsage::default();
    let mut events = Vec::new();
    let mut mcp_calls = BTreeMap::new();
    let mut skipped_lines = 0;
    let mut started_at = None;
    let mut last_activity = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            skipped_lines += 1;
            continue;
        };
        if let Some(t) = parse_timestamp(msg.get("timestamp").or_else(|| msg.pointer("/time/created")))
        {
            started_at = Some(started_at.map_or(t, |cur: chrono::DateTime<chrono::Utc>| cur.min(t)));
            last_activity = Some(last_activity.map_or(t, |cur: chrono::DateTime<chrono::Utc>| cur.max(t)));
        }
        ingest_message(
            &msg,
            None,
            &mut model,
            &mut turns,
            &mut provider_usage,
            &mut events,
            &mut mcp_calls,
        );
    }

    if events.is_empty() && !provider_usage.is_nonzero() {
        return None;
    }
    if turns == 0 {
        turns = 1;
    }

    Some(RawSession {
        id,
        agent: AgentKind::OpenCode,
        project,
        cwd: None,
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

fn ingest_message(
    msg: &Value,
    part_root: Option<&Path>,
    model: &mut Option<String>,
    turns: &mut u64,
    provider_usage: &mut ProviderUsage,
    events: &mut Vec<RawEvent>,
    mcp_calls: &mut BTreeMap<String, u64>,
) {
    let role = msg.get("role").and_then(|v| v.as_str()).unwrap_or("");
    if role == "assistant" {
        *turns += 1;
    }
    if let Some(m) = msg
        .get("modelID")
        .or_else(|| msg.get("model"))
        .and_then(|v| v.as_str())
    {
        if !m.is_empty() {
            *model = Some(m.to_string());
        }
    }
    let ts = parse_timestamp(msg.pointer("/time/created").or_else(|| msg.get("timestamp")));

    if let Some(toks) = msg.get("tokens").and_then(|v| v.as_object()) {
        let cache_read = toks
            .get("cache")
            .and_then(|c| c.get("read"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_write = toks
            .get("cache")
            .and_then(|c| c.get("write"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        provider_usage.add_assign(&ProviderUsage {
            input_tokens: toks.get("input").and_then(|v| v.as_u64()).unwrap_or(0),
            output_tokens: toks.get("output").and_then(|v| v.as_u64()).unwrap_or(0),
            cache_read_tokens: cache_read,
            cache_creation_tokens: cache_write,
        });
    }

    if let Some(text) = msg.get("content").and_then(|v| v.as_str()) {
        let tokens = estimate_block_tokens(text, 8);
        if tokens > 0 {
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
    }

    // Inline parts array
    if let Some(parts) = msg.get("parts").and_then(|v| v.as_array()) {
        for part in parts {
            ingest_part(part, role, ts, events, mcp_calls);
        }
    }

    // Split storage parts directory: storage/part/<message_id>/*.json
    if let (Some(pr), Some(mid)) = (part_root, msg.get("id").and_then(|v| v.as_str())) {
        let pdir = pr.join(mid);
        if pdir.exists() {
            for p_entry in WalkDir::new(&pdir)
                .follow_links(false)
                .into_iter()
                .filter_map(Result::ok)
            {
                if !p_entry.file_type().is_file() {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(p_entry.path()) {
                    if let Ok(part) = serde_json::from_str::<Value>(&raw) {
                        ingest_part(&part, role, ts, events, mcp_calls);
                    }
                }
            }
        }
    }
}

fn ingest_part(
    part: &Value,
    role: &str,
    ts: Option<chrono::DateTime<chrono::Utc>>,
    events: &mut Vec<RawEvent>,
    mcp_calls: &mut BTreeMap<String, u64>,
) {
    let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ptype {
        "text" => {
            let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let tokens = estimate_block_tokens(text, 6);
            if tokens > 0 {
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
        }
        "tool" | "tool-invocation" => {
            let tool_name = part
                .get("tool")
                .or_else(|| part.get("toolName"))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let state = part.get("state").unwrap_or(part);
            let input = state.get("input").or_else(|| part.get("args")).unwrap_or(&Value::Null);
            let output_str = state
                .get("output")
                .or_else(|| part.get("result"))
                .map(|v| match v {
                    Value::String(s) => s.clone(),
                    other => serde_json::to_string(other).unwrap_or_default(),
                })
                .unwrap_or_default();

            let target = extract_tool_target(&tool_name, input);
            let mcp_info = parse_mcp_tool_name(&tool_name);
            let mcp_server = mcp_info.as_ref().map(|(s, _)| s.clone());

            if let Some((server, tool)) = mcp_info {
                *mcp_calls.entry(server.clone()).or_insert(0) += 1;
                let call_toks =
                    estimate_block_tokens(&serde_json::to_string(input).unwrap_or_default(), 12);
                events.push(RawEvent {
                    kind: EventKind::McpToolCall { server, tool },
                    tokens: call_toks,
                    timestamp: ts,
                });
            }

            let out_tokens = estimate_block_tokens(&output_str, 10);
            if out_tokens > 0 {
                if is_file_read_tool(&tool_name) {
                    let path = extract_file_path_arg(input).unwrap_or(target);
                    events.push(RawEvent {
                        kind: EventKind::FileRead { path, tool_name },
                        tokens: out_tokens,
                        timestamp: ts,
                    });
                } else if is_file_edit_tool(&tool_name) && out_tokens < 180 {
                    let path = extract_file_path_arg(input).unwrap_or(target);
                    events.push(RawEvent {
                        kind: EventKind::FileEdit { path, tool_name },
                        tokens: out_tokens,
                        timestamp: ts,
                    });
                } else {
                    let is_error = state
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(|s| s == "error")
                        .unwrap_or(false);
                    events.push(RawEvent {
                        kind: EventKind::ToolOutput {
                            tool_name,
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
        _ => {}
    }
}
