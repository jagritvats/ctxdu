use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ctxdu::analyzer::{analyze, TOOL_DUMP_THRESHOLD_TOKENS};
use ctxdu::demo::build_demo_report;
use ctxdu::handoff::{generate_handoff, sanitize_text};
use ctxdu::mcp::{
    discover_mcp_configs, execute_prune_plan, probe_mcp_servers, render_disabled_codex_toml,
    PrunePlan,
};
use ctxdu::model::{AgentKind, BucketKind, ConfigFormat, McpServerConfig, SchemaEstimateSource};
use ctxdu::parsers::{claude, codex, gemini, opencode, scan_all_sessions, ScanConfig};
use ctxdu::summary::render_summary;
use ctxdu::tui::{draw_frame, ActiveTab, AppState, DrillLevel};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[test]
fn parses_claude_jsonl_usage_repeats_tools_and_mcps() {
    let dir = tempdir().unwrap();
    let transcript = dir.path().join("demo-proj").join("sess-claude-01.jsonl");
    let big_lockfile = "name = \"serde\"\nversion = \"1.0.210\"\n".repeat(120);
    let big_test_dump = "running 48 tests\ntest result: FAILED. 3 failed; 45 passed\n".repeat(90);

    let lines = [
        serde_json::json!({
            "type": "user",
            "sessionId": "claude-test-001",
            "cwd": "/workspace/sample-app",
            "timestamp": "2026-04-01T10:00:00Z",
            "message": { "role": "user", "content": "Investigate failing build and check schema." }
        })
        .to_string(),
        // Malformed line must be skipped cleanly
        "{not valid json".to_string(),
        serde_json::json!({
            "type": "assistant",
            "sessionId": "claude-test-001",
            "timestamp": "2026-04-01T10:00:05Z",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-20250514",
                "usage": {
                    "input_tokens": 12000,
                    "output_tokens": 600,
                    "cache_read_input_tokens": 45000,
                    "cache_creation_input_tokens": 4000
                },
                "content": [
                    { "type": "tool_use", "id": "tu_r1", "name": "Read", "input": { "file_path": "/workspace/sample-app/Cargo.lock" } },
                    { "type": "tool_use", "id": "tu_b1", "name": "Bash", "input": { "command": "cargo test --workspace" } },
                    { "type": "tool_use", "id": "tu_m1", "name": "mcp__postgres__query", "input": { "sql": "SELECT 1" } }
                ]
            }
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "sessionId": "claude-test-001",
            "timestamp": "2026-04-01T10:00:06Z",
            "message": {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_r1", "content": big_lockfile },
                    { "type": "tool_result", "tool_use_id": "tu_b1", "content": big_test_dump, "is_error": true },
                    { "type": "tool_result", "tool_use_id": "tu_m1", "content": "rows: 1" }
                ]
            }
        })
        .to_string(),
        // Second and third reads of Cargo.lock -> should be flagged in Repeated File Reads
        serde_json::json!({
            "type": "assistant",
            "sessionId": "claude-test-001",
            "timestamp": "2026-04-01T10:01:00Z",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4-20250514",
                "usage": { "input_tokens": 8000, "output_tokens": 300, "cache_read_input_tokens": 50000, "cache_creation_input_tokens": 0 },
                "content": [
                    { "type": "tool_use", "id": "tu_r2", "name": "Read", "input": { "file_path": "/workspace/sample-app/Cargo.lock" } },
                    { "type": "tool_use", "id": "tu_r3", "name": "Read", "input": { "file_path": "/workspace/sample-app/Cargo.lock" } }
                ]
            }
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "sessionId": "claude-test-001",
            "timestamp": "2026-04-01T10:01:02Z",
            "message": {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_r2", "content": big_lockfile },
                    { "type": "tool_result", "tool_use_id": "tu_r3", "content": big_lockfile }
                ]
            }
        })
        .to_string(),
    ];

    write_file(&transcript, &lines.join("\n"));

    let sessions = claude::scan_dir(dir.path());
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s.id, "claude-test-001");
    assert_eq!(s.agent, AgentKind::ClaudeCode);
    assert_eq!(s.project, "sample-app");
    assert_eq!(s.turns, 2);
    assert_eq!(s.skipped_lines, 1);
    assert_eq!(s.provider_usage.input_tokens, 20_000);
    assert_eq!(s.provider_usage.cache_read_tokens, 95_000);
    assert_eq!(s.provider_usage.output_tokens, 900);
    assert_eq!(s.mcp_calls.get("postgres"), Some(&1));

    let report = analyze(&sessions, &[], false);
    assert_eq!(report.sessions.len(), 1);
    let analyzed = &report.sessions[0];
    assert_eq!(analyzed.repeated_files.len(), 1);
    assert_eq!(analyzed.repeated_files[0].read_count, 3);
    assert!(analyzed.repeated_files[0].path.ends_with("Cargo.lock"));
    assert!(analyzed.repeated_files[0].wasted_tokens > 0);
    assert!(analyzed
        .tool_dumps
        .iter()
        .any(|d| d.tool_name == "Bash" && d.is_error));
}

