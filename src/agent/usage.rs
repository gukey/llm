//! Session-level token, cache, latency and cost accounting.
//!
//! Every model round (main, summarizer, helper `model_request`) reports a
//! [`Usage`]; this module folds those provider-reported counts into a
//! per-request ledger and keeps the original v1 cumulative fields in sync as
//! a compatibility mirror. `/usage`, the status row and the JSON context read
//! the same record, and the ledger is persisted beside the thread so a restart
//! continues the same totals. Provider token fields stay unknown when the wire
//! does not report them; cost is a local estimate from the price snapshot
//! captured with each request, never a Provider invoice.

use serde::{Deserialize, Serialize};

use crate::core::http::Usage;

/// Schema written by this build. Files without a version are v1 aggregate
/// sidecars and are migrated on load without inventing request provenance.
pub const USAGE_SCHEMA_VERSION: u32 = 2;

fn legacy_schema_version() -> u32 {
    1
}

fn usd_currency() -> String {
    "USD".to_string()
}

/// Cumulative usage for one conversation, plus the v2 per-request ledger.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionUsage {
    /// v2 writes this; a v1 file without the field deserializes as version 1.
    #[serde(default = "legacy_schema_version")]
    pub schema_version: u32,
    /// accounted model requests (main rounds, summarizer folds, helper calls,
    /// and any accounted failed/cancelled attempt)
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
    /// v2: whether any request actually reported a cache-write field,
    /// including a genuine zero. The coarse legacy `Usage` shape can only
    /// signal a non-zero write through this mirror; a v1 file keeps its old
    /// non-zero meaning inside `legacy_totals`.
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
    /// the most recent qualified model accounted into these totals for
    /// compatibility; per-request provenance lives in `request_records`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// One immutable record per accounted model request. This is the source
    /// for historical cost and `/usage` details; the fields above remain the
    /// old-reader mirror of `legacy_totals + request_records`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub request_records: Vec<RequestRecord>,
    /// Aggregates recovered from a v1 sidecar. They have no request-level
    /// model/provider/price provenance, so they are never priced or rewritten
    /// under the current model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_totals: Option<LegacyTotals>,
}

impl Default for SessionUsage {
    fn default() -> Self {
        SessionUsage {
            schema_version: USAGE_SCHEMA_VERSION,
            requests: 0,
            input: 0,
            output: 0,
            reasoning: None,
            cached: 0,
            cached_write: 0,
            cache_reported: false,
            cache_write_seen: false,
            latency_ms: 0,
            last_latency_ms: 0,
            compaction_count: 0,
            compaction_before_tokens: 0,
            compaction_after_tokens: 0,
            model: None,
            request_records: Vec::new(),
            legacy_totals: None,
        }
    }
}

/// The v1 aggregate sidecar, preserved verbatim for migration/reporting.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LegacyTotals {
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    #[serde(default)]
    pub cached: u64,
    #[serde(default)]
    pub cached_write: u64,
    #[serde(default)]
    pub cache_reported: bool,
    /// v1 spelling: whether a non-zero cache write was ever reported.
    #[serde(default)]
    pub cache_write_seen: bool,
    #[serde(default)]
    pub latency_ms: u64,
    #[serde(default)]
    pub last_latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl LegacyTotals {
    fn from_session(stats: &SessionUsage) -> Self {
        LegacyTotals {
            requests: stats.requests,
            input: stats.input,
            output: stats.output,
            reasoning: stats.reasoning,
            cached: stats.cached,
            cached_write: stats.cached_write,
            cache_reported: stats.cache_reported,
            cache_write_seen: stats.cache_write_seen,
            latency_ms: stats.latency_ms,
            last_latency_ms: stats.last_latency_ms,
            model: stats.model.clone(),
        }
    }
}

/// Token counters on one request. `None` means the Provider did not return
/// that field; a genuine zero is `Some(0)`. `input` is the whole prompt
/// (including cache read/write) and `reasoning` is a subset of `output`, so
/// neither cached tokens nor reasoning are added a second time to totals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCounts {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
}

/// Effective prices captured when a request was accounted, in USD per
/// million tokens. Missing `cache_read`/`cache_write` config entries are
/// resolved to the input rate here so later config edits cannot change it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PriceSnapshot {
    #[serde(default = "usd_currency")]
    pub currency: String,
    pub input_per_million_usd: f64,
    pub output_per_million_usd: f64,
    pub cache_read_per_million_usd: f64,
    pub cache_write_per_million_usd: f64,
}

impl PriceSnapshot {
    fn cost_for_usage(&self, usage: &Usage) -> f64 {
        // A Provider that reports no cache accounting is priced at the plain
        // input rate. That is an explicit estimate, not a claim that no
        // cached tokens existed.
        let (cached, written) = if usage.cache_reported {
            (usage.cached as f64, usage.cached_write as f64)
        } else {
            (0.0, 0.0)
        };
        let uncached = (usage.input as f64 - cached - written).max(0.0);
        (uncached * self.input_per_million_usd
            + cached * self.cache_read_per_million_usd
            + written * self.cache_write_per_million_usd
            + usage.output as f64 * self.output_per_million_usd)
            / 1_000_000.0
    }
}

