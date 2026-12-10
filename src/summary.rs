use crate::model::{AnalysisReport, BucketKind};
use crate::tokens::{format_tokens, format_usd};
use std::fmt::Write;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";
const MAGENTA: &str = "\x1b[35m";

/// Renders a crisp, screenshot-ready `ncdu`-style summary report directly to stdout.
pub fn render_summary(report: &AnalysisReport, color: bool) -> String {
    let mut out = String::new();
    let c = |code: &'static str| if color { code } else { "" };

    let demo_tag = if report.is_demo { " [demo]" } else { "" };
    let _ = writeln!(
        out,
        "{}{}ctxdu{} v{}{demo_tag}  |  {} sessions  |  {} turns  |  {} tokens  |  {}{:.1}% bloat{}  |  est. {}",
        c(BOLD),
        c(CYAN),
        c(RESET),
        env!("CARGO_PKG_VERSION"),
        report.total_sessions,
        report.total_turns,
        format_tokens(report.total_tokens),
        c(if report.waste_pct >= 50.0 { RED } else { YELLOW }),
        report.waste_pct,
        c(RESET),
        format_usd(report.total_cost_usd),
    );

    if report.provider_usage.is_nonzero() {
        let _ = writeln!(
            out,
            "{}provider-reported usage: {} total ({} in / {} cache-read / {} out){}",
            c(DIM),
            format_tokens(report.provider_usage.total()),
            format_tokens(report.provider_usage.input_tokens),
            format_tokens(report.provider_usage.cache_read_tokens),
            format_tokens(report.provider_usage.output_tokens),
            c(RESET),
        );
    }

    if report.total_sessions == 0 && report.mcp_servers.is_empty() {
        let _ = writeln!(
            out,
            "\nNo agent session logs or MCP configs found. Try `ctxdu demo --summary` to preview."
        );
        return out;
    }

    // Section 1: 4-Bucket ncdu Bar Chart
    let _ = writeln!(out, "\n{}Context Attribution{}", c(BOLD), c(RESET));
    let bar_width = 26usize;
    for b in &report.buckets {
        let bar = render_bar(b.pct, bar_width);
        let b_color = match b.kind {
            BucketKind::ToolOutputDumps => c(YELLOW),
            BucketKind::ZombieMcpSchemas => c(RED),
            BucketKind::RepeatedFileReads => c(MAGENTA),
            BucketKind::ActiveCodeAndPrompts => c(GREEN),
        };
        let _ = writeln!(
            out,
            "  {b_color}{bar}{} {:>7} {:>5.1}%  {:>7}  {:<22} {}({} items){}",
            c(RESET),
            format_tokens(b.tokens),
            b.pct,
            format_usd(b.cost_usd),
            b.kind.label(),
            c(DIM),
            b.item_count,
            c(RESET),
        );
    }

    // Section 2: Top Context Offenders
    if !report.top_offenders.is_empty() {
        let _ = writeln!(out, "\n{}Top Offenders{}", c(BOLD), c(RESET));
        let max_toks = report
            .top_offenders
            .first()
            .map(|o| o.tokens)
            .unwrap_or(1)
            .max(1);
        for item in report.top_offenders.iter().take(8) {
            let rel_pct = (item.tokens as f64 / max_toks as f64) * 100.0;
            let mini_bar = render_bar(rel_pct, 12);
            let tag = match item.bucket {
                BucketKind::ToolOutputDumps => format!("{}tool{}", c(YELLOW), c(RESET)),
                BucketKind::ZombieMcpSchemas => format!("{}mcp {}", c(RED), c(RESET)),
                BucketKind::RepeatedFileReads => format!("{}read{}", c(MAGENTA), c(RESET)),
                BucketKind::ActiveCodeAndPrompts => format!("{}code{}", c(GREEN), c(RESET)),
            };
            let label = truncate_str(&item.label, 48);
            let _ = writeln!(
                out,
                "  [{tag}] {mini_bar} {:>7}  {:>7}  {label}",
                format_tokens(item.tokens),
                format_usd(item.cost_usd),
            );
        }
    }

    // Section 3: Zombie MCP Tax
    let zombies: Vec<_> = report
        .mcp_servers
        .iter()
        .filter(|m| m.is_zombie)
        .collect();
    if !zombies.is_empty() {
        let total_z_toks: u64 = zombies.iter().map(|z| z.wasted_tokens).sum();
        let total_z_usd: f64 = zombies.iter().map(|z| z.wasted_cost_usd).sum();
        let _ = writeln!(
            out,
            "\n{}Zombie MCP Tax{} ({} unused servers, {} tokens / {} est.)",
            c(BOLD),
            c(RESET),
            zombies.len(),
            format_tokens(total_z_toks),
            format_usd(total_z_usd),
        );
        for z in zombies.iter().take(6) {
            let cfg_name = z
                .config_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("config");
            let _ = writeln!(
                out,
                "  {}{:<18}{}  {:>7}  {:>7}  {}({}/turn x {} turns, {}, {}){}",
                c(RED),
                truncate_str(&z.name, 18),
                c(RESET),
                format_tokens(z.wasted_tokens),
                format_usd(z.wasted_cost_usd),
                c(DIM),
                format_tokens(z.schema_tokens_per_turn),
                z.eligible_turns,
                z.schema_source.label(),
                cfg_name,
                c(RESET),
            );
        }
        let _ = writeln!(
            out,
            "  {}hint: run `ctxdu prune-mcp` (dry-run) or `ctxdu --probe-mcp --summary` for live tool counts{}",
            c(DIM),
            c(RESET),
        );
    }

    // Section 4: Agents
    if !report.agents.is_empty() {
        let _ = writeln!(out, "\n{}Agents{}", c(BOLD), c(RESET));
        for a in &report.agents {
            let a_waste = if a.total_tokens > 0 {
                (a.bloat_tokens as f64 / a.total_tokens as f64) * 100.0
            } else {
                0.0
            };
            let sess_word = if a.sessions == 1 { "session " } else { "sessions" };
            let _ = writeln!(
                out,
                "  {:<12}  {:>3} {sess_word}  {:>4} turns  {:>7} tok  {:>5.1}% bloat  {:>7}",
                a.agent.display_name(),
                a.sessions,
                a.turns,
                format_tokens(a.total_tokens),
                a_waste,
                format_usd(a.cost_usd),
            );
        }
    }

    out
}

pub fn render_bar(pct: f64, width: usize) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f64).round() as usize;
    let filled = filled.min(width);
    let mut s = String::with_capacity(width * 3);
    for _ in 0..filled {
        s.push('█');
    }
    for _ in filled..width {
        s.push('░');
    }
    s
}

pub fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let taken: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() && max_chars > 3 {
        let shorter: String = taken.chars().take(max_chars - 3).collect();
        format!("{shorter}...")
    } else {
        taken
    }
}