#[test]
fn parses_codex_jsonl_token_counts_and_tool_calls() {
    let dir = tempdir().unwrap();
    let rollout = dir
        .path()
        .join("2026")
        .join("04")
        .join("rollout-codex-01.jsonl");
    let file_body = "pub fn handle() -> Result<(), Error> { Ok(()) }\n".repeat(80);
    let test_log = "FAILED tests/api.rs: assertion left == right\n".repeat(110);

    let lines = [
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:00Z",
            "type": "session_meta",
            "payload": { "id": "codex-sess-99", "cwd": "/repo/payments", "model": "gpt-5-codex" }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:01Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Fix failing API tests" }]
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:02Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "shell",
                "call_id": "call_1",
                "arguments": serde_json::json!({"command": ["bash", "-lc", "cat src/handler.rs"]}).to_string()
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:03Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_1",
                "output": file_body
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:04Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "shell",
                "call_id": "call_2",
                "arguments": serde_json::json!({"command": ["bash", "-lc", "cat src/handler.rs"]}).to_string()
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:05Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_2",
                "output": file_body
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:06Z",
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call",
                "name": "mcp__filesystem__read_file",
                "call_id": "call_3",
                "input": { "path": "Cargo.toml" }
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:07Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "shell",
                "call_id": "call_4",
                "arguments": serde_json::json!({"command": ["bash", "-lc", "cargo test"]}).to_string()
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:08Z",
            "type": "response_item",
            "payload": {
                "type": "function_call_output",
                "call_id": "call_4",
                "output": format!("Exit code: 1\n{test_log}")
            }
        })
        .to_string(),
        serde_json::json!({
            "timestamp": "2026-04-02T12:00:10Z",
            "type": "event_msg",
            "payload": {
                "type": "token_count",
                "info": {
                    "total_token_usage": {
                        "input_tokens": 50000,
                        "cached_input_tokens": 35000,
                        "output_tokens": 2400,
                        "reasoning_output_tokens": 800
                    }
                }
            }
        })
        .to_string(),
    ];

    write_file(&rollout, &lines.join("\n"));

    let sessions = codex::scan_dir(dir.path());
    assert_eq!(sessions.len(), 1);
    let s = &sessions[0];
    assert_eq!(s.id, "codex-sess-99");
    assert_eq!(s.agent, AgentKind::CodexCli);
    assert_eq!(s.project, "payments");
    assert_eq!(s.provider_usage.input_tokens, 15_000);
    assert_eq!(s.provider_usage.cache_read_tokens, 35_000);
    assert_eq!(s.provider_usage.output_tokens, 3_200);
    assert_eq!(s.mcp_calls.get("filesystem"), Some(&1));

    let report = analyze(&sessions, &[], false);
    let analyzed = &report.sessions[0];
    assert_eq!(analyzed.repeated_files.len(), 1);
    assert_eq!(analyzed.repeated_files[0].read_count, 2);
    assert!(analyzed.repeated_files[0].path.contains("src/handler.rs"));
    assert!(analyzed.tool_dumps.iter().any(|d| d.target.contains("cargo test")));
}

#[test]
fn parses_opencode_and_gemini_and_skips_missing_dirs() {
    let dir = tempdir().unwrap();

    // Missing dirs return cleanly with zero errors
    assert!(opencode::scan_dir(&dir.path().join("nope-opencode")).is_empty());
    assert!(gemini::scan_dir(&dir.path().join("nope-gemini")).is_empty());

    // OpenCode split storage layout
    let oc = dir.path().join("opencode");
    write_file(
        &oc.join("storage/session/proj1/oc-1.json"),
        &serde_json::json!({
            "id": "oc-1",
            "directory": "/work/oc-app",
            "time": { "created": 1775000000000i64, "updated": 1775000300000i64 }
        })
        .to_string(),
    );
    write_file(
        &oc.join("storage/message/oc-1/m1.json"),
        &serde_json::json!({
            "id": "m1",
            "role": "assistant",
            "modelID": "claude-sonnet-4",
            "tokens": { "input": 4200, "output": 800, "cache": { "read": 9000, "write": 0 } }
        })
        .to_string(),
    );
    write_file(
        &oc.join("storage/part/m1/p1.json"),
        &serde_json::json!({
            "type": "tool",
            "tool": "bash",
            "state": { "input": { "command": "pytest -vv" }, "output": "passed\n".repeat(120) }
        })
        .to_string(),
    );

    let oc_sessions = opencode::scan_dir(&oc);
    assert_eq!(oc_sessions.len(), 1);
    assert_eq!(oc_sessions[0].agent, AgentKind::OpenCode);
    assert_eq!(oc_sessions[0].provider_usage.input_tokens, 4200);

    // Gemini CLI chat JSON layout
    let gem = dir.path().join("gemini");
    write_file(
        &gem.join("tmp/abc12345/chats/session-gem-1.json"),
        &serde_json::json!({
            "sessionId": "gem-001",
            "projectHash": "abc12345deadbeef",
            "startTime": "2026-04-03T08:00:00Z",
            "lastUpdated": "2026-04-03T08:15:00Z",
            "messages": [
                { "type": "user", "content": "Inspect build.rs" },
                {
                    "type": "gemini",
                    "model": "gemini-2.5-pro",
                    "content": "Checking build.rs now.",
                    "tokens": { "input": 9000, "cached": 3000, "output": 500, "thoughts": 200 },
                    "toolCalls": [
                        { "name": "read_file", "args": { "path": "build.rs" }, "result": "fn main() {}\n".repeat(40) },
                        { "name": "read_file", "args": { "path": "build.rs" }, "result": "fn main() {}\n".repeat(40) }
                    ]
                }
            ]
        })
        .to_string(),
    );

    let gem_sessions = gemini::scan_dir(&gem);
    assert_eq!(gem_sessions.len(), 1);
    assert_eq!(gem_sessions[0].agent, AgentKind::GeminiCli);
    assert_eq!(gem_sessions[0].provider_usage.input_tokens, 6000);
    assert_eq!(gem_sessions[0].provider_usage.cache_read_tokens, 3000);
}

