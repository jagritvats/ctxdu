use crate::handoff::generate_handoff;
use crate::mcp::{execute_prune_plan, PrunePlan};
use crate::model::{AnalysisReport, BucketItem, BucketKind, SortKey};
use crate::summary::{render_bar, truncate_str};
use crate::tokens::{format_tokens, format_usd};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::{Frame, Terminal};
use std::fs;
use std::io::{self, Stdout};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Overview,
    Sessions,
    ZombieMcps,
    TopOffenders,
}

impl ActiveTab {
    pub const ALL: [ActiveTab; 4] = [
        ActiveTab::Overview,
        ActiveTab::Sessions,
        ActiveTab::ZombieMcps,
        ActiveTab::TopOffenders,
    ];

    pub fn index(self) -> usize {
        match self {
            ActiveTab::Overview => 0,
            ActiveTab::Sessions => 1,
            ActiveTab::ZombieMcps => 2,
            ActiveTab::TopOffenders => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ActiveTab::Overview => "1:Overview",
            ActiveTab::Sessions => "2:Sessions",
            ActiveTab::ZombieMcps => "3:Zombie MCPs",
            ActiveTab::TopOffenders => "4:Top Offenders",
        }
    }

    pub fn next(self) -> Self {
        match self {
            ActiveTab::Overview => ActiveTab::Sessions,
            ActiveTab::Sessions => ActiveTab::ZombieMcps,
            ActiveTab::ZombieMcps => ActiveTab::TopOffenders,
            ActiveTab::TopOffenders => ActiveTab::Overview,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            ActiveTab::Overview => ActiveTab::TopOffenders,
            ActiveTab::Sessions => ActiveTab::Overview,
            ActiveTab::ZombieMcps => ActiveTab::Sessions,
            ActiveTab::TopOffenders => ActiveTab::ZombieMcps,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrillLevel {
    Root,
    OverviewBucket(BucketKind),
    SessionBuckets(usize),
    SessionBucketItems(usize, BucketKind),
}

pub struct AppState {
    pub report: AnalysisReport,
    pub tab: ActiveTab,
    pub drill: DrillLevel,
    pub sort: SortKey,
    pub selected: usize,
    pub show_help: bool,
    pub confirm_prune: Option<PrunePlan>,
    pub status_message: String,
    pub handoff_output_path: PathBuf,
    pub should_quit: bool,
}

impl AppState {
    pub fn new(report: AnalysisReport) -> Self {
        let default_status = if report.is_demo {
            "Demo mode | Enter/l: drill down | Backspace/h: up | Tab: switch view | ?: help | q: quit"
                .to_string()
        } else {
            "Enter/l: drill down | Backspace/h: up | Tab: view | s: sort | d: disable MCP | H: handoff | ?: help"
                .to_string()
        };
        Self {
            report,
            tab: ActiveTab::Overview,
            drill: DrillLevel::Root,
            sort: SortKey::Tokens,
            selected: 0,
            show_help: false,
            confirm_prune: None,
            status_message: default_status,
            handoff_output_path: PathBuf::from("HANDOFF.md"),
            should_quit: false,
        }
    }

    pub fn switch_tab(&mut self, tab: ActiveTab) {
        self.tab = tab;
        self.drill = DrillLevel::Root;
        self.selected = 0;
    }

    pub fn current_len(&self) -> usize {
        match self.tab {
            ActiveTab::Overview => match self.drill {
                DrillLevel::Root => self.report.buckets.len(),
                DrillLevel::OverviewBucket(kind) => self
                    .report
                    .buckets
                    .iter()
                    .find(|b| b.kind == kind)
                    .map(|b| b.top_items.len())
                    .unwrap_or(0),
                _ => 0,
            },
            ActiveTab::Sessions => match self.drill {
                DrillLevel::Root => self.report.sessions.len(),
                DrillLevel::SessionBuckets(idx) => self
                    .report
                    .sessions
                    .get(idx)
                    .map(|s| s.buckets.len())
                    .unwrap_or(0),
                DrillLevel::SessionBucketItems(idx, kind) => self
                    .report
                    .sessions
                    .get(idx)
                    .and_then(|s| s.buckets.iter().find(|b| b.kind == kind))
                    .map(|b| b.top_items.len())
                    .unwrap_or(0),
                _ => 0,
            },
            ActiveTab::ZombieMcps => self.report.mcp_servers.len(),
            ActiveTab::TopOffenders => self.report.top_offenders.len(),
        }
    }

    fn clamp_selection(&mut self) {
        let len = self.current_len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn move_down(&mut self) {
        let len = self.current_len();
        if len > 0 {
            self.selected = (self.selected + 1).min(len - 1);
        }
    }

    pub fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    pub fn drill_in(&mut self) {
        match self.tab {
            ActiveTab::Overview => {
                if self.drill == DrillLevel::Root {
                    if let Some(bucket) = self.report.buckets.get(self.selected) {
                        self.drill = DrillLevel::OverviewBucket(bucket.kind);
                        self.selected = 0;
                    }
                }
            }
            ActiveTab::Sessions => match self.drill {
                DrillLevel::Root => {
                    if self.selected < self.report.sessions.len() {
                        self.drill = DrillLevel::SessionBuckets(self.selected);
                        self.selected = 0;
                    }
                }
                DrillLevel::SessionBuckets(s_idx) => {
                    if let Some(kind) = self
                        .report
                        .sessions
                        .get(s_idx)
                        .and_then(|s| s.buckets.get(self.selected))
                        .map(|b| b.kind)
                    {
                        self.drill = DrillLevel::SessionBucketItems(s_idx, kind);
                        self.selected = 0;
                    }
                }
                _ => {}
            },
            ActiveTab::ZombieMcps => {
                self.request_prune_selected();
            }
            ActiveTab::TopOffenders => {
                if let Some(sid) = self
                    .report
                    .top_offenders
                    .get(self.selected)
                    .and_then(|item| item.session_id.clone())
                {
                    if let Some(pos) = self.report.sessions.iter().position(|s| s.id == sid) {
                        self.tab = ActiveTab::Sessions;
                        self.drill = DrillLevel::SessionBuckets(pos);
                        self.selected = 0;
                    }
                }
            }
        }
    }

    pub fn drill_out(&mut self) {
        match self.drill {
            DrillLevel::Root => {}
            DrillLevel::OverviewBucket(_) => {
                self.drill = DrillLevel::Root;
                self.selected = 0;
            }
            DrillLevel::SessionBuckets(idx) => {
                self.drill = DrillLevel::Root;
                self.selected = idx.min(self.report.sessions.len().saturating_sub(1));
            }
            DrillLevel::SessionBucketItems(idx, _) => {
                self.drill = DrillLevel::SessionBuckets(idx);
                self.selected = 0;
            }
        }
    }

    pub fn cycle_sort(&mut self) {
        self.sort = self.sort.next();
        self.apply_sort();
        self.status_message = format!("Sorted by: {}", self.sort.label());
    }

    fn apply_sort(&mut self) {
        match self.sort {
            SortKey::Tokens => {
                self.report
                    .sessions
                    .sort_by_key(|b| std::cmp::Reverse(b.total_tokens));
                self.report
                    .buckets
                    .sort_by_key(|b| std::cmp::Reverse(b.tokens));
                self.report
                    .top_offenders
                    .sort_by_key(|b| std::cmp::Reverse(b.tokens));
                self.report
                    .mcp_servers
                    .sort_by_key(|b| std::cmp::Reverse(b.wasted_tokens));
            }
            SortKey::Cost => {
                self.report.sessions.sort_by(|a, b| {
                    b.estimated_cost_usd
                        .partial_cmp(&a.estimated_cost_usd)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                self.report.buckets.sort_by(|a, b| {
                    b.cost_usd
                        .partial_cmp(&a.cost_usd)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                self.report.top_offenders.sort_by(|a, b| {
                    b.cost_usd
                        .partial_cmp(&a.cost_usd)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                self.report.mcp_servers.sort_by(|a, b| {
                    b.wasted_cost_usd
                        .partial_cmp(&a.wasted_cost_usd)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
            SortKey::WastePct => {
                self.report.sessions.sort_by(|a, b| {
                    b.waste_pct
                        .partial_cmp(&a.waste_pct)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                self.report.buckets.sort_by(|a, b| {
                    b.kind
                        .is_bloat()
                        .cmp(&a.kind.is_bloat())
                        .then_with(|| b.tokens.cmp(&a.tokens))
                });
            }
            SortKey::Recency => {
                self.report.sessions.sort_by(|a, b| {
                    b.last_activity
                        .or(b.started_at)
                        .cmp(&a.last_activity.or(a.started_at))
                });
            }
        }
        self.clamp_selection();
    }

    pub fn request_prune_selected(&mut self) {
        if self.tab != ActiveTab::ZombieMcps {
            self.switch_tab(ActiveTab::ZombieMcps);
            self.status_message =
                "Select a Zombie MCP server and press 'd' to preview/disable it safely."
                    .to_string();
            return;
        }
        if let Some(entry) = self.report.mcp_servers.get(self.selected) {
            if !entry.is_zombie {
                self.status_message = format!(
                    "'{}' is {}; only active Zombie MCPs (0 calls) are offered for disable.",
                    entry.name,
                    if entry.disabled {
                        "already disabled"
                    } else {
                        "actively used"
                    }
                );
                return;
            }
            self.confirm_prune = Some(PrunePlan::from_zombie(entry));
        }
    }

    pub fn confirm_prune_apply(&mut self) {
        let Some(plan) = self.confirm_prune.take() else {
            return;
        };
        if self.report.is_demo {
            let preview = execute_prune_plan(&plan, true).unwrap_or_default();
            if let Some(m) = self
                .report
                .mcp_servers
                .iter_mut()
                .find(|m| {
                    m.name == plan.server_name
                        && m.config_path == plan.config_path
                        && m.project_key == plan.project_key
                })
            {
                m.disabled = true;
                m.is_zombie = false;
            }
            self.status_message = format!("{preview} (demo simulated)");
            return;
        }
        match execute_prune_plan(&plan, false) {
            Ok(msg) => {
                if let Some(m) = self
                    .report
                    .mcp_servers
                    .iter_mut()
                    .find(|m| {
                    m.name == plan.server_name
                        && m.config_path == plan.config_path
                        && m.project_key == plan.project_key
                })
                {
                    m.disabled = true;
                    m.is_zombie = false;
                }
                self.status_message = msg;
            }
            Err(err) => {
                self.status_message = format!("Prune failed: {err}");
            }
        }
    }

    pub fn export_handoff_file(&mut self) {
        let session_id = match (self.tab, &self.drill) {
            (ActiveTab::Sessions, DrillLevel::Root) => self
                .report
                .sessions
                .get(self.selected)
                .map(|s| s.id.as_str()),
            (ActiveTab::Sessions, DrillLevel::SessionBuckets(idx))
            | (ActiveTab::Sessions, DrillLevel::SessionBucketItems(idx, _)) => {
                self.report.sessions.get(*idx).map(|s| s.id.as_str())
            }
            _ => None,
        };

        let md = generate_handoff(&self.report, session_id);
        match fs::write(&self.handoff_output_path, md) {
            Ok(()) => {
                self.status_message =
                    format!("Exported lean handoff to {}", self.handoff_output_path.display());
            }
            Err(e) => {
                self.status_message = format!("Failed to write handoff: {e}");
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        // Modal: confirm prune dialog
        if self.confirm_prune.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => self.confirm_prune_apply(),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.confirm_prune = None;
                    self.status_message = "Cancelled MCP disable (no files modified).".to_string();
                }
                _ => {}
            }
            return;
        }

        // Modal: help overlay
        if self.show_help {
            match key.code {
                KeyCode::Char('?') | KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                    self.show_help = false;
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Esc => {
                if self.drill != DrillLevel::Root {
                    self.drill_out();
                } else {
                    self.should_quit = true;
                }
            }
            KeyCode::Char('?') => self.show_help = true,
            KeyCode::Down | KeyCode::Char('j') => self.move_down(),
            KeyCode::Up | KeyCode::Char('k') => self.move_up(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.drill_in(),
            KeyCode::Backspace | KeyCode::Left | KeyCode::Char('h') => self.drill_out(),
            KeyCode::Tab => self.switch_tab(self.tab.next()),
            KeyCode::BackTab => self.switch_tab(self.tab.prev()),
            KeyCode::Char('1') => self.switch_tab(ActiveTab::Overview),
            KeyCode::Char('2') => self.switch_tab(ActiveTab::Sessions),
            KeyCode::Char('3') => self.switch_tab(ActiveTab::ZombieMcps),
            KeyCode::Char('4') => self.switch_tab(ActiveTab::TopOffenders),
            KeyCode::Char('s') => self.cycle_sort(),
            KeyCode::Char('d') => self.request_prune_selected(),
            KeyCode::Char('H') => self.export_handoff_file(),
            _ => {}
        }
    }
}

/// Runs the interactive ratatui TUI until the user quits.
pub fn run_tui(report: AnalysisReport) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = AppState::new(report);
    let res = run_event_loop(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    res
}

fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut AppState,
) -> io::Result<()> {
    loop {
        terminal.draw(|f| draw_ui(f, app))?;
        if app.should_quit {
            break;
        }
        if event::poll(Duration::from_millis(120))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == crossterm::event::KeyEventKind::Press {
                    app.handle_key(key);
                }
            }
        }
    }
    Ok(())
}

/// Renders one frame onto any ratatui `Backend` (used both live and in headless `TestBackend` tests).
pub fn draw_frame<B: Backend>(terminal: &mut Terminal<B>, app: &AppState) -> io::Result<()> {
    terminal.draw(|f| draw_ui(f, app))?;
    Ok(())
}

pub fn draw_ui(f: &mut Frame, app: &AppState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header stats
            Constraint::Length(3), // Tabs + breadcrumb
            Constraint::Min(8),    // Main ncdu list
            Constraint::Length(2), // Footer status
        ])
        .split(f.area());

    render_header(f, app, chunks[0]);
    render_tabs(f, app, chunks[1]);
    render_main(f, app, chunks[2]);
    render_footer(f, app, chunks[3]);

    if app.show_help {
        render_help_modal(f);
    } else if let Some(plan) = &app.confirm_prune {
        render_prune_modal(f, plan, app.report.is_demo);
    }
}

fn render_header(f: &mut Frame, app: &AppState, area: Rect) {
    let r = &app.report;
    let demo_str = if r.is_demo { " [DEMO]" } else { "" };
    let waste_color = if r.waste_pct >= 50.0 {
        Color::Red
    } else if r.waste_pct >= 25.0 {
        Color::Yellow
    } else {
        Color::Green
    };

    let line = Line::from(vec![
        Span::styled(
            format!(" ctxdu v{}{demo_str} ", env!("CARGO_PKG_VERSION")),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" | "),
        Span::raw(format!("{} sessions", r.total_sessions)),
        Span::raw(" | "),
        Span::raw(format!("{} turns", r.total_turns)),
        Span::raw(" | "),
        Span::styled(
            format!("{} tok", format_tokens(r.total_tokens)),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(" | "),
        Span::styled(
            format!("{:.1}% bloat", r.waste_pct),
            Style::default()
                .fg(waste_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" | "),
        Span::styled(
            format!("est. {}", format_usd(r.total_cost_usd)),
            Style::default().fg(Color::Yellow),
        ),
        Span::raw(format!(" | sort:{}", app.sort.label())),
    ]);

    let p = Paragraph::new(line).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(Color::DarkGray)),
    );
    f.render_widget(p, area);
}

fn render_tabs(f: &mut Frame, app: &AppState, area: Rect) {
    let titles: Vec<Line> = ActiveTab::ALL
        .iter()
        .map(|t| Line::from(t.title()))
        .collect();
    let tabs = Tabs::new(titles)
        .select(app.tab.index())
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(breadcrumb(app))
                .border_style(Style::default().fg(Color::DarkGray)),
        )
        .highlight_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );
    f.render_widget(tabs, area);
}

fn breadcrumb(app: &AppState) -> String {
    match (app.tab, &app.drill) {
        (ActiveTab::Overview, DrillLevel::Root) => " / overview ".to_string(),
        (ActiveTab::Overview, DrillLevel::OverviewBucket(kind)) => {
            format!(" / overview / {} ", kind.label())
        }
        (ActiveTab::Sessions, DrillLevel::Root) => " / sessions ".to_string(),
        (ActiveTab::Sessions, DrillLevel::SessionBuckets(idx)) => {
            let name = app
                .report
                .sessions
                .get(*idx)
                .map(|s| format!("{} ({})", s.project, s.agent.short_tag()))
                .unwrap_or_else(|| "session".to_string());
            format!(" / sessions / {name} ")
        }
        (ActiveTab::Sessions, DrillLevel::SessionBucketItems(idx, kind)) => {
            let name = app
                .report
                .sessions
                .get(*idx)
                .map(|s| s.project.as_str())
                .unwrap_or("session");
            format!(" / sessions / {name} / {} ", kind.label())
        }
        (ActiveTab::ZombieMcps, _) => " / zombie-mcps ".to_string(),
        (ActiveTab::TopOffenders, _) => " / top-offenders ".to_string(),
        _ => " / ".to_string(),
    }
}

fn render_main(f: &mut Frame, app: &AppState, area: Rect) {
    let inner_width = area.width.saturating_sub(4) as usize;
    let bar_w = if inner_width >= 95 { 22 } else { 14 };

    let items: Vec<ListItem> = match app.tab {
        ActiveTab::Overview => match app.drill {
            DrillLevel::Root => app
                .report
                .buckets
                .iter()
                .map(|b| {
                    let bar = render_bar(b.pct, bar_w);
                    let color = bucket_color(b.kind);
                    ListItem::new(Line::from(vec![
                        Span::styled(bar, Style::default().fg(color)),
                        Span::raw(format!(
                            " {:>7} {:>5.1}%  {:>7}  ",
                            format_tokens(b.tokens),
                            b.pct,
                            format_usd(b.cost_usd)
                        )),
                        Span::styled(
                            format!("{:<22}", b.kind.label()),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("({} items)", b.item_count),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                })
                .collect(),
            DrillLevel::OverviewBucket(kind) => app
                .report
                .buckets
                .iter()
                .find(|b| b.kind == kind)
                .map(|b| render_bucket_items(&b.top_items, bar_w, inner_width))
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        ActiveTab::Sessions => match app.drill {
            DrillLevel::Root => {
                let max_toks = app
                    .report
                    .sessions
                    .iter()
                    .map(|s| s.total_tokens)
                    .max()
                    .unwrap_or(1)
                    .max(1);
                app.report
                    .sessions
                    .iter()
                    .map(|s| {
                        let rel = (s.total_tokens as f64 / max_toks as f64) * 100.0;
                        let bar = render_bar(rel, bar_w.min(16));
                        let wcolor = if s.waste_pct >= 50.0 {
                            Color::Red
                        } else if s.waste_pct >= 25.0 {
                            Color::Yellow
                        } else {
                            Color::Green
                        };
                        ListItem::new(Line::from(vec![
                            Span::styled(bar, Style::default().fg(wcolor)),
                            Span::raw(format!(
                                " {:>7} {:>7} ",
                                format_tokens(s.total_tokens),
                                format_usd(s.estimated_cost_usd)
                            )),
                            Span::styled(
                                format!("{:>5.1}% ", s.waste_pct),
                                Style::default().fg(wcolor),
                            ),
                            Span::styled(
                                format!("[{:<8}] ", s.agent.short_tag()),
                                Style::default().fg(Color::Cyan),
                            ),
                            Span::styled(
                                truncate_str(&s.project, 24),
                                Style::default().add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("  {}t  {}", s.turns, truncate_str(&s.model, 22)),
                                Style::default().fg(Color::DarkGray),
                            ),
                        ]))
                    })
                    .collect()
            }
            DrillLevel::SessionBuckets(idx) => app
                .report
                .sessions
                .get(idx)
                .map(|s| {
                    s.buckets
                        .iter()
                        .map(|b| {
                            let bar = render_bar(b.pct, bar_w);
                            let color = bucket_color(b.kind);
                            ListItem::new(Line::from(vec![
                                Span::styled(bar, Style::default().fg(color)),
                                Span::raw(format!(
                                    " {:>7} {:>5.1}%  {:>7}  ",
                                    format_tokens(b.tokens),
                                    b.pct,
                                    format_usd(b.cost_usd)
                                )),
                                Span::styled(
                                    format!("{:<22}", b.kind.label()),
                                    Style::default().add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    format!("({} items)", b.item_count),
                                    Style::default().fg(Color::DarkGray),
                                ),
                            ]))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            DrillLevel::SessionBucketItems(idx, kind) => app
                .report
                .sessions
                .get(idx)
                .and_then(|s| s.buckets.iter().find(|b| b.kind == kind))
                .map(|b| render_bucket_items(&b.top_items, bar_w, inner_width))
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        ActiveTab::ZombieMcps => {
            let max_wasted = app
                .report
                .mcp_servers
                .iter()
                .map(|m| m.wasted_tokens)
                .max()
                .unwrap_or(1)
                .max(1);
            app.report
                .mcp_servers
                .iter()
                .map(|m| {
                    let rel = (m.wasted_tokens as f64 / max_wasted as f64) * 100.0;
                    let bar = render_bar(rel, 14);
                    let (badge, color) = if m.disabled {
                        ("DISABLED", Color::DarkGray)
                    } else if m.is_zombie {
                        ("ZOMBIE  ", Color::Red)
                    } else {
                        ("ACTIVE  ", Color::Green)
                    };
                    let cfg_file = m
                        .config_path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("config");
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            format!("[{badge}] "),
                            Style::default().fg(color).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(bar, Style::default().fg(color)),
                        Span::raw(format!(
                            " {:>7} {:>7}  ",
                            format_tokens(m.wasted_tokens),
                            format_usd(m.wasted_cost_usd)
                        )),
                        Span::styled(
                            format!("{:<16}", truncate_str(&m.name, 16)),
                            Style::default().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(
                                "calls:{} | {}/turn x {}t [{}] ({cfg_file})",
                                m.calls_observed,
                                format_tokens(m.schema_tokens_per_turn),
                                m.eligible_turns,
                                m.schema_source.label()
                            ),
                            Style::default().fg(Color::DarkGray),
                        ),
                    ]))
                })
                .collect()
        }
        ActiveTab::TopOffenders => render_bucket_items(&app.report.top_offenders, bar_w, inner_width),
    };

    if items.is_empty() {
        let empty = Paragraph::new(
            "No entries in this view. Press Backspace/h to go back, Tab to switch views, or run `ctxdu demo`.",
        )
        .style(Style::default().fg(Color::DarkGray))
        .block(Block::default().borders(Borders::ALL));
        f.render_widget(empty, area);
        return;
    }

    let mut state = ListState::default();
    state.select(Some(app.selected.min(items.len().saturating_sub(1))));

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL))
        .highlight_style(
            Style::default()
                .bg(Color::DarkGray)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");

    f.render_stateful_widget(list, area, &mut state);
}

fn render_bucket_items(items: &[BucketItem], bar_w: usize, inner_width: usize) -> Vec<ListItem<'static>> {
    let max_toks = items.iter().map(|i| i.tokens).max().unwrap_or(1).max(1);
    let label_budget = inner_width.saturating_sub(bar_w + 28).clamp(20, 56);

    items
        .iter()
        .map(|item| {
            let rel = (item.tokens as f64 / max_toks as f64) * 100.0;
            let bar = render_bar(rel, bar_w.min(16));
            let color = bucket_color(item.bucket);
            ListItem::new(Line::from(vec![
                Span::styled(bar, Style::default().fg(color)),
                Span::raw(format!(
                    " {:>7} {:>7}  ",
                    format_tokens(item.tokens),
                    format_usd(item.cost_usd)
                )),
                Span::styled(
                    truncate_str(&item.label, label_budget),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", truncate_str(&item.detail, 36)),
                    Style::default().fg(Color::DarkGray),
                ),
            ]))
        })
        .collect()
}

fn bucket_color(kind: BucketKind) -> Color {
    match kind {
        BucketKind::ToolOutputDumps => Color::Yellow,
        BucketKind::ZombieMcpSchemas => Color::Red,
        BucketKind::RepeatedFileReads => Color::Magenta,
        BucketKind::ActiveCodeAndPrompts => Color::Green,
    }
}

fn render_footer(f: &mut Frame, app: &AppState, area: Rect) {
    let p = Paragraph::new(Line::from(vec![
        Span::styled(" > ", Style::default().fg(Color::Cyan)),
        Span::raw(&app.status_message),
    ]))
    .style(Style::default().fg(Color::Gray));
    f.render_widget(p, area);
}

fn render_help_modal(f: &mut Frame) {
    let area = centered_rect(70, 65, f.area());
    f.render_widget(Clear, area);
    let text = vec![
        Line::from(Span::styled(
            "ctxdu Keyboard Controls",
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  j / k, Down / Up      Move selection"),
        Line::from("  Enter / l / Right     Drill into bucket, session, or offender"),
        Line::from("  Backspace / h / Left  Go back up one level"),
        Line::from("  Tab / Shift+Tab       Cycle tabs (Overview / Sessions / Zombie MCPs / Offenders)"),
        Line::from("  1 / 2 / 3 / 4         Jump directly to a tab"),
        Line::from("  s                     Cycle sort (tokens / cost / waste% / recent)"),
        Line::from("  d                     Safe disable selected Zombie MCP (creates .bak backup)"),
        Line::from("  H                     Export lean anonymized HANDOFF.md"),
        Line::from("  ?                     Toggle this help"),
        Line::from("  q / Esc               Quit (or step back up from drill-down)"),
    ];
    let p = Paragraph::new(text)
        .block(
            Block::default()
                .title(" Help ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Cyan)),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn render_prune_modal(f: &mut Frame, plan: &PrunePlan, is_demo: bool) {
    let area = centered_rect(76, 45, f.area());
    f.render_widget(Clear, area);
    let mode_note = if is_demo {
        "Demo mode: confirming simulates disabling without modifying disk."
    } else {
        "A .bak backup will be written before editing the config file."
    };
    let text = vec![
        Line::from(Span::styled(
            format!("Disable Zombie MCP '{}'?", plan.server_name),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(format!("  Action:  {}", plan.action_summary())),
        Line::from(format!(
            "  Savings: {} tokens / {} est. across scanned sessions",
            format_tokens(plan.wasted_tokens),
            format_usd(plan.wasted_cost_usd)
        )),
        Line::from(""),
        Line::from(Span::styled(mode_note, Style::default().fg(Color::Yellow))),
        Line::from(""),
        Line::from(Span::styled(
            "  Press [y] to apply, or [n] / [Esc] to cancel.",
            Style::default().add_modifier(Modifier::BOLD),
        )),
    ];
    let p = Paragraph::new(text)
        .block(
            Block::default()
                .title(" Confirm Safe MCP Disable ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Red)),
        )
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_layout[1])[1]
}
