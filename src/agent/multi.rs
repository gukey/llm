//! Lightweight in-process multi-agent coordination: a main agent delegates
//! well-scoped subtasks to child agents that run the same Rust agent loop in
//! worker threads with their own context.
//!
//! What this module owns:
//! - the `subagents` built-in tool (batch execution with serial, parallel and
//!   dependency-ordered tasks, concurrency and token budgets, timeouts,
//!   cancellation and bounded retries);
//! - per-agent-type model selection (`agent.subagents.models`);
//! - write-conflict control: declared write scopes serialize overlapping
//!   tasks, and undeclared concurrent writes to the same file are refused by
//!   the shared claim registry (`check_file_claim`);
//! - the persistent task board behind `/agents`;
//! - optional git-worktree isolation for development subtasks.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::approval::Tier;
use crate::agent::compact::CompactConfig;
use crate::agent::permission::PermissionMode;
use crate::agent::tools::ToolProgress;
use crate::agent::{
    AgentOptions, AgentUpdate, ApprovalResponse, RunCallbacks, RunRequest, SteerPoint, SteerResult,
};
use crate::providers::ResolvedModel;

/// The built-in tool name the main agent calls to delegate work. It stays
/// distinct from the optional `extensions/subagent` plugin's `subagent` tool,
/// so installing that plugin keeps its agent definitions/fork/chain surface
/// working instead of being shadowed and renamed.
pub const SUBAGENT_TOOL: &str = "subagents";
/// Default concurrent sub-agent limit (configurable).
pub const DEFAULT_MAX_CONCURRENCY: usize = 3;
/// Hard ceiling on concurrency so one request cannot spawn unbounded threads.
pub const HARD_MAX_CONCURRENCY: usize = 8;
/// Default retries after a failed subtask.
pub const DEFAULT_MAX_RETRIES: u32 = 0;

/// `agent.subagents` settings from config.json plus the runtime limits.
#[derive(Clone, Debug)]
pub struct SubAgentConfig {
    pub max_concurrency: usize,
    /// allow a child to spawn grandchildren (depth-bounded to 2)
    pub allow_nesting: bool,
    /// agent type (`worker`, `scout`, `reviewer`, `planner`, `tester`, ...) →
    /// model id; unset types inherit the main agent's model
    pub models: BTreeMap<String, String>,
    /// default per-batch token budget when the call does not set one
    pub token_budget: Option<u64>,
    /// default per-task timeout in seconds
    pub timeout_secs: Option<u64>,
}

impl Default for SubAgentConfig {
    fn default() -> SubAgentConfig {
        SubAgentConfig {
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            allow_nesting: false,
            models: BTreeMap::new(),
            token_budget: None,
            timeout_secs: None,
        }
    }
}

impl SubAgentConfig {
    /// Parse `agent.subagents` from the parsed config root. A malformed value
    /// is an error rather than a silent widening of limits.
    pub fn from_root(root: &Value) -> Result<SubAgentConfig, String> {
        let mut cfg = SubAgentConfig::default();
        let Some(table) = root.get("agent").and_then(|a| a.get("subagents")) else {
            return Ok(cfg);
        };
        if !table.is_object() {
            return Err("agent.subagents must be an object".into());
        }
        if let Some(n) = table.get("max_concurrency") {
            match n.as_u64() {
                Some(n) if n >= 1 => cfg.max_concurrency = (n as usize).min(HARD_MAX_CONCURRENCY),
                _ => {
                    return Err("agent.subagents.max_concurrency must be a positive integer".into());
                }
            }
        }
        if let Some(n) = table.get("allow_nesting") {
            cfg.allow_nesting = n
                .as_bool()
                .ok_or_else(|| "agent.subagents.allow_nesting must be a boolean".to_string())?;
        }
        if let Some(n) = table.get("token_budget") {
            match n.as_u64() {
                Some(n) if n > 0 => cfg.token_budget = Some(n),
                _ => return Err("agent.subagents.token_budget must be a positive integer".into()),
            }
        }
        if let Some(n) = table.get("timeout_secs") {
            match n.as_u64() {
                Some(n) if n > 0 => cfg.timeout_secs = Some(n),
                _ => return Err("agent.subagents.timeout_secs must be a positive integer".into()),
            }
        }
        if let Some(models) = table.get("models") {
            let map = models
                .as_object()
                .ok_or_else(|| "agent.subagents.models must be an object".to_string())?;
            for (kind, model) in map {
                let model = model.as_str().ok_or_else(|| {
                    format!("agent.subagents.models.{kind} must be a model id string")
                })?;
                cfg.models.insert(kind.clone(), model.to_string());
            }
        }
        Ok(cfg)
    }
}

/// One subtask described in the `subagents` tool call.
#[derive(Clone, Debug)]
pub struct SubTask {
    pub id: String,
    pub name: String,
    pub goal: String,
    pub agent: String,
    pub model: Option<String>,
    pub depends_on: Vec<String>,
    pub timeout_secs: Option<u64>,
    pub retries: u32,
    pub write_scope: Vec<String>,
    pub worktree: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    Running,
    /// The task stopped producing new work and is waiting for its worker to
    /// exit and release resources. It is still non-terminal: the worker may
    /// finish an in-flight write or outlive the grace period.
    Cancelling,
    Done,
    Failed,
    Timeout,
    Cancelled,
    Skipped,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Running => "running",
            TaskStatus::Cancelling => "cancelling",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
            TaskStatus::Timeout => "timeout",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Skipped => "skipped",
        }
    }
    pub fn is_terminal(&self) -> bool {
        !matches!(
            self,
            TaskStatus::Pending | TaskStatus::Running | TaskStatus::Cancelling
        )
    }
    pub fn is_success(&self) -> bool {
        matches!(self, TaskStatus::Done)
    }
}

/// One subtask's record on the persistent board (`/agents` reads this).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentTaskRecord {
    pub id: String,
    pub name: String,
    pub agent: String,
    pub goal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub status: TaskStatus,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub result_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_scope: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentBoard {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(default)]
    pub updated: String,
    #[serde(default)]
    pub tasks: Vec<AgentTaskRecord>,
    /// Sub-agent request records waiting for the parent session to drain.
    /// In-memory only: the parent's `usage/<thread>.json` ledger persists
    /// them exactly once, so the board file never double-counts on reload.
    #[serde(skip)]
    pub usage_records: Vec<crate::agent::usage::RequestRecord>,
}

impl AgentBoard {
    pub fn set_tasks(&mut self, records: Vec<AgentTaskRecord>) {
        self.tasks = records;
        self.updated = crate::core::db::now_turn_datetime();
    }
}

/// In-process board registry: a `Weak` map so a board frees once no session
/// holds it (no unbounded growth across many resumed sessions).
fn board_registry() -> &'static Mutex<HashMap<String, std::sync::Weak<Mutex<AgentBoard>>>> {
    static REGISTRY: std::sync::OnceLock<
        Mutex<HashMap<String, std::sync::Weak<Mutex<AgentBoard>>>>,
    > = std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The shared board for a thread key, restored from disk on first use.
pub fn board_for(thread: Option<&str>) -> Arc<Mutex<AgentBoard>> {
    let key = thread.unwrap_or("session").to_string();
    let mut registry = crate::core::sync::lock(board_registry());
    if let Some(existing) = registry.get(&key).and_then(|weak| weak.upgrade()) {
        return existing;
    }
    let loaded = load_board(&key).unwrap_or_default();
    let board = Arc::new(Mutex::new(loaded));
    registry.insert(key, Arc::downgrade(&board));
    board
}

/// `~/.yak/agents/<thread>.json` (unit tests use a temp directory so they
/// never write into the operator's session boards).
#[cfg(not(test))]
pub fn board_path(thread: &str) -> PathBuf {
    let clean: String = thread
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    crate::core::config::user_dir()
        .join("agents")
        .join(format!("{clean}.json"))
}

#[cfg(test)]
pub fn board_path(thread: &str) -> PathBuf {
    let clean: String = thread
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    std::env::temp_dir()
        .join("yak-unit-agents")
        .join(format!("{clean}.json"))
}

pub fn load_board(thread: &str) -> Option<AgentBoard> {
    let bytes = std::fs::read(board_path(thread)).ok()?;
    match serde_json::from_slice::<AgentBoard>(&bytes) {
        Ok(mut board) => {
            // A task still marked running/pending comes from a process that
            // ended before finishing it: report it as cancelled instead of
            // leaving a forever-running row on `/agents` after a restart.
            for task in &mut board.tasks {
                if !task.status.is_terminal() {
                    task.status = TaskStatus::Cancelled;
                    task.error = Some("上次进程结束时任务未完成，已标记为取消".to_string());
                }
            }
            Some(board)
        }
        Err(e) => {
            eprintln!("Warning: ignoring corrupt agent board for {thread}: {e}");
            None
        }
    }
}

pub fn save_board(thread: &str, board: &AgentBoard) {
    let path = board_path(thread);
    let write = || -> Result<(), String> {
        if let Some(dir) = path.parent() {
            crate::core::fsx::create_private_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let value = serde_json::to_value(board).map_err(|e| e.to_string())?;
        let body = crate::jsonfmt::dumps_indent(&value, 2);
        crate::core::fsx::write_private(&path, body.as_bytes()).map_err(|e| e.to_string())
    };
    if let Err(e) = write() {
        eprintln!("Warning: could not save agent board: {e}");
    }
}

/// Snapshot the live batch into the shared board and (when this session has a
/// thread id) its private file. Called at start and whenever a task changes
/// state, so a process that exits mid-batch leaves the real pending/running
/// rows on disk; the next launch reports those as cancelled instead of losing
/// the batch or resurrecting an older one.
fn persist_board(ctx: &AgentContext, records: &[AgentTaskRecord]) {
    let mut board = crate::core::sync::lock(&ctx.board);
    board.thread = ctx.thread.clone();
    board.set_tasks(records.to_vec());
    if let Some(thread) = ctx.thread.as_deref() {
        save_board(thread, &board);
    }
}

/// Everything a sub-agent run needs from the live session. Captured at task
/// boundaries into the `subagents` tool's context cell.
#[derive(Clone)]
pub struct AgentContext {
    pub model: Option<ResolvedModel>,
    /// Provider-attached models for `agent.subagents.models` entries, resolved
    /// on the session thread before the batch starts. (`Extensions` itself is
    /// never cloned into a worker context: its `Drop` shuts the shared plugin
    /// connections down, so a temporary clone would kill the live host.)
    pub resolved_models: HashMap<String, ResolvedModel>,
    /// Manual capacity override (`agent.context_window`) applied after a
    /// child's explicit model is resolved/attached.
    pub context_window: Option<u64>,
    pub cwd: PathBuf,
    pub system: Option<String>,
    pub max_request_bytes: usize,
    pub max_rounds: Option<usize>,
    pub max_tokens: Option<u64>,
    pub stream: bool,
    pub compact: CompactConfig,
    pub cache_ttl: Option<crate::providers::CacheTtl>,
    pub thinking: Option<String>,
    pub permission: PermissionMode,
    pub thread: Option<String>,
    pub config: SubAgentConfig,
    pub board: Arc<Mutex<AgentBoard>>,
    pub depth: u8,
}

/// Shared claim registry: normalized path → agent id currently writing it.
fn claim_registry() -> &'static Mutex<HashMap<String, String>> {
    static CLAIMS: std::sync::OnceLock<Mutex<HashMap<String, String>>> = std::sync::OnceLock::new();
    CLAIMS.get_or_init(|| Mutex::new(HashMap::new()))
}