#[test]
fn detects_zombie_mcps_and_safely_prunes_with_dry_run_and_backups() {
    let dir = tempdir().unwrap();
    let workspace = dir.path().join("workspace");
    let home = dir.path().join("home");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&home).unwrap();

    // Workspace `.mcp.json` with one Zombie (`playwright`) and one Active (`postgres`)
    let mcp_json = workspace.join(".mcp.json");
    let original_mcp_json = serde_json::to_string_pretty(&serde_json::json!({
        "mcpServers": {
            "playwright": { "command": "npx", "args": ["-y", "@playwright/mcp"] },
            "postgres": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres"] }
        }
    }))
    .unwrap();
    write_file(&mcp_json, &original_mcp_json);

    // `~/.codex/config.toml` with one Zombie (`sentry`)
    let codex_toml = home.join(".codex/config.toml");
    let original_codex_toml = r#"model = "gpt-5-codex"

[mcp_servers.sentry]
command = "npx"
args = ["-y", "@sentry/mcp-server"]
"#;
    write_file(&codex_toml, original_codex_toml);

    // Claude session inside `workspace` calling ONLY `postgres`
    let ws_str = workspace.to_string_lossy().into_owned();
    let claude_log = home.join(".claude/projects/app/s1.jsonl");
    write_file(
        &claude_log,
        &[
            serde_json::json!({
                "type": "assistant",
                "sessionId": "s1",
                "cwd": ws_str,
                "message": {
                    "role": "assistant",
                    "model": "claude-sonnet-4",
                    "content": [
                        { "type": "tool_use", "id": "t1", "name": "mcp__postgres__query", "input": { "sql": "SELECT 1" } }
                    ]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "sessionId": "s1",
                "message": { "role": "assistant", "content": "Done." }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Codex session inside `workspace` with 0 MCP calls
    let codex_log = home.join(".codex/sessions/2026/r1.jsonl");
    write_file(
        &codex_log,
        &[
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "codex-r1", "cwd": ws_str }
            })
            .to_string(),
            serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "Compiled cleanly." }]
                }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    let cfg = ScanConfig {
        home_dir: Some(home.clone()),
        workspace_dir: Some(workspace.clone()),
        ..Default::default()
    };
    let sessions = scan_all_sessions(&cfg);
    assert_eq!(sessions.len(), 2);

    let mcps = discover_mcp_configs(&workspace, Some(&home));
    assert_eq!(mcps.len(), 3);

    let report = analyze(&sessions, &mcps, false);
    let pw = report.mcp_servers.iter().find(|m| m.name == "playwright").unwrap();
    let pg = report.mcp_servers.iter().find(|m| m.name == "postgres").unwrap();
    let sentry = report.mcp_servers.iter().find(|m| m.name == "sentry").unwrap();

    assert!(pw.is_zombie);
    assert_eq!(pw.eligible_turns, 3); // 2 Claude + 1 Codex (global .mcp.json)
    assert_eq!(pw.wasted_tokens, 3 * 11_200);

    assert!(!pg.is_zombie);
    assert_eq!(pg.calls_observed, 1);
    assert_eq!(pg.wasted_tokens, 0);

    assert!(sentry.is_zombie);
    assert_eq!(sentry.eligible_turns, 1); // 1 Codex turn

    // Dry-run must leave files untouched and create NO .bak
    let pw_plan = PrunePlan::from_zombie(pw);
    let dry_msg = execute_prune_plan(&pw_plan, true).unwrap();
    assert!(dry_msg.starts_with("[dry-run]"));
    assert_eq!(fs::read_to_string(&mcp_json).unwrap(), original_mcp_json);
    assert!(!pw_plan.backup_path.exists());

    // Apply on `.mcp.json` must create `.bak` and remove ONLY `playwright`
    let apply_msg = execute_prune_plan(&pw_plan, false).unwrap();
    assert!(apply_msg.starts_with("[applied]"));
    assert!(pw_plan.backup_path.exists());
    assert_eq!(fs::read_to_string(&pw_plan.backup_path).unwrap(), original_mcp_json);
    let updated_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mcp_json).unwrap()).unwrap();
    assert!(updated_json["mcpServers"].get("playwright").is_none());
    assert!(updated_json["mcpServers"].get("postgres").is_some());

    // Apply on `~/.codex/config.toml` must create `.bak` and set `enabled = false`
    let sentry_plan = PrunePlan::from_zombie(sentry);
    let toml_msg = execute_prune_plan(&sentry_plan, false).unwrap();
    assert!(toml_msg.starts_with("[applied]"));
    assert!(sentry_plan.backup_path.exists());
    let updated_toml: toml::Value =
        fs::read_to_string(&codex_toml).unwrap().parse().unwrap();
    assert_eq!(
        updated_toml["mcp_servers"]["sentry"]["enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(updated_toml["model"].as_str(), Some("gpt-5-codex"));
}

#[test]
fn handoff_sanitizes_secrets_and_personal_paths() {
    let raw = "Read C:\\Users\\alice\\work\\app\\.env with token sk-ant-1234567890abcdef and ghp_abcdefghijklmnopqrstuvwxyz and API_KEY=supersecretvalue123";
    let clean = sanitize_text(raw);
    assert!(!clean.contains("alice"));
    assert!(!clean.contains("sk-ant-1234567890abcdef"));
    assert!(!clean.contains("ghp_abcdefghijklmnopqrstuvwxyz"));
    assert!(!clean.contains("supersecretvalue123"));
    assert!(clean.contains("~/work/app/.env"));
    assert!(clean.contains("[REDACTED]"));

    let demo = build_demo_report();
    let md = generate_handoff(&demo, None);
    assert!(md.contains("# Session Handoff"));
    assert!(md.contains("Cargo.lock"));
    assert!(md.contains("ctxdu prune-mcp"));
}

#[test]
fn summary_and_json_and_cli_binary_work_end_to_end() {
    let demo = build_demo_report();
    let summary_plain = render_summary(&demo, false);
    assert!(summary_plain.contains("Context Attribution"));
    assert!(summary_plain.contains("Tool Output Dumps"));
    assert!(summary_plain.contains("Zombie MCP Schemas"));
    assert!(summary_plain.contains("Repeated File Reads"));
    assert!(summary_plain.contains("Active Code & Prompts"));
    assert!(summary_plain.contains("Cargo.lock (6x)"));
    assert!(summary_plain.contains("github"));
    assert!(!summary_plain.contains("\x1b["));

    let summary_color = render_summary(&demo, true);
    assert!(summary_color.contains("\x1b["));

    // Run compiled binary via Cargo test env
    let bin = env!("CARGO_BIN_EXE_ctxdu");

    let json_out = Command::new(bin)
        .args(["demo", "--json"])
        .output()
        .expect("run ctxdu demo --json");
    assert!(json_out.status.success());
    let parsed: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["is_demo"], true);
    assert_eq!(parsed["total_sessions"], 4);
    assert_eq!(parsed["buckets"].as_array().unwrap().len(), 4);

    let sum_out = Command::new(bin)
        .args(["demo", "--summary", "--no-color"])
        .output()
        .expect("run ctxdu demo --summary");
    assert!(sum_out.status.success());
    let sum_str = String::from_utf8(sum_out.stdout).unwrap();
    assert!(sum_str.contains("Zombie MCP Tax"));

    let prune_out = Command::new(bin)
        .args(["prune-mcp", "--demo"])
        .output()
        .expect("run ctxdu prune-mcp --demo");
    assert!(prune_out.status.success());
    let prune_str = String::from_utf8(prune_out.stdout).unwrap();
    assert!(prune_str.contains("[dry-run]"));

    let handoff_out = Command::new(bin)
        .args(["export-handoff", "--demo", "-o", "-"])
        .output()
        .expect("run ctxdu export-handoff --demo -o -");
    assert!(handoff_out.status.success());
    let handoff_str = String::from_utf8(handoff_out.stdout).unwrap();
    assert!(handoff_str.contains("# Session Handoff"));
}