/// Outcome reported by the caller. `add_request` predates outcome tracking,
/// so records made through it stay `Unknown` until the call site opts in;
/// this is deliberately not guessed as success.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome {
    Completed,
    Failed,
    Cancelled,
    #[default]
    Unknown,
}

impl RequestOutcome {
    #[allow(dead_code)] // used by render_report, wired by the REPL owner
    pub fn label(self) -> &'static str {
        match self {
            RequestOutcome::Completed => "完成",
            RequestOutcome::Failed => "失败",
            RequestOutcome::Cancelled => "已取消",
            RequestOutcome::Unknown => "结果未标注",
        }
    }
}

/// Sub-Agent ownership attached to each child request, so the parent ledger
/// can retain independent per-batch/per-task detail.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestScope {
    /// Batch/run identity assigned by the sub-Agent coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    /// Task id inside the batch (attempts still have distinct request ids).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Agent type/role, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Display label/name for `/usage` grouping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// One immutable request-level accounting record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestRecord {
    /// Unique accounting id for this request; future finalize/gateway paths
    /// can use it for idempotent insertion through `finalize_request`.
    pub request_id: String,
    /// Provider alias parsed from the qualified model id when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Bare model id (the part after the first `/` when qualified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The original `provider/model` string passed by the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_model: Option<String>,
    /// Sub-Agent ownership for independently queryable child details; `None`
    /// for the main session's own requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RequestScope>,
    /// Provider-reported counters, per field; absent fields stay unknown.
    pub tokens: TokenCounts,
    /// Coarse Provider cache-accounting flag from the wire. Used for the
    /// hit-rate denominator only when the request actually reported cache.
    #[serde(default)]
    pub cache_reported: bool,
    /// Wall-clock latency measured by the caller around this request.
    pub latency_ms: u64,
    /// Completed / failed / cancelled / not labelled by the caller.
    #[serde(default)]
    pub outcome: RequestOutcome,
    /// Request-time price snapshot, if `agent.pricing` had a matching table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<PriceSnapshot>,
    /// Locally estimated from `tokens` and `pricing`; never Provider-billed
    /// truth. `None` when price or usage was unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

impl RequestRecord {
    fn has_cache_accounting(&self) -> bool {
        self.cache_reported || self.tokens.cache_read.is_some() || self.tokens.cache_write.is_some()
    }

    /// Build a record from the existing `Usage` event shape. New call sites
    /// that know a failure/cancellation can pass that outcome explicitly.
    pub fn from_usage(
        usage: Option<Usage>,
        latency_ms: u64,
        model: Option<&str>,
        pricing: Option<&Pricing>,
        outcome: RequestOutcome,
    ) -> Self {
        let (provider, model_id, qualified_model) = match model {
            Some(qualified) => match qualified.split_once('/') {
                Some((provider, id)) if !provider.is_empty() && !id.is_empty() => (
                    Some(provider.to_string()),
                    Some(id.to_string()),
                    Some(qualified.to_string()),
                ),
                _ => (
                    None,
                    Some(qualified.to_string()),
                    Some(qualified.to_string()),
                ),
            },
            None => (None, None, None),
        };
        let cache_reported = usage.is_some_and(|u| u.cache_reported);
        let tokens = usage
            .map(|u| TokenCounts {
                input: Some(u.input),
                output: Some(u.output),
                // `Usage` has one coarse cache flag; absence of that flag is
                // unknown, never zero. A non-zero write is definitely reported;
                // a reported zero write still needs the future field-level
                // Usage shape to distinguish it from an unreported write.
                cache_read: u.cache_reported.then_some(u.cached),
                cache_write: (u.cache_reported && u.cached_write > 0).then_some(u.cached_write),
                reasoning: u.reasoning,
            })
            .unwrap_or_default();
        let snapshot = pricing.map(Pricing::snapshot);
        let cost_usd = match (&snapshot, usage) {
            (Some(prices), Some(u)) => Some(prices.cost_for_usage(&u)),
            _ => None,
        };
        RequestRecord {
            request_id: crate::core::db::ulid(),
            provider,
            model: model_id,
            qualified_model,
            scope: None,
            tokens,
            cache_reported,
            latency_ms,
            outcome,
            pricing: snapshot,
            cost_usd,
        }
    }

    /// Attach sub-Agent ownership before merging the record into the parent
    /// session ledger (builder style keeps existing constructors simple).
    #[allow(dead_code)] // integration API for the sub-Agent/session owner
    pub fn with_scope(mut self, scope: RequestScope) -> Self {
        self.scope = Some(scope);
        self
    }
}

impl SessionUsage {
    fn migrate_legacy_if_needed(&mut self) {
        if self.schema_version >= USAGE_SCHEMA_VERSION {
            return;
        }
        if self.request_records.is_empty() && self.legacy_totals.is_none() {
            self.legacy_totals = Some(LegacyTotals::from_session(self));
        }
        self.schema_version = USAGE_SCHEMA_VERSION;
    }

    fn has_ledger(&self) -> bool {
        !self.request_records.is_empty() || self.legacy_totals.is_some()
    }

