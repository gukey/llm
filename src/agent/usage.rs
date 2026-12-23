//! Session-level token, cache, latency and cost accounting.
//!
//! Every model round (main, summarizer, helper `model_request`) reports a
//! [`Usage`]; this module folds those provider-reported counts into one
//! per-session record that `/usage`, the status row and the JSON context
//! expose, and persists it beside the thread so a restart continues the same
//! totals. Nothing here estimates: fields a provider does not report stay
//! unknown (`None` / `cache_reported: false`), never zero-filled.

use serde::{Deserialize, Serialize};

use crate::core::http::Usage;

/// Cumulative usage for one conversation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    /// completed model requests (main rounds, summarizer folds, helper calls)
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    /// API-reported reasoning tokens (`None` when no provider reported them)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    #[serde(default)]
    pub cached: u64,
    #[serde(default)]
    pub cached_write: u64,
    /// whether any request reported cache accounting at all
    #[serde(default)]
    pub cache_reported: bool,
    /// whether any request actually reported a non-zero cache write; a zero
    /// without this flag means "provider does not report writes", not "0"
    #[serde(default)]
    pub cache_write_seen: bool,
    /// total wall time of all model requests
    #[serde(default)]
    pub latency_ms: u64,
    /// the most recent request's wall time
    #[serde(default)]
    pub last_latency_ms: u64,
    /// automatic + manual context folds applied in this conversation
    #[serde(default)]
    pub compaction_count: u64,
    #[serde(default)]
    pub compaction_before_tokens: u64,
    #[serde(default)]
    pub compaction_after_tokens: u64,
    /// the most recent model that billed into these totals
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl SessionUsage {
    /// Fold one request's provider-reported usage in. Latency is measured by
    /// the caller around the request; a round with no usage report still
    /// counts as a request so `/usage` shows real request counts.
    pub fn add_request(&mut self, usage: Option<Usage>, latency_ms: u64, model: Option<&str>) {
        self.requests = self.requests.saturating_add(1);
        self.latency_ms = self.latency_ms.saturating_add(latency_ms);
        self.last_latency_ms = latency_ms;
        if let Some(model) = model {
            self.model = Some(model.to_string());
        }
        let Some(usage) = usage else {
            return;
        };
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.cached = self.cached.saturating_add(usage.cached);
        self.cached_write = self.cached_write.saturating_add(usage.cached_write);
        self.cache_reported |= usage.cache_reported;
        self.cache_write_seen |= usage.cached_write > 0;
        self.reasoning = match (self.reasoning, usage.reasoning) {
            (Some(a), Some(b)) => Some(a.saturating_add(b)),
            (None, b) => b,
            (a, None) => a,
        };
    }

    /// Record one applied context fold with the token sizes before and after.
    pub fn record_compaction(&mut self, before_tokens: u64, after_tokens: u64) {
        self.compaction_count = self.compaction_count.saturating_add(1);
        self.compaction_before_tokens = self.compaction_before_tokens.saturating_add(before_tokens);
        self.compaction_after_tokens = self.compaction_after_tokens.saturating_add(after_tokens);
    }

    /// Cumulative input + output tokens (the number the status row shows).
    pub fn total_tokens(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    /// Normalized cache hit rate in whole percent, or `None` when no request
    /// reported cache accounting.
    pub fn cache_hit_percent(&self) -> Option<u64> {
        if !self.cache_reported || self.input == 0 {
            return None;
        }
        Some((self.cached * 100) / self.input)
    }

    /// Prompt tokens billed at full price; `None` when cache accounting is
    /// unsupported by every provider this session talked to.
    pub fn cache_miss_tokens(&self) -> Option<u64> {
        if !self.cache_reported {
            return None;
        }
        Some(
            self.input
                .saturating_sub(self.cached)
                .saturating_sub(self.cached_write),
        )
    }
}

/// Per-million-token prices in US dollars, from `agent.pricing` in config.json.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    /// cached-read price; falls back to `input` when absent
    #[serde(default)]
    pub cache_read: Option<f64>,
    /// cache-write price; falls back to `input` when absent
    #[serde(default)]
    pub cache_write: Option<f64>,
}

impl Pricing {
    /// Cost of one session's totals under this price table. Unknown cache
    /// accounting prices the whole input at the plain input rate.
    pub fn cost(&self, stats: &SessionUsage) -> f64 {
        let input_rate = self.input;
        let read_rate = self.cache_read.unwrap_or(input_rate);
        let write_rate = self.cache_write.unwrap_or(input_rate);
        let cached = stats.cached as f64;
        let written = stats.cached_write as f64;
        let uncached = (stats.input as f64 - cached - written).max(0.0);
        let output = stats.output as f64;
        (uncached * input_rate + cached * read_rate + written * write_rate + output * self.output)
            / 1_000_000.0
    }
}