#[test]
fn tui_renders_and_handles_navigation_in_headless_test_backend() {
    let dir = tempdir().unwrap();
    let report = build_demo_report();
    let mut app = AppState::new(report);
    app.handoff_output_path = dir.path().join("HANDOFF.md");

    let backend = TestBackend::new(110, 30);
    let mut terminal = Terminal::new(backend).unwrap();

    let key = |code: KeyCode| KeyEvent::new(code, KeyModifiers::NONE);

    // 1. Render root Overview
    draw_frame(&mut terminal, &app).unwrap();
    let screen = buffer_to_string(terminal.backend().buffer());
    assert!(screen.contains("ctxdu"));
    assert!(screen.contains("1:Overview"));
    assert!(screen.contains("Zombie MCP Schemas"));

    // 2. Drill into top bucket, verify breadcrumb, drill back out
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.drill, DrillLevel::OverviewBucket(_)));
    draw_frame(&mut terminal, &app).unwrap();
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.drill, DrillLevel::Root);

    // 3. Switch to Sessions tab, sort, drill into session buckets -> items
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.tab, ActiveTab::Sessions);
    app.handle_key(key(KeyCode::Char('s')));
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.drill, DrillLevel::SessionBuckets(_)));
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.drill, DrillLevel::SessionBucketItems(_, _)));
    draw_frame(&mut terminal, &app).unwrap();
    let sess_screen = buffer_to_string(terminal.backend().buffer());
    assert!(sess_screen.contains("/ sessions /"));

    // 4. Jump to Zombie MCPs tab, open disable modal with 'd', confirm with 'y' (demo simulated)
    app.handle_key(key(KeyCode::Char('3')));
    assert_eq!(app.tab, ActiveTab::ZombieMcps);
    draw_frame(&mut terminal, &app).unwrap();
    let mcp_screen = buffer_to_string(terminal.backend().buffer());
    assert!(mcp_screen.contains("ZOMBIE"));

    app.handle_key(key(KeyCode::Char('d')));
    assert!(app.confirm_prune.is_some());
    draw_frame(&mut terminal, &app).unwrap();
    let modal_screen = buffer_to_string(terminal.backend().buffer());
    assert!(modal_screen.contains("Confirm Safe MCP Disable"));

    app.handle_key(key(KeyCode::Char('y')));
    assert!(app.confirm_prune.is_none());
    assert!(app.status_message.contains("demo simulated"));

    // 5. Export HANDOFF.md via 'H'
    app.handle_key(key(KeyCode::Char('H')));
    assert!(app.handoff_output_path.exists());
    let exported = fs::read_to_string(&app.handoff_output_path).unwrap();
    assert!(exported.contains("# Session Handoff"));

    // 6. Help overlay '?' and quit 'q'
    app.handle_key(key(KeyCode::Char('?')));
    assert!(app.show_help);
    draw_frame(&mut terminal, &app).unwrap();
    let help_screen = buffer_to_string(terminal.backend().buffer());
    assert!(help_screen.contains("ctxdu Keyboard Controls"));
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.show_help);

    app.handle_key(key(KeyCode::Char('q')));
    assert!(app.should_quit);
}