thread_local! {
    /// The child agent identity active on this thread.
    static ACTIVE_AGENT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

struct AgentScope {
    previous: Option<String>,
}

fn install_agent_scope(id: &str) -> AgentScope {
    let previous = ACTIVE_AGENT.with(|cell| cell.borrow_mut().replace(id.to_string()));
    AgentScope { previous }
}

impl Drop for AgentScope {
    fn drop(&mut self) {
        ACTIVE_AGENT.with(|cell| *cell.borrow_mut() = self.previous.take());
    }
}

/// Claim a file for the active sub-agent before it writes. A path already
/// claimed by a *different* running agent is refused so two agents never write
/// the same file at once without coordination. Claims are released by the
/// owning worker's [`ClaimGuard`] only when that thread actually exits, so a
/// cancelled worker that outlived the batch's grace period still fences its
/// paths. The main agent has no claim of its own, but is refused for a path
/// that is currently claimed by a still-live worker for the same reason.
pub fn check_file_claim(cwd: &std::path::Path, path: &std::path::Path) -> Result<(), String> {
    let agent = ACTIVE_AGENT.with(|cell| cell.borrow().clone());
    let normalized = normalize_path(cwd, path);
    let mut claims = crate::core::sync::lock(claim_registry());
    match claims.get(&normalized) {
        Some(owner) if agent.as_deref() != Some(owner.as_str()) => Err(format!(
            "文件 {} 正被 {owner} 占用（该 Agent 可能正在退出或清理），不能同时修改；\
             请等待其退出、交由主 Agent 协调或在独立工作区进行",
            path.display()
        )),
        _ => {
            if let Some(agent) = agent {
                claims.insert(normalized, agent);
            }
            Ok(())
        }
    }
}

/// Releases every file claim owned by one worker when that worker's thread
/// returns or unwinds. The scheduler must never release a live worker's
/// claims on its behalf.
struct ClaimGuard {
    agent: String,
}

impl ClaimGuard {
    fn new(agent: &str) -> ClaimGuard {
        ClaimGuard {
            agent: agent.to_string(),
        }
    }
}

impl Drop for ClaimGuard {
    fn drop(&mut self) {
        release_claims(&self.agent);
    }
}

fn release_claims(agent: &str) {
    let mut claims = crate::core::sync::lock(claim_registry());
    claims.retain(|_, owner| owner != agent);
}

/// Normalize one path against cwd for scope/claim comparisons.
fn normalize_path(cwd: &std::path::Path, path: &std::path::Path) -> String {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut parts: Vec<String> = Vec::new();
    for component in joined.components() {
        use std::path::Component;
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            Component::RootDir | Component::Prefix(_) => {
                parts.push(component.as_os_str().to_string_lossy().to_lowercase())
            }
            Component::Normal(p) => parts.push(p.to_string_lossy().to_lowercase()),
        }
    }
    parts.join("/")
}

/// Whether two declared write scopes overlap: equal paths or one containing
/// the other (a directory scope covers every file below it).
fn scopes_overlap(a: &[String], b: &[String]) -> bool {
    for left in a {
        for right in b {
            let l = left.trim_end_matches('/').to_lowercase();
            let r = right.trim_end_matches('/').to_lowercase();
            if l.is_empty() || r.is_empty() {
                continue;
            }
            if l == r || l.starts_with(&format!("{r}/")) || r.starts_with(&format!("{l}/")) {
                return true;
            }
        }
    }
    false
}

/// Parse the `subagents` tool arguments into subtasks. Accepts either a
/// `tasks` array or a single top-level `task` string.
pub fn parse_tasks(args: &Value) -> Result<Vec<SubTask>, String> {
    let mut tasks = Vec::new();
    if let Some(list) = args.get("tasks").and_then(|t| t.as_array()) {
        for (index, item) in list.iter().enumerate() {
            tasks.push(parse_one(item, index)?);
        }
    } else if let Some(single) = args.get("task").and_then(|t| t.as_str()) {
        let mut item = args.clone();
        item["task"] = json!(single);
        tasks.push(parse_one(&item, 0)?);
    }
    if tasks.is_empty() {
        return Err("subagent requires a non-empty `tasks` array (or a `task` string)".into());
    }
    let mut ids = std::collections::HashSet::new();
    for task in &tasks {
        if !ids.insert(task.id.clone()) {
            return Err(format!("duplicate subtask id '{}'", task.id));
        }
    }
    for task in &tasks {
        for dep in &task.depends_on {
            if !ids.contains(dep) {
                return Err(format!(
                    "subtask '{}' depends on unknown subtask '{dep}'",
                    task.id
                ));
            }
            if dep == &task.id {
                return Err(format!("subtask '{}' cannot depend on itself", task.id));
            }
        }
    }
    // cycle check (DFS over the dependency graph)
    let graph: HashMap<&str, &Vec<String>> = tasks
        .iter()
        .map(|t| (t.id.as_str(), &t.depends_on))
        .collect();
    fn visit<'a>(
        id: &'a str,
        graph: &HashMap<&'a str, &'a Vec<String>>,
        visiting: &mut Vec<&'a str>,
        done: &mut Vec<&'a str>,
    ) -> Result<(), String> {
        if done.contains(&id) {
            return Ok(());
        }
        if visiting.contains(&id) {
            return Err(format!("subtask dependency cycle through '{id}'"));
        }
        visiting.push(id);
        if let Some(deps) = graph.get(id) {
            for dep in deps.iter() {
                visit(dep.as_str(), graph, visiting, done)?;
            }
        }
        visiting.pop();
        done.push(id);
        Ok(())
    }
    let mut visiting = Vec::new();
    let mut done = Vec::new();
    for task in &tasks {
        visit(task.id.as_str(), &graph, &mut visiting, &mut done)?;
    }
    Ok(tasks)
}