/// The price table for one qualified model id (`provider/model`) from the
/// parsed config root. `agent.pricing` accepts either one flat table
/// (`{"input": .., "output": ..}`) applied to every model, or a map of
/// qualified/bare model ids (optionally `"default"`/`"*"`) to such tables.
pub fn pricing_for_model(root: &serde_json::Value, qualified: &str) -> Option<Pricing> {
    let pricing = root.get("agent")?.get("pricing")?;
    if !pricing.is_object() {
        return None;
    }
    if pricing.get("input").is_some() {
        return serde_json::from_value(pricing.clone()).ok();
    }
    let bare = qualified.split_once('/').map_or(qualified, |(_, m)| m);
    let entry = pricing
        .get(qualified)
        .or_else(|| pricing.get(bare))
        .or_else(|| pricing.get("default"))
        .or_else(|| pricing.get("*"))?;
    serde_json::from_value(entry.clone()).ok()
}

/// The usage directory next to a thread store: `<user_dir>/usage` in normal
/// operation (`<user_dir>/threads`), or a `usage/` directory beside a
/// scratch/custom store so isolated sessions never write to real user state.
pub fn dir_for_store(store: Option<&crate::core::threads::Store>) -> std::path::PathBuf {
    match store {
        Some(store) => {
            let dir = store.dir();
            let is_threads = dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("threads"));
            if is_threads {
                dir.parent()
                    .map(|root| root.join("usage"))
                    .unwrap_or_else(|| dir.join("usage"))
            } else {
                dir.join("usage")
            }
        }
        None => crate::core::config::user_dir().join("usage"),
    }
}

/// Thread ids are ULID-shaped, but `/resume`/RPC accept arbitrary ids; keep
/// file names path-safe without losing the readable prefix.
fn safe_name(id: &str) -> String {
    let clean: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.len() > 80 {
        clean[..80].to_string()
    } else {
        clean
    }
}

/// Load a session's persisted totals from an explicit usage directory.
/// A missing file is a fresh session; an unreadable or corrupt one is
/// reported and treated as fresh (statistics are never allowed to break a
/// run).
pub fn load_in(dir: &std::path::Path, thread: &str) -> SessionUsage {
    let path = dir.join(format!("{}.json", safe_name(thread)));
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return SessionUsage::default(),
        Err(e) => {
            eprintln!("Warning: cannot read usage stats {}: {e}", path.display());
            return SessionUsage::default();
        }
    };
    match serde_json::from_slice(&bytes) {
        Ok(stats) => stats,
        Err(e) => {
            eprintln!(
                "Warning: ignoring corrupt usage stats {}: {e}",
                path.display()
            );
            SessionUsage::default()
        }
    }
}