    fn apply_record_to_mirror(&mut self, record: &RequestRecord) {
        self.requests = self.requests.saturating_add(1);
        self.latency_ms = self.latency_ms.saturating_add(record.latency_ms);
        self.last_latency_ms = record.latency_ms;
        if let Some(model) = record.qualified_model.as_ref().or(record.model.as_ref()) {
            self.model = Some(model.clone());
        }
        if let Some(n) = record.tokens.input {
            self.input = self.input.saturating_add(n);
        }
        if let Some(n) = record.tokens.output {
            self.output = self.output.saturating_add(n);
        }
        if let Some(n) = record.tokens.cache_read {
            self.cached = self.cached.saturating_add(n);
        }
        if let Some(n) = record.tokens.cache_write {
            self.cached_write = self.cached_write.saturating_add(n);
        }
        self.cache_reported |= record.has_cache_accounting();
        // New semantics: reported, including a genuine zero write. Legacy v1
        // bytes keep their old non-zero meaning inside `legacy_totals`.
        self.cache_write_seen |= record.tokens.cache_write.is_some();
        if let Some(n) = record.tokens.reasoning {
            self.reasoning = match self.reasoning {
                Some(existing) => Some(existing.saturating_add(n)),
                None => Some(n),
            };
        }
    }

    /// Insert one finalized request exactly once. A repeated `request_id` is
    /// ignored, which makes future worker/retry integration idempotent.
    pub fn finalize_request(&mut self, mut record: RequestRecord) -> bool {
        self.migrate_legacy_if_needed();
        if self
            .request_records
            .iter()
            .any(|existing| existing.request_id == record.request_id)
        {
            return false;
        }
        record.cache_reported = record.has_cache_accounting();
        self.apply_record_to_mirror(&record);
        self.request_records.push(record);
        true
    }

    /// Merge already-recorded requests (for example a sub-Agent's ledger)
    /// into this session. Returns how many new records were accepted;
    /// duplicate request ids are ignored.
    #[allow(dead_code)] // integration API for the sub-Agent/session owner
    pub fn add_external_records(
        &mut self,
        records: impl IntoIterator<Item = RequestRecord>,
    ) -> usize {
        records
            .into_iter()
            .filter(|record| self.finalize_request(record.clone()))
            .count()
    }

    /// Sum of locally estimated costs stored on individual requests. `None`
    /// when no request has a price snapshot; never recomputed from current
    /// pricing or the current model.
    #[allow(dead_code)] // used by render_report, wired by the REPL owner
    pub fn recorded_cost_usd(&self) -> Option<f64> {
        let mut any = false;
        let mut total = 0.0;
        for record in &self.request_records {
            if let Some(cost) = record.cost_usd {
                any = true;
                total += cost;
            }
        }
        any.then_some(total)
    }

    #[allow(dead_code)] // used by render_report, wired by the REPL owner
    pub fn priced_request_count(&self) -> usize {
        self.request_records
            .iter()
            .filter(|record| record.cost_usd.is_some())
            .count()
    }

    /// Whether any accounted request actually reported a cache-write field,
    /// including a genuine reported zero. Legacy aggregates can only carry
    /// the old non-zero hint.
    #[allow(dead_code)] // used by render_report, wired by the REPL owner
    pub fn cache_write_reported(&self) -> bool {
        if !self.has_ledger() {
            return self.cache_write_seen;
        }
        self.legacy_totals
            .as_ref()
            .is_some_and(|legacy| legacy.cache_write_seen)
            || self
                .request_records
                .iter()
                .any(|record| record.tokens.cache_write.is_some())
    }

    /// `(reported_any, prompt_input, cache_read, cache_write)` over requests
    /// that actually reported cache accounting. Requests from Providers
    /// without cache fields are deliberately excluded from the denominator.
    fn cache_accounting(&self) -> (bool, u64, u64, u64) {
        if !self.has_ledger() {
            return (
                self.cache_reported,
                self.input,
                self.cached,
                self.cached_write,
            );
        }
        let mut reported = false;
        let mut input = 0u64;
        let mut read = 0u64;
        let mut write = 0u64;
        if let Some(legacy) = &self.legacy_totals
            && legacy.cache_reported
        {
            reported = true;
            input = input.saturating_add(legacy.input);
            read = read.saturating_add(legacy.cached);
            write = write.saturating_add(legacy.cached_write);
        }
        for record in &self.request_records {
            if !record.has_cache_accounting() {
                continue;
            }
            reported = true;
            input = input.saturating_add(record.tokens.input.unwrap_or(0));
            read = read.saturating_add(record.tokens.cache_read.unwrap_or(0));
            write = write.saturating_add(record.tokens.cache_write.unwrap_or(0));
        }
        (reported, input, read, write)
    }
}

impl SessionUsage {
    /// Fold one request's provider-reported usage in. Latency is measured by
    /// the caller around the request; a round with no usage report still
    /// counts as a request so `/usage` shows real request counts.
    /// Account one request using the current `agent.pricing` at call time.
    /// The signature is unchanged for existing call sites; pricing is looked
    /// up by the qualified model passed here and snapshotted into the record.
    pub fn add_request(&mut self, usage: Option<Usage>, latency_ms: u64, model: Option<&str>) {
        self.add_request_with_outcome(usage, latency_ms, model, RequestOutcome::Unknown);
    }

