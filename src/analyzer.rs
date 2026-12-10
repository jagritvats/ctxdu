use crate::model::{
    AgentBreakdown, AgentKind, AnalysisReport, AnalyzedSession, BucketItem, BucketKind,
    BucketSummary, EventKind, FileReadOffender, McpServerConfig, ProviderUsage, RawSession,
    ToolDumpOffender, ZombieMcpEntry,
};
use crate::parsers::{display_file_path, normalize_mcp_name, session_matches_project_scope};
use crate::tokens::estimate_input_cost_usd;
use chrono::Utc;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Minimum token size for a raw tool output to be classified as an oversized "Tool Output Dump"
/// rather than normal concise tool output (which stays in Active Code & Prompts).
pub const TOOL_DUMP_THRESHOLD_TOKENS: u64 = 1_000;

/// Runs 4-bucket context attribution and Zombie MCP cross-referencing across all sessions.
pub fn analyze(
    raw_sessions: &[RawSession],
    mcp_configs: &[McpServerConfig],
    is_demo: bool,
) -> AnalysisReport {
    let total_turns: u64 = raw_sessions
        .iter()
        .fold(0u64, |acc, s| acc.saturating_add(s.turns));

    // 1. Evaluate each configured MCP server strictly within its matching agent & project scope.
    let mut zombie_entries: Vec<ZombieMcpEntry> = Vec::with_capacity(mcp_configs.len());
    let mut config_norm_names: Vec<String> = Vec::with_capacity(mcp_configs.len());

    for cfg in mcp_configs {
        let mut calls_observed: u64 = 0;
        let mut matching_turns: u64 = 0;

        for s in raw_sessions {
            if !mcp_applies_to_session(cfg, s) {
                continue;
            }
            matching_turns = matching_turns.saturating_add(s.turns);
            for (server, &count) in &s.mcp_calls {
                let norm_obs = normalize_mcp_name(server);
                if mcp_name_matches(&norm_obs, &cfg.normalized_name) {
                    calls_observed = calls_observed.saturating_add(count);
                }
            }
        }

        let is_zombie = !cfg.disabled && matching_turns > 0 && calls_observed == 0;
        config_norm_names.push(cfg.normalized_name.clone());
        zombie_entries.push(ZombieMcpEntry {
            name: cfg.name.clone(),
            config_path: cfg.config_path.clone(),
            config_format: cfg.config_format,
            project_key: cfg.project_key.clone(),
            project_scope: cfg.project_scope.clone(),
            agent_scope: cfg.agent_scope,
            calls_observed,
            is_zombie,
            disabled: cfg.disabled,
            // For active/disabled configs, display matching_turns; for zombies,
            // accumulate exact deduplicated turns during per-session attribution below.
            eligible_turns: if is_zombie { 0 } else { matching_turns },
            schema_tokens_per_turn: cfg.schema_tokens_per_turn,
            schema_source: cfg.schema_source,
            probed_tool_count: cfg.probed_tool_count,
            wasted_tokens: 0,
            wasted_cost_usd: 0.0,
        });
    }

    // Order zombie indices so project-scoped entries take priority over unscoped/global entries
    // when deduplicating the same server name within a single session.
    let mut zombie_order: Vec<usize> = (0..zombie_entries.len())
        .filter(|&i| zombie_entries[i].is_zombie)
        .collect();
    zombie_order.sort_by(|&a, &b| {
        let a_proj = zombie_entries[a].project_scope.is_some();
        let b_proj = zombie_entries[b].project_scope.is_some();
        let a_agent = zombie_entries[a].agent_scope.is_some();
        let b_agent = zombie_entries[b].agent_scope.is_some();
        b_proj
            .cmp(&a_proj)
            .then_with(|| b_agent.cmp(&a_agent))
            .then_with(|| zombie_entries[a].name.cmp(&zombie_entries[b].name))
    });

    // 2. Analyze each session into the 4 context buckets.
    let mut analyzed_sessions: Vec<AnalyzedSession> = Vec::with_capacity(raw_sessions.len());
    let mut global_bucket_tokens: BTreeMap<BucketKind, u64> = BTreeMap::new();
    let mut global_bucket_cost: BTreeMap<BucketKind, f64> = BTreeMap::new();
    let mut global_bucket_items: BTreeMap<BucketKind, Vec<BucketItem>> = BTreeMap::new();
    for kind in BucketKind::ALL {
        global_bucket_tokens.insert(kind, 0);
        global_bucket_cost.insert(kind, 0.0);
        global_bucket_items.insert(kind, Vec::new());
    }

    let mut global_provider_usage = ProviderUsage::default();
    let mut total_skipped_lines: u64 = 0;

    // Track per-agent rollups
    let mut agent_map: BTreeMap<AgentKind, AgentBreakdown> = BTreeMap::new();

    for raw in raw_sessions {
        total_skipped_lines = total_skipped_lines.saturating_add(raw.skipped_lines);
        global_provider_usage.add_assign(&raw.provider_usage);

        let model_name = raw
            .model
            .clone()
            .unwrap_or_else(|| raw.agent.default_model().to_string());

        let mut tool_dump_tokens: u64 = 0;
        let mut active_tokens: u64 = 0;
        let mut repeated_read_tokens: u64 = 0;

        let mut tool_dumps: Vec<ToolDumpOffender> = Vec::new();
        let mut file_reads: HashMap<String, (u64, u64, u64)> = HashMap::new(); // path -> (count, first_tokens, wasted_tokens)
        let mut active_files_set: BTreeSet<String> = BTreeSet::new();
        let mut recent_prompts: Vec<String> = Vec::new();
        let mut active_items: Vec<BucketItem> = Vec::new();

        for ev in &raw.events {
            match &ev.kind {
                EventKind::FileRead { path, .. } => {
                    let display = display_file_path(path);
                    active_files_set.insert(display);
                    let entry = file_reads.entry(path.clone()).or_insert((0, 0, 0));
                    entry.0 += 1;
                    if entry.0 == 1 {
                        entry.1 = ev.tokens;
                        active_tokens = active_tokens.saturating_add(ev.tokens);
                    } else {
                        entry.2 = entry.2.saturating_add(ev.tokens);
                        repeated_read_tokens = repeated_read_tokens.saturating_add(ev.tokens);
                    }
                }
                EventKind::ToolOutput {
                    tool_name,
                    command_or_target,
                    mcp_server,
                    is_error,
                } => {
                    if ev.tokens >= TOOL_DUMP_THRESHOLD_TOKENS {
                        tool_dump_tokens = tool_dump_tokens.saturating_add(ev.tokens);
                        let cost = estimate_input_cost_usd(ev.tokens, Some(&model_name));
                        tool_dumps.push(ToolDumpOffender {
                            tool_name: tool_name.clone(),
                            target: command_or_target.clone(),
                            tokens: ev.tokens,
                            cost_usd: cost,
                            is_error: *is_error,
                            session_id: raw.id.clone(),
                            agent: raw.agent,
                        });
                    } else {
                        // Concise tool results (< TOOL_DUMP_THRESHOLD_TOKENS) are normal working context, not bloat.
                        active_tokens = active_tokens.saturating_add(ev.tokens);
                        let detail = if mcp_server.is_some() {
                            "concise MCP output"
                        } else if *is_error {
                            "concise tool error"
                        } else {
                            "concise tool output"
                        };
                        active_items.push(BucketItem {
                            label: format!("{tool_name}: {command_or_target}"),
                            detail: detail.to_string(),
                            tokens: ev.tokens,
                            cost_usd: estimate_input_cost_usd(ev.tokens, Some(&model_name)),
                            count: 1,
                            session_id: Some(raw.id.clone()),
                            agent: Some(raw.agent),
                            bucket: BucketKind::ActiveCodeAndPrompts,
                        });
                    }
                }
                EventKind::FileEdit { path, tool_name } => {
                    let display = display_file_path(path);
                    active_files_set.insert(display.clone());
                    active_tokens = active_tokens.saturating_add(ev.tokens);
                    active_items.push(BucketItem {
                        label: format!("{tool_name}: {display}"),
                        detail: "code edit".to_string(),
                        tokens: ev.tokens,
                        cost_usd: estimate_input_cost_usd(ev.tokens, Some(&model_name)),
                        count: 1,
                        session_id: Some(raw.id.clone()),
                        agent: Some(raw.agent),
                        bucket: BucketKind::ActiveCodeAndPrompts,
                    });
                }
                EventKind::UserPrompt { preview } => {
                    active_tokens = active_tokens.saturating_add(ev.tokens);
                    if !preview.is_empty() {
                        recent_prompts.push(preview.clone());
                    }
                    active_items.push(BucketItem {
                        label: format!("user: {preview}"),
                        detail: "prompt".to_string(),
                        tokens: ev.tokens,
                        cost_usd: estimate_input_cost_usd(ev.tokens, Some(&model_name)),
                        count: 1,
                        session_id: Some(raw.id.clone()),
                        agent: Some(raw.agent),
                        bucket: BucketKind::ActiveCodeAndPrompts,
                    });
                }
                EventKind::AssistantText { preview } => {
                    active_tokens = active_tokens.saturating_add(ev.tokens);
                    active_items.push(BucketItem {
                        label: format!("assistant: {preview}"),
                        detail: "response".to_string(),
                        tokens: ev.tokens,
                        cost_usd: estimate_input_cost_usd(ev.tokens, Some(&model_name)),
                        count: 1,
                        session_id: Some(raw.id.clone()),
                        agent: Some(raw.agent),
                        bucket: BucketKind::ActiveCodeAndPrompts,
                    });
                }
                EventKind::McpToolCall { server, tool } => {
                    active_tokens = active_tokens.saturating_add(ev.tokens);
                    active_items.push(BucketItem {
                        label: format!("mcp:{server}/{tool}"),
                        detail: "active MCP call".to_string(),
                        tokens: ev.tokens,
                        cost_usd: estimate_input_cost_usd(ev.tokens, Some(&model_name)),
                        count: 1,
                        session_id: Some(raw.id.clone()),
                        agent: Some(raw.agent),
                        bucket: BucketKind::ActiveCodeAndPrompts,
                    });
                }
            }
        }

        // Add first-read files to active_items
        for (path, (count, first_tokens, _)) in &file_reads {
            if *first_tokens > 0 {
                let display = display_file_path(path);
                active_items.push(BucketItem {
                    label: format!("read: {display}"),
                    detail: format!("initial read ({count}x total)"),
                    tokens: *first_tokens,
                    cost_usd: estimate_input_cost_usd(*first_tokens, Some(&model_name)),
                    count: 1,
                    session_id: Some(raw.id.clone()),
                    agent: Some(raw.agent),
                    bucket: BucketKind::ActiveCodeAndPrompts,
                });
            }
        }

        // Build repeated file read offenders
        let mut repeated_files: Vec<FileReadOffender> = file_reads
            .into_iter()
            .filter(|(_, (count, _, wasted))| *count > 1 && *wasted > 0)
            .map(|(path, (read_count, first_read_tokens, wasted_tokens))| {
                let cost_usd = estimate_input_cost_usd(wasted_tokens, Some(&model_name));
                FileReadOffender {
                    path: display_file_path(&path),
                    read_count,
                    first_read_tokens,
                    wasted_tokens,
                    cost_usd,
                    session_id: raw.id.clone(),
                    agent: raw.agent,
                }
            })
            .collect();
        repeated_files.sort_by(|a, b| {
            b.wasted_tokens
                .cmp(&a.wasted_tokens)
                .then_with(|| b.read_count.cmp(&a.read_count))
        });

        tool_dumps.sort_by_key(|b| std::cmp::Reverse(b.tokens));
        active_items.sort_by_key(|b| std::cmp::Reverse(b.tokens));

        // Session's share of Zombie MCP schema tax (scoped & deduplicated by server name per session)
        let mut session_zombie_tokens: u64 = 0;
        let mut session_zombie_items: Vec<BucketItem> = Vec::new();
        let mut seen_session_zombies: HashSet<String> = HashSet::new();
        for &idx in &zombie_order {
            if !mcp_applies_to_session(&mcp_configs[idx], raw) {
                continue;
            }
            if !seen_session_zombies.insert(config_norm_names[idx].clone()) {
                continue;
            }
            let z = &mut zombie_entries[idx];
            let toks = z.schema_tokens_per_turn.saturating_mul(raw.turns);
            if toks > 0 {
                let cost = estimate_input_cost_usd(toks, Some(&model_name));
                z.eligible_turns = z.eligible_turns.saturating_add(raw.turns);
                z.wasted_tokens = z.wasted_tokens.saturating_add(toks);
                z.wasted_cost_usd += cost;

                session_zombie_tokens = session_zombie_tokens.saturating_add(toks);
                session_zombie_items.push(BucketItem {
                    label: format!("{} (0 calls)", z.name),
                    detail: format!(
                        "{} tok/turn x {} turns [{}]",
                        z.schema_tokens_per_turn,
                        raw.turns,
                        z.schema_source.label()
                    ),
                    tokens: toks,
                    cost_usd: cost,
                    count: raw.turns,
                    session_id: Some(raw.id.clone()),
                    agent: Some(raw.agent),
                    bucket: BucketKind::ZombieMcpSchemas,
                });
            }
        }
        session_zombie_items.sort_by_key(|b| std::cmp::Reverse(b.tokens));

        let total_tokens = tool_dump_tokens
            .saturating_add(session_zombie_tokens)
            .saturating_add(repeated_read_tokens)
            .saturating_add(active_tokens);
        let bloat_tokens = tool_dump_tokens
            .saturating_add(session_zombie_tokens)
            .saturating_add(repeated_read_tokens);
        let waste_pct = if total_tokens > 0 {
            (bloat_tokens as f64 / total_tokens as f64) * 100.0
        } else {
            0.0
        };

        let tool_cost = estimate_input_cost_usd(tool_dump_tokens, Some(&model_name));
        let zombie_cost = estimate_input_cost_usd(session_zombie_tokens, Some(&model_name));
        let repeat_cost = estimate_input_cost_usd(repeated_read_tokens, Some(&model_name));
        let active_cost = estimate_input_cost_usd(active_tokens, Some(&model_name));
        let estimated_cost_usd = tool_cost + zombie_cost + repeat_cost + active_cost;

        let tool_items: Vec<BucketItem> = tool_dumps
            .iter()
            .map(|t| BucketItem {
                label: format!("{}: {}", t.tool_name, t.target),
                detail: if t.is_error {
                    "tool error output".to_string()
                } else {
                    "raw tool output".to_string()
                },
                tokens: t.tokens,
                cost_usd: t.cost_usd,
                count: 1,
                session_id: Some(raw.id.clone()),
                agent: Some(raw.agent),
                bucket: BucketKind::ToolOutputDumps,
            })
            .collect();

        let repeat_items: Vec<BucketItem> = repeated_files
            .iter()
            .map(|f| BucketItem {
                label: format!("{} ({}x)", f.path, f.read_count),
                detail: format!(
                    "{} redundant reads (1st read: {} tok)",
                    f.read_count - 1,
                    f.first_read_tokens
                ),
                tokens: f.wasted_tokens,
                cost_usd: f.cost_usd,
                count: f.read_count,
                session_id: Some(raw.id.clone()),
                agent: Some(raw.agent),
                bucket: BucketKind::RepeatedFileReads,
            })
            .collect();

        let session_buckets = vec![
            build_bucket_summary(
                BucketKind::ToolOutputDumps,
                tool_dump_tokens,
                total_tokens,
                tool_cost,
                tool_items.clone(),
            ),
            build_bucket_summary(
                BucketKind::ZombieMcpSchemas,
                session_zombie_tokens,
                total_tokens,
                zombie_cost,
                session_zombie_items,
            ),
            build_bucket_summary(
                BucketKind::RepeatedFileReads,
                repeated_read_tokens,
                total_tokens,
                repeat_cost,
                repeat_items.clone(),
            ),
            build_bucket_summary(
                BucketKind::ActiveCodeAndPrompts,
                active_tokens,
                total_tokens,
                active_cost,
                active_items.iter().take(25).cloned().collect(),
            ),
        ];

        // Accumulate into global buckets
        *global_bucket_tokens.get_mut(&BucketKind::ToolOutputDumps).unwrap() += tool_dump_tokens;
        *global_bucket_cost.get_mut(&BucketKind::ToolOutputDumps).unwrap() += tool_cost;
        global_bucket_items
            .get_mut(&BucketKind::ToolOutputDumps)
            .unwrap()
            .extend(tool_items);

        *global_bucket_tokens.get_mut(&BucketKind::ZombieMcpSchemas).unwrap() +=
            session_zombie_tokens;
        *global_bucket_cost.get_mut(&BucketKind::ZombieMcpSchemas).unwrap() += zombie_cost;

        *global_bucket_tokens.get_mut(&BucketKind::RepeatedFileReads).unwrap() +=
            repeated_read_tokens;
        *global_bucket_cost.get_mut(&BucketKind::RepeatedFileReads).unwrap() += repeat_cost;
        global_bucket_items
            .get_mut(&BucketKind::RepeatedFileReads)
            .unwrap()
            .extend(repeat_items);

        *global_bucket_tokens
            .get_mut(&BucketKind::ActiveCodeAndPrompts)
            .unwrap() += active_tokens;
        *global_bucket_cost
            .get_mut(&BucketKind::ActiveCodeAndPrompts)
            .unwrap() += active_cost;
        global_bucket_items
            .get_mut(&BucketKind::ActiveCodeAndPrompts)
            .unwrap()
            .extend(active_items.into_iter().take(10));

        // Per-agent rollup
        let ab = agent_map.entry(raw.agent).or_insert(AgentBreakdown {
            agent: raw.agent,
            sessions: 0,
            turns: 0,
            total_tokens: 0,
            bloat_tokens: 0,
            cost_usd: 0.0,
        });
        ab.sessions += 1;
        ab.turns = ab.turns.saturating_add(raw.turns);
        ab.total_tokens = ab.total_tokens.saturating_add(total_tokens);
        ab.bloat_tokens = ab.bloat_tokens.saturating_add(bloat_tokens);
        ab.cost_usd += estimated_cost_usd;

        // Keep last 5 prompts for HANDOFF.md
        if recent_prompts.len() > 5 {
            let keep_from = recent_prompts.len() - 5;
            recent_prompts = recent_prompts.split_off(keep_from);
        }

        analyzed_sessions.push(AnalyzedSession {
            id: raw.id.clone(),
            agent: raw.agent,
            project: raw.project.clone(),
            model: model_name,
            source_path: raw.source_path.clone(),
            started_at: raw.started_at,
            last_activity: raw.last_activity,
            turns: raw.turns,
            total_tokens,
            bloat_tokens,
            waste_pct,
            estimated_cost_usd,
            provider_usage: raw.provider_usage.clone(),
            buckets: session_buckets,
            repeated_files,
            tool_dumps,
            zombie_mcp_tokens: session_zombie_tokens,
            active_files: active_files_set.into_iter().collect(),
            recent_prompts,
            mcp_calls: raw.mcp_calls.clone(),
        });
    }

    // Sort Zombie MCP entries by wasted tokens descending now that exact per-session sums are final.
    zombie_entries.sort_by(|a, b| {
        b.wasted_tokens
            .cmp(&a.wasted_tokens)
            .then_with(|| b.is_zombie.cmp(&a.is_zombie))
            .then_with(|| a.name.cmp(&b.name))
    });

    // Populate global Zombie MCP bucket items (one clean item per Zombie server).
    let zombie_global_items: Vec<BucketItem> = zombie_entries
        .iter()
        .filter(|z| z.is_zombie && z.wasted_tokens > 0)
        .map(|z| BucketItem {
            label: format!("{} (0 calls)", z.name),
            detail: format!(
                "{} tok/turn x {} turns [{}] ({})",
                z.schema_tokens_per_turn,
                z.eligible_turns,
                z.schema_source.label(),
                z.config_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("config")
            ),
            tokens: z.wasted_tokens,
            cost_usd: z.wasted_cost_usd,
            count: z.eligible_turns,
            session_id: None,
            agent: z.agent_scope,
            bucket: BucketKind::ZombieMcpSchemas,
        })
        .collect();
    global_bucket_items.insert(BucketKind::ZombieMcpSchemas, zombie_global_items);

    // Aggregate repeated file reads globally by path so the top-level tree shows e.g. `Cargo.lock (6x)` cleanly.
    let aggregated_repeats = aggregate_repeated_items(
        global_bucket_items
            .remove(&BucketKind::RepeatedFileReads)
            .unwrap_or_default(),
    );
    global_bucket_items.insert(BucketKind::RepeatedFileReads, aggregated_repeats);

    let total_tokens: u64 = global_bucket_tokens.values().sum();
    let bloat_tokens: u64 = BucketKind::ALL
        .iter()
        .filter(|k| k.is_bloat())
        .map(|k| global_bucket_tokens.get(k).copied().unwrap_or(0))
        .sum();
    let waste_pct = if total_tokens > 0 {
        (bloat_tokens as f64 / total_tokens as f64) * 100.0
    } else {
        0.0
    };
    let total_cost_usd: f64 = global_bucket_cost.values().sum();

    let mut buckets: Vec<BucketSummary> = BucketKind::ALL
        .iter()
        .map(|&kind| {
            let mut items = global_bucket_items.remove(&kind).unwrap_or_default();
            items.sort_by_key(|b| std::cmp::Reverse(b.tokens));
            build_bucket_summary(
                kind,
                global_bucket_tokens.get(&kind).copied().unwrap_or(0),
                total_tokens,
                global_bucket_cost.get(&kind).copied().unwrap_or(0.0),
                items,
            )
        })
        .collect();

    // Sort buckets by token share descending for ncdu visual flow!
    buckets.sort_by_key(|b| std::cmp::Reverse(b.tokens));

    // Merge global top offenders across the 3 bloat buckets
    let mut top_offenders: Vec<BucketItem> = buckets
        .iter()
        .filter(|b| b.kind.is_bloat())
        .flat_map(|b| b.top_items.iter().take(15).cloned())
        .collect();
    top_offenders.sort_by_key(|b| std::cmp::Reverse(b.tokens));
    top_offenders.truncate(30);

    // Sort sessions by total tokens descending by default.
    analyzed_sessions.sort_by_key(|b| std::cmp::Reverse(b.total_tokens));

    let mut agents: Vec<AgentBreakdown> = agent_map.into_values().collect();
    agents.sort_by_key(|b| std::cmp::Reverse(b.total_tokens));

    AnalysisReport {
        generated_at: Utc::now(),
        is_demo,
        total_sessions: analyzed_sessions.len(),
        total_turns,
        total_tokens,
        bloat_tokens,
        waste_pct,
        total_cost_usd,
        provider_usage: global_provider_usage,
        skipped_lines: total_skipped_lines,
        buckets,
        agents,
        sessions: analyzed_sessions,
        mcp_servers: zombie_entries,
        top_offenders,
    }
}

