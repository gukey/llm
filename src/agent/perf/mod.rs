use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod render;
pub(crate) use render::{brief, report};

const EVENT_LIMIT: usize = 512;
const KEY_LIMIT: usize = 128;
const REPEAT_LIMIT: usize = 512;
const N: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Status {
    #[default]
    Running,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(usize)]
pub(crate) enum Phase {
    Other,
    Tool,
    Waiting,
    Stream,
    Compact,
    Retry,
    Approval,
    Background,
}

impl Phase {
    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Stats {
    calls: u64,
    #[serde(default)]
    unfinished: u64,
    errors: u64,
    repeats: u64,
    total_us: u64,
    max_us: u64,
    input: u64,
    output: u64,
    usage_samples: u64,
    cache_read: u64,
    cache_samples: u64,
    response_us: u64,
    response_samples: u64,
    reasoning_us: u64,
    reasoning_samples: u64,
    text_us: u64,
    text_samples: u64,
    #[serde(default)]
    stream_us: u64,
    #[serde(default)]
    stream_samples: u64,
}

#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Model {
    provider: String,
    model: String,
    configured: String,
    effort: String,
    automatic: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    model_reason: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    started_us: u64,
    duration_us: u64,
    phase: Phase,
    name: String,
    lane: u32,
    error: bool,
    #[serde(default)]
    unfinished: bool,
    model: Option<Model>,
    reason: Option<String>,
    first_response_us: Option<u64>,
    first_reasoning_us: Option<u64>,
    first_text_us: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Report {
    task_id: String,
    session_id: Option<String>,
    status: Status,
    wall_us: u64,
    wall: [u64; N],
    overlap_us: u64,
    cumulative_us: [u64; N],
    requests: Stats,
    #[serde(default)]
    active_requests: u64,
    tool_stats: Stats,
    models: Vec<(Model, Stats)>,
    tools: BTreeMap<String, Stats>,
    compactions: u64,
    retries: u64,
    dropped: u64,
    timeline: Vec<Entry>,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct History {
    pub(crate) owner: Option<String>,
    last: Option<Report>,
    tasks: u64,
    wall_us: u64,
    requests: u64,
    tools: u64,
    failed: u64,
    compactions: u64,
    overlap_us: u64,
    input: u64,
    output: u64,
    usage_samples: u64,
    timeline_dropped: u64,
}

impl History {
    pub(crate) fn load(path: &Path, owner: Option<&str>) -> Self {
        let mut restored = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .unwrap_or_default();
        if restored.owner.as_deref() != owner {
            restored = Self::default();
        }
        restored.owner = owner.map(str::to_owned);
        restored
    }

    pub(crate) fn latest(&self) -> Option<&Report> {
        self.last.as_ref()
    }

    pub(crate) fn save(&self, path: &Path) -> std::io::Result<()> {
        crate::core::fsx::create_private_dir_all(path.parent().expect("sidecar parent"))?;
        crate::core::fsx::write_atomic_synced(path, &serde_json::to_vec(self)?, Some(0o600))
    }

    pub(crate) fn add(&mut self, report: Report) {
        self.tasks += 1;
        self.failed += u64::from(report.status != Status::Completed);
        self.wall_us += report.wall_us;
        self.requests += report.requests.calls;
        self.tools += report.tool_stats.calls;
        self.compactions += report.compactions;
        self.overlap_us += report.overlap_us;
        self.input += report.requests.input;
        self.output += report.requests.output;
        self.usage_samples += report.requests.usage_samples;
        self.timeline_dropped += report.dropped;
        self.last = Some(report);
    }
}

#[derive(Clone)]
pub(crate) struct Observer {
    state: Arc<Mutex<State>>,
    lane: u32,
    background: bool,
}

struct State {
    origin: Instant,
    last_us: u64,
    active: [u32; N],
    active_lanes: BTreeMap<u32, u32>,
    lanes: u32,
    next_request: u64,
    pending: BTreeMap<u64, Entry>,
    report: Report,
    repeated: HashSet<u64>,
}

impl State {
    fn advance(&mut self, now: u64) {
        let interval = now.saturating_sub(self.last_us);
        let selected = (0..Phase::Background.index())
            .rev()
            .find(|&i| self.active[i] > 0)
            .unwrap_or(0);
        self.report.wall[selected] += interval;
        for (i, active) in self.active.iter().enumerate() {
            self.report.cumulative_us[i] += interval * u64::from(*active);
        }
        if self.active_lanes.len() > 1 {
            self.report.overlap_us += interval;
        }
        self.report.wall_us = now;
        self.last_us = now;
    }

    fn now(&self) -> u64 {
        self.origin.elapsed().as_micros() as u64
    }
}

#[derive(Clone, Default)]
struct Context {
    observer: Option<Observer>,
    configured: Option<String>,
    reason: Option<&'static str>,
    model_reason: Option<&'static str>,
}

thread_local! {
    static CONTEXT: RefCell<Context> = RefCell::new(Context::default());
    static WIRE_EFFORT: RefCell<Option<WireCapture>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct WireCapture {
    effort: Option<String>,
    request: Option<(Observer, u64)>,
}

/// Read only control fields from the serialized wire envelope. Native plugins
/// with their own codecs can leave these details unavailable.
pub(crate) fn wire(body: &serde_json::Value) {
    WIRE_EFFORT.with(|cell| {
        let mut capture = cell.borrow_mut();
        let Some(capture) = capture.as_mut() else {
            return;
        };
        let text = body["reasoning_effort"]
            .as_str()
            .or_else(|| body["reasoning"]["effort"].as_str())
            .or_else(|| body["output_config"]["effort"].as_str())
            .or_else(|| {
                body["input"].as_array().and_then(|items| {
                    items.iter().rev().find_map(|item| {
                        (item["type"].as_str() == Some("configuration_update"))
                            .then(|| item["reasoning"]["effort"].as_str())
                            .flatten()
                    })
                })
            })
            .or_else(|| body["thinking"]["type"].as_str())
            .or_else(|| {
                body["enable_thinking"]
                    .as_bool()
                    .map(|enabled| if enabled { "enabled" } else { "disabled" })
            });
        // Only report known effort values. Provider options may contain arbitrary text.
        capture.effort = text
            .filter(|value| {
                matches!(
                    *value,
                    "none"
                        | "off"
                        | "disabled"
                        | "enabled"
                        | "adaptive"
                        | "minimal"
                        | "low"
                        | "medium"
                        | "high"
                        | "xhigh"
                        | "max"
                        | "ultra"
                )
            })
            .map(str::to_owned);
        if let Some((observer, id)) = &capture.request
            && let Some(model) = crate::core::sync::lock(&observer.state)
                .pending
                .get_mut(id)
                .and_then(|entry| entry.model.as_mut())
        {
            model.effort = capture.effort.as_deref().unwrap_or("N/A").to_owned();
        }
    });
}

pub(crate) struct Wire(Option<WireCapture>);

impl Wire {
    pub(crate) fn start(span: &Span) -> Self {
        let request = span.request.map(|id| (span.observer.clone(), id));
        Self(WIRE_EFFORT.with(|cell| {
            cell.replace(Some(WireCapture {
                effort: None,
                request,
            }))
        }))
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        WIRE_EFFORT.with(|cell| cell.replace(self.0.take()));
    }
}

pub(crate) struct Scope(Context);

impl Drop for Scope {
    fn drop(&mut self) {
        CONTEXT.with(|cell| cell.replace(std::mem::take(&mut self.0)));
    }
}

pub(crate) fn observe() -> Option<Observer> {
    CONTEXT.with(|cell| cell.borrow().observer.clone())
}

pub(crate) fn attach(observer: Option<Observer>) -> Scope {
    attach_model(observer, None)
}

pub(crate) fn attach_model(
    observer: Option<Observer>,
    model_reason: Option<&'static str>,
) -> Scope {
    Scope(CONTEXT.with(|cell| {
        cell.replace(Context {
            observer,
            model_reason,
            ..Context::default()
        })
    }))
}

pub(crate) fn route(configured: Option<&str>, reason: &'static str) -> Option<Scope> {
    CONTEXT.with(|cell| {
        let mut context = cell.borrow_mut();
        context.observer.as_ref()?;
        let mut next = context.clone();
        next.configured = configured.map(str::to_owned);
        next.reason = Some(reason);
        Some(Scope(std::mem::replace(&mut *context, next)))
    })
}

impl Observer {
    pub(crate) fn new(task_id: Option<&str>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                origin: Instant::now(),
                last_us: 0,
                active: [0; N],
                active_lanes: BTreeMap::new(),
                lanes: 0,
                next_request: 0,
                pending: BTreeMap::new(),
                report: Report {
                    task_id: task_id
                        .map(str::to_owned)
                        .unwrap_or_else(crate::core::db::ulid),
                    ..Report::default()
                },
                repeated: HashSet::new(),
            })),
            lane: 0,
            background: false,
        }
    }

    pub(crate) fn child(&self, background: bool) -> Self {
        let mut state = crate::core::sync::lock(&self.state);
        state.lanes += 1;
        Self {
            state: self.state.clone(),
            lane: state.lanes,
            background,
        }
    }

    pub(crate) fn snapshot(&self) -> Report {
        let mut state = crate::core::sync::lock(&self.state);
        if state.report.status == Status::Running {
            let now = state.now();
            state.advance(now);
        }
        state.report.clone()
    }

    pub(crate) fn finish(&self, status: Status, owner: Option<&str>) -> Report {
        let mut state = crate::core::sync::lock(&self.state);
        if state.report.status != Status::Running {
            return state.report.clone();
        }
        let now = state.now();
        state.advance(now);
        if status != Status::Running {
            // Finishing an interrupted/cancelled task can race with spans that
            // are still alive on another lane. Their later Drop must not leak
            // an "in flight" count or active lane into the completed report.
            state.active = [0; N];
            state.active_lanes.clear();
            state.report.active_requests = 0;
            for (_, mut entry) in std::mem::take(&mut state.pending) {
                entry.duration_us = now.saturating_sub(entry.started_us);
                entry.unfinished = true;
                state.report.record_request(&entry, None, None);
                state.report.record_entry(entry);
            }
        }
        state.report.status = status;
        state.report.session_id = owner.map(str::to_owned);
        state.report.clone()
    }

    fn start(&self, phase: Phase, name: &str, model: Option<Model>) -> Span {
        let mut state = crate::core::sync::lock(&self.state);
        let now = state.now();
        let clock = if self.background {
            Phase::Background
        } else {
            phase
        };
        let entry = Entry {
            started_us: now,
            duration_us: 0,
            phase,
            name: safe_label(name),
            lane: self.lane,
            error: false,
            unfinished: false,
            reason: model.as_ref().map(|model| model.reason.clone()),
            model,
            first_response_us: None,
            first_reasoning_us: None,
            first_text_us: None,
        };
        let mut request = None;
        if state.report.status == Status::Running && phase != Phase::Other {
            state.advance(now);
            state.active[clock.index()] += 1;
            *state.active_lanes.entry(self.lane).or_default() += 1;
            if phase == Phase::Waiting {
                state.report.active_requests += 1;
                state.next_request += 1;
                let id = state.next_request;
                state.pending.insert(id, entry.clone());
                request = Some(id);
            }
        }
        Span {
            observer: self.clone(),
            clock,
            current: phase,
            entry,
            request,
            usage: None,
            repeated: false,
            stream_started_us: None,
        }
    }
}