fn parse_one(item: &Value, index: usize) -> Result<SubTask, String> {
    let goal = item
        .get("task")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| format!("subtask #{index} is missing a non-empty `task`"))?
        .to_string();
    let id = item
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}", index + 1));
    let name = item
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            crate::core::text::truncate_chars(goal.lines().next().unwrap_or(&goal), 24)
        });
    let agent = item
        .get("agent")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("general")
        .to_string();
    let depends_on = item
        .get("depends_on")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let write_scope = item
        .get("write_scope")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Ok(SubTask {
        id,
        name,
        goal,
        agent,
        model: item
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
        depends_on,
        timeout_secs: item.get("timeout_secs").and_then(|v| v.as_u64()),
        retries: item
            .get("retries")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_MAX_RETRIES as u64) as u32,
        write_scope,
        worktree: item
            .get("worktree")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

/// The built-in `subagents` tool: batches of child agents run through the same
/// Rust loop in worker threads, coordinated here.
pub struct SubAgentTool {
    context: Arc<Mutex<Option<AgentContext>>>,
}

impl Default for SubAgentTool {
    fn default() -> Self {
        Self::new()
    }
}

impl SubAgentTool {
    pub fn new() -> SubAgentTool {
        SubAgentTool {
            context: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_context(&self, ctx: AgentContext) {
        *crate::core::sync::lock(&self.context) = Some(ctx);
    }

    pub fn board(&self) -> Option<Arc<Mutex<AgentBoard>>> {
        crate::core::sync::lock(&self.context)
            .as_ref()
            .map(|ctx| Arc::clone(&ctx.board))
    }
}

impl crate::agent::tools::Tool for SubAgentTool {
    fn name(&self) -> &str {
        SUBAGENT_TOOL
    }

    fn set_agent_context(&self, ctx: AgentContext) {
        self.set_context(ctx);
    }

    fn agent_board(&self) -> Option<Arc<Mutex<AgentBoard>>> {
        self.board()
    }

    fn tier(&self) -> Tier {
        Tier::Exec
    }

    fn description(&self) -> &str {
        "Delegate well-scoped subtasks to child agents that work in independent contexts. \
         Simple tasks should be done directly instead of delegating. Each task gets its own \
         context window and the built-in tools (read/write/edit/bash); results come back as a \
         per-task summary. Tasks run in parallel up to the concurrency limit, serially when \
         `depends_on` names a task or when write scopes overlap. Child agents cannot spawn \
         further agents unless nesting is enabled in config."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "description": "Subtasks to run; each is an independent child agent",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string", "description": "Task id (defaults to its 1-based index); referenced by depends_on"},
                            "name": {"type": "string", "description": "Short display name shown in the agent status rows"},
                            "task": {"type": "string", "description": "Clear, self-contained task description and expected result"},
                            "agent": {"type": "string", "description": "Agent type: general, worker, scout, reviewer, planner, tester (model per type from agent.subagents.models)"},
                            "model": {"type": "string", "description": "Optional explicit provider/model override"},
                            "depends_on": {"type": "array", "items": {"type": "string"}, "description": "Ids of subtasks that must finish first"},
                            "timeout_secs": {"type": "integer", "description": "Per-task timeout in seconds"},
                            "retries": {"type": "integer", "description": "Retries after a failure (default 0)"},
                            "write_scope": {"type": "array", "items": {"type": "string"}, "description": "Files or directories this task may modify; overlapping parallel tasks are serialized"},
                            "worktree": {"type": "boolean", "description": "Run in an isolated git worktree branch instead of the shared workspace"}
                        },
                        "required": ["task"]
                    }
                },
                "max_concurrency": {"type": "integer", "description": "Concurrent sub-agent limit for this batch (capped by agent.subagents.max_concurrency)"},
                "token_budget": {"type": "integer", "description": "Total token budget for this batch; tasks not yet started when it is exhausted are skipped"}
            },
            "required": ["tasks"]
        })
    }

    fn preview(&self, args: &Value) -> String {
        match parse_tasks(args) {
            Ok(tasks) => {
                if tasks.len() == 1 {
                    format!(
                        "{} · {}",
                        tasks[0].name,
                        crate::agent::tools::short(&tasks[0].goal)
                    )
                } else {
                    format!(
                        "{} 个子任务: {}",
                        tasks.len(),
                        tasks
                            .iter()
                            .map(|t| t.name.clone())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            }
            Err(_) => SUBAGENT_TOOL.to_string(),
        }
    }

    fn execute(
        &self,
        args: &Value,
        cwd: &std::path::Path,
        log: &mut dyn FnMut(ToolProgress),
    ) -> crate::agent::tools::ToolOutput {
        let Some(ctx) = crate::core::sync::lock(&self.context).clone() else {
            return crate::agent::tools::ToolOutput::err(
                "subagents runtime is not configured in this session",
            );
        };
        // The optional extensions/subagent plugin marks its child processes
        // with YAK_SUBAGENT_DEPTH and relies on that to forbid recursion. Do
        // not let a plugin child bypass its own guard through the in-process
        // coordinator unless nesting was explicitly enabled here.
        if std::env::var_os("YAK_SUBAGENT_DEPTH").is_some() && !ctx.config.allow_nesting {
            return crate::agent::tools::ToolOutput::err(
                "nested subagents are disabled (YAK_SUBAGENT_DEPTH set); finish this subtask directly",
            );
        }
        let tasks = match parse_tasks(args) {
            Ok(tasks) => tasks,
            Err(e) => return crate::agent::tools::ToolOutput::err(e),
        };
        run_batch(ctx, tasks, args, cwd, log)
    }
}

/// Progress reports from a worker thread back to the scheduler (which owns the
/// terminal `log` callback).
enum ChildMsg {
    Phase {
        id: String,
        text: String,
    },
    /// Incremental provider-reported input+output tokens from one child, so
    /// the scheduler's live batch budget and `/agents` totals include in-flight
    /// work instead of only completed tasks.
    Usage {
        id: String,
        tokens: u64,
    },
    Result {
        id: String,
        outcome: ChildOutcome,
    },
}

struct ChildOutcome {
    status: TaskStatus,
    summary: String,
    error: Option<String>,
    tokens: u64,
    elapsed_ms: u64,
}

/// Apply one worker attempt's outcome to its task record. The scheduler has
/// already consumed the attempt's usage and timing before calling this.
fn apply_record_outcome(
    record: &mut AgentTaskRecord,
    outcome: &ChildOutcome,
    can_retry: bool,
    interrupted: bool,
    cancel_intent: Option<(TaskStatus, String)>,
) {
    if record.status.is_terminal() {
        // A result that arrives after the record already settled is stale:
        // keep its status and summary.
        return;
    }
    if record.status == TaskStatus::Cancelling {
        // The worker confirmed it exited. A genuinely completed outcome wins
        // over the pending cancel decision; otherwise report why it stopped.
        if outcome.status.is_success() {
            record.status = TaskStatus::Done;
            record.result_summary = outcome.summary.clone();
            record.error = None;
        } else if let Some((status, error)) = cancel_intent {
            record.status = status;
            record.result_summary = outcome.summary.clone();
            record.error = Some(error);
        } else {
            record.status = outcome.status.clone();
            record.result_summary = outcome.summary.clone();
            record.error = outcome.error.clone();
        }
        return;
    }
    if !outcome.status.is_success()
        && !matches!(outcome.status, TaskStatus::Cancelled | TaskStatus::Timeout)
        && can_retry
    {
        if interrupted {
            // A retry must never start after cancellation.
            record.status = TaskStatus::Cancelled;
            record.result_summary = outcome.summary.clone();
            record.error = Some("用户中断，已取消".to_string());
        } else {
            // bounded retry: go back to pending, the scheduler re-runs it on
            // the next pass
            record.status = TaskStatus::Pending;
            record.error = None;
        }
    } else if outcome.status.is_success() {
        record.status = TaskStatus::Done;
        record.result_summary = outcome.summary.clone();
        record.error = None;
    } else {
        record.status = outcome.status.clone();
        record.result_summary = outcome.summary.clone();
        record.error = outcome.error.clone();
    }
}

struct Running {
    token: Arc<AtomicBool>,
    /// this child's own HTTP agent: shutdown() closes its sockets so a
    /// blocked connect/read returns at once when the task is cancelled
    agent: ureq::Agent,
    started: std::time::Instant,
    /// Set by the worker immediately before it sends its result. A completed
    /// result that is still waiting in the channel must not be overwritten by
    /// a timeout or cancellation decision taken in the same scheduler pass.
    completed: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Running {
    /// Stop the child: flip its cooperative cancel token (checked between
    /// rounds and by shell execution) and shut down its HTTP sockets.
    fn cancel(&self) {
        self.token.store(true, Ordering::Relaxed);
        self.agent.clone().shutdown();
    }
}

/// Execute one batch of subtasks: schedule, run, aggregate.
fn run_batch(
    ctx: AgentContext,
    tasks: Vec<SubTask>,
    args: &Value,
    cwd: &std::path::Path,
    log: &mut dyn FnMut(ToolProgress),
) -> crate::agent::tools::ToolOutput {
    let concurrency = args
        .get("max_concurrency")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, ctx.config.max_concurrency.max(1)))
        .unwrap_or(ctx.config.max_concurrency.max(1));
    let budget = args
        .get("token_budget")
        .and_then(|v| v.as_u64())
        .or(ctx.config.token_budget);
    let (tx, rx) = std::sync::mpsc::channel::<ChildMsg>();

    let mut records: Vec<AgentTaskRecord> = tasks
        .iter()
        .map(|task| AgentTaskRecord {
            id: task.id.clone(),
            name: task.name.clone(),
            agent: task.agent.clone(),
            goal: task.goal.clone(),
            model: task
                .model
                .clone()
                .or_else(|| ctx.config.models.get(&task.agent).cloned())
                .or_else(|| ctx.model.as_ref().map(|m| m.qualified_id())),
            status: TaskStatus::Pending,
            attempts: 0,
            started_at: None,
            elapsed_ms: 0,
            tokens: 0,
            result_summary: String::new(),
            error: None,
            write_scope: task.write_scope.clone(),
        })
        .collect();
    // lane names for the terminal status rows (`Agent 1`, `Agent 2`, ...)
    let lanes: HashMap<String, String> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), format!("Agent {}", i + 1)))
        .collect();
    let lane = |id: &str| {
        lanes
            .get(id)
            .cloned()
            .unwrap_or_else(|| "Agent".to_string())
    };
    let batch_id = crate::core::db::ulid();
    let claim_id = |id: &str| format!("agent-{batch_id}-{id}");

    let mut running: HashMap<String, Running> = HashMap::new();
    let mut spent_tokens: u64 = 0;
    // per-attempt tokens already reported through `ChildMsg::Usage`, used to
    // reconcile the final result without double counting retries
    let mut attempt_tokens: HashMap<String, u64> = HashMap::new();
    // hard token allowance reserved for each running attempt when a batch
    // budget is set; unused allowance is released when the attempt ends
    let mut attempt_caps: HashMap<String, u64> = HashMap::new();
    // Why a task entered `Cancelling` and the terminal status/message to report
    // once its worker confirms it stopped. Kept after a grace-period detach so
    // a late result can still settle the record if the batch is still alive.
    let mut cancel_intent: HashMap<String, (TaskStatus, String)> = HashMap::new();
    let mut reap_at: HashMap<String, std::time::Instant> = HashMap::new();
    let mut interrupted = false;
    let mut dirty = false;
    persist_board(&ctx, &records);

    loop {
        // drain worker messages
        loop {
            match rx.try_recv() {
                Ok(ChildMsg::Phase { id, text }) => {
                    let name = records
                        .iter()
                        .find(|r| r.id == id)
                        .map(|r| r.name.clone())
                        .unwrap_or_default();
                    log(ToolProgress::Lane {
                        lane: lane(&id),
                        text: format!("{text} · {name}"),
                    });
                }
                Ok(ChildMsg::Usage { id, tokens }) => {
                    if tokens > 0 {
                        spent_tokens = spent_tokens.saturating_add(tokens);
                        let slot = attempt_tokens.entry(id.clone()).or_insert(0);
                        *slot = slot.saturating_add(tokens);
                        if let Some(record) = records.iter_mut().find(|r| r.id == id) {
                            record.tokens = record.tokens.saturating_add(tokens);
                        }
                        dirty = true;
                    }
                }
                Ok(ChildMsg::Result { id, outcome }) => {
                    dirty = true;
                    if let Some(run) = running.remove(&id)
                        && let Some(handle) = run.handle
                    {
                        let _ = handle.join();
                    }
                    // File claims are owned by the worker's `ClaimGuard` and
                    // are released only when its thread actually exits; the
                    // scheduler must not release a detached worker's claims.
                    let reported = attempt_tokens.remove(&id).unwrap_or(0);
                    attempt_caps.remove(&id);
                    reap_at.remove(&id);
                    // `outcome.tokens` is the attempt's full total; what the
                    // live Usage messages already added is not counted twice
                    let extra = outcome.tokens.saturating_sub(reported);
                    spent_tokens = spent_tokens.saturating_add(extra);
                    let task = tasks.iter().find(|t| t.id == id);
                    if let Some(record) = records.iter_mut().find(|r| r.id == id) {
                        record.tokens = record.tokens.saturating_add(extra);
                        record.elapsed_ms = outcome.elapsed_ms;
                        let can_retry = task.is_some_and(|t| record.attempts <= t.retries);
                        let intent = if record.status == TaskStatus::Cancelling {
                            cancel_intent.remove(&id)
                        } else {
                            None
                        };
                        apply_record_outcome(
                            record,
                            &outcome,
                            can_retry,
                            interrupted || crate::core::http::interrupted(),
                            intent,
                        );
                    }
                    log(ToolProgress::Lane {
                        lane: lane(&id),
                        text: format!(
                            "{} · {}",
                            records
                                .iter()
                                .find(|r| r.id == id)
                                .map(|r| r.status.as_str())
                                .unwrap_or("done"),
                            records
                                .iter()
                                .find(|r| r.id == id)
                                .map(|r| r.name.clone())
                                .unwrap_or_default()
                        ),
                    });
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        // global interrupt cancels everything pending
        if crate::core::http::interrupted() && !interrupted {
            interrupted = true;
            let now = std::time::Instant::now();
            for record in records.iter_mut() {
                if record.status == TaskStatus::Pending {
                    record.status = TaskStatus::Cancelled;
                    record.error = Some("用户中断，已取消".to_string());
                    dirty = true;
                } else if record.status == TaskStatus::Running {
                    let Some(run) = running.get(&record.id) else {
                        continue;
                    };
                    if run.completed.load(Ordering::Acquire) {
                        // The worker already sent its result; let the drain at
                        // the top of the next pass settle it truthfully.
                        continue;
                    }
                    run.cancel();
                    record.elapsed_ms = now.duration_since(run.started).as_millis() as u64;
                    record.status = TaskStatus::Cancelling;
                    record.error = Some("用户中断，正在停止子 Agent 并清理…".to_string());
                    cancel_intent.insert(
                        record.id.clone(),
                        (TaskStatus::Cancelled, "用户中断，已取消".to_string()),
                    );
                    reap_at.insert(record.id.clone(), now + std::time::Duration::from_secs(3));
                    dirty = true;
                }
            }
        }
        // timeouts
        let now = std::time::Instant::now();
        for record in records.iter_mut() {
            if record.status != TaskStatus::Running {
                continue;
            }
            let Some(run) = running.get(&record.id) else {
                continue;
            };
            let limit = tasks
                .iter()
                .find(|t| t.id == record.id)
                .and_then(|t| t.timeout_secs)
                .or(ctx.config.timeout_secs);
            if let Some(limit) = limit
                && now.duration_since(run.started).as_secs() >= limit
                && !run.completed.load(Ordering::Acquire)
            {
                run.cancel();
                record.status = TaskStatus::Cancelling;
                record.error = Some(format!("超过 {limit}s 超时，正在停止子 Agent 并清理…"));
                record.elapsed_ms = now.duration_since(run.started).as_millis() as u64;
                // Release this attempt's reserved budget; the worker is being
                // stopped and a stuck one must not hold the batch forever.
                attempt_caps.remove(&record.id);
                cancel_intent.insert(
                    record.id.clone(),
                    (TaskStatus::Timeout, format!("超过 {limit}s 超时，已取消")),
                );
                reap_at.insert(record.id.clone(), now + std::time::Duration::from_secs(3));
                dirty = true;
            }
        }
        // a worker that exited without sending a result panicked: do not
        // let its task stay "running" forever
        let crashed: Vec<String> = running
            .iter()
            .filter(|(id, run)| {
                !run.completed.load(Ordering::Acquire)
                    && run.handle.as_ref().is_some_and(|h| h.is_finished())
                    && records.iter().any(|r| &r.id == *id)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in crashed {
            if let Some(mut run) = running.remove(&id)
                && let Some(handle) = run.handle.take()
            {
                let _ = handle.join();
            }
            attempt_caps.remove(&id);
            reap_at.remove(&id);
            if let Some(record) = records.iter_mut().find(|r| r.id == id) {
                if record.status == TaskStatus::Running {
                    record.status = TaskStatus::Failed;
                    record.error = Some("子 Agent 线程异常结束".to_string());
                } else if record.status == TaskStatus::Cancelling {
                    if let Some((status, message)) = cancel_intent.remove(&id) {
                        record.status = status;
                        record.error = Some(format!("{message}（清理期间线程异常结束）"));
                    } else {
                        record.status = TaskStatus::Failed;
                        record.error = Some("子 Agent 线程在清理期间异常结束".to_string());
                    }
                }
            }
            dirty = true;
        }
        // Timeout/cancel starts a 3s grace. If the worker still has not exited,
        // detach it instead of letting one unresponsive thread hold the batch
        // forever, but keep the record visibly in `Cancelling` (never claim it
        // stopped) and keep its file claims fenced until the thread exits.
        let now = std::time::Instant::now();
        let expired: Vec<String> = reap_at
            .iter()
            .filter(|(id, at)| now >= **at && running.contains_key(*id))
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            let Some(run) = running.get(&id) else {
                reap_at.remove(&id);
                continue;
            };
            if run.completed.load(Ordering::Acquire)
                || run.handle.as_ref().is_some_and(|h| h.is_finished())
            {
                // The result is already in the channel (or the thread ended
                // without one and the crash check above handles it next pass).
                continue;
            }
            reap_at.remove(&id);
            let Some(run) = running.remove(&id) else {
                continue;
            };
            // Dropping the JoinHandle detaches the still-running worker. Its
            // `ClaimGuard` stays alive with the thread and releases its file
            // claims only when the thread actually exits.
            drop(run.handle);
            attempt_caps.remove(&id);
            if let Some(record) = records.iter_mut().find(|r| r.id == id) {
                if record.status == TaskStatus::Running {
                    record.status = TaskStatus::Cancelling;
                    cancel_intent.entry(id.clone()).or_insert_with(|| {
                        (
                            TaskStatus::Cancelled,
                            "子 Agent 在宽限期后仍未确认退出".to_string(),
                        )
                    });
                }
                if record.status == TaskStatus::Cancelling {
                    let previous = record
                        .error
                        .take()
                        .unwrap_or_else(|| "任务已取消".to_string());
                    record.error = Some(format!(
                        "{previous}；3s 宽限期结束但子 Agent 线程仍在退出/清理中（已停止等待，\
                         未确认停止），文件占用保留到线程真正退出"
                    ));
                }
            }
            dirty = true;
        }
        // schedule ready tasks
        let ready: Vec<usize> = records
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status == TaskStatus::Pending && !interrupted)
            .map(|(i, _)| i)
            .collect();
        for index in ready {
            // The ready list was computed once above; cancellation can land
            // while earlier tasks in this pass are being prepared. Re-check
            // before every task so a cancelled batch never spawns a new
            // attempt. The next scheduler pass takes the global-cancel branch.
            if interrupted || crate::core::http::interrupted() {
                break;
            }
            let task = tasks[index].clone();
            // dependency gating
            let mut waiting = false;
            let mut blocked: Option<String> = None;
            for dep in &task.depends_on {
                match records
                    .iter()
                    .find(|r| &r.id == dep)
                    .map(|r| r.status.clone())
                {
                    Some(TaskStatus::Done) => {}
                    Some(status) if status.is_terminal() => {
                        blocked = Some(format!("依赖子任务 {dep} 未成功（{}）", status.as_str()));
                        break;
                    }
                    _ => {
                        waiting = true;
                        break;
                    }
                }
            }
            if let Some(reason) = blocked {
                records[index].status = TaskStatus::Skipped;
                records[index].error = Some(reason);
                dirty = true;
                continue;
            }
            if waiting {
                continue;
            }
            if running.len() >= concurrency {
                continue;
            }
            if let Some(limit) = budget
                && spent_tokens >= limit
            {
                records[index].status = TaskStatus::Skipped;
                records[index].error = Some(format!(
                    "Token 预算已用尽（{spent_tokens}/{limit}），未开始执行"
                ));
                dirty = true;
                continue;
            }
            // Reserve a fair share of the still-uncommitted batch budget for
            // this task. In-flight attempts hold their unused allowance until
            // they finish, so three children can never each spend the whole
            // budget; when one ends early the next task receives the freed
            // share.
            let mut child_max: Option<u64> = ctx.max_tokens;
            if let Some(limit) = budget {
                let reserved: u64 = attempt_caps
                    .iter()
                    .map(|(id, cap)| {
                        cap.saturating_sub(attempt_tokens.get(id).copied().unwrap_or(0))
                    })
                    .sum();
                let available = limit.saturating_sub(spent_tokens).saturating_sub(reserved);
                let slots = concurrency.saturating_sub(running.len()).max(1) as u64;
                let share = available / slots;
                if share == 0 {
                    // All budget is currently reserved by in-flight work;
                    // wait for a completion to release its unused share.
                    continue;
                }
                child_max = Some(child_max.map_or(share, |cap| cap.min(share)));
            }
            // write scope overlap with a running task: wait for it to finish
            let normalized_task_scope = normalized_scope(cwd, &task.write_scope);
            let blocked_by_scope = running.keys().any(|running_id| {
                records
                    .iter()
                    .find(|r| &r.id == running_id)
                    .is_some_and(|other| {
                        scopes_overlap(
                            &normalized_task_scope,
                            &normalized_scope(cwd, &other.write_scope),
                        )
                    })
            });
            if blocked_by_scope {
                continue;
            }
            // Last check immediately before marking the task running/spawning;
            // the thread body also checks its token before doing any work.
            if interrupted || crate::core::http::interrupted() {
                break;
            }
            // start the task
            records[index].status = TaskStatus::Running;
            records[index].attempts = records[index].attempts.saturating_add(1);
            records[index].started_at = Some(crate::core::db::now_turn_datetime());
            records[index].error = None;
            dirty = true;
            let token = Arc::new(AtomicBool::new(false));
            let child_cancel = Arc::clone(&token);
            let completed = Arc::new(AtomicBool::new(false));
            let completed_for_child = Arc::clone(&completed);
            let child_agent = crate::core::http::owned_agent();
            let agent_for_child = child_agent.clone();
            let task_clone = task.clone();
            let ctx_clone = ctx.clone();
            let tx_clone = tx.clone();
            let id = task.id.clone();
            let scope_id = claim_id(&id);
            let scope_for_child = scope_id.clone();
            let cwd_owned = cwd.to_path_buf();
            let observer = crate::agent::perf::observe().map(|task| task.child(false));
            let handle = std::thread::Builder::new()
                .name(format!("yak-agent-{id}"))
                .spawn(move || {
                    let _scope = crate::agent::perf::attach(observer);
                    let mut span =
                        crate::agent::perf::span(crate::agent::perf::Phase::Other, "子 Agent");
                    let outcome = run_one(
                        &ctx_clone,
                        &task_clone,
                        &cwd_owned,
                        &tx_clone,
                        child_max,
                        &scope_for_child,
                        &child_cancel,
                        &agent_for_child,
                    );
                    if let Some(span) = span.as_mut() {
                        span.error(outcome.status != TaskStatus::Done);
                    }
                    // Mark completion before sending: a timeout/cancel that
                    // observes this must leave the queued result for the
                    // scheduler's drain to settle normally.
                    completed_for_child.store(true, Ordering::Release);
                    let _ = tx_clone.send(ChildMsg::Result { id, outcome });
                });
            match handle {
                Ok(handle) => {
                    if let Some(cap) = child_max {
                        attempt_caps.insert(task.id.clone(), cap);
                    }
                    running.insert(
                        task.id.clone(),
                        Running {
                            token,
                            agent: child_agent,
                            started: std::time::Instant::now(),
                            completed,
                            handle: Some(handle),
                        },
                    );
                    log(ToolProgress::Lane {
                        lane: lane(&task.id),
                        text: format!("开始执行 · {}", task.name),
                    });
                }
                Err(e) => {
                    records[index].status = TaskStatus::Failed;
                    records[index].error = Some(format!("无法启动子 Agent 线程: {e}"));
                    dirty = true;
                }
            }
        }
        if dirty {
            persist_board(&ctx, &records);
            dirty = false;
        }
        if running.is_empty() && records.iter().all(|r| r.status.is_terminal()) {
            break;
        }
        if running.is_empty() {
            // nothing running and nothing startable: remaining pending tasks
            // can never run (an earlier dependency failed or was skipped)
            let mut changed = false;
            for record in records.iter_mut() {
                if record.status == TaskStatus::Pending {
                    record.status = TaskStatus::Skipped;
                    record.error = Some("依赖的子任务未成功，已跳过".to_string());
                    changed = true;
                }
            }
            if changed {
                persist_board(&ctx, &records);
                dirty = false;
                continue;
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    // Defensive final sweep: normally the loop only exits after `running` is
    // empty. If anything is still here, give it the same bounded grace, but
    // never pretend it stopped: keep it `Cancelling` and leave its file claims
    // to its own `ClaimGuard` (released only when the thread really exits).
    for run in running.values() {
        run.cancel();
    }
    for (id, run) in running.iter_mut() {
        if let Some(handle) = run.handle.take() {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !handle.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if handle.is_finished() {
                let _ = handle.join();
            } else {
                // Dropping the handle detaches the still-running thread; its
                // claims remain fenced by the worker's own guard.
                drop(handle);
            }
        }
        if let Some(record) = records.iter_mut().find(|r| &r.id == id)
            && !record.status.is_terminal()
        {
            record.status = TaskStatus::Cancelling;
            record.error = Some(
                "批次收尾时子 Agent 线程仍在退出/清理中（已停止等待，未确认停止），\
                 文件占用保留到线程真正退出"
                    .to_string(),
            );
            cancel_intent
                .entry(id.clone())
                .or_insert_with(|| (TaskStatus::Cancelled, "子 Agent 未确认退出".to_string()));
        }
    }
    // persist the board and build the model-visible summary
    persist_board(&ctx, &records);
    let mut out = String::new();
    out.push_str(&format!(
        "子 Agent 执行结果（{} 个任务，并发上限 {concurrency}）:\n",
        records.len()
    ));
    for record in &records {
        out.push_str(&format!(
            "- [{}] {}（{} · {}）状态: {} · 尝试 {} 次 · tokens {} · {:.1}s\n",
            record.id,
            record.name,
            record.agent,
            record.model.as_deref().unwrap_or("-"),
            record.status.as_str(),
            record.attempts,
            record.tokens,
            record.elapsed_ms as f64 / 1000.0
        ));
        if !record.result_summary.is_empty() {
            out.push_str(&indent_block(&record.result_summary, "    结果: "));
        }
        if let Some(error) = &record.error {
            out.push_str(&format!("    错误: {error}\n"));
        }
    }
    let all_ok = records.iter().all(|r| r.status.is_success());
    if all_ok {
        crate::agent::tools::ToolOutput::ok(out)
    } else {
        crate::agent::tools::ToolOutput::err(out)
    }
}

fn normalized_scope(cwd: &std::path::Path, scope: &[String]) -> Vec<String> {
    scope
        .iter()
        .map(|raw| normalize_path(cwd, std::path::Path::new(raw)))
        .collect()
}

fn indent_block(text: &str, prefix: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        if i == 0 {
            out.push_str(&format!("{prefix}{line}\n"));
        } else {
            out.push_str(&format!("             {line}\n"));
        }
    }
    out
}

/// Run one child agent to completion on its own thread. Installs the agent
/// scope (file claims) and the per-thread cancellation token around the
/// child's loop.
#[allow(clippy::too_many_arguments)]
fn run_one(
    ctx: &AgentContext,
    task: &SubTask,
    parent_cwd: &std::path::Path,
    tx: &std::sync::mpsc::Sender<ChildMsg>,
    max_tokens: Option<u64>,
    agent_scope_id: &str,
    cancel: &Arc<AtomicBool>,
    agent: &ureq::Agent,
) -> ChildOutcome {
    let started = std::time::Instant::now();
    let _agent_scope = install_agent_scope(agent_scope_id);
    // Owns this worker's file claims. It drops only when the worker thread
    // returns or unwinds, never when the scheduler stops waiting for it.
    let _claim_guard = ClaimGuard::new(agent_scope_id);
    let _cancel_scope = crate::platform::interrupt::local_scope(Arc::clone(cancel));
    let _http_scope = crate::core::http::cancel_scope_on(Arc::clone(cancel), agent.clone());
    // A task can be cancelled between being marked ready and its worker
    // starting. Do nothing (no model resolution, no worktree) in that case.
    if cancel.load(Ordering::Relaxed) || crate::core::http::interrupted() {
        return ChildOutcome {
            status: TaskStatus::Cancelled,
            summary: String::new(),
            error: Some("任务在开始前已取消".to_string()),
            tokens: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
        };
    }

    // model: explicit > per-agent-type config > inherited main model
    let configured = task
        .model
        .clone()
        .or_else(|| ctx.config.models.get(&task.agent).cloned());
    let mut model = match configured {
        Some(query) => {
            if let Some(model) = ctx.resolved_models.get(&query) {
                model.clone()
            } else if ctx
                .model
                .as_ref()
                .is_some_and(|main| main.qualified_id() == query)
            {
                ctx.model.clone().expect("checked above")
            } else {
                match crate::providers::resolve_model_by_id(&query) {
                    Ok(model) => model,
                    Err(e) => {
                        return ChildOutcome {
                            status: TaskStatus::Failed,
                            summary: String::new(),
                            error: Some(format!("无法解析子 Agent 模型 '{query}': {e}")),
                            tokens: 0,
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        };
                    }
                }
            }
        }
        None => match ctx.model.clone() {
            Some(model) => model,
            None => {
                return ChildOutcome {
                    status: TaskStatus::Failed,
                    summary: String::new(),
                    error: Some("主会话尚未配置模型，子 Agent 无法运行".to_string()),
                    tokens: 0,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                };
            }
        },
    };
    if model.context_window.is_none() {
        model.context_window = ctx.context_window;
    }

    // working directory: an isolated worktree when requested, else cwd
    let mut cwd = parent_cwd.to_path_buf();
    let mut worktree_summary = String::new();
    let mut worktree: Option<(PathBuf, String)> = None;
    if task.worktree {
        match create_worktree(parent_cwd, &task.id) {
            Ok((path, branch)) => {
                cwd = path.clone();
                worktree_summary = format!("\n独立 Git 工作区分支: {branch}");
                worktree = Some((path, branch));
            }
            Err(e) => {
                return ChildOutcome {
                    status: TaskStatus::Failed,
                    summary: String::new(),
                    error: Some(format!("无法创建独立 Git 工作区: {e}")),
                    tokens: 0,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                };
            }
        }
    }

    // A child never exceeds its parent's permission ceiling: `readonly` stays
    // read-only, and `confirm` stays `confirm`. Children have no interactive
    // approval surface, so any confirmation-gated call is denied rather than
    // silently auto-approved (which would be a privilege escalation).
    let permission = ctx.permission;

    // tools: built-ins only; nesting is opt-in and depth-bounded
    let mut tools: Vec<Box<dyn crate::agent::tools::Tool>> = crate::agent::tools::builtin_tools();
    if ctx.config.allow_nesting && ctx.depth < 1 {
        let nested = SubAgentTool::new();
        let mut nested_ctx = ctx.clone();
        nested_ctx.depth = ctx.depth + 1;
        nested_ctx.cwd = cwd.clone();
        nested_ctx.permission = permission;
        nested_ctx.model = Some(model.clone());
        nested.set_context(nested_ctx);
        tools.push(Box::new(nested));
    }

    // system prompt: the session's own base plus the sub-agent role note
    let system = format!(
        "{}{}\n\n## 子 Agent 职责\n你是主 Agent 调度的子 Agent（类型: {}）。只完成分配给你的子任务，\
         不要扩大任务范围；完成后用简洁的结构化摘要汇报结果、修改的文件（如有）和未解决的问题。\n{}",
        ctx.system.as_deref().unwrap_or(""),
        if ctx.system.is_some() { "\n" } else { "" },
        task.agent,
        if task.worktree {
            "你的工作目录是一个独立的 Git 工作区（worktree），可以直接修改并提交；主 Agent 负责合并与最终验证。\n"
        } else {
            ""
        }
    );
    let cache_key = format!("subagent-{}", task.id);
    let child_compact = ctx.compact.clone();
    let opts = AgentOptions {
        system: Some(&system),
        cwd: cwd.clone(),
        max_request_bytes: ctx.max_request_bytes,
        max_rounds: ctx.max_rounds,
        max_tokens,
        stream: ctx.stream,
        compact: Some(child_compact),
        reasoning: ctx.thinking.clone(),
        hooks: empty_hooks(),
        cache_key: Some(&cache_key),
        cache_anchor: None,
        cache_ttl: ctx.cache_ttl,
        permission,
    };

    let hooks = empty_hooks();
    let tx_phase = tx.clone();
    let task_id = task.id.clone();
    let qualified_model = model.qualified_id();
    let usage_pricing = crate::agent::usage::pricing_for_model(
        &crate::core::config::read_root_or_die(),
        &qualified_model,
    );
    let usage_board = Arc::clone(&ctx.board);
    let usage_scope = crate::agent::usage::RequestScope {
        batch_id: agent_scope_id
            .strip_prefix("agent-")
            .and_then(|rest| rest.get(..26))
            .map(str::to_string),
        task_id: Some(task.id.clone()),
        agent: Some(task.agent.clone()),
        label: Some(task.name.clone()),
    };
    // Sum every model request this child is billed for (completed rounds,
    // failed-round usage and summarizer folds), mirroring the session's
    // accounting, instead of trusting `AgentOutcome.usage` (last round only).
    let child_usage = std::cell::Cell::new(crate::core::http::Usage::default());
    let last_child_usage = std::cell::Cell::new(None::<crate::core::http::Usage>);
    let reported_tokens = std::cell::Cell::new(0u64);
    let mut on_update = |update: AgentUpdate| {
        let reported = match &update {
            AgentUpdate::TurnEnd { usage: Some(usage) }
            | AgentUpdate::Compacted {
                usage: Some(usage), ..
            } => Some(*usage),
            _ => None,
        };
        if let Some(usage) = reported {
            let mut total = child_usage.get();
            total.add(usage);
            child_usage.set(total);
            last_child_usage.set(Some(usage));
            let record = crate::agent::usage::RequestRecord::from_usage(
                Some(usage),
                0,
                Some(&qualified_model),
                usage_pricing.as_ref(),
                crate::agent::usage::RequestOutcome::Completed,
            )
            .with_scope(usage_scope.clone());
            crate::core::sync::lock(&usage_board)
                .usage_records
                .push(record);
            let tokens = total.input.saturating_add(total.output);
            let delta = tokens.saturating_sub(reported_tokens.replace(tokens));
            if delta > 0 {
                let _ = tx_phase.send(ChildMsg::Usage {
                    id: task_id.clone(),
                    tokens: delta,
                });
            }
        }
        match update {
            AgentUpdate::ToolStart { name, preview, .. } => {
                let _ = tx_phase.send(ChildMsg::Phase {
                    id: task_id.clone(),
                    text: format!("{name} {}", crate::core::text::truncate_chars(&preview, 40)),
                });
            }
            AgentUpdate::Compacted {
                before_tokens,
                after_tokens,
                ..
            } if before_tokens > 0 => {
                let _ = tx_phase.send(ChildMsg::Phase {
                    id: task_id.clone(),
                    text: format!(
                        "上下文压缩 {} → {}",
                        crate::agent::usage::format_tokens(before_tokens),
                        crate::agent::usage::format_tokens(after_tokens)
                    ),
                });
            }
            _ => {}
        }
    };
    let mut on_round_start = || {};
    let mut on_round_end = |_: &[crate::providers::Msg], _: Option<crate::core::http::Usage>| {};
    let mut on_approval = |_req: crate::agent::ApprovalRequest| ApprovalResponse::Deny;
    let mut steer = |_point: SteerPoint| SteerResult::Empty;
    let result = crate::agent::run_agent(
        RunRequest {
            model: &model,
            tools: &tools,
            prompt: &task.goal,
            attachments: Vec::new(),
            seed: Vec::new(),
            opts: &opts,
        },
        RunCallbacks {
            on_update: &mut on_update,
            on_round_start: &mut on_round_start,
            on_round_end: &mut on_round_end,
            on_approval: &mut on_approval,
            steer: &mut steer,
            take_effort: None,
        },
    );
    let _ = hooks;
    // the child's request agent is per-task: shut its sockets down when the
    // task is over so no idle connection outlives it
    crate::core::http::shutdown_local_agent();
    let elapsed_ms = started.elapsed().as_millis() as u64;

    // A failed round can return usage that was never emitted as TurnEnd; the
    // completed rounds/folds are already in `child_usage`. Add a final sample
    // only when it is not the one just emitted (the max-round failure repeats
    // the last completed round's usage).
    let mut total_usage = child_usage.get();
    let final_extra = match &result {
        Ok(outcome) => outcome
            .usage
            .filter(|usage| Some(*usage) != last_child_usage.get()),
        Err(failure) => failure
            .usage
            .filter(|usage| Some(*usage) != last_child_usage.get()),
    };
    if let Some(usage) = final_extra {
        total_usage.add(usage);
        let interrupted = crate::core::http::interrupted()
            || crate::platform::interrupt::local_cancelled()
            || cancel.load(Ordering::Relaxed);
        let outcome = if interrupted {
            crate::agent::usage::RequestOutcome::Cancelled
        } else if result.is_ok() {
            crate::agent::usage::RequestOutcome::Completed
        } else {
            crate::agent::usage::RequestOutcome::Failed
        };
        let record = crate::agent::usage::RequestRecord::from_usage(
            Some(usage),
            0,
            Some(&qualified_model),
            usage_pricing.as_ref(),
            outcome,
        )
        .with_scope(usage_scope.clone());
        crate::core::sync::lock(&usage_board)
            .usage_records
            .push(record);
    }
    let tokens = total_usage.input.saturating_add(total_usage.output);

    let mut outcome = match result {
        Ok(outcome) => {
            let mut summary = summarize_child_answer(&outcome.final_text);
            summary.push_str(&worktree_summary);
            ChildOutcome {
                status: if outcome.interrupted {
                    TaskStatus::Cancelled
                } else {
                    TaskStatus::Done
                },
                summary,
                error: outcome.interrupted.then(|| "用户中断，已取消".to_string()),
                tokens,
                elapsed_ms,
            }
        }
        Err(failure) => {
            let status = if crate::core::http::interrupted()
                || crate::platform::interrupt::local_cancelled()
            {
                TaskStatus::Cancelled
            } else {
                TaskStatus::Failed
            };
            ChildOutcome {
                status,
                summary: summarize_child_answer(&failure.final_text),
                error: Some(failure.message),
                tokens,
                elapsed_ms,
            }
        }
    };

    if let Some((worktree_path, branch)) = worktree {
        finalize_worktree(
            ctx,
            &worktree_path,
            &branch,
            &outcome.status,
            &mut outcome.summary,
        );
    }
    // Test-only hook modelling a stuck worker that has not exited even after
    // its run returned; used to exercise the scheduler's grace-period detach
    // while the worker still owns its file claims.
    #[cfg(test)]
    test_hooks::wait_if_held(&task.id);
    outcome
}

/// The result the main agent reads is a summary, not the child's full output:
/// keep the head of the child's final answer bounded.
fn summarize_child_answer(text: &str) -> String {
    let limit = 4000usize;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.chars().count() <= limit {
        return trimmed.to_string();
    }
    format!("{}…", trimmed.chars().take(limit).collect::<String>())
}

fn empty_hooks() -> &'static crate::agent::ext::Extensions {
    static EMPTY: std::sync::OnceLock<crate::agent::ext::Extensions> = std::sync::OnceLock::new();
    EMPTY.get_or_init(crate::agent::ext::Extensions::empty)
}

const GIT_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const GIT_WORKTREE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

struct GitOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

impl GitOutput {
    fn detail(&self) -> String {
        let stderr = self.stderr.trim();
        if !stderr.is_empty() {
            stderr.to_string()
        } else {
            self.stdout.trim().to_string()
        }
    }
}

/// Resolve the git executable. Normal installs use PATH; the local test/build
/// environment may only have a portable MinGit under the temp directory, which
/// is accepted as a fallback without mutating the process environment.
fn git_program() -> PathBuf {
    static GIT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    GIT.get_or_init(|| {
        if std::process::Command::new("git")
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            return PathBuf::from("git");
        }
        let mut candidates = Vec::new();
        if let Some(temp) = std::env::var_os("TEMP") {
            candidates.push(
                PathBuf::from(temp)
                    .join("yak-build-tools")
                    .join("MinGit")
                    .join("cmd")
                    .join("git.exe"),
            );
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(local)
                    .join("Temp")
                    .join("yak-build-tools")
                    .join("MinGit")
                    .join("cmd")
                    .join("git.exe"),
            );
        }
        #[cfg(windows)]
        candidates.push(PathBuf::from(r"C:\Program Files\Git\cmd\git.exe"));
        candidates
            .into_iter()
            .find(|path| path.is_file())
            .unwrap_or_else(|| PathBuf::from("git"))
    })
    .clone()
}

/// Run one git command with a hard deadline. Stdout/stderr are drained on
/// reader threads so a large `git status` cannot deadlock on a full pipe while
/// the parent polls for exit.
fn run_git(
    cwd: &std::path::Path,
    args: &[&str],
    timeout: std::time::Duration,
) -> Result<GitOutput, String> {
    use std::io::Read as _;
    let program = git_program();
    let mut child = std::process::Command::new(&program)
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动 git ({}): {e}", program.display()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr {
            let _ = pipe.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_reader.join();
                    let _ = stderr_reader.join();
                    return Err(format!(
                        "git {} 在 {}s 内未完成，已终止",
                        args.join(" "),
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(format!("等待 git 失败: {e}"));
            }
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(GitOutput {
        success: status.success(),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn default_worktrees_root() -> PathBuf {
    crate::core::config::user_dir()
        .join("tmp")
        .join("worktrees")
}

/// Create a detached worktree on a fresh branch for an isolated development
/// subtask. Returns the worktree path and branch name.
fn create_worktree(cwd: &std::path::Path, id: &str) -> Result<(PathBuf, String), String> {
    create_worktree_in(&default_worktrees_root(), cwd, id)
}

/// Same as [`create_worktree`], with the base directory injected so tests can
/// keep every worktree under their own scratch tree instead of the user's
/// `~/.yak/tmp/worktrees`.
fn create_worktree_in(
    root_base: &std::path::Path,
    cwd: &std::path::Path,
    id: &str,
) -> Result<(PathBuf, String), String> {
    let root = root_base.join(format!(
        "{}-{}",
        crate::core::text::truncate_chars(id, 12),
        crate::core::db::ulid()
    ));
    if let Some(parent) = root.parent() {
        crate::core::fsx::create_private_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let branch = format!(
        "yak-agent-{}-{}",
        crate::core::text::truncate_chars(id, 12),
        &crate::core::db::ulid()[..6]
    );
    let root_arg = root.to_string_lossy().into_owned();
    let result = run_git(
        cwd,
        &["worktree", "add", "-b", &branch, &root_arg, "HEAD"],
        GIT_WORKTREE_TIMEOUT,
    )?;
    if !result.success {
        let detail = result.detail();
        return Err(if detail.is_empty() {
            "git worktree add 失败（退出状态非零）".to_string()
        } else {
            format!("git worktree add 失败: {detail}")
        });
    }
    Ok((root, branch))
}

/// Settle an isolated worktree without ever discarding work. A dirty tree
/// (tracked modifications or untracked files), a cancelled/failed task, or a
/// status/remove command that cannot be confirmed keeps the worktree on disk
/// and reports its path, branch and state. Only a confirmed-clean worktree of
/// a completed task is removed, without `--force`; the branch stays in the
/// repository for the main agent to review/merge.
fn finalize_worktree(
    ctx: &AgentContext,
    worktree: &std::path::Path,
    branch: &str,
    task_status: &TaskStatus,
    summary: &mut String,
) {
    let location = format!("  路径: {}\n  分支: {branch}", worktree.display());
    let status = match run_git(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
        GIT_STATUS_TIMEOUT,
    ) {
        Ok(output) if output.success => output.stdout,
        Ok(output) => {
            summary.push_str(&format!(
                "\n独立 Git 工作区状态无法确认，已保留未删除:\n{location}\n  错误: {}\n",
                output.detail()
            ));
            return;
        }
        Err(error) => {
            summary.push_str(&format!(
                "\n独立 Git 工作区状态无法确认，已保留未删除:\n{location}\n  错误: {error}\n"
            ));
            return;
        }
    };
    let dirty = status.trim();
    if !dirty.is_empty() {
        let shown = crate::core::text::truncate_chars(dirty, 4000);
        let listed = shown
            .lines()
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        summary.push_str(&format!(
            "\n独立 Git 工作区有未提交/未跟踪改动或冲突（任务状态: {}），已保留未删除:\n{location}\n  \
             状态（git status --porcelain --untracked-files=all）:\n{listed}\n",
            task_status.as_str()
        ));
        return;
    }
    if !task_status.is_success() {
        summary.push_str(&format!(
            "\n子 Agent 未成功完成（{}），独立 Git 工作区已保留未删除:\n{location}\n",
            task_status.as_str()
        ));
        return;
    }
    let worktree_arg = worktree.to_string_lossy().into_owned();
    match run_git(
        &ctx.cwd,
        &["worktree", "remove", &worktree_arg],
        GIT_WORKTREE_TIMEOUT,
    ) {
        Ok(output) if output.success => summary.push_str(&format!(
            "\n独立 Git 工作区干净，已移除工作树目录（分支 {branch} 保留，提交历史仍在）\n"
        )),
        Ok(output) => summary.push_str(&format!(
            "\n独立 Git 工作区干净但移除失败，已保留未删除:\n{location}\n  错误: {}\n",
            output.detail()
        )),
        Err(error) => summary.push_str(&format!(
            "\n独立 Git 工作区干净但移除失败，已保留未删除:\n{location}\n  错误: {error}\n"
        )),
    }
}

#[cfg(test)]
mod test_hooks {
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    pub(super) type Gate = Arc<(Mutex<bool>, Condvar)>;

    static EXIT_HOLDS: OnceLock<Mutex<Vec<(String, Gate)>>> = OnceLock::new();

    fn holds() -> &'static Mutex<Vec<(String, Gate)>> {
        EXIT_HOLDS.get_or_init(|| Mutex::new(Vec::new()))
    }

    /// Make the next worker with `task_id` block right before returning from
    /// `run_one` until the returned gate is released.
    pub(super) fn hold_worker_exit(task_id: &str) -> Gate {
        let gate: Gate = Arc::new((Mutex::new(false), Condvar::new()));
        let mut held = holds().lock().unwrap_or_else(|e| e.into_inner());
        held.push((task_id.to_string(), Arc::clone(&gate)));
        gate
    }

    pub(super) fn wait_if_held(task_id: &str) {
        let gate = {
            let mut held = holds().lock().unwrap_or_else(|e| e.into_inner());
            held.iter()
                .position(|(id, _)| id == task_id)
                .map(|position| held.remove(position).1)
        };
        let Some(gate) = gate else {
            return;
        };
        let (lock, wake) = &*gate;
        let mut released = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*released {
            released = wake.wait(released).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(super) fn release_worker_exit(gate: &Gate) {
        let (lock, wake) = &**gate;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_batches_and_defaults_ids_and_names() {
        let tasks = parse_tasks(&json!({"tasks": [
            {"task": "分析 src/agent 模块结构"},
            {"id": "t2", "name": "回归测试", "task": "运行 cargo test", "depends_on": ["1"]}
        ]}))
        .unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].id, "1");
        assert_eq!(tasks[1].id, "t2");
        assert_eq!(tasks[1].depends_on, vec!["1"]);
        assert_eq!(tasks[1].agent, "general");
    }

    #[test]
    fn accepts_single_task_and_rejects_bad_graphs() {
        let single = parse_tasks(&json!({"task": "do one thing"})).unwrap();
        assert_eq!(single.len(), 1);
        assert!(parse_tasks(&json!({"tasks": []})).is_err());
        assert!(
            parse_tasks(&json!({"tasks": [
                {"id": "a", "task": "x", "depends_on": ["b"]},
                {"id": "b", "task": "y", "depends_on": ["a"]}
            ]}))
            .is_err()
        );
        assert!(
            parse_tasks(&json!({"tasks": [{"id": "a", "task": "x", "depends_on": ["zz"]}]}))
                .is_err()
        );
    }

    #[test]
    fn overlapping_write_scopes_are_detected() {
        assert!(scopes_overlap(&["src/a.rs".into()], &["src/a.rs".into()]));
        assert!(scopes_overlap(&["src/".into()], &["src/a.rs".into()]));
        assert!(!scopes_overlap(&["src/a.rs".into()], &["src/b.rs".into()]));
        assert!(!scopes_overlap(&[], &["src/a.rs".into()]));
    }

    #[test]
    fn subagent_config_parses_and_rejects_bad_values() {
        let cfg = SubAgentConfig::from_root(&json!({
            "agent": {"subagents": {
                "max_concurrency": 5,
                "allow_nesting": true,
                "models": {"worker": "prov/coder", "reviewer": "prov/reasoner"},
                "token_budget": 100000,
                "timeout_secs": 300
            }}
        }))
        .unwrap();
        assert_eq!(cfg.max_concurrency, 5);
        assert!(cfg.allow_nesting);
        assert_eq!(
            cfg.models.get("worker").map(String::as_str),
            Some("prov/coder")
        );
        assert_eq!(cfg.token_budget, Some(100_000));
        assert_eq!(cfg.timeout_secs, Some(300));
        assert!(
            SubAgentConfig::from_root(&json!({"agent": {"subagents": {"max_concurrency": 0}}}))
                .is_err()
        );
    }

    #[test]
    fn board_round_trips_through_the_private_file() {
        let key = format!("test-{}", crate::core::db::ulid());
        let mut board = AgentBoard {
            thread: Some(key.clone()),
            ..Default::default()
        };
        board.set_tasks(vec![AgentTaskRecord {
            id: "1".into(),
            name: "分析".into(),
            agent: "scout".into(),
            goal: "查看代码结构".into(),
            model: Some("prov/m".into()),
            status: TaskStatus::Done,
            attempts: 1,
            started_at: None,
            elapsed_ms: 1200,
            tokens: 321,
            result_summary: "结构摘要".into(),
            error: None,
            write_scope: Vec::new(),
        }]);
        save_board(&key, &board);
        let loaded = load_board(&key).unwrap();
        assert_eq!(loaded.tasks.len(), 1);
        assert_eq!(loaded.tasks[0].status, TaskStatus::Done);
        assert_eq!(loaded.tasks[0].tokens, 321);
        let _ = std::fs::remove_file(board_path(&key));
    }

    // ---- orchestration tests against a local mock model server ----

    struct MockServer {
        port: u16,
        stop: Arc<AtomicBool>,
        /// (tag, start, end) for every completed request, in completion order
        log: Arc<Mutex<Vec<(String, std::time::Instant, std::time::Instant)>>>,
        /// how many times each tag was requested
        counts: Arc<Mutex<HashMap<String, u32>>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl MockServer {
        fn start() -> MockServer {
            use std::io::{Read as _, Write as _};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let log: Arc<Mutex<Vec<(String, std::time::Instant, std::time::Instant)>>> =
                Arc::new(Mutex::new(Vec::new()));
            let counts: Arc<Mutex<HashMap<String, u32>>> = Arc::new(Mutex::new(HashMap::new()));
            let stop2 = Arc::clone(&stop);
            let log2 = Arc::clone(&log);
            let counts2 = Arc::clone(&counts);
            let thread = std::thread::spawn(move || {
                while !stop2.load(Ordering::Relaxed) {
                    let (mut stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(3));
                            continue;
                        }
                        Err(_) => break,
                    };
                    // Windows accepted sockets can inherit the listener's
                    // non-blocking mode; the handler below must block on
                    // read until the request body has arrived.
                    stream.set_nonblocking(false).unwrap();
                    let log = Arc::clone(&log2);
                    let counts = Arc::clone(&counts2);
                    std::thread::spawn(move || {
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                        let mut raw = Vec::new();
                        let mut buf = [0u8; 4096];
                        let body = loop {
                            let n = stream.read(&mut buf).unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            raw.extend_from_slice(&buf[..n]);
                            if let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                                let head = String::from_utf8_lossy(&raw[..head_end]).to_lowercase();
                                let len: usize = head
                                    .lines()
                                    .find_map(|l| l.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse().ok())
                                    .unwrap_or(0);
                                if raw.len() >= head_end + 4 + len {
                                    break String::from_utf8_lossy(
                                        &raw[head_end + 4..head_end + 4 + len],
                                    )
                                    .into_owned();
                                }
                            }
                        };
                        let parsed: Value = serde_json::from_str(&body).unwrap_or_default();
                        let messages = parsed["messages"].as_array().cloned().unwrap_or_default();
                        let last_user = messages
                            .iter()
                            .rev()
                            .find(|m| m["role"].as_str() == Some("user"))
                            .and_then(|m| m["content"].as_str())
                            .unwrap_or_default()
                            .to_string();
                        let has_tool_result =
                            messages.iter().any(|m| m["role"].as_str() == Some("tool"));
                        let tag = last_user
                            .split_whitespace()
                            .next()
                            .unwrap_or("?")
                            .trim_start_matches("TAG:")
                            .to_string();
                        let started = std::time::Instant::now();
                        let attempt = {
                            let mut counts = crate::core::sync::lock(&counts);
                            let slot = counts.entry(tag.clone()).or_insert(0);
                            *slot += 1;
                            *slot
                        };
                        // behavioural knobs encoded in the task text
                        if last_user.contains("SLOW:") {
                            let ms: u64 = last_user
                                .split("SLOW:")
                                .nth(1)
                                .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
                                .and_then(|n| n.parse().ok())
                                .unwrap_or(100);
                            std::thread::sleep(std::time::Duration::from_millis(ms));
                        }
                        // Like SLOW:, but only after the tool result comes
                        // back: lets a test finish a real write first and then
                        // hold the child's next model request open.
                        if has_tool_result && last_user.contains("SLOWAFTERTOOL:") {
                            let ms: u64 = last_user
                                .split("SLOWAFTERTOOL:")
                                .nth(1)
                                .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
                                .and_then(|n| n.parse().ok())
                                .unwrap_or(100);
                            std::thread::sleep(std::time::Duration::from_millis(ms));
                        }
                        if last_user.contains("FAILFIRST") && attempt == 1 {
                            let payload = r#"{"error":{"message":"invalid"}}"#;
                            let _ = stream.write_all(
                                format!(
                                    "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
                                    payload.len()
                                )
                                .as_bytes(),
                            );
                            let _ = stream.flush();
                            return;
                        }
                        // A task carrying `WRITEFILE:<path>` asks the child to
                        // write a file first; the instruction is repeated so
                        // the second model round (after the tool result) ends
                        // with the normal "done <tag>" answer.
                        if last_user.contains("WRITEFILE:") && !has_tool_result {
                            let path = last_user
                                .split("WRITEFILE:")
                                .nth(1)
                                .unwrap_or_default()
                                .trim()
                                .to_string();
                            let arguments = json!({
                                "path": path,
                                "content": "from child",
                            })
                            .to_string();
                            let call = json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                                "index":0,"id":"w1","function":{"name":"write","arguments": arguments}
                            }]}}]});
                            let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
                            let payload =
                                format!("data: {call}\n\ndata: {end}\n\ndata: [DONE]\n\n");
                            let _ = stream.write_all(
                                format!(
                                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{payload}",
                                    payload.len()
                                )
                                .as_bytes(),
                            );
                            let _ = stream.flush();
                            return;
                        }
                        // On the round after a tool call, surface a denial so
                        // tests can tell that the write never ran.
                        let tool_denied = messages
                            .iter()
                            .rev()
                            .find(|m| m["role"].as_str() == Some("tool"))
                            .and_then(|m| m["content"].as_str())
                            .is_some_and(|content| {
                                content.contains("denied") || content.contains("已拒绝")
                            });
                        let text = if tool_denied {
                            "tool denied".to_string()
                        } else {
                            format!("done {tag}")
                        };
                        let chunk = json!({
                            "choices":[{"index":0,"delta":{"content":text}}]
                        });
                        let end = json!({
                            "choices":[{"index":0,"delta":{},"finish_reason":"stop"}],
                            "usage":{"prompt_tokens":20,"completion_tokens":7,
                                     "completion_tokens_details":{"reasoning_tokens":3},
                                     "prompt_cache_hit_tokens":12}
                        });
                        let payload = format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n");
                        let _ = stream.write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{payload}",
                                payload.len()
                            )
                            .as_bytes(),
                        );
                        let _ = stream.flush();
                        crate::core::sync::lock(&log).push((
                            tag,
                            started,
                            std::time::Instant::now(),
                        ));
                    });
                }
            });
            MockServer {
                port,
                stop,
                log,
                counts,
                thread: Some(thread),
            }
        }

        fn shutdown(mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    impl Drop for MockServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    fn test_ctx(port: u16) -> AgentContext {
        let model = ResolvedModel {
            provider_name: "mock".into(),
            kind: "openai-compat".into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            api_key: Some("sk-x".into()),
            model_id: "m".into(),
            backend: None,
            context_window: Some(1_000_000),
            options: vec![],
        };
        AgentContext {
            model: Some(model),
            resolved_models: HashMap::new(),
            context_window: None,
            cwd: std::env::temp_dir(),
            system: None,
            max_request_bytes: crate::core::http::MAX_REQUEST_BYTES,
            max_rounds: Some(6),
            max_tokens: None,
            stream: true,
            compact: CompactConfig {
                trigger_tokens: Some(0),
                keep_recent_tokens: 0,
                buffer: None,
                background: false,
            },
            cache_ttl: None,
            thinking: None,
            permission: PermissionMode::Full,
            thread: None,
            config: SubAgentConfig::default(),
            board: Arc::new(Mutex::new(AgentBoard::default())),
            depth: 0,
        }
    }

    fn run(ctx: AgentContext, args: Value) -> crate::agent::tools::ToolOutput {
        let tasks = parse_tasks(&args).unwrap();
        let cwd = std::env::temp_dir();
        run_batch(ctx, tasks, &args, &cwd, &mut |_| {})
    }

    #[test]
    fn independent_tasks_run_in_parallel_and_collect_summaries() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        let started = std::time::Instant::now();
        let out = run(
            ctx,
            json!({"tasks": [
                {"id": "a", "name": "A", "task": "TAG:alpha SLOW:250"},
                {"id": "b", "name": "B", "task": "TAG:beta SLOW:250"},
                {"id": "c", "name": "C", "task": "TAG:gamma"}
            ]}),
        );
        let elapsed = started.elapsed();
        eprintln!("CONTENT:\n{}", out.content);
        assert!(!out.is_error(), "{}", out.content);
        assert!(out.content.contains("done alpha"), "{}", out.content);
        assert!(out.content.contains("done beta"), "{}", out.content);
        assert!(out.content.contains("done gamma"), "{}", out.content);
        // alpha and beta are 250ms each: parallel means the batch is far
        // below their serial sum
        assert!(
            elapsed < std::time::Duration::from_millis(700),
            "{elapsed:?}"
        );
        // both slow requests overlapped in time
        let log = crate::core::sync::lock(&server.log).clone();
        let alpha = log.iter().find(|(t, _, _)| t == "alpha").unwrap();
        let beta = log.iter().find(|(t, _, _)| t == "beta").unwrap();
        assert!(
            alpha.1 < beta.2 && beta.1 < alpha.2,
            "requests did not overlap"
        );
        server.shutdown();
    }

    #[test]
    fn perf_records_parallel_subagent_lanes_and_overlap() {
        let server = MockServer::start();
        let observer = crate::agent::perf::Observer::new(None);
        let _scope = crate::agent::perf::attach(Some(observer.clone()));
        let out = run(
            test_ctx(server.port),
            json!({"tasks": [
                {"id": "a", "name": "A", "task": "TAG:alpha SLOW:180"},
                {"id": "b", "name": "B", "task": "TAG:beta SLOW:180"}
            ]}),
        );
        let report =
            serde_json::to_value(observer.finish(crate::agent::perf::Status::Completed, None))
                .unwrap();
        server.shutdown();
        assert!(!out.is_error(), "{}", out.content);
        assert_eq!(report["requests"]["calls"], 2);
        assert_eq!(report["requests"]["errors"], 0);
        assert!(
            report["overlap_us"].as_u64() > Some(0),
            "parallel child model waits were not reported as overlap: {}",
            report["wall"]
        );
        assert!(
            report["timeline"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["lane"].as_u64() > Some(0) && entry["name"] == "子 Agent")
        );
    }

    #[test]
    fn dependent_tasks_wait_for_their_dependency() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        let out = run(
            ctx,
            json!({"tasks": [
                {"id": "first", "name": "第一步", "task": "TAG:first SLOW:120"},
                {"id": "second", "name": "第二步", "task": "TAG:second", "depends_on": ["first"]}
            ]}),
        );
        assert!(!out.is_error(), "{}", out.content);
        let log = crate::core::sync::lock(&server.log).clone();
        let first = log.iter().find(|(t, _, _)| t == "first").unwrap();
        let second = log.iter().find(|(t, _, _)| t == "second").unwrap();
        assert!(
            first.2 <= second.1,
            "dependent task started before its dependency finished"
        );
        server.shutdown();
    }

    #[test]
    fn overlapping_write_scopes_are_serialized() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        let started = std::time::Instant::now();
        let out = run(
            ctx,
            json!({"tasks": [
                {"id": "a", "name": "A", "task": "TAG:wa SLOW:180", "write_scope": ["src/a.rs"]},
                {"id": "b", "name": "B", "task": "TAG:wb SLOW:180", "write_scope": ["src/a.rs"]}
            ]}),
        );
        let elapsed = started.elapsed();
        assert!(!out.is_error(), "{}", out.content);
        assert!(
            elapsed >= std::time::Duration::from_millis(340),
            "overlapping write scopes must serialize: {elapsed:?}"
        );
        let log = crate::core::sync::lock(&server.log).clone();
        let a = log.iter().find(|(t, _, _)| t == "wa").unwrap();
        let b = log.iter().find(|(t, _, _)| t == "wb").unwrap();
        assert!(a.2 <= b.1 || b.2 <= a.1, "write-scoped tasks overlapped");
        server.shutdown();
    }

    #[test]
    fn failed_task_is_retried_then_succeeds() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        let out = run(
            ctx,
            json!({"tasks": [
                {"id": "r", "name": "重试", "task": "TAG:retry FAILFIRST", "retries": 1}
            ]}),
        );
        assert!(!out.is_error(), "{}", out.content);
        assert!(out.content.contains("尝试 2 次"), "{}", out.content);
        let counts = crate::core::sync::lock(&server.counts).clone();
        assert_eq!(counts.get("retry").copied(), Some(2));
        server.shutdown();
    }

    #[test]
    fn timed_out_task_is_cancelled_and_reported() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        let started = std::time::Instant::now();
        let out = run(
            ctx,
            json!({"tasks": [
                {"id": "slow", "name": "超时任务", "task": "TAG:slow SLOW:5000", "timeout_secs": 1}
            ]}),
        );
        let elapsed = started.elapsed();
        assert!(out.is_error(), "a timed-out batch reports failure");
        assert!(out.content.contains("timeout"), "{}", out.content);
        // timeout fires at ~1s; the socket shutdown ends the child promptly
        // instead of waiting the full 5s request
        assert!(elapsed < std::time::Duration::from_secs(4), "{elapsed:?}");
        server.shutdown();
    }

    #[test]
    fn failed_dependency_skips_dependents() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        // the first task fails twice (retries 0 => single 400 attempt)
        let out = run(
            ctx,
            json!({"tasks": [
                {"id": "a", "name": "A", "task": "TAG:fail FAILFIRST"},
                {"id": "b", "name": "B", "task": "TAG:dep", "depends_on": ["a"]}
            ]}),
        );
        assert!(out.is_error(), "{}", out.content);
        assert!(out.content.contains("skipped"), "{}", out.content);
        let counts = crate::core::sync::lock(&server.counts).clone();
        assert_eq!(counts.get("dep").copied(), None, "dependent must not run");
        server.shutdown();
    }

    #[test]
    fn concurrent_undeclared_writes_to_one_file_are_refused() {
        let dir = crate::core::testutil::scratch_dir("agent-claim");
        let path = dir.join("shared.txt");
        let _ = std::fs::write(&path, b"x");
        {
            let _scope = install_agent_scope("agent-one");
            assert!(check_file_claim(&dir, &path).is_ok());
        }
        // another agent starts: the same file is still claimed by the first
        {
            let _scope = install_agent_scope("agent-two");
            let err = check_file_claim(&dir, &path).unwrap_err();
            assert!(err.contains("agent-one"), "{err}");
            // a different file stays free
            assert!(check_file_claim(&dir, &dir.join("other.txt")).is_ok());
        }
        // Claims stay fenced while their owning worker is alive, including
        // after the scheduler has stopped waiting for it; the main agent has
        // no active-agent scope, and is refused for a path another live
        // worker still claims.
        let err = check_file_claim(&dir, &path).unwrap_err();
        assert!(err.contains("agent-one"), "{err}");
        release_claims("agent-one");
        release_claims("agent-two");
        // Once released (a worker's guard does this on real thread exit), the
        // main agent and unrelated paths are allowed again.
        assert!(check_file_claim(&dir, &path).is_ok());
        assert!(check_file_claim(&dir, &dir.join("other.txt")).is_ok());
        {
            let _scope = install_agent_scope("agent-three");
            assert!(check_file_claim(&dir, &path).is_ok());
        }
        release_claims("agent-three");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn board_records_token_and_model_of_each_child() {
        let server = MockServer::start();
        let ctx = test_ctx(server.port);
        let board = Arc::clone(&ctx.board);
        let out = run(
            ctx,
            json!({"tasks": [{"id": "1", "name": "统计", "task": "TAG:stats", "agent": "scout"}]}),
        );
        assert!(!out.is_error(), "{}", out.content);
        let board = crate::core::sync::lock(&board);
        assert_eq!(board.tasks.len(), 1);
        let task = &board.tasks[0];
        assert_eq!(task.status, TaskStatus::Done);
        assert_eq!(task.agent, "scout");
        assert_eq!(task.tokens, 27);
        assert_eq!(task.result_summary, "done stats");
        assert!(
            !board.usage_records.is_empty(),
            "child requests must leave scoped records for the parent ledger"
        );
        let child_tokens: u64 = board
            .usage_records
            .iter()
            .map(|record| record.tokens.input.unwrap_or(0) + record.tokens.output.unwrap_or(0))
            .sum();
        assert_eq!(child_tokens, 27);
        let scope = board.usage_records[0].scope.as_ref().unwrap();
        assert_eq!(scope.task_id.as_deref(), Some("1"));
        assert_eq!(scope.agent.as_deref(), Some("scout"));
        assert!(scope.batch_id.is_some());
        server.shutdown();
    }

    #[test]
    fn child_inherits_the_parent_permission_ceiling() {
        let server = MockServer::start();
        let dir = crate::core::testutil::scratch_dir("agent-permissions");

        // full: write is allowed and the child's tool call really runs
        let full_file = dir.join("full.txt");
        let mut ctx = test_ctx(server.port);
        ctx.permission = PermissionMode::Full;
        let out = run(
            ctx,
            json!({"tasks": [{
                "id": "full",
                "name": "full write",
                "task": format!("TAG:full WRITEFILE:{}", full_file.display())
            }]}),
        );
        assert!(!out.is_error(), "{}", out.content);
        assert_eq!(
            std::fs::read_to_string(&full_file).unwrap_or_default(),
            "from child"
        );

        // confirm: the child has no user to ask, so the write is denied
        // instead of silently inheriting a wider full-access mode
        let confirm_file = dir.join("confirm.txt");
        let mut ctx = test_ctx(server.port);
        ctx.permission = PermissionMode::Confirm;
        let out = run(
            ctx,
            json!({"tasks": [{
                "id": "confirm",
                "name": "confirm write",
                "task": format!("TAG:confirm WRITEFILE:{}", confirm_file.display())
            }]}),
        );
        assert!(out.content.contains("tool denied"), "{}", out.content);
        assert!(!confirm_file.exists(), "confirm child must not write");

        // readonly: the child stays read-only
        let readonly_file = dir.join("readonly.txt");
        let mut ctx = test_ctx(server.port);
        ctx.permission = PermissionMode::Readonly;
        let out = run(
            ctx,
            json!({"tasks": [{
                "id": "readonly",
                "name": "readonly write",
                "task": format!("TAG:readonly WRITEFILE:{}", readonly_file.display())
            }]}),
        );
        assert!(out.content.contains("tool denied"), "{}", out.content);
        assert!(!readonly_file.exists(), "readonly child must not write");

        let _ = std::fs::remove_dir_all(&dir);
        server.shutdown();
    }

    fn sample_record(status: TaskStatus) -> AgentTaskRecord {
        AgentTaskRecord {
            id: "t".into(),
            name: "task".into(),
            agent: "worker".into(),
            goal: "do work".into(),
            model: None,
            status,
            attempts: 1,
            started_at: None,
            elapsed_ms: 0,
            tokens: 0,
            result_summary: String::new(),
            error: None,
            write_scope: Vec::new(),
        }
    }

    #[test]
    fn completed_result_wins_over_a_pending_cancel_intent() {
        let mut record = sample_record(TaskStatus::Cancelling);
        let outcome = ChildOutcome {
            status: TaskStatus::Done,
            summary: "finished before cancellation won".into(),
            error: None,
            tokens: 10,
            elapsed_ms: 5,
        };
        apply_record_outcome(
            &mut record,
            &outcome,
            false,
            true,
            Some((TaskStatus::Timeout, "超过 1s 超时，已取消".into())),
        );
        assert_eq!(record.status, TaskStatus::Done);
        assert_eq!(record.result_summary, "finished before cancellation won");
        assert!(record.error.is_none());
    }

    #[test]
    fn cancelling_worker_reports_the_intended_timeout_reason() {
        let mut record = sample_record(TaskStatus::Cancelling);
        let outcome = ChildOutcome {
            status: TaskStatus::Cancelled,
            summary: String::new(),
            error: Some("interrupted".into()),
            tokens: 3,
            elapsed_ms: 7,
        };
        apply_record_outcome(
            &mut record,
            &outcome,
            false,
            true,
            Some((TaskStatus::Timeout, "超过 1s 超时，已取消".into())),
        );
        assert_eq!(record.status, TaskStatus::Timeout);
        assert_eq!(record.error.as_deref(), Some("超过 1s 超时，已取消"));
    }

    #[test]
    fn failed_attempt_is_not_retried_once_cancel_is_observed() {
        let mut record = sample_record(TaskStatus::Running);
        let outcome = ChildOutcome {
            status: TaskStatus::Failed,
            summary: String::new(),
            error: Some("network error".into()),
            tokens: 0,
            elapsed_ms: 1,
        };
        apply_record_outcome(&mut record, &outcome, true, true, None);
        assert_eq!(record.status, TaskStatus::Cancelled);
        assert_eq!(record.error.as_deref(), Some("用户中断，已取消"));
    }

    #[test]
    fn live_worker_claim_blocks_main_and_other_agents_until_the_thread_exits() {
        let dir = crate::core::testutil::scratch_dir("agent-claim-live");
        let path = dir.join("shared.txt");
        std::fs::write(&path, "x").unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let worker_dir = dir.clone();
        let worker_path = path.clone();
        // The handle stays unjoined while the assertions run: this is the
        // same situation as a worker detached by the scheduler after its
        // grace period, with the main agent now continuing.
        let worker = std::thread::spawn(move || {
            let _scope = install_agent_scope("agent-live");
            let _guard = ClaimGuard::new("agent-live");
            assert!(check_file_claim(&worker_dir, &worker_path).is_ok());
            ready_tx.send(()).unwrap();
            let _ = release_rx.recv();
            // `_guard` drops here, only when this thread really exits.
        });
        ready_rx.recv().unwrap();
        // Main agent has no active-agent scope, but the live claim still
        // fences the path against it.
        let main_err = check_file_claim(&dir, &path).unwrap_err();
        assert!(main_err.contains("agent-live"), "{main_err}");
        // Another agent is refused for the same path too.
        let other_dir = dir.clone();
        let other_path = path.clone();
        let other = std::thread::spawn(move || {
            let _scope = install_agent_scope("agent-other");
            check_file_claim(&other_dir, &other_path)
        })
        .join()
        .unwrap();
        assert!(other.unwrap_err().contains("agent-live"));
        // The main agent may still write unrelated paths.
        assert!(check_file_claim(&dir, &dir.join("unrelated.txt")).is_ok());
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        // The guard released the claim when the worker thread exited, so the
        // main agent may now write the path again.
        assert!(check_file_claim(&dir, &path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detached_timeout_worker_keeps_its_claim_until_it_really_exits() {
        let server = MockServer::start();
        let dir = crate::core::testutil::scratch_dir("agent-claim-detach");
        let target = dir.join("held-by-detached-worker.txt");
        // The worker finishes a real `write` and then is held just before
        // `run_one` returns, so its file claim stays owned by the live thread
        // while the scheduler times it out and detaches it after the grace.
        let gate = test_hooks::hold_worker_exit("hold");
        let ctx = test_ctx(server.port);
        let args = json!({"tasks": [{
            "id": "hold",
            "name": "持有路径",
            "task": format!(
                "TAG:hold SLOWAFTERTOOL:5000 WRITEFILE:{}",
                target.display()
            ),
            "timeout_secs": 1
        }]});
        let started = std::time::Instant::now();
        let out = run(ctx, args);
        let elapsed = started.elapsed();
        assert!(out.is_error(), "{}", out.content);
        assert!(
            out.content.contains("cancelling"),
            "the detached worker must stay visibly non-terminal: {}",
            out.content
        );
        assert!(out.content.contains("清理中"), "{}", out.content);
        assert!(out.content.contains("占用保留"), "{}", out.content);
        assert!(
            elapsed >= std::time::Duration::from_secs(3),
            "the scheduler should have used the grace period before detaching: {elapsed:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "from child",
            "the child's write must have happened before it was held"
        );
        // The worker is still alive after run_batch returned: its claim must
        // still block the main agent and any other agent for this path.
        let main_err = check_file_claim(&dir, &target).unwrap_err();
        assert!(main_err.contains("agent-"), "{main_err}");
        let other_dir = dir.clone();
        let other_target = target.clone();
        let other = std::thread::spawn(move || {
            let _scope = install_agent_scope("agent-after-detach");
            check_file_claim(&other_dir, &other_target)
        })
        .join()
        .unwrap();
        assert!(
            other.unwrap_err().contains("agent-"),
            "another agent must be refused while the detached worker still lives"
        );
        // Let the worker really exit; its own guard releases the claim.
        test_hooks::release_worker_exit(&gate);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if check_file_claim(&dir, &target).is_ok() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "claim was not released after the detached worker exited"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir_all(&dir);
        server.shutdown();
    }

    #[test]
    fn pre_cancelled_worker_token_skips_model_and_tool_work() {
        let ctx = test_ctx(0);
        let tasks = parse_tasks(&json!({"tasks": [{"id": "pre", "task": "TAG:never"}]})).unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let token = Arc::new(AtomicBool::new(true));
        let agent = crate::core::http::owned_agent();
        let outcome = run_one(
            &ctx,
            &tasks[0],
            std::path::Path::new("."),
            &tx,
            None,
            "agent-pre-cancelled",
            &token,
            &agent,
        );
        assert_eq!(outcome.status, TaskStatus::Cancelled);
        assert_eq!(outcome.tokens, 0);
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|error| error.contains("开始前")),
            "{:?}",
            outcome.error
        );
        agent.shutdown();
    }

    #[test]
    fn cancelled_write_edit_and_bash_do_not_touch_the_workspace() {
        let dir = crate::core::testutil::scratch_dir("agent-tools-cancel");
        let existing = dir.join("existing.txt");
        std::fs::write(&existing, "original\n").unwrap();
        let token = Arc::new(AtomicBool::new(true));
        {
            let _scope = crate::platform::interrupt::local_scope(Arc::clone(&token));
            let tools = crate::agent::tools::builtin_tools();
            let write = tools.iter().find(|tool| tool.name() == "write").unwrap();
            let edit = tools.iter().find(|tool| tool.name() == "edit").unwrap();
            let bash = tools.iter().find(|tool| tool.name() == "bash").unwrap();

            let overwrite = write.execute(
                &json!({
                    "path": existing.display().to_string(),
                    "content": "changed by a cancelled write",
                }),
                &dir,
                &mut |_| {},
            );
            assert!(overwrite.is_error());
            assert!(
                overwrite.content.contains("cancelled"),
                "{}",
                overwrite.content
            );
            assert_eq!(std::fs::read_to_string(&existing).unwrap(), "original\n");

            let fresh = dir.join("fresh.txt");
            let create = write.execute(
                &json!({
                    "path": fresh.display().to_string(),
                    "content": "must not appear",
                }),
                &dir,
                &mut |_| {},
            );
            assert!(create.is_error());
            assert!(create.content.contains("cancelled"), "{}", create.content);
            assert!(
                !fresh.exists(),
                "cancelled write created {}",
                fresh.display()
            );

            let edit_out = edit.execute(
                &json!({
                    "path": existing.display().to_string(),
                    "edits": [{"oldText": "original", "newText": "changed"}],
                }),
                &dir,
                &mut |_| {},
            );
            assert!(edit_out.is_error());
            assert!(
                edit_out.content.contains("cancelled"),
                "{}",
                edit_out.content
            );
            assert_eq!(std::fs::read_to_string(&existing).unwrap(), "original\n");

            let bash_out = bash.execute(
                &json!({"command": "echo changed > bash-should-not-run.txt"}),
                &dir,
                &mut |_| {},
            );
            assert!(bash_out.is_error());
            assert!(
                bash_out.content.contains("cancelled"),
                "{}",
                bash_out.content
            );
            assert!(!dir.join("bash-should-not-run.txt").exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_git_available() -> bool {
        std::process::Command::new(git_program())
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn test_git_ok(cwd: &std::path::Path, args: &[&str]) {
        let output = run_git(cwd, args, std::time::Duration::from_secs(20)).unwrap();
        assert!(
            output.success,
            "git {} failed: {}",
            args.join(" "),
            output.detail()
        );
    }

    fn init_test_git_repo(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        test_git_ok(dir, &["init", "-q"]);
        test_git_ok(dir, &["config", "user.email", "yak-test@example.invalid"]);
        test_git_ok(dir, &["config", "user.name", "Yak Test"]);
        std::fs::write(dir.join("tracked.txt"), "base\n").unwrap();
        test_git_ok(dir, &["add", "tracked.txt"]);
        test_git_ok(
            dir,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "initial",
            ],
        );
    }

    fn force_cleanup_test_git_repo(
        dir: &std::path::Path,
        repo: &std::path::Path,
        worktrees: &[&std::path::Path],
    ) {
        for worktree in worktrees {
            let _ = std::process::Command::new(git_program())
                .arg("-C")
                .arg(repo)
                .args(["worktree", "remove", "--force"])
                .arg(worktree)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn worktree_with_tracked_or_untracked_changes_is_kept_and_reported() {
        if !test_git_available() {
            eprintln!("skipping git worktree test: git is not available");
            return;
        }
        let dir = crate::core::testutil::scratch_dir("agent-worktree-dirty");
        let repo = dir.join("repo");
        init_test_git_repo(&repo);
        let (worktree, branch) =
            create_worktree_in(&dir.join("worktrees"), &repo, "dirty").unwrap();
        assert!(worktree.exists());
        std::fs::write(worktree.join("tracked.txt"), "edited but not committed\n").unwrap();
        std::fs::write(worktree.join("notes-untracked.txt"), "keep this too\n").unwrap();
        let ctx = AgentContext {
            cwd: repo.clone(),
            ..test_ctx(0)
        };
        let mut summary = String::new();
        finalize_worktree(&ctx, &worktree, &branch, &TaskStatus::Done, &mut summary);
        assert!(worktree.exists(), "dirty worktree was removed");
        assert_eq!(
            std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
            "edited but not committed\n"
        );
        assert_eq!(
            std::fs::read_to_string(worktree.join("notes-untracked.txt")).unwrap(),
            "keep this too\n"
        );
        assert!(summary.contains("已保留未删除"), "{summary}");
        assert!(
            summary.contains(&worktree.display().to_string()),
            "{summary}"
        );
        assert!(summary.contains(&branch), "{summary}");
        assert!(summary.contains("tracked.txt"), "{summary}");
        assert!(summary.contains("notes-untracked.txt"), "{summary}");
        assert!(summary.contains("done"), "{summary}");
        force_cleanup_test_git_repo(&dir, &repo, &[worktree.as_path()]);
    }

    #[test]
    fn clean_worktree_of_cancelled_failed_or_timed_out_task_is_kept() {
        if !test_git_available() {
            eprintln!("skipping git worktree test: git is not available");
            return;
        }
        let dir = crate::core::testutil::scratch_dir("agent-worktree-unfinished");
        let repo = dir.join("repo");
        init_test_git_repo(&repo);
        let (worktree, branch) =
            create_worktree_in(&dir.join("worktrees"), &repo, "unfinished").unwrap();
        let ctx = AgentContext {
            cwd: repo.clone(),
            ..test_ctx(0)
        };
        for status in [
            TaskStatus::Cancelled,
            TaskStatus::Failed,
            TaskStatus::Timeout,
            TaskStatus::Cancelling,
        ] {
            let mut summary = String::new();
            finalize_worktree(&ctx, &worktree, &branch, &status, &mut summary);
            assert!(
                worktree.exists(),
                "worktree of unfinished task ({}) was removed",
                status.as_str()
            );
            assert!(summary.contains("已保留未删除"), "{summary}");
            assert!(
                summary.contains(&worktree.display().to_string()),
                "{summary}"
            );
            assert!(summary.contains(&branch), "{summary}");
            assert!(summary.contains(status.as_str()), "{summary}");
        }
        force_cleanup_test_git_repo(&dir, &repo, &[worktree.as_path()]);
    }

    #[test]
    fn only_a_confirmed_clean_completed_worktree_is_removed_and_branch_survives() {
        if !test_git_available() {
            eprintln!("skipping git worktree test: git is not available");
            return;
        }
        let dir = crate::core::testutil::scratch_dir("agent-worktree-clean");
        let repo = dir.join("repo");
        init_test_git_repo(&repo);
        let (worktree, branch) =
            create_worktree_in(&dir.join("worktrees"), &repo, "clean").unwrap();
        assert!(worktree.exists());
        let ctx = AgentContext {
            cwd: repo.clone(),
            ..test_ctx(0)
        };
        let mut summary = String::new();
        finalize_worktree(&ctx, &worktree, &branch, &TaskStatus::Done, &mut summary);
        assert!(
            !worktree.exists(),
            "clean completed worktree should be removed"
        );
        assert!(summary.contains("已移除"), "{summary}");
        assert!(summary.contains(&branch), "{summary}");
        // The branch and any commits on it stay in the repository.
        let branches = run_git(
            &repo,
            &["branch", "--list", &branch],
            std::time::Duration::from_secs(10),
        )
        .unwrap();
        assert!(branches.success);
        assert!(branches.stdout.contains(&branch), "{}", branches.stdout);
        force_cleanup_test_git_repo(&dir, &repo, &[worktree.as_path()]);
    }
}