/// Persist a session's totals privately (0600) into an explicit usage
/// directory.
pub fn save_in(dir: &std::path::Path, thread: &str, stats: &SessionUsage) -> Result<(), String> {
    let path = dir.join(format!("{}.json", safe_name(thread)));
    if let Some(dir) = path.parent() {
        crate::core::fsx::create_private_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let value = serde_json::to_value(stats).map_err(|e| e.to_string())?;
    let body = crate::jsonfmt::dumps_indent(&value, 2);
    crate::core::fsx::write_private(&path, body.as_bytes()).map_err(|e| e.to_string())
}

/// `108.6K` / `32.4K` / `950` — the compact token figure the status row and
/// compaction notice use (one decimal above 1000, three significant digits).
pub fn format_tokens(tokens: u64) -> String {
    if tokens < 1000 {
        return tokens.to_string();
    }
    if tokens < 1_000_000 {
        let tenths = (tokens + 50) / 100;
        format!("{}.{}K", tenths / 10, tenths % 10)
    } else {
        let tenths = (tokens + 50_000) / 100_000;
        format!("{}.{}M", tenths / 10, tenths % 10)
    }
}

/// One-line status summary for the bottom status row:
/// `上下文 32.4K/128K · 缓存 92% · Token 186K`.
/// Fields that are unknown are omitted rather than zero-filled. The context
/// occupancy carries `~` while it is the local heuristic (no provider usage
/// sample covers it), and the capacity carries `~` when it is the conservative
/// assumed window rather than a configured/detected one.
pub fn status_line(stats: &SessionUsage, context: &crate::agent::context::ContextStats) -> String {
    let mut parts = Vec::new();
    let window = context.window;
    let used = if context.source == "estimated" {
        format!("~{}", format_tokens(context.tokens))
    } else {
        format_tokens(context.tokens)
    };
    match window {
        Some(window) => {
            let shown = format_window(window);
            let shown = if context.window_source == "assumed" {
                format!("~{shown}")
            } else {
                shown
            };
            parts.push(format!("上下文 {used}/{shown}"));
        }
        None => parts.push(format!("上下文 {used}")),
    }
    match stats.cache_hit_percent() {
        Some(percent) => parts.push(format!("缓存 {percent}%")),
        None => parts.push("缓存 不支持".to_string()),
    }
    parts.push(format!(
        "Token {}",
        crate::term::render::humanize_tokens(stats.total_tokens())
    ));
    parts.join(" · ")
}

fn format_window(tokens: u64) -> String {
    if tokens.is_multiple_of(1024) && tokens >= 1024 {
        format!("{}K", tokens / 1024)
    } else if tokens.is_multiple_of(1000) && tokens >= 1000 {
        format!("{}K", tokens / 1000)
    } else {
        format_tokens(tokens)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_totals_fold_reported_fields_without_inventing_unknowns() {
        let mut stats = SessionUsage::default();
        stats.add_request(
            Some(Usage {
                input: 1000,
                output: 120,
                cached: 800,
                cached_write: 50,
                reasoning: Some(40),
                cache_reported: true,
            }),
            1500,
            Some("deepseek/deepseek-chat"),
        );
        assert_eq!(stats.requests, 1);
        assert_eq!(stats.total_tokens(), 1120);
        assert_eq!(stats.cache_hit_percent(), Some(80));
        assert_eq!(stats.cache_miss_tokens(), Some(150));
        assert_eq!(stats.reasoning, Some(40));
        assert_eq!(stats.last_latency_ms, 1500);

        // a provider that never reports cache accounting leaves it unknown
        let mut plain = SessionUsage::default();
        plain.add_request(
            Some(Usage {
                input: 500,
                output: 20,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            300,
            None,
        );
        assert_eq!(plain.cache_hit_percent(), None);
        assert_eq!(plain.cache_miss_tokens(), None);
        assert_eq!(plain.reasoning, None);
    }

    #[test]
    fn compaction_totals_accumulate_before_and_after_sizes() {
        let mut stats = SessionUsage::default();
        stats.record_compaction(108_600, 32_400);
        stats.record_compaction(60_000, 20_000);
        assert_eq!(stats.compaction_count, 2);
        assert_eq!(stats.compaction_before_tokens, 168_600);
        assert_eq!(stats.compaction_after_tokens, 52_400);
    }

    #[test]
    fn cost_uses_configured_or_fallback_cache_rates() {
        let pricing = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: Some(0.1),
            cache_write: None,
        };
        let stats = SessionUsage {
            input: 1_000_000,
            output: 500_000,
            cached: 600_000,
            cached_write: 100_000,
            cache_reported: true,
            ..Default::default()
        };
        // uncached 300k * 1.0 + cached 600k * 0.1 + write 100k * 1.0 (fallback)
        // + output 500k * 2.0 = 0.3 + 0.06 + 0.1 + 1.0 = 1.46
        let cost = pricing.cost(&stats);
        assert!((cost - 1.46).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn pricing_reads_flat_and_per_model_tables() {
        let flat: serde_json::Value = serde_json::json!({
            "agent": {"pricing": {"input": 0.5, "output": 1.5}}
        });
        assert_eq!(
            pricing_for_model(&flat, "deepseek/deepseek-chat").map(|p| p.input),
            Some(0.5)
        );
        let per_model: serde_json::Value = serde_json::json!({
            "agent": {"pricing": {
                "deepseek/deepseek-chat": {"input": 0.27, "output": 1.1},
                "default": {"input": 1.0, "output": 2.0}
            }}
        });
        assert_eq!(
            pricing_for_model(&per_model, "deepseek/deepseek-chat").map(|p| p.input),
            Some(0.27)
        );
        assert_eq!(
            pricing_for_model(&per_model, "other/model").map(|p| p.input),
            Some(1.0)
        );
        assert!(pricing_for_model(&serde_json::json!({}), "x/y").is_none());
    }

    #[test]
    fn token_formatting_matches_the_notice_shape() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(108_600), "108.6K");
        assert_eq!(format_tokens(32_400), "32.4K");
        assert_eq!(format_tokens(131_072), "131.1K");
        assert_eq!(format_tokens(1_500_000), "1.5M");
    }

    #[test]
    fn status_line_omits_unknown_cache_instead_of_showing_zero() {
        let context = crate::agent::context::ContextStats {
            tokens: 32_400,
            window: Some(131_072),
            percent: None,
            remaining: None,
            compact_at: None,
            source: "estimated",
            window_source: "configured",
            breakdown: crate::agent::context::Breakdown {
                system: 0,
                tools: 0,
                messages: 0,
            },
            unpriced_attachments: 0,
        };
        let known = SessionUsage {
            input: 100,
            output: 20,
            cached: 92,
            cache_reported: true,
            ..Default::default()
        };
        assert_eq!(
            status_line(&known, &context),
            "上下文 ~32.4K/128K · 缓存 92% · Token 120"
        );
        let unknown = SessionUsage::default();
        assert_eq!(
            status_line(&unknown, &context),
            "上下文 ~32.4K/128K · 缓存 不支持 · Token 0"
        );
        let assumed = crate::agent::context::ContextStats {
            source: "provider_calibrated",
            window: Some(crate::agent::compact::ASSUMED_CONTEXT_WINDOW),
            window_source: "assumed",
            ..context
        };
        assert_eq!(
            status_line(&known, &assumed),
            "上下文 32.4K/~64K · 缓存 92% · Token 120"
        );
    }
}
