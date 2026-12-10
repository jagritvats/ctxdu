use clap::Parser;
use ctxdu::analyzer::analyze;
use ctxdu::cli::{Cli, Commands};
use ctxdu::demo::build_demo_report;
use ctxdu::handoff::generate_handoff;
use ctxdu::mcp::{discover_mcp_configs, execute_prune_plan, probe_mcp_servers, PrunePlan};
use ctxdu::model::AnalysisReport;
use ctxdu::parsers::scan_all_sessions;
use ctxdu::summary::render_summary;
use ctxdu::tui::run_tui;
use std::fs;
use std::io::IsTerminal;
use std::process::ExitCode;
use std::time::Duration;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("ctxdu: {msg}");
            ExitCode::FAILURE
        }
    }
}

fn build_live_report(cli: &Cli) -> AnalysisReport {
    let scan_cfg = cli.to_scan_config();
    let sessions = scan_all_sessions(&scan_cfg);
    let workspace = scan_cfg.resolved_workspace();
    let home = scan_cfg.resolved_home();
    let mut mcp_configs = discover_mcp_configs(&workspace, home.as_deref());
    if cli.probe_mcp {
        probe_mcp_servers(&mut mcp_configs, Duration::from_secs(3));
    }
    analyze(&sessions, &mcp_configs, false)
}

fn should_use_color(cli: &Cli) -> bool {
    if cli.no_color || std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    std::io::stdout().is_terminal()
}

fn run(cli: Cli) -> Result<(), String> {
    match &cli.command {
        Some(Commands::Scan) => {
            let report = build_live_report(&cli);
            if cli.json {
                let json = serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("failed to serialize JSON: {e}"))?;
                println!("{json}");
            } else {
                print!("{}", render_summary(&report, should_use_color(&cli)));
            }
            Ok(())
        }
        Some(Commands::Demo) => {
            let report = build_demo_report();
            if cli.json {
                let json = serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("failed to serialize JSON: {e}"))?;
                println!("{json}");
            } else if cli.summary {
                print!("{}", render_summary(&report, should_use_color(&cli)));
            } else {
                run_tui(report).map_err(|e| format!("TUI error: {e}"))?;
            }
            Ok(())
        }
        Some(Commands::ExportHandoff {
            session,
            output,
            demo,
        }) => {
            let report = if *demo {
                build_demo_report()
            } else {
                build_live_report(&cli)
            };
            let md = generate_handoff(&report, session.as_deref());
            if output.as_os_str() == "-" {
                print!("{md}");
            } else {
                fs::write(output, md)
                    .map_err(|e| format!("failed to write {}: {e}", output.display()))?;
                println!("Wrote lean handoff to {}", output.display());
            }
            Ok(())
        }
        Some(Commands::PruneMcp {
            server,
            dry_run,
            apply,
            demo,
        }) => {
            let report = if *demo {
                build_demo_report()
            } else {
                build_live_report(&cli)
            };
            let effective_dry_run = *demo || *dry_run || !*apply;
            let targets: Vec<_> = report
                .mcp_servers
                .iter()
                .filter(|m| m.is_zombie)
                .filter(|m| {
                    server
                        .as_deref()
                        .map(|s| m.name.eq_ignore_ascii_case(s))
                        .unwrap_or(true)
                })
                .collect();

            if targets.is_empty() {
                println!("No active Zombie MCP servers matched.");
                return Ok(());
            }

            for entry in targets {
                let plan = PrunePlan::from_zombie(entry);
                let msg = execute_prune_plan(&plan, effective_dry_run)?;
                println!("{msg}");
            }
            if effective_dry_run && !*demo {
                println!("Dry-run complete (no files modified). Pass --apply to write .bak backups and disable.");
            }
            Ok(())
        }
        None => {
            let report = build_live_report(&cli);
            if cli.json {
                let json = serde_json::to_string_pretty(&report)
                    .map_err(|e| format!("failed to serialize JSON: {e}"))?;
                println!("{json}");
            } else if cli.summary {
                print!("{}", render_summary(&report, should_use_color(&cli)));
            } else {
                run_tui(report).map_err(|e| format!("TUI error: {e}"))?;
            }
            Ok(())
        }
    }
}