fn safe_label(s: &str) -> String {
    s.chars().filter(|ch| !ch.is_control()).take(96).collect()
}

pub(crate) struct Span {
    observer: Observer,
    clock: Phase,
    current: Phase,
    entry: Entry,
    request: Option<u64>,
    usage: Option<crate::core::http::Usage>,
    repeated: bool,
    stream_started_us: Option<u64>,
}

pub(crate) fn span(phase: Phase, name: &str) -> Option<Span> {
    Some(observe()?.start(phase, name, None))
}

pub(crate) fn tool(name: &str, args: &serde_json::Value) -> Option<Span> {
    let observer = observe()?;
    let mut hash = DefaultHasher::new();
    name.hash(&mut hash);
    args.hash(&mut hash);
    let digest = hash.finish();
    let mut span = observer.start(Phase::Tool, name, None);
    let mut state = crate::core::sync::lock(&observer.state);
    span.repeated = state.repeated.contains(&digest);
    if state.repeated.len() < REPEAT_LIMIT {
        state.repeated.insert(digest);
    }
    Some(span)
}

pub(crate) fn model(provider: &str, name: &str, configured: Option<&str>) -> Option<Span> {
    CONTEXT.with(|cell| {
        let context = cell.borrow();
        let observer = context.observer.as_ref()?;
        let configured = context
            .configured
            .as_deref()
            .or(configured)
            .unwrap_or("默认");
        let model = Model {
            provider: safe_label(provider),
            model: safe_label(name),
            configured: safe_label(configured),
            effort: "N/A".into(),
            automatic: configured == "auto",
            reason: context.reason.unwrap_or("请求参数").to_owned(),
            model_reason: context.model_reason.map(str::to_owned),
        };
        Some(observer.start(Phase::Waiting, "模型请求", Some(model)))
    })
}