    /// Same as `add_request`, with an explicit completed/failed/cancelled
    /// outcome for callers that can classify the billed attempt.
    #[allow(dead_code)] // available to the session owner for outcome integration
    pub fn add_request_with_outcome(
        &mut self,
        usage: Option<Usage>,
        latency_ms: u64,
        model: Option<&str>,
        outcome: RequestOutcome,
    ) {
        let pricing = model.and_then(|qualified| {
            let root = crate::core::config::read_root_or_die();
            pricing_for_model(&root, qualified)
        });
        self.add_request_with_pricing_and_outcome(
            usage,
            latency_ms,
            model,
            pricing.as_ref(),
            outcome,
        );
    }

    /// Explicit-price variant for callers that already resolved a snapshot
    /// (or for tests/offline accounting). Outcome stays `Unknown` because the
    /// legacy event shape does not say whether a billed attempt failed.
    #[allow(dead_code)] // integration API for pre-resolved request-time pricing
    pub fn add_request_with_pricing(
        &mut self,
        usage: Option<Usage>,
        latency_ms: u64,
        model: Option<&str>,
        pricing: Option<&Pricing>,
    ) {
        self.add_request_with_pricing_and_outcome(
            usage,
            latency_ms,
            model,
            pricing,
            RequestOutcome::Unknown,
        );
    }

    /// Full record entry point for callers that can classify the attempt.
    pub fn add_request_with_pricing_and_outcome(
        &mut self,
        usage: Option<Usage>,
        latency_ms: u64,
        model: Option<&str>,
        pricing: Option<&Pricing>,
        outcome: RequestOutcome,
    ) {
        let record = RequestRecord::from_usage(usage, latency_ms, model, pricing, outcome);
        let _ = self.finalize_request(record);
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
        let (reported, input, cached, _) = self.cache_accounting();
        if !reported || input == 0 {
            return None;
        }
        Some(cached.saturating_mul(100) / input)
    }

