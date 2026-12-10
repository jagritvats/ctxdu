/// Fast, deterministic BPE-calibrated token estimator.
///
/// Prose averages ~4.0-4.2 chars/token; code, JSON, and stack traces contain heavy
/// punctuation and indentation that BPE splits more aggressively (~2.0-3.2 chars/token).
/// This single-pass estimator stays within ~10-15% of cl100k_base/o200k_base without
/// requiring external tokenizer tables or GPU/network calls.
pub fn estimate_tokens(text: &str) -> u64 {
    if text.is_empty() {
        return 0;
    }

    let mut prose_units: u64 = 0;
    let mut symbol_units: u64 = 0;
    let mut non_ascii_units: u64 = 0;
    let mut newlines: u64 = 0;

    for ch in text.chars() {
        if ch == '\n' {
            newlines += 1;
        } else if !ch.is_ascii() {
            non_ascii_units += 1;
        } else if ch.is_ascii_alphanumeric() || ch == ' ' || ch == '\t' {
            prose_units += 1;
        } else {
            symbol_units += 1;
        }
    }

    // Weighted fixed-point numerator (scaled by 100):
    // - prose/space: 25/100 (4.0 chars per token)
    // - punctuation/JSON/code symbols: 50/100 (2.0 chars per token)
    // - non-ASCII / UTF-8 multibyte: 60/100 (~1.67 chars per token)
    // - newlines: 45/100 (structural indentation/line break tokens)
    let scaled = prose_units
        .saturating_mul(25)
        .saturating_add(symbol_units.saturating_mul(50))
        .saturating_add(non_ascii_units.saturating_mul(60))
        .saturating_add(newlines.saturating_mul(45));

    scaled.div_ceil(100).max(1)
}

/// Estimates tokens for a structured message or tool call block including role/framing overhead.
pub fn estimate_block_tokens(text: &str, overhead: u64) -> u64 {
    let body = estimate_tokens(text);
    if body == 0 {
        0
    } else {
        body.saturating_add(overhead)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelRates {
    /// USD per 1M uncached input tokens.
    pub input_per_m: f64,
    /// USD per 1M cached input tokens.
    pub cached_input_per_m: f64,
    /// USD per 1M output tokens.
    pub output_per_m: f64,
}

/// Approximate public list pricing (USD per 1M tokens) used to estimate context cost.
pub fn rates_for_model(model: Option<&str>) -> ModelRates {
    let m = model.unwrap_or("").to_ascii_lowercase();
    if m.contains("opus") {
        ModelRates {
            input_per_m: 15.0,
            cached_input_per_m: 1.5,
            output_per_m: 75.0,
        }
    } else if m.contains("haiku") {
        ModelRates {
            input_per_m: 0.80,
            cached_input_per_m: 0.08,
            output_per_m: 4.0,
        }
    } else if m.contains("sonnet") || m.contains("claude") {
        ModelRates {
            input_per_m: 3.0,
            cached_input_per_m: 0.30,
            output_per_m: 15.0,
        }
    } else if m.contains("o3") && !m.contains("mini") {
        ModelRates {
            input_per_m: 2.0,
            cached_input_per_m: 0.50,
            output_per_m: 8.0,
        }
    } else if m.contains("o4-mini") || m.contains("codex-mini") || m.contains("gpt-4.1-mini") {
        ModelRates {
            input_per_m: 1.10,
            cached_input_per_m: 0.275,
            output_per_m: 4.40,
        }
    } else if m.contains("gpt-5") || m.contains("codex") || m.contains("gpt-4") {
        ModelRates {
            input_per_m: 2.0,
            cached_input_per_m: 0.50,
            output_per_m: 8.0,
        }
    } else if m.contains("gemini") && m.contains("flash") {
        ModelRates {
            input_per_m: 0.30,
            cached_input_per_m: 0.075,
            output_per_m: 2.50,
        }
    } else if m.contains("gemini") {
        ModelRates {
            input_per_m: 1.25,
            cached_input_per_m: 0.31,
            output_per_m: 10.0,
        }
    } else {
        ModelRates {
            input_per_m: 3.0,
            cached_input_per_m: 0.30,
            output_per_m: 15.0,
        }
    }
}

/// Estimates USD cost for context input tokens (blended input rate; context window bloat is input-side).
pub fn estimate_input_cost_usd(tokens: u64, model: Option<&str>) -> f64 {
    let rates = rates_for_model(model);
    (tokens as f64 / 1_000_000.0) * rates.input_per_m
}

/// Estimates USD cost for exact provider-reported usage counts.
pub fn estimate_provider_usage_cost_usd(
    usage: &crate::model::ProviderUsage,
    model: Option<&str>,
) -> f64 {
    let rates = rates_for_model(model);
    let input = (usage.input_tokens as f64 / 1_000_000.0) * rates.input_per_m;
    let cache_read = (usage.cache_read_tokens as f64 / 1_000_000.0) * rates.cached_input_per_m;
    // Prompt cache write is typically ~1.25x input rate on Anthropic.
    let cache_create =
        (usage.cache_creation_tokens as f64 / 1_000_000.0) * (rates.input_per_m * 1.25);
    let output = (usage.output_tokens as f64 / 1_000_000.0) * rates.output_per_m;
    input + cache_read + cache_create + output
}

/// Formats token counts compactly like `ncdu` (`842`, `14.2k`, `1.48M`).
pub fn format_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else if tokens >= 1_000 {
        format!("{:.2}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Formats USD costs cleanly (`$0.00`, `$0.42`, `$12.80`).
pub fn format_usd(usd: f64) -> String {
    if usd < 0.005 && usd > 0.0 {
        "<$0.01".to_string()
    } else if usd >= 100.0 {
        format!("${usd:.1}")
    } else {
        format!("${usd:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimator_scales_with_prose_and_json() {
        assert_eq!(estimate_tokens(""), 0);
        let prose = "The quick brown fox jumps over the lazy dog in the terminal window.";
        let prose_toks = estimate_tokens(prose);
        assert!((14..=22).contains(&prose_toks), "got {prose_toks}");

        let json = r#"{"tool":"mcp__github__list_issues","args":{"owner":"acme","repo":"app","state":"open"}}"#;
        let json_toks = estimate_tokens(json);
        // JSON has denser punctuation so chars/token should be tighter than prose
        assert!(json_toks > (json.len() as u64 / 4), "got {json_toks}");
    }

    #[test]
    fn formats_tokens_and_usd() {
        assert_eq!(format_tokens(512), "512");
        assert_eq!(format_tokens(1_450), "1.45k");
        assert_eq!(format_tokens(24_800), "24.8k");
        assert_eq!(format_tokens(1_250_000), "1.25M");
        assert_eq!(format_usd(0.001), "<$0.01");
        assert_eq!(format_usd(1.234), "$1.23");
    }
}