impl Span {
    pub(crate) fn apply_wire(&mut self) {
        if let Some(model) = self.entry.model.as_mut() {
            let wire = WIRE_EFFORT.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .and_then(|capture| capture.effort.clone())
            });
            if let Some(wire) = wire {
                model.effort = wire;
            }
        }
    }
    pub(crate) fn error(&mut self, error: bool) {
        self.entry.error = error;
    }

    pub(crate) fn event(&mut self, event: &crate::core::http::Event, stream: bool) {
        use crate::core::http::Event;
        match event {
            Event::Usage(usage) => self.usage = Some(*usage),
            Event::Done {
                usage: Some(usage), ..
            } => self.usage = Some(*usage),
            _ => {}
        }
        // Buffered providers expose a single complete response, not token timing.
        let text = matches!(event, Event::Delta(t) if !t.is_empty());
        let reasoning = matches!(event, Event::ReasoningDelta { text, .. } if !text.is_empty());
        let tool = matches!(event, Event::ToolCallDelta { .. });
        if !(text || reasoning || tool) {
            return;
        }
        let mut state = crate::core::sync::lock(&self.observer.state);
        if state.report.status != Status::Running {
            return;
        }
        let now = state.now();
        let elapsed = now.saturating_sub(self.entry.started_us);
        if stream {
            self.stream_started_us.get_or_insert(elapsed);
        }
        if self.entry.first_response_us.is_none() {
            self.entry.first_response_us = Some(elapsed);
            if stream && !self.observer.background {
                state.advance(now);
                state.active[self.clock.index()] -= 1;
                self.clock = Phase::Stream;
                state.active[self.clock.index()] += 1;
            }
        }
        if stream && text {
            self.entry.first_text_us.get_or_insert(elapsed);
        }
        if stream && reasoning {
            self.entry.first_reasoning_us.get_or_insert(elapsed);
        }
    }
}