fn buffer_to_string(buf: &ratatui::buffer::Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn prunes_claude_json_project_scoped_mcp_with_backup() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    let claude_json = home.join(".claude.json");
    let orig = serde_json::to_string_pretty(&serde_json::json!({
        "projects": {
            "/workspace/acme": {
                "mcpServers": {
                    "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
                    "postgres": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres"] }
                }
            }
        }
    }))
    .unwrap();
    write_file(&claude_json, &orig);

    // One Claude session with 3 turns calling postgres only
    write_file(
        &home.join(".claude/projects/acme/s1.jsonl"),
        &serde_json::json!({
            "type": "assistant",
            "sessionId": "c1",
            "cwd": "/workspace/acme",
            "message": {
                "role": "assistant",
                "content": [
                    { "type": "tool_use", "id": "u1", "name": "mcp__postgres__query", "input": { "sql": "SELECT 1" } }
                ]
            }
        })
        .to_string(),
    );

    let sessions = claude::scan_dir(&home.join(".claude/projects"));
    let mcps = discover_mcp_configs(&workspace, Some(&home));
    let report = analyze(&sessions, &mcps, false);

    let gh = report.mcp_servers.iter().find(|m| m.name == "github").unwrap();
    assert!(gh.is_zombie);
    assert_eq!(gh.project_key.as_deref(), Some("/workspace/acme"));

    let plan = PrunePlan::from_zombie(gh);
    execute_prune_plan(&plan, false).unwrap();
    assert!(plan.backup_path.exists());

    let updated: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).unwrap()).unwrap();
    let proj_mcps = &updated["projects"]["/workspace/acme"]["mcpServers"];
    assert!(proj_mcps.get("github").is_none());
    assert!(proj_mcps.get("postgres").is_some());
}

#[test]
fn cli_scan_isolated_tempdir_workspace_and_home() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();

    write_file(
        &workspace.join(".mcp.json"),
        &serde_json::json!({
            "mcpServers": {
                "linear": { "command": "npx", "args": ["-y", "linear-mcp"] }
            }
        })
        .to_string(),
    );
    write_file(
        &home.join(".claude/projects/demo/s1.jsonl"),
        &serde_json::json!({
            "type": "assistant",
            "sessionId": "s1",
            "cwd": workspace.to_string_lossy(),
            "message": { "role": "assistant", "content": "Hello world" }
        })
        .to_string(),
    );

    let bin = env!("CARGO_BIN_EXE_ctxdu");
    let out = Command::new(bin)
        .args([
            "scan",
            "--no-color",
            "--home",
            home.to_str().unwrap(),
            "--workspace",
            workspace.to_str().unwrap(),
        ])
        .output()
        .expect("run ctxdu scan");
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("1 sessions"));
    assert!(stdout.contains("linear"));
    assert!(stdout.contains("Zombie MCP Tax"));
}