    /// Prompt tokens billed at full price; `None` when cache accounting is
    /// unsupported by every provider this session talked to.
    pub fn cache_miss_tokens(&self) -> Option<u64> {
        let (reported, input, cached, written) = self.cache_accounting();
        if !reported {
            return None;
        }
        Some(input.saturating_sub(cached).saturating_sub(written))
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
    /// Resolve optional cache rates to the effective request-time snapshot.
    pub fn snapshot(&self) -> PriceSnapshot {
        PriceSnapshot {
            currency: "USD".to_string(),
            input_per_million_usd: self.input,
            output_per_million_usd: self.output,
            cache_read_per_million_usd: self.cache_read.unwrap_or(self.input),
            cache_write_per_million_usd: self.cache_write.unwrap_or(self.input),
        }
    }

    /// Cost of one session's totals under this price table. Unknown cache
    /// accounting prices the whole input at the plain input rate. Retained for
    /// callers that only hold a synthetic aggregate; `/usage` historical cost
    /// comes from each record's captured snapshot instead.
    #[cfg(test)]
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
    match serde_json::from_slice::<SessionUsage>(&bytes) {
        Ok(mut stats) => {
            // A v1 file (no schema_version) has only aggregate fields. Keep
            // those totals verbatim as legacy data; never turn them into
            // fabricated per-request records or reprice them later.
            stats.migrate_legacy_if_needed();
            stats
        }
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

#[allow(dead_code)] // used by render_report, wired by the REPL owner
fn option_tokens(value: Option<u64>) -> String {
    match value {
        Some(tokens) => format!(
            "{}（{}）",
            crate::term::render::humanize_tokens(tokens),
            tokens
        ),
        None => "未知".to_string(),
    }
}

/// `/usage`: detailed report built from the immutable request ledger.
///
/// Historical fees are the sum of each record's own request-time price
/// snapshot. `current_model` is displayed for orientation only; `_root` is
/// accepted so callers can pass the parsed config root, but it is never used
/// to reprice old requests. A v1 aggregate has no provenance and is shown as
/// legacy with unknown cost.
#[allow(dead_code)] // wired by the REPL owner
pub fn render_report(
    stats: &SessionUsage,
    current_model: &str,
    _root: &serde_json::Value,
) -> String {
    use crate::term::render::humanize_tokens;

    let mut out = String::new();
    let _ = std::fmt::Write::write_fmt(&mut out, format_args!("当前模型: {current_model}\n"));
    let _ =
        std::fmt::Write::write_fmt(&mut out, format_args!("累计请求次数: {}\n", stats.requests));
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            "输入 Token: {}（{}）\n",
            humanize_tokens(stats.input),
            stats.input
        ),
    );
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            "输出 Token: {}（{}）\n",
            humanize_tokens(stats.output),
            stats.output
        ),
    );
    match stats.reasoning {
        Some(n) => {
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!("推理 Token: {}（{}，API 报告）\n", humanize_tokens(n), n),
            );
        }
        None => out.push_str("推理 Token: 未知（当前 Provider 未单独报告）\n"),
    }
    match stats.cache_hit_percent() {
        Some(percent) => {
            let write = if stats.cache_write_reported() {
                humanize_tokens(stats.cached_write)
            } else {
                "未知/未报告".to_string()
            };
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "缓存命中率: {percent}%（仅统计实际报告缓存字段的请求：缓存读取 {} · 缓存写入 {} · 未命中 {}）\n",
                    humanize_tokens(stats.cached),
                    write,
                    humanize_tokens(stats.cache_miss_tokens().unwrap_or(0))
                ),
            );
        }
        None => {
            out.push_str(
                "缓存命中率: 未知/不支持（尚无请求报告缓存字段，不用 0 或本地估算填充）\n",
            );
        }
    }
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            "当前请求耗时: {} ms（累计 {} ms，均值 {} ms；本机实测）\n",
            stats.last_latency_ms,
            stats.latency_ms,
            stats.latency_ms.checked_div(stats.requests).unwrap_or(0)
        ),
    );

    let priced = stats.priced_request_count();
    let total_records = stats.request_records.len();
    let unpriced = total_records.saturating_sub(priced);
    match stats.recorded_cost_usd() {
        Some(cost) if unpriced == 0 => {
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!("累计费用: ${cost:.4}（按请求时单价本地估算，非 Provider 账单）\n"),
            );
        }
        Some(cost) => {
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "累计已计价费用: ${cost:.4}（{priced} 次请求按请求时单价本地估算，非 Provider 账单；另有 {unpriced} 次费用未知）\n"
                ),
            );
        }
        None if total_records > 0 => {
            out.push_str(
                "累计费用: 未知（没有可用的请求时价格快照或 usage；不按当前模型单价补算）\n",
            );
        }
        None if stats.legacy_totals.is_some() => {
            out.push_str(
                "累计费用: 未知（旧版 usage 只有聚合值，无逐请求模型与单价，不按当前模型重算）\n",
            );
        }
        None => {
            out.push_str(
                "累计费用: 未知（没有带请求时价格快照的请求；不按当前模型单价估算历史）\n",
            );
        }
    }
    if let Some(legacy) = &stats.legacy_totals {
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "旧版累计（无逐请求明细，费用不重算）: 请求 {} 次 · 输入 {} · 输出 {} · 缓存读取 {} · 缓存写入 {} · 累计耗时 {} ms\n",
                legacy.requests,
                humanize_tokens(legacy.input),
                humanize_tokens(legacy.output),
                humanize_tokens(legacy.cached),
                if legacy.cache_write_seen {
                    humanize_tokens(legacy.cached_write)
                } else {
                    "未知/未报告".to_string()
                },
                legacy.latency_ms
            ),
        );
        if legacy.reasoning.is_some() {
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "旧版推理 Token: {}\n",
                    humanize_tokens(legacy.reasoning.unwrap_or(0))
                ),
            );
        }
        out.push_str(
            "旧版费用: 未知（旧版未保存逐请求 Provider、模型与单价，不可用当前价格回填）\n",
        );
    }
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            "上下文压缩次数: {}（累计 {} → {}，前后大小为本地估算）\n",
            stats.compaction_count,
            format_tokens(stats.compaction_before_tokens),
            format_tokens(stats.compaction_after_tokens)
        ),
    );

    if !stats.request_records.is_empty() {
        let _ = std::fmt::Write::write_fmt(
            &mut out,
            format_args!(
                "逐请求明细（{} 条；Token 为 Provider 实际返回字段，费用为本地估算）:\n",
                stats.request_records.len()
            ),
        );
        for (index, record) in stats.request_records.iter().enumerate() {
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "  #{} [{}] {} · {} ms\n",
                    index + 1,
                    record.outcome.label(),
                    record.request_id,
                    record.latency_ms
                ),
            );
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "    Provider: {} · 模型: {} · 限定 ID: {}\n",
                    record.provider.as_deref().unwrap_or("未知"),
                    record.model.as_deref().unwrap_or("未知"),
                    record.qualified_model.as_deref().unwrap_or("未知")
                ),
            );
            if let Some(scope) = &record.scope {
                let _ = std::fmt::Write::write_fmt(
                    &mut out,
                    format_args!(
                        "    来源: 子 Agent · 批次 {} · 任务 {} · 类型 {} · 名称 {}\n",
                        scope.batch_id.as_deref().unwrap_or("未知"),
                        scope.task_id.as_deref().unwrap_or("未知"),
                        scope.agent.as_deref().unwrap_or("未知"),
                        scope.label.as_deref().unwrap_or("未知")
                    ),
                );
            }
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(
                    "    Token: 输入 {} · 输出 {} · 推理 {} · 缓存读取 {} · 缓存写入 {}\n",
                    option_tokens(record.tokens.input),
                    option_tokens(record.tokens.output),
                    option_tokens(record.tokens.reasoning),
                    option_tokens(record.tokens.cache_read),
                    option_tokens(record.tokens.cache_write)
                ),
            );
            match &record.pricing {
                Some(prices) => {
                    let _ = std::fmt::Write::write_fmt(
                        &mut out,
                        format_args!(
                            "    单价（{}/百万 Token，请求时快照）: 输入 ${:.4} · 输出 ${:.4} · 缓存读取 ${:.4} · 缓存写入 ${:.4}\n",
                            prices.currency,
                            prices.input_per_million_usd,
                            prices.output_per_million_usd,
                            prices.cache_read_per_million_usd,
                            prices.cache_write_per_million_usd
                        ),
                    );
                }
                None => out.push_str("    单价: 未知（请求时未配置 agent.pricing）\n"),
            }
            match record.cost_usd {
                Some(cost) => {
                    let _ = std::fmt::Write::write_fmt(
                        &mut out,
                        format_args!(
                            "    费用: ${cost:.4}（按请求时单价本地估算，非 Provider 账单）\n"
                        ),
                    );
                }
                None => out.push_str("    费用: 未知（缺少请求时单价或可用 usage）\n"),
            }
        }
    }

    out.push_str(
        "说明: Token/缓存读取/缓存写入/推理仅来自 Provider 实际返回，未返回字段显示未知，不估算填充；缓存命中率只统计报告了缓存字段的请求。费用按每条记录保存的请求时单价本地估算，不是 Provider 账单，旧版聚合不重算。耗时为本机实测；压缩前后为本地估算。",
    );
    out
}