impl Stats {
    fn add(
        &mut self,
        entry: &Entry,
        usage: Option<crate::core::http::Usage>,
        repeated: bool,
        stream_started_us: Option<u64>,
    ) {
        self.calls += 1;
        self.unfinished += u64::from(entry.unfinished);
        self.errors += u64::from(entry.error);
        self.repeats += u64::from(repeated);
        self.total_us += entry.duration_us;
        self.max_us = self.max_us.max(entry.duration_us);
        if let Some(usage) = usage {
            self.input += usage.input;
            self.output += usage.output;
            self.usage_samples += 1;
            if usage.cache_reported {
                self.cache_read += usage.cached;
                self.cache_samples += 1;
            }
        }
        for (sample, total, count) in [
            (
                entry.first_response_us,
                &mut self.response_us,
                &mut self.response_samples,
            ),
            (
                entry.first_reasoning_us,
                &mut self.reasoning_us,
                &mut self.reasoning_samples,
            ),
            (
                entry.first_text_us,
                &mut self.text_us,
                &mut self.text_samples,
            ),
        ] {
            if let Some(value) = sample {
                *total += value;
                *count += 1;
            }
        }
        if let Some(started) = stream_started_us {
            self.stream_us += entry.duration_us.saturating_sub(started);
            self.stream_samples += 1;
        }
    }
}