fn build_bucket_summary(
    kind: BucketKind,
    tokens: u64,
    total_tokens: u64,
    cost_usd: f64,
    mut items: Vec<BucketItem>,
) -> BucketSummary {
    let item_count = items.len();
    items.truncate(50);
    let pct = if total_tokens > 0 {
        (tokens as f64 / total_tokens as f64) * 100.0
    } else {
        0.0
    };
    BucketSummary {
        kind,
        tokens,
        pct,
        cost_usd,
        item_count,
        top_items: items,
    }
}

fn aggregate_repeated_items(items: Vec<BucketItem>) -> Vec<BucketItem> {
    // Group by base file path (strip trailing ` (Nx)` from label)
    let mut map: HashMap<String, BucketItem> = HashMap::new();
    for item in items {
        let base_path = item
            .label
            .rsplit_once(" (")
            .map(|(p, _)| p.to_string())
            .unwrap_or_else(|| item.label.clone());
        let entry = map.entry(base_path.clone()).or_insert_with(|| BucketItem {
            label: base_path.clone(),
            detail: String::new(),
            tokens: 0,
            cost_usd: 0.0,
            count: 0,
            session_id: item.session_id.clone(),
            agent: item.agent,
            bucket: BucketKind::RepeatedFileReads,
        });
        entry.tokens = entry.tokens.saturating_add(item.tokens);
        entry.cost_usd += item.cost_usd;
        entry.count = entry.count.saturating_add(item.count);
        if entry.session_id != item.session_id {
            entry.session_id = None;
        }
    }

    let mut out: Vec<BucketItem> = map
        .into_iter()
        .map(|(path, mut item)| {
            item.label = format!("{path} ({}x)", item.count);
            item.detail = format!("{} total reads across sessions", item.count);
            item
        })
        .collect();
    out.sort_by_key(|b| std::cmp::Reverse(b.tokens));
    out
}

fn mcp_applies_to_session(cfg: &McpServerConfig, session: &RawSession) -> bool {
    if let Some(agent) = cfg.agent_scope {
        if session.agent != agent {
            return false;
        }
    }
    if let Some(ref scope) = cfg.project_scope {
        return session_matches_project_scope(session.cwd.as_deref(), scope);
    }
    true
}

/// Matches normalized MCP server names on underscore token boundaries only so e.g.
/// `server_github` matches `github`, while `git` never falsely matches `github`.
fn mcp_name_matches(observed_norm: &str, config_norm: &str) -> bool {
    if observed_norm == config_norm {
        return true;
    }
    let obs_parts: Vec<&str> = observed_norm.split('_').filter(|p| !p.is_empty()).collect();
    let cfg_parts: Vec<&str> = config_norm.split('_').filter(|p| !p.is_empty()).collect();
    if obs_parts.is_empty() || cfg_parts.is_empty() {
        return false;
    }
    obs_parts.ends_with(&cfg_parts)
        || obs_parts.starts_with(&cfg_parts)
        || cfg_parts.ends_with(&obs_parts)
        || cfg_parts.starts_with(&obs_parts)
}