/// One-line status summary for the bottom status row:
/// `上下文 32.4K/128K │ 缓存 92% │ Token 186K`.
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
    parts.join(" │ ")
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
            "上下文 ~32.4K/128K │ 缓存 92% │ Token 120"
        );
        let unknown = SessionUsage::default();
        assert_eq!(
            status_line(&unknown, &context),
            "上下文 ~32.4K/128K │ 缓存 不支持 │ Token 0"
        );
        let assumed = crate::agent::context::ContextStats {
            source: "provider_calibrated",
            window: Some(crate::agent::compact::ASSUMED_CONTEXT_WINDOW),
            window_source: "assumed",
            ..context
        };
        assert_eq!(
            status_line(&known, &assumed),
            "上下文 32.4K/~64K │ 缓存 92% │ Token 120"
        );
    }

    #[test]
    fn request_record_snapshots_provider_model_tokens_prices_and_cost() {
        let pricing = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: Some(0.1),
            cache_write: Some(1.25),
        };
        let mut stats = SessionUsage::default();
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 1_000_000,
                output: 500_000,
                cached: 600_000,
                cached_write: 100_000,
                reasoning: Some(40),
                cache_reported: true,
            }),
            125,
            Some("deepseek/deepseek-chat"),
            Some(&pricing),
            RequestOutcome::Completed,
        );
        let record = &stats.request_records[0];
        assert_eq!(record.provider.as_deref(), Some("deepseek"));
        assert_eq!(record.model.as_deref(), Some("deepseek-chat"));
        assert_eq!(
            record.qualified_model.as_deref(),
            Some("deepseek/deepseek-chat")
        );
        assert_eq!(record.tokens.input, Some(1_000_000));
        assert_eq!(record.tokens.output, Some(500_000));
        assert_eq!(record.tokens.cache_read, Some(600_000));
        assert_eq!(record.tokens.cache_write, Some(100_000));
        assert_eq!(record.tokens.reasoning, Some(40));
        assert_eq!(record.latency_ms, 125);
        assert_eq!(record.outcome, RequestOutcome::Completed);
        let prices = record.pricing.as_ref().expect("request-time snapshot");
        assert_eq!(prices.currency, "USD");
        assert_eq!(prices.cache_read_per_million_usd, 0.1);
        assert_eq!(prices.cache_write_per_million_usd, 1.25);
        // 300k uncached + 600k read + 100k write + 500k output.
        let expected = 0.3 + 0.06 + 0.125 + 1.0;
        assert!((record.cost_usd.expect("locally estimated cost") - expected).abs() < 1e-9);
        assert_eq!(record.cost_usd, stats.recorded_cost_usd());
        assert_eq!(stats.priced_request_count(), 1);
    }

    #[test]
    fn switching_model_and_changing_prices_do_not_reprice_saved_history() {
        let first_prices = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: Some(0.1),
            cache_write: None,
        };
        let second_prices = Pricing {
            input: 10.0,
            output: 20.0,
            cache_read: None,
            cache_write: None,
        };
        let mut stats = SessionUsage::default();
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 1_000_000,
                output: 500_000,
                cached: 600_000,
                cached_write: 100_000,
                reasoning: None,
                cache_reported: true,
            }),
            100,
            Some("deepseek/deepseek-chat"),
            Some(&first_prices),
            RequestOutcome::Completed,
        );
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 1_000_000,
                output: 0,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            200,
            Some("openai/gpt-test"),
            Some(&second_prices),
            RequestOutcome::Completed,
        );
        let first_cost = stats.request_records[0].cost_usd.expect("first cost");
        let second_cost = stats.request_records[1].cost_usd.expect("second cost");
        assert!((first_cost - 1.46).abs() < 1e-9, "{first_cost}");
        assert!((second_cost - 10.0).abs() < 1e-9, "{second_cost}");
        assert!((stats.recorded_cost_usd().expect("sum") - 11.46).abs() < 1e-9);

        // Even if current config/model prices changed drastically, the report
        // sums the two saved snapshots and never applies this table to history.
        let current_root = serde_json::json!({
            "agent": {"pricing": {
                "deepseek/deepseek-chat": {"input": 1000.0, "output": 2000.0},
                "openai/gpt-test": {"input": 500.0, "output": 900.0},
                "default": {"input": 777.0, "output": 888.0}
            }}
        });
        let report = render_report(&stats, "anthropic/claude-new", &current_root);
        assert!(report.contains("累计费用: $11.4600"), "{report}");
        assert!(report.contains("按请求时单价本地估算"), "{report}");
        assert!(!report.contains("$777"), "{report}");
        assert_eq!(stats.request_records[0].cost_usd, Some(first_cost));
        assert_eq!(stats.request_records[1].cost_usd, Some(second_cost));
        assert_eq!(
            stats.request_records[0].model.as_deref(),
            Some("deepseek-chat")
        );
        assert_eq!(stats.request_records[1].model.as_deref(), Some("gpt-test"));
    }

    #[test]
    fn cache_hit_rate_excludes_requests_without_provider_cache_fields() {
        let mut stats = SessionUsage::default();
        stats.add_request_with_pricing(
            Some(Usage {
                input: 100,
                output: 10,
                cached: 80,
                cached_write: 0,
                reasoning: None,
                cache_reported: true,
            }),
            10,
            Some("anthropic/claude-test"),
            None,
        );
        stats.add_request_with_pricing(
            Some(Usage {
                input: 900,
                output: 20,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            20,
            Some("plain/no-cache"),
            None,
        );
        assert_eq!(stats.input, 1000);
        assert_eq!(stats.cached, 80);
        assert_eq!(stats.cache_hit_percent(), Some(80));
        assert_eq!(stats.cache_miss_tokens(), Some(20));
        assert!(!stats.cache_write_reported());
        // A non-zero write that was actually reported still enters the
        // reported-only accounting.
        stats.add_request_with_pricing(
            Some(Usage {
                input: 100,
                output: 0,
                cached: 10,
                cached_write: 20,
                reasoning: None,
                cache_reported: true,
            }),
            5,
            Some("anthropic/claude-test"),
            None,
        );
        assert_eq!(stats.cache_hit_percent(), Some(45));
        assert_eq!(stats.cache_miss_tokens(), Some(90));
        assert!(stats.cache_write_reported());
    }

    #[test]
    fn reported_zero_cache_write_is_distinct_from_unreported_write() {
        let mut reported = SessionUsage::default();
        let record = RequestRecord {
            request_id: "reported-zero".into(),
            provider: Some("anthropic".into()),
            model: Some("claude-test".into()),
            qualified_model: Some("anthropic/claude-test".into()),
            scope: None,
            tokens: TokenCounts {
                input: Some(1000),
                output: Some(10),
                cache_read: Some(100),
                cache_write: Some(0),
                reasoning: None,
            },
            cache_reported: true,
            latency_ms: 12,
            outcome: RequestOutcome::Completed,
            pricing: None,
            cost_usd: None,
        };
        assert!(reported.finalize_request(record));
        assert!(reported.cache_write_reported());
        assert!(reported.cache_write_seen);
        let report = render_report(&reported, "anthropic/claude-test", &serde_json::json!({}));
        assert!(report.contains("缓存写入 0（0）"), "{report}");

        let mut unknown = SessionUsage::default();
        unknown.add_request_with_pricing(
            Some(Usage {
                input: 1000,
                output: 10,
                cached: 100,
                cached_write: 0,
                reasoning: None,
                cache_reported: true,
            }),
            12,
            Some("anthropic/claude-test"),
            None,
        );
        assert!(!unknown.cache_write_reported());
        assert!(!unknown.cache_write_seen);
        let report = render_report(&unknown, "anthropic/claude-test", &serde_json::json!({}));
        assert!(report.contains("缓存写入 未知"), "{report}");
    }

    #[test]
    fn legacy_usage_file_migrates_without_fabricating_records_or_cost() {
        let dir = crate::core::testutil::scratch_dir("usage-legacy-ledger");
        let legacy = serde_json::json!({
            "requests": 2,
            "input": 1000,
            "output": 200,
            "reasoning": 30,
            "cached": 400,
            "cached_write": 50,
            "cache_reported": true,
            "cache_write_seen": true,
            "latency_ms": 300,
            "last_latency_ms": 150,
            "compaction_count": 1,
            "compaction_before_tokens": 5000,
            "compaction_after_tokens": 1000,
            "model": "old/model"
        });
        std::fs::write(
            dir.join("thread-old.json"),
            serde_json::to_vec(&legacy).expect("legacy json"),
        )
        .expect("write legacy sidecar");
        let mut stats = load_in(&dir, "thread-old");
        assert_eq!(stats.schema_version, USAGE_SCHEMA_VERSION);
        assert!(stats.request_records.is_empty());
        assert_eq!(stats.legacy_totals.as_ref().map(|l| l.requests), Some(2));
        assert_eq!(stats.legacy_totals.as_ref().map(|l| l.input), Some(1000));
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.input, 1000);
        assert_eq!(stats.cache_hit_percent(), Some(40));
        assert_eq!(stats.recorded_cost_usd(), None);
        let report = render_report(
            &stats,
            "current/model",
            &serde_json::json!({"agent":{"pricing":{"default":{"input":1.0,"output":2.0}}}}),
        );
        assert!(report.contains("旧版累计"), "{report}");
        assert!(report.contains("旧版费用: 未知"), "{report}");
        assert!(!report.contains("逐请求明细（"), "{report}");
        assert!(!report.contains("$0.001"), "{report}");

        let pricing = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: None,
            cache_write: None,
        };
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 100,
                output: 20,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            10,
            Some("new/model"),
            Some(&pricing),
            RequestOutcome::Completed,
        );
        assert_eq!(stats.requests, 3);
        assert_eq!(stats.input, 1100);
        assert_eq!(stats.output, 220);
        assert_eq!(stats.request_records.len(), 1);
        assert_eq!(stats.recorded_cost_usd(), Some(0.00014));
        assert_eq!(stats.legacy_totals.as_ref().map(|l| l.requests), Some(2));
        assert_eq!(stats.cache_hit_percent(), Some(40));

        save_in(&dir, "thread-old", &stats).expect("save migrated ledger");
        let reloaded = load_in(&dir, "thread-old");
        assert_eq!(reloaded, stats);
        let before = (
            reloaded.requests,
            reloaded.input,
            reloaded.output,
            reloaded.recorded_cost_usd(),
            reloaded.request_records.len(),
            reloaded.legacy_totals.as_ref().map(|l| l.requests),
        );
        save_in(&dir, "thread-old", &reloaded).expect("save again");
        let reloaded_again = load_in(&dir, "thread-old");
        assert_eq!(
            before,
            (
                reloaded_again.requests,
                reloaded_again.input,
                reloaded_again.output,
                reloaded_again.recorded_cost_usd(),
                reloaded_again.request_records.len(),
                reloaded_again.legacy_totals.as_ref().map(|l| l.requests),
            )
        );
        drop(reloaded);
        drop(reloaded_again);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finalize_request_is_idempotent_and_external_records_merge_once() {
        let prices = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: None,
            cache_write: None,
        };
        let mut stats = SessionUsage::default();
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 1000,
                output: 100,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            10,
            Some("main/model"),
            Some(&prices),
            RequestOutcome::Completed,
        );
        let first = stats.request_records[0].clone();
        let before = (
            stats.requests,
            stats.input,
            stats.output,
            stats.recorded_cost_usd(),
        );
        assert!(!stats.finalize_request(first.clone()));
        assert_eq!(
            before,
            (
                stats.requests,
                stats.input,
                stats.output,
                stats.recorded_cost_usd(),
            )
        );

        let mut child = SessionUsage::default();
        child.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 2000,
                output: 300,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            20,
            Some("child/model"),
            Some(&prices),
            RequestOutcome::Failed,
        );
        let mut child_record = child.request_records[0].clone();
        child_record.scope = Some(RequestScope {
            batch_id: Some("batch-1".into()),
            task_id: Some("child-task".into()),
            agent: Some("worker".into()),
            label: Some("统计".into()),
        });
        let scoped = child_record.clone().with_scope(RequestScope {
            batch_id: Some("batch-1".into()),
            task_id: Some("child-task".into()),
            agent: Some("worker".into()),
            label: Some("统计".into()),
        });
        assert_eq!(stats.add_external_records([scoped]), 1);
        assert_eq!(stats.add_external_records([child_record]), 0);
        assert_eq!(stats.add_external_records(child.request_records.clone()), 0);
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.input, 3000);
        assert_eq!(stats.output, 400);
        assert_eq!(stats.request_records.len(), 2);
        assert!((stats.recorded_cost_usd().expect("cost sum") - (0.0012 + 0.0026)).abs() < 1e-9);
        let report = render_report(&stats, "main/model", &serde_json::json!({}));
        assert!(
            report.contains(
                "来源: 子 Agent · 批次 batch-1 · 任务 child-task · 类型 worker · 名称 统计"
            ),
            "{report}"
        );
    }

    #[test]
    fn usage_report_lists_request_details_and_keeps_estimates_labelled() {
        let prices = Pricing {
            input: 1.0,
            output: 2.0,
            cache_read: Some(0.1),
            cache_write: None,
        };
        let mut stats = SessionUsage::default();
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 1000,
                output: 100,
                cached: 200,
                cached_write: 50,
                reasoning: Some(40),
                cache_reported: true,
            }),
            123,
            Some("deepseek/deepseek-chat"),
            Some(&prices),
            RequestOutcome::Completed,
        );
        stats.add_request_with_pricing_and_outcome(
            Some(Usage {
                input: 500,
                output: 20,
                cached: 0,
                cached_write: 0,
                reasoning: None,
                cache_reported: false,
            }),
            45,
            Some("other/model"),
            None,
            RequestOutcome::Cancelled,
        );
        stats.record_compaction(10_000, 2_500);
        let report = render_report(&stats, "other/model", &serde_json::json!({}));
        assert!(report.contains("逐请求明细（2 条"), "{report}");
        assert!(
            report.contains("Provider: deepseek · 模型: deepseek-chat"),
            "{report}"
        );
        assert!(
            report.contains("限定 ID: deepseek/deepseek-chat"),
            "{report}"
        );
        assert!(report.contains("[完成]"), "{report}");
        assert!(report.contains("[已取消]"), "{report}");
        assert!(report.contains("推理 40（40）"), "{report}");
        assert!(report.contains("缓存写入 50（50）"), "{report}");
        assert!(report.contains("输入 $1.0000 · 输出 $2.0000"), "{report}");
        assert!(
            report.contains("按请求时单价本地估算，非 Provider 账单"),
            "{report}"
        );
        assert!(report.contains("另有 1 次费用未知"), "{report}");
        assert!(report.contains("上下文压缩次数: 1"), "{report}");
        assert!(report.contains("前后大小为本地估算"), "{report}");
        assert!(report.contains("不是 Provider 账单"), "{report}");
    }
}