impl Report {
    fn record_request(
        &mut self,
        entry: &Entry,
        usage: Option<crate::core::http::Usage>,
        stream_started_us: Option<u64>,
    ) {
        self.requests.add(entry, usage, false, stream_started_us);
        if let Some(model) = &entry.model {
            if let Some((_, counts)) = self.models.iter_mut().find(|(key, _)| key == model) {
                counts.add(entry, usage, false, stream_started_us);
            } else if self.models.len() < KEY_LIMIT {
                let mut counts = Stats::default();
                counts.add(entry, usage, false, stream_started_us);
                self.models.push((model.clone(), counts));
            }
        }
    }

    fn record_entry(&mut self, entry: Entry) {
        if self.timeline.len() < EVENT_LIMIT {
            self.timeline.push(entry);
        } else {
            self.dropped += 1;
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let mut state = crate::core::sync::lock(&self.observer.state);
        if state.report.status != Status::Running {
            return;
        }
        let now = state.now();
        state.advance(now);
        if self.current != Phase::Other {
            state.active[self.clock.index()] -= 1;
            if let Some(id) = self.request {
                state.pending.remove(&id);
                state.report.active_requests = state.report.active_requests.saturating_sub(1);
            }
            if let std::collections::btree_map::Entry::Occupied(mut lane) =
                state.active_lanes.entry(self.observer.lane)
            {
                *lane.get_mut() -= 1;
                if *lane.get() == 0 {
                    lane.remove();
                }
            }
        }
        self.entry.duration_us = now.saturating_sub(self.entry.started_us);
        let report = &mut state.report;
        match self.current {
            Phase::Waiting => {
                report.record_request(&self.entry, self.usage, self.stream_started_us);
            }
            Phase::Tool => {
                report
                    .tool_stats
                    .add(&self.entry, None, self.repeated, None);
                if report.tools.contains_key(&self.entry.name) || report.tools.len() < KEY_LIMIT {
                    report
                        .tools
                        .entry(self.entry.name.clone())
                        .or_default()
                        .add(&self.entry, None, self.repeated, None);
                }
            }
            Phase::Compact if !self.entry.error && self.entry.name == "上下文压缩" => {
                report.compactions += 1
            }
            Phase::Retry => report.retries += 1,
            _ => {}
        }
        report.record_entry(self.entry.clone());
    }
}

pub(crate) fn enabled() -> bool {
    !matches!(std::env::var("YAK_PERF").as_deref(), Ok("0" | "off"))
}

pub(crate) fn brief_enabled() -> bool {
    !matches!(std::env::var("YAK_PERF_BRIEF").as_deref(), Ok("0" | "off"))
}

pub(crate) fn completions(input: &str) -> Option<Vec<String>> {
    let prefix = input.strip_prefix("/perf ")?;
    Some(
        [
            "current",
            "session",
            "tools",
            "tools all",
            "models",
            "timeline",
            "export",
        ]
        .into_iter()
        .filter(|command| command.starts_with(prefix))
        .map(|command| format!("/perf {command}"))
        .collect(),
    )
}

#[cfg(test)]
mod tests;