#[test]
fn concise_tool_outputs_stay_active_while_oversized_dumps_are_bloat() {
    let dir = tempdir().unwrap();
    let transcript = dir.path().join("proj").join("concise-vs-dump.jsonl");
    let huge_dump = "FAILED test_case_xyz: assertion failed left != right\n".repeat(120);

    let lines = [
        serde_json::json!({
            "type": "assistant",
            "sessionId": "s-threshold",
            "cwd": "/workspace/app",
            "message": {
                "role": "assistant",
                "model": "claude-sonnet-4",
                "content": [
                    { "type": "tool_use", "id": "tu_ls", "name": "Bash", "input": { "command": "ls -la" } },
                    { "type": "tool_use", "id": "tu_mcp", "name": "mcp__postgres__query", "input": { "sql": "SELECT 1" } },
                    { "type": "tool_use", "id": "tu_dump", "name": "Bash", "input": { "command": "cargo test -- --nocapture" } }
                ]
            }
        })
        .to_string(),
        serde_json::json!({
            "type": "user",
            "sessionId": "s-threshold",
            "message": {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_ls", "content": "Cargo.toml\nsrc/\ntests/\n" },
                    { "type": "tool_result", "tool_use_id": "tu_mcp", "content": "rows: 1" },
                    { "type": "tool_result", "tool_use_id": "tu_dump", "content": huge_dump, "is_error": true }
                ]
            }
        })
        .to_string(),
    ];

    write_file(&transcript, &lines.join("\n"));
    let sessions = claude::scan_dir(dir.path());
    let report = analyze(&sessions, &[], false);

    let analyzed = &report.sessions[0];
    // Only the oversized dump (>= TOOL_DUMP_THRESHOLD_TOKENS) should appear in Tool Output Dumps.
    assert_eq!(analyzed.tool_dumps.len(), 1);
    assert!(analyzed.tool_dumps[0].tokens >= TOOL_DUMP_THRESHOLD_TOKENS);
    assert!(analyzed.tool_dumps[0].target.contains("cargo test"));

    // Concise `ls -la` and `mcp__postgres__query` results must stay in Active Code & Prompts.
    let active_bucket = analyzed
        .buckets
        .iter()
        .find(|b| b.kind == BucketKind::ActiveCodeAndPrompts)
        .unwrap();
    assert!(active_bucket.top_items.iter().any(|i| i.label.contains("ls -la")));
    assert!(active_bucket
        .top_items
        .iter()
        .any(|i| i.detail == "concise MCP output"));
}

