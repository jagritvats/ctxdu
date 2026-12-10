use crate::analyzer::TOOL_DUMP_THRESHOLD_TOKENS;
use crate::model::{AnalysisReport, AnalyzedSession};
use crate::tokens::{format_tokens, format_usd};
use std::collections::BTreeSet;

/// Generates a lean, anonymized `HANDOFF.md` ready to seed a fresh coding agent session
/// without carrying over bloated tool dumps, repeated file reads, or private paths/secrets.
pub fn generate_handoff(report: &AnalysisReport, session_id: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str("# Session Handoff\n\n");

    let target_sessions: Vec<&AnalyzedSession> = if let Some(sid) = session_id {
        let matched: Vec<&AnalyzedSession> = report
            .sessions
            .iter()
            .filter(|s| s.id == sid || s.id.starts_with(sid))
            .collect();
        if matched.is_empty() {
            report.sessions.iter().take(3).collect()
        } else {
            matched
        }
    } else {
        report.sessions.iter().take(3).collect()
    };

    if target_sessions.is_empty() {
        out.push_str("No coding-agent sessions were found to summarize.\n");
        return out;
    }

    out.push_str("## Context Snapshot\n\n");
    for s in &target_sessions {
        out.push_str(&format!(
            "- **{}** (`{}` / `{}`): {} turns, {} context tokens ({:.1}% bloat, est. {})\n",
            s.project,
            s.agent.short_tag(),
            short_id(&s.id),
            s.turns,
            format_tokens(s.total_tokens),
            s.waste_pct,
            format_usd(s.estimated_cost_usd),
        ));
    }
    out.push('\n');

    // Collect active files across selected sessions
    let mut active_files: BTreeSet<String> = BTreeSet::new();
    for s in &target_sessions {
        for f in &s.active_files {
            active_files.insert(sanitize_text(f));
        }
    }
    if !active_files.is_empty() {
        out.push_str("## Active Files\n\n");
        for f in active_files.iter().take(25) {
            out.push_str(&format!("- `{f}`\n"));
        }
        out.push('\n');
    }

    // Recent user intents (sanitized)
    let mut prompts: Vec<String> = Vec::new();
    for s in &target_sessions {
        for p in &s.recent_prompts {
            let clean = sanitize_text(p);
            if !clean.is_empty() && !prompts.contains(&clean) {
                prompts.push(clean);
            }
        }
    }
    if !prompts.is_empty() {
        out.push_str("## Recent Goals\n\n");
        for p in prompts.iter().take(8) {
            out.push_str(&format!("- {p}\n"));
        }
        out.push('\n');
    }

    // Bloat notes to avoid repeating in the new context window
    out.push_str("## Context Hygiene Notes\n\n");
    let mut wrote_note = false;

    let mut repeats: Vec<(String, u64, u64)> = target_sessions
        .iter()
        .flat_map(|s| {
            s.repeated_files
                .iter()
                .map(|r| (sanitize_text(&r.path), r.read_count, r.wasted_tokens))
        })
        .collect();
    repeats.sort_by_key(|b| std::cmp::Reverse(b.2));
    for (path, count, wasted) in repeats.into_iter().take(5) {
        out.push_str(&format!(
            "- Avoid re-reading `{path}` (read {count}x, {} wasted tokens).\n",
            format_tokens(wasted)
        ));
        wrote_note = true;
    }

    let mut dumps: Vec<(String, String, u64)> = target_sessions
        .iter()
        .flat_map(|s| {
            s.tool_dumps.iter().map(|d| {
                (
                    d.tool_name.clone(),
                    sanitize_text(&d.target),
                    d.tokens,
                )
            })
        })
        .collect();
    dumps.sort_by_key(|b| std::cmp::Reverse(b.2));
    for (tool, target, toks) in dumps.into_iter().take(5) {
        if toks >= TOOL_DUMP_THRESHOLD_TOKENS {
            out.push_str(&format!(
                "- Pipe/truncate `{tool}: {target}` output (dumped {} tokens).\n",
                format_tokens(toks)
            ));
            wrote_note = true;
        }
    }

    let zombies: Vec<_> = report
        .mcp_servers
        .iter()
        .filter(|m| m.is_zombie && m.wasted_tokens > 0)
        .take(5)
        .collect();
    if !zombies.is_empty() {
        let names = zombies
            .iter()
            .map(|z| format!("`{}` ({} tok/turn)", z.name, format_tokens(z.schema_tokens_per_turn)))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "- Unused MCP servers loaded every turn: {names}. Run `ctxdu prune-mcp` to preview disabling them.\n"
        ));
        wrote_note = true;
    }

    if !wrote_note {
        out.push_str("- Context looked lean; no major repeat-read or MCP bloat flagged.\n");
    }

    out
}

fn short_id(id: &str) -> String {
    id.chars().take(12).collect()
}

/// Redacts common secret prefixes and home-directory usernames so exported handoffs stay safe.
pub fn sanitize_text(input: &str) -> String {
    let mut s = input.replace('\\', "/");

    // Strip /Users/<name>/, /home/<name>/, C:/Users/<name>/
    for prefix in ["C:/Users/", "c:/Users/", "C:/users/", "/Users/", "/home/"] {
        while let Some(idx) = s.find(prefix) {
            let after = &s[idx + prefix.len()..];
            let end_rel = after.find('/').unwrap_or(after.len());
            let mut replaced = String::with_capacity(s.len());
            replaced.push_str(&s[..idx]);
            replaced.push('~');
            replaced.push_str(&after[end_rel..]);
            s = replaced;
        }
    }

    // Redact token-like strings per whitespace-delimited word
    let words: Vec<String> = s
        .split_whitespace()
        .map(|w| {
            let trimmed = w.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
            if looks_like_secret(trimmed) {
                "[REDACTED]".to_string()
            } else {
                w.to_string()
            }
        })
        .collect();

    words.join(" ")
}

fn looks_like_secret(tok: &str) -> bool {
    let prefixes = [
        "sk-",
        "sk_live_",
        "sk_test_",
        "ghp_",
        "gho_",
        "github_pat_",
        "AIza",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "hf_",
        "glpat-",
    ];
    if prefixes.iter().any(|p| tok.starts_with(p)) && tok.len() >= 14 {
        return true;
    }
    if let Some((k, v)) = tok.split_once('=') {
        let kl = k.to_ascii_lowercase();
        if (kl.contains("api_key") || kl.contains("secret") || kl.contains("token") || kl.contains("password"))
            && v.len() >= 10
        {
            return true;
        }
    }
    false
}
