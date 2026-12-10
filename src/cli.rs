use crate::model::AgentKind;
use crate::parsers::ScanConfig;
use clap::{Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum AgentArg {
    Claude,
    Codex,
    Opencode,
    Gemini,
}

impl From<AgentArg> for AgentKind {
    fn from(value: AgentArg) -> Self {
        match value {
            AgentArg::Claude => AgentKind::ClaudeCode,
            AgentArg::Codex => AgentKind::CodexCli,
            AgentArg::Opencode => AgentKind::OpenCode,
            AgentArg::Gemini => AgentKind::GeminiCli,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "ctxdu",
    version,
    about = "ncdu for coding agent context windows and Zombie MCP tax"
)]
pub struct Cli {
    /// Print a crisp ANSI terminal bar-chart summary straight to stdout (no TUI)
    #[arg(long, global = true)]
    pub summary: bool,

    /// Emit machine-readable JSON report to stdout
    #[arg(long, global = true)]
    pub json: bool,

    /// Disable ANSI colors in --summary output
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Filter to one or more coding agents (repeatable: --agent claude --agent codex)
    #[arg(long = "agent", value_enum, global = true)]
    pub agents: Vec<AgentArg>,

    /// Only include sessions active within the last N days
    #[arg(long, global = true)]
    pub days: Option<u64>,

    /// Limit number of most recent sessions analyzed
    #[arg(long, global = true)]
    pub limit: Option<usize>,

    /// Opt-in: spawn configured stdio MCP servers (3s timeout) to query exact tools/list schemas
    #[arg(long, global = true)]
    pub probe_mcp: bool,

    /// Workspace directory to inspect for project `.mcp.json` (defaults to current dir)
    #[arg(long, global = true)]
    pub workspace: Option<PathBuf>,

    /// Override home directory (useful for testing or custom log roots)
    #[arg(long, global = true)]
    pub home: Option<PathBuf>,

    /// Override Claude Code projects log directory
    #[arg(long, global = true)]
    pub claude_dir: Option<PathBuf>,

    /// Override Codex CLI sessions log directory
    #[arg(long, global = true)]
    pub codex_dir: Option<PathBuf>,

    /// Override OpenCode data directory
    #[arg(long, global = true)]
    pub opencode_dir: Option<PathBuf>,

    /// Override Gemini CLI root directory
    #[arg(long, global = true)]
    pub gemini_dir: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Scan local agent logs and print a crisp ANSI summary to stdout
    Scan,

    /// Launch interactive TUI (or --summary / --json) on a realistic synthetic demo dataset
    Demo,

    /// Export a lean, anonymized HANDOFF.md for starting a fresh session
    ExportHandoff {
        /// Optional session ID (or prefix) to summarize
        #[arg(long)]
        session: Option<String>,

        /// Output file path (use `-` to print to stdout)
        #[arg(short, long, default_value = "HANDOFF.md")]
        output: PathBuf,

        /// Use the synthetic demo dataset instead of local logs
        #[arg(long)]
        demo: bool,
    },

    /// Safely disable Zombie MCP servers (defaults to dry-run; creates .bak before editing)
    PruneMcp {
        /// Disable only this specific MCP server name (otherwise targets all active Zombies)
        #[arg(long)]
        server: Option<String>,

        /// Preview changes without modifying any files (default when --apply is omitted)
        #[arg(long)]
        dry_run: bool,

        /// Write .bak backups and actually disable Zombie MCP servers in config files
        #[arg(long)]
        apply: bool,

        /// Preview against the synthetic demo dataset
        #[arg(long)]
        demo: bool,
    },
}

impl Cli {
    pub fn to_scan_config(&self) -> ScanConfig {
        let agents = if self.agents.is_empty() {
            None
        } else {
            Some(self.agents.iter().copied().map(AgentKind::from).collect())
        };
        ScanConfig {
            home_dir: self.home.clone(),
            workspace_dir: self.workspace.clone(),
            claude_dir: self.claude_dir.clone(),
            codex_dir: self.codex_dir.clone(),
            opencode_dir: self.opencode_dir.clone(),
            gemini_dir: self.gemini_dir.clone(),
            agents,
            since_days: self.days,
            limit_sessions: self.limit,
        }
    }
}