#[test]
fn zombie_mcp_scoping_prevents_cross_agent_cross_project_and_double_counting() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let workspace = dir.path().join("other-workspace");
    fs::create_dir_all(&workspace).unwrap();

    // `~/.claude.json` has:
    // - global `github` (Claude only, should NOT count on Codex/Gemini, and `git` call must NOT clear it!)
    // - project `/workspace/repo-a` `github` (same name as global -> must NOT double-count in repo-a!)
    // - project `/workspace/repo-a` `sentry` (must ONLY count against repo-a, NOT repo-b!)
    // - project `/workspace/untouched` `stripe` (0 matching turns -> must NOT be flagged zombie!)
    write_file(
        &home.join(".claude.json"),
        &serde_json::json!({
            "mcpServers": {
                "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] }
            },
            "projects": {
                "/workspace/repo-a": {
                    "mcpServers": {
                        "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
                        "sentry": { "command": "npx", "args": ["-y", "@sentry/mcp-server"] }
                    }
                },
                "/workspace/untouched": {
                    "mcpServers": {
                        "stripe": { "command": "npx", "args": ["-y", "stripe-mcp"] }
                    }
                }
            }
        })
        .to_string(),
    );

    // Claude session in /workspace/repo-a (2 turns, calls `git` MCP which must NOT clear `github`!)
    write_file(
        &home.join(".claude/projects/repo-a/s1.jsonl"),
        &[
            serde_json::json!({
                "type": "assistant",
                "sessionId": "cl-a",
                "cwd": "/workspace/repo-a",
                "message": {
                    "role": "assistant",
                    "content": [
                        { "type": "tool_use", "id": "u1", "name": "mcp__git__status", "input": {} }
                    ]
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "sessionId": "cl-a",
                "cwd": "/workspace/repo-a",
                "message": { "role": "assistant", "content": "Clean repo." }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Claude session in /workspace/repo-b (3 turns)
    write_file(
        &home.join(".claude/projects/repo-b/s2.jsonl"),
        &[
            serde_json::json!({
                "type": "assistant",
                "sessionId": "cl-b",
                "cwd": "/workspace/repo-b",
                "message": { "role": "assistant", "content": "Turn 1" }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "sessionId": "cl-b",
                "cwd": "/workspace/repo-b",
                "message": { "role": "assistant", "content": "Turn 2" }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "sessionId": "cl-b",
                "cwd": "/workspace/repo-b",
                "message": { "role": "assistant", "content": "Turn 3" }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Codex session in /workspace/repo-a (5 turns -> must get ZERO Claude MCP tax!)
    let mut codex_lines = vec![serde_json::json!({
        "type": "session_meta",
        "payload": { "id": "cx-a", "cwd": "/workspace/repo-a" }
    })
    .to_string()];
    for i in 0..5 {
        codex_lines.push(
            serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": format!("Codex turn {i}") }]
                }
            })
            .to_string(),
        );
    }
    write_file(&home.join(".codex/sessions/2026/cx.jsonl"), &codex_lines.join("\n"));

    let cfg = ScanConfig {
        home_dir: Some(home.clone()),
        workspace_dir: Some(workspace.clone()),
        ..Default::default()
    };
    let sessions = scan_all_sessions(&cfg);
    let mcps = discover_mcp_configs(&workspace, Some(&home));
    let report = analyze(&sessions, &mcps, false);

    // Codex session must have ZERO Zombie MCP tokens from ~/.claude.json
    let codex_sess = report
        .sessions
        .iter()
        .find(|s| s.agent == AgentKind::CodexCli)
        .unwrap();
    assert_eq!(codex_sess.zombie_mcp_tokens, 0);

    // Project-scoped `sentry` in repo-a must ONLY count 2 turns (not repo-b's 3 turns or Codex's 5)
    let sentry = report.mcp_servers.iter().find(|m| m.name == "sentry").unwrap();
    assert!(sentry.is_zombie);
    assert_eq!(sentry.eligible_turns, 2);
    assert_eq!(sentry.wasted_tokens, 2 * 6_500);

    // `github` must NOT be cleared by `mcp__git__status` AND must NOT double-count in repo-a!
    // Total Claude turns across repo-a (2) + repo-b (3) = 5 turns total -> 5 * 14_500.
    let total_github_tokens: u64 = report
        .mcp_servers
        .iter()
        .filter(|m| m.name == "github")
        .map(|m| m.wasted_tokens)
        .sum();
    assert_eq!(total_github_tokens, 5 * 14_500);

    // `stripe` in untouched repo has 0 eligible turns -> must NOT be flagged zombie
    let stripe = report.mcp_servers.iter().find(|m| m.name == "stripe").unwrap();
    assert!(!stripe.is_zombie);
    assert_eq!(stripe.wasted_tokens, 0);

    // Sum of ZombieMcpEntry wasted_tokens must exactly equal ZombieMcpSchemas bucket tokens
    let zombie_bucket = report
        .buckets
        .iter()
        .find(|b| b.kind == BucketKind::ZombieMcpSchemas)
        .unwrap();
    let sum_entries: u64 = report.mcp_servers.iter().map(|m| m.wasted_tokens).sum();
    assert_eq!(zombie_bucket.tokens, sum_entries);
}

#[test]
fn codex_toml_prune_preserves_comments_formatting_and_ignores_similar_sections() {
    let original = r#"# User's personal Codex settings
model = "gpt-5-codex"

# Similar-prefix server must NOT be touched!
[mcp_servers.sentry_extra]
command = "npx"
args = ["-y", "sentry-extra"]

# Target server with inline comment
[mcp_servers.sentry] # prod errors
command = "npx"
args = ["-y", "@sentry/mcp-server"]

[mcp_servers.sentry.env]
SENTRY_ORG = "acme"

# Quoted server name with dot and existing enabled = true
[mcp_servers."my.custom"]
command = "node"
enabled = true # keep this comment
"#;

    let edited_sentry =
        render_disabled_codex_toml(original, "sentry", Path::new("config.toml")).unwrap();
    assert!(edited_sentry.contains("# User's personal Codex settings"));
    assert!(edited_sentry.contains("# Similar-prefix server must NOT be touched!"));
    assert!(edited_sentry.contains("[mcp_servers.sentry] # prod errors"));
    assert!(edited_sentry.contains("[mcp_servers.sentry.env]"));

    let doc: toml::Value = edited_sentry.parse().unwrap();
    assert_eq!(doc["mcp_servers"]["sentry"]["enabled"].as_bool(), Some(false));
    assert!(doc["mcp_servers"]["sentry_extra"].get("enabled").is_none());
    assert_eq!(
        doc["mcp_servers"]["sentry"]["env"]["SENTRY_ORG"].as_str(),
        Some("acme")
    );
    assert_eq!(doc["mcp_servers"]["my.custom"]["enabled"].as_bool(), Some(true));

    // Now disable quoted key with existing `enabled = true # keep this comment`
    let edited_both =
        render_disabled_codex_toml(&edited_sentry, "my.custom", Path::new("config.toml")).unwrap();
    assert!(edited_both.contains("enabled = false # keep this comment"));
    let doc2: toml::Value = edited_both.parse().unwrap();
    assert_eq!(doc2["mcp_servers"]["my.custom"]["enabled"].as_bool(), Some(false));
}

#[test]
fn claude_json_prune_preserves_other_keys_and_writes_unique_backups() {
    let dir = tempdir().unwrap();
    let claude_json = dir.path().join(".claude.json");
    let orig = serde_json::to_string_pretty(&serde_json::json!({
        "numStartups": 42,
        "theme": "dark",
        "mcpServers": {
            "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
            "playwright": { "command": "npx", "args": ["-y", "@playwright/mcp"] },
            "postgres": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-postgres"] }
        },
        "projects": {
            "/work/app": { "allowedTools": ["Read"] }
        }
    }))
    .unwrap();
    write_file(&claude_json, &orig);

    let plan1 = PrunePlan {
        server_name: "github".into(),
        config_path: claude_json.clone(),
        config_format: ConfigFormat::JsonMcpServers,
        project_key: None,
        backup_path: dir.path().join(".claude.json.bak"),
        wasted_tokens: 14_500,
        wasted_cost_usd: 0.04,
    };
    execute_prune_plan(&plan1, false).unwrap();

    // Second prune in the exact same second must create a distinct second backup
    let plan2 = PrunePlan {
        server_name: "playwright".into(),
        config_path: claude_json.clone(),
        config_format: ConfigFormat::JsonMcpServers,
        project_key: None,
        backup_path: dir.path().join(".claude.json.bak"),
        wasted_tokens: 11_200,
        wasted_cost_usd: 0.03,
    };
    let msg2 = execute_prune_plan(&plan2, false).unwrap();
    assert!(msg2.starts_with("[applied]"));

    // Original `.claude.json.bak` must still contain untouched original JSON (with github & playwright)
    let bak1: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join(".claude.json.bak")).unwrap())
            .unwrap();
    assert!(bak1["mcpServers"].get("github").is_some());
    assert!(bak1["mcpServers"].get("playwright").is_some());

    // Final `.claude.json` must preserve numStartups, theme, projects, and postgres
    let final_doc: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&claude_json).unwrap()).unwrap();
    assert_eq!(final_doc["numStartups"], 42);
    assert_eq!(final_doc["theme"], "dark");
    assert_eq!(final_doc["projects"]["/work/app"]["allowedTools"][0], "Read");
    assert!(final_doc["mcpServers"].get("github").is_none());
    assert!(final_doc["mcpServers"].get("playwright").is_none());
    assert!(final_doc["mcpServers"].get("postgres").is_some());
}

#[test]
fn probe_mcp_strict_handshake_and_timeout_kills_hanging_child() {
    let py = ["python3", "python"].into_iter().find(|bin| {
        Command::new(bin)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    });
    let Some(python_bin) = py else {
        return;
    };

    // 1. Strict MCP mock server: enforces initialize -> notifications/initialized -> tools/list order
    let strict_script = r#"
import json, sys
state = 0
for raw in sys.stdin:
    msg = json.loads(raw)
    m = msg.get("method")
    if m == "initialize" and state == 0:
        state = 1
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}}}}), flush=True)
    elif m == "notifications/initialized" and state == 1:
        state = 2
    elif m == "tools/list" and state == 2:
        tools = [
            {"name":"list_issues","description":"List issues","inputSchema":{"type":"object","properties":{"repo":{"type":"string"}}}},
            {"name":"create_pr","description":"Create PR","inputSchema":{"type":"object","properties":{"title":{"type":"string"}}}}
        ]
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"tools":tools}}), flush=True)
        break
    else:
        print(json.dumps({"jsonrpc":"2.0","id":msg.get("id",0),"error":{"code":-32002,"message":"out of order"}}), flush=True)
        break
"#;

    // 2. Hanging server that never responds -> must be killed promptly on timeout
    let hang_script = "import time; time.sleep(30)";

    let mut servers = vec![
        McpServerConfig {
            name: "strict_mock".into(),
            normalized_name: "strict_mock".into(),
            command: Some(python_bin.into()),
            args: vec!["-u".into(), "-c".into(), strict_script.into()],
            url: None,
            disabled: false,
            config_path: std::path::PathBuf::from(".mcp.json"),
            config_format: ConfigFormat::JsonMcpServers,
            project_key: None,
            project_scope: None,
            agent_scope: None,
            schema_tokens_per_turn: 3_200,
            schema_source: SchemaEstimateSource::DefaultHeuristic,
            probed_tool_count: None,
        },
        McpServerConfig {
            name: "hanging_mock".into(),
            normalized_name: "hanging_mock".into(),
            command: Some(python_bin.into()),
            args: vec!["-u".into(), "-c".into(), hang_script.into()],
            url: None,
            disabled: false,
            config_path: std::path::PathBuf::from(".mcp.json"),
            config_format: ConfigFormat::JsonMcpServers,
            project_key: None,
            project_scope: None,
            agent_scope: None,
            schema_tokens_per_turn: 3_200,
            schema_source: SchemaEstimateSource::DefaultHeuristic,
            probed_tool_count: None,
        },
    ];

    let started = std::time::Instant::now();
    probe_mcp_servers(&mut servers, std::time::Duration::from_millis(400));
    let elapsed = started.elapsed();

    assert_eq!(servers[0].schema_source, SchemaEstimateSource::Probed);
    assert_eq!(servers[0].probed_tool_count, Some(2));
    assert!(servers[0].schema_tokens_per_turn > 0);

    // Hanging server must stay unprobed and timeout must return well before 30s
    assert_eq!(servers[1].schema_source, SchemaEstimateSource::DefaultHeuristic);
    assert_eq!(servers[1].probed_tool_count, None);
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "probe took too long: {elapsed:?}"
    );
}
