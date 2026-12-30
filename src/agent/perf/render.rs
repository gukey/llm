use super::{History, Model, Phase, Report, Status};
use std::fmt::Write as _;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy)]
struct Paint((u8, u8, u8), u8, u8);

const WHITE: Paint = Paint((226, 232, 240), 255, 37);
const GRAY: Paint = Paint((148, 163, 184), 246, 37);
const RULE: Paint = Paint((71, 85, 105), 240, 90);
const PURPLE: Paint = Paint((167, 139, 250), 141, 35);
const BLUE: Paint = Paint((96, 165, 250), 75, 34);
const GREEN: Paint = Paint((74, 222, 128), 78, 32);
const ORANGE: Paint = Paint((245, 158, 11), 214, 33);
const RED: Paint = Paint((248, 113, 113), 203, 31);
const OTHER: Paint = Paint((100, 116, 139), 243, 90);

const PHASES: [(Phase, &str, Paint); 7] = [
    (Phase::Waiting, "首响应等待", PURPLE),
    (Phase::Stream, "模型流式输出", BLUE),
    (Phase::Tool, "工具执行", GREEN),
    (Phase::Compact, "上下文压缩", ORANGE),
    (Phase::Retry, "请求重试", RED),
    (Phase::Approval, "审批等待", GRAY),
    (Phase::Other, "其他", OTHER),
];

#[derive(Clone, Copy)]
pub(super) struct Look {
    pub(super) ascii: bool,
    pub(super) color: bool,
    pub(super) basic: bool,
    pub(super) muted: bool,
}

impl Look {
    fn detect() -> Self {
        let term = std::env::var("TERM").unwrap_or_default();
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        Self {
            ascii: term == "dumb" || std::env::var_os("YAK_PERF_ASCII").is_some(),
            color: !no_color && term != "dumb" && !crate::theme::err().reset.is_empty(),
            basic: std::env::var("YAK_PERF_COLOR").as_deref() == Ok("16"),
            muted: std::env::var("YAK_PERF_COLOR").as_deref() == Ok("256"),
        }
    }
}

struct View {
    out: String,
    width: usize,
    ascii: bool,
    color: bool,
    basic: bool,
    muted: bool,
}

impl View {
    fn new(width: usize) -> Self {
        Self::with(width, Look::detect())
    }

    fn with(width: usize, look: Look) -> Self {
        Self {
            out: String::new(),
            width: width.saturating_sub(1).clamp(20, 159),
            ascii: look.ascii,
            color: look.color,
            basic: look.basic,
            muted: look.muted,
        }
    }

    fn sep(&self) -> &'static str {
        if self.ascii { " | " } else { " · " }
    }

    fn paint(&self, text: &str, paint: Paint, strong: bool) -> String {
        let Paint(rgb, ansi, basic) = paint;
        if !self.color || text.is_empty() {
            return text.to_owned();
        }
        let color = if self.basic {
            format!("\x1b[{basic}m")
        } else if self.muted {
            format!("\x1b[38;5;{ansi}m")
        } else {
            crate::theme::status_color(rgb, ansi)
        };
        format!(
            "{color}{}{text}\x1b[0m",
            if strong { "\x1b[1m" } else { "" }
        )
    }

    fn line(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }

    fn rule(&mut self) {
        let rule = if self.ascii { "-" } else { "─" }.repeat(self.width);
        self.line(&self.paint(&rule, RULE, false));
    }

    fn title(&mut self, title: &str, status: Option<Status>) {
        if let Some(status) = status {
            let (name, color) = status_label(status);
            let space = self.width.saturating_sub(title.width() + name.width());
            if space > 0 {
                self.line(&format!(
                    "{}{}{}",
                    self.paint(title, WHITE, true),
                    " ".repeat(space),
                    self.paint(name, color, true)
                ));
            } else {
                self.line(&self.paint(title, WHITE, true));
                self.line(&self.paint(name, color, true));
            }
        } else {
            self.line(&self.paint(title, WHITE, true));
        }
        self.rule();
    }

    fn grid(&mut self, pairs: &[(&str, String)]) {
        let columns = if self.width >= 72 {
            pairs.len()
        } else if pairs.len() <= 2 && self.width >= 45 {
            2
        } else {
            1
        };
        let width = self.width / columns;
        for row in pairs.chunks(columns) {
            for (label, value) in [(true, GRAY), (false, WHITE)] {
                let cells = row
                    .iter()
                    .enumerate()
                    .map(|(i, (key, val))| {
                        let text: &str = if label { key } else { val };
                        let clipped = clip(text, width);
                        let padding = if i + 1 == row.len() {
                            0
                        } else {
                            width.saturating_sub(clipped.width())
                        };
                        format!(
                            "{}{}",
                            self.paint(&clipped, value, !label),
                            " ".repeat(padding)
                        )
                    })
                    .collect::<String>();
                self.line(&cells);
            }
        }
    }

    fn bar(&self, amount: usize, color: Paint) -> String {
        self.paint(
            &if self.ascii { "#" } else { "█" }.repeat(amount),
            color,
            false,
        )
    }

    fn stack(&mut self, values: &[(u64, Paint)]) {
        let total: u128 = values.iter().map(|(n, _)| u128::from(*n)).sum();
        if total == 0 {
            self.line(&self.paint(
                &if self.ascii { "-" } else { "─" }.repeat(self.width),
                RULE,
                false,
            ));
            return;
        }
        let mut end = 0_u128;
        let mut cells = 0;
        let mut line = String::new();
        for &(value, paint) in values {
            end += u128::from(value);
            let next = (end * self.width as u128 / total) as usize;
            line.push_str(&self.bar(next - cells, paint));
            cells = next;
        }
        self.line(&line);
    }

    fn phase(&mut self, label: &str, color: Paint, us: u64, total: u64) {
        let right = format!("{:>9} {:>7}", duration(us), pct(us, total, self.ascii));
        let dot = self.paint(if self.ascii { "*" } else { "●" }, color, false);
        let left = clip(label, self.width.saturating_sub(right.width() + 3));
        let space = self.width.saturating_sub(2 + left.width() + right.width());
        self.line(&format!("{dot} {left}{}{right}", " ".repeat(space)));
    }
}

fn clip(text: &str, limit: usize) -> String {
    let mut width = 0;
    text.chars()
        .take_while(|ch| {
            width += ch.width().unwrap_or(0);
            width <= limit
        })
        .collect()
}

fn duration(us: u64) -> String {
    format!("{:.1}s", us as f64 / 1_000_000.0)
}

fn elapsed(us: u64) -> String {
    if us < 60_000_000 {
        return duration(us);
    }
    let seconds = us / 1_000_000;
    if seconds < 3_600 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {:02}m", seconds / 3_600, seconds / 60 % 60)
    }
}

fn pct(n: u64, total: u64, ascii: bool) -> String {
    if total == 0 {
        if ascii { "-".into() } else { "—".into() }
    } else {
        format!("{:.1}%", n as f64 * 100.0 / total as f64)
    }
}

fn mean(us: u64, n: u64) -> String {
    if n == 0 {
        "N/A".into()
    } else {
        format!("{:.2}s", us as f64 / n as f64 / 1_000_000.0)
    }
}

fn number(value: u64) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped
}

fn measured(value: u64, samples: u64) -> String {
    if samples > 0 {
        number(value)
    } else {
        "N/A".into()
    }
}

fn status_label(status: Status) -> (&'static str, Paint) {
    match status {
        Status::Running => ("Running", BLUE),
        Status::Completed => ("Completed", GREEN),
        Status::Failed => ("Failed", RED),
        Status::Interrupted => ("Interrupted", ORANGE),
        Status::Cancelled => ("Cancelled", ORANGE),
    }
}

pub(crate) fn brief(report: &Report) -> String {
    let view = View::new(crate::term::columns());
    let (_, color) = status_label(report.status);
    let flag = if view.ascii {
        "Task completed"
    } else {
        "✓ Task completed"
    };
    let sep = view.sep();
    format!(
        "{}\n  {}",
        view.paint(flag, color, false),
        view.paint(
            &format!(
                "耗时 {}{sep}模型 {} 次{sep}工具 {} 次{sep}压缩 {} 次",
                elapsed(report.wall_us),
                report.requests.calls,
                report.tool_stats.calls,
                report.compactions
            ),
            GRAY,
            false
        )
    )
}

fn overview(view: &mut View, task: &Report) {
    view.title("Task Performance", Some(task.status));
    let requests = if task.status == Status::Running && task.active_requests > 0 {
        format!("{}（在途 {}）", task.requests.calls, task.active_requests)
    } else {
        task.requests.calls.to_string()
    };
    view.grid(&[
        ("总耗时", elapsed(task.wall_us)),
        ("模型请求", requests),
        ("工具调用", task.tool_stats.calls.to_string()),
    ]);
    if task.status == Status::Running && task.active_requests > 0 {
        view.line(&view.paint(&format!("在途请求 {}", task.active_requests), BLUE, false));
    }
    view.rule();
    view.line(&view.paint("耗时分布", WHITE, true));
    let mut phases: Vec<_> = PHASES.into_iter().collect();
    phases.retain(|(phase, _, _)| *phase != Phase::Approval || task.wall[phase.index()] > 0);
    view.stack(
        &phases
            .iter()
            .map(|(phase, _, color)| (task.wall[phase.index()], *color))
            .collect::<Vec<_>>(),
    );
    for (phase, title, color) in phases {
        view.phase(title, color, task.wall[phase.index()], task.wall_us);
    }
    view.rule();
    view.line(&view.paint("自动路由统计", WHITE, true));
    let effort_calls = |effort: &str| {
        task.models
            .iter()
            .filter(|(key, _)| key.automatic && key.effort == effort)
            .map(|(_, stats)| stats.calls)
            .sum()
    };
    let (low, high) = (effort_calls("low"), effort_calls("high"));
    if low + high > 0 {
        view.stack(&[(low, GREEN), (high, ORANGE)]);
        let left = format!("Low{}{low} 次", view.sep());
        let right = format!("High{}{high} 次", view.sep());
        let pad = view.width.saturating_sub(left.width() + right.width());
        view.line(&format!(
            "{}{}{}",
            view.paint(&left, GREEN, false),
            " ".repeat(pad),
            view.paint(&right, ORANGE, false)
        ));
    } else {
        view.line(&view.paint("暂无自动 Low / High 请求", GRAY, false));
    }
    view.grid(&[
        (
            "输入 Tokens",
            measured(task.requests.input, task.requests.usage_samples),
        ),
        (
            "输出 Tokens",
            measured(task.requests.output, task.requests.usage_samples),
        ),
    ]);
    view.grid(&[
        (
            "平均首响应时间",
            mean(task.requests.response_us, task.requests.response_samples),
        ),
        ("工具失败次数", task.tool_stats.errors.to_string()),
    ]);
    view.rule();
    view.line(&view.paint("性能分析", BLUE, true));
    let mut ordered = [
        (
            "模型响应",
            task.wall[Phase::Waiting.index()] + task.wall[Phase::Stream.index()],
        ),
        ("工具执行", task.wall[Phase::Tool.index()]),
        ("上下文压缩", task.wall[Phase::Compact.index()]),
        ("请求重试", task.wall[Phase::Retry.index()]),
        ("审批等待", task.wall[Phase::Approval.index()]),
        ("其他", task.wall[Phase::Other.index()]),
    ];
    ordered.sort_by_key(|&(_, time)| std::cmp::Reverse(time));
    if let [(label, time), (second, next), ..] = ordered
        && time > 0
    {
        view.line(&view.paint(
            &format!(
                "{label}占总耗时的 {}。",
                pct(time, task.wall_us, view.ascii)
            ),
            GRAY,
            false,
        ));
        if next > 0 {
            view.line(&view.paint(&format!("{second}是第二大耗时来源。"), GRAY, false));
        }
    }
    if task.overlap_us > 0 {
        view.line(&view.paint(
            &format!("并行重叠 {}", duration(task.overlap_us)),
            GRAY,
            false,
        ));
    }
}

fn tools(view: &mut View, task: &Report, all: bool) {
    view.title("Tool Performance", None);
    let mut rows: Vec<_> = task.tools.iter().collect();
    rows.sort_by(|a, b| b.1.total_us.cmp(&a.1.total_us).then(a.0.cmp(b.0)));
    let max = rows.first().map_or(0, |(_, stats)| stats.total_us);
    let bar_width = view.width.saturating_sub(32).min(48);
    let max_name = view.width.saturating_sub(bar_width + 18).clamp(4, 14);
    for (i, (name, stats)) in rows
        .into_iter()
        .take(if all { usize::MAX } else { 5 })
        .enumerate()
    {
        let name = clip(name, max_name);
        let count = if max == 0 {
            0
        } else {
            (u128::from(stats.total_us) * bar_width as u128 / u128::from(max)) as usize
        };
        view.line(&format!(
            "{name}{} {}{} {:>8} {:>6}",
            " ".repeat(max_name - name.width()),
            view.bar(count, if i == 0 { ORANGE } else { BLUE }),
            " ".repeat(bar_width - count),
            duration(stats.total_us),
            stats.calls
        ));
        view.line(&view.paint(
            &format!(
                "  平均 {}  最长 {}  失败 {}  重复 {}",
                mean(stats.total_us, stats.calls),
                duration(stats.max_us),
                stats.errors,
                stats.repeats
            ),
            GRAY,
            false,
        ));
    }
    view.rule();
    view.line(&format!(
        "累计工具耗时       {}",
        duration(task.tool_stats.total_us)
    ));
    view.line(&format!("工具调用次数       {}", task.tool_stats.calls));
    view.line(&format!("工具失败次数       {}", task.tool_stats.errors));
}

fn model_reason(reason: Option<&str>) -> &str {
    match reason {
        Some("session model") => "沿用会话模型",
        Some("model pool") => "从模型池选中",
        Some("kept model for provider-specific history") => "为兼容服务商专属历史保留模型",
        Some("no eligible pooled model") => "模型池无合适候选，回退到会话模型",
        Some(reason) => reason,
        None => "N/A",
    }
}

fn models(view: &mut View, task: &Report) {
    view.title("Model & Routing Performance", None);
    if task.models.is_empty() {
        view.line("暂无模型请求。");
    }
    let mut rows: Vec<_> = task.models.iter().collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (key, stats) in rows {
        view.line(&view.paint(
            &clip(&format!("{}/{}", key.provider, key.model), view.width),
            WHITE,
            true,
        ));
        view.line(&clip(
            &format!("配置 {}  /  实际请求 {}", key.configured, key.effort),
            view.width,
        ));
        view.line(&clip(
            &format!("模型选择原因 {}", model_reason(key.model_reason.as_deref())),
            view.width,
        ));
        if !key.reason.is_empty() {
            view.line(&clip(&format!("思考档位原因 {}", key.reason), view.width));
        }
        view.grid(&[
            (
                "调用次数",
                format!(
                    "{} ({})",
                    stats.calls,
                    pct(stats.calls, task.requests.calls, view.ascii)
                ),
            ),
            ("平均耗时", mean(stats.total_us, stats.calls)),
            ("累计耗时", duration(stats.total_us)),
        ]);
        if stats.unfinished > 0 {
            view.line(&view.paint(
                &format!("任务结束时未完成 {} 次", stats.unfinished),
                ORANGE,
                false,
            ));
        }
        view.grid(&[
            ("输入 Tokens", measured(stats.input, stats.usage_samples)),
            ("输出 Tokens", measured(stats.output, stats.usage_samples)),
        ]);
        view.grid(&[
            (
                "首响应 / 首推理",
                format!(
                    "{} / {}",
                    mean(stats.response_us, stats.response_samples),
                    mean(stats.reasoning_us, stats.reasoning_samples)
                ),
            ),
            (
                "首正文 / 缓存命中",
                format!(
                    "{} / {}",
                    mean(stats.text_us, stats.text_samples),
                    measured(stats.cache_read, stats.cache_samples)
                ),
            ),
        ]);
        let stream_total = if stats.stream_samples > 0 {
            duration(stats.stream_us)
        } else {
            "N/A".into()
        };
        view.grid(&[
            ("流式生成均值", mean(stats.stream_us, stats.stream_samples)),
            ("流式生成累计", stream_total),
        ]);
        view.line(&view.paint("独立推理耗时 N/A", GRAY, false));
        view.rule();
    }
    view.line(&view.paint("路由记录", BLUE, true));
    let mut events: Vec<_> = task
        .timeline
        .iter()
        .filter(|entry| entry.model.is_some())
        .collect();
    events.sort_by_key(|entry| entry.started_us);
    for entry in events.iter().rev().take(12).rev() {
        let key = entry.model.as_ref().expect("filtered model");
        let message = format!(
            "{}  {}/{} / {}  {} / {}",
            duration(entry.started_us),
            key.provider,
            key.model,
            key.effort,
            model_reason(key.model_reason.as_deref()),
            entry.reason.as_deref().unwrap_or("请求参数")
        );
        view.line(&view.paint(&clip(&message, view.width), model_color(key), false));
    }
}

fn model_color(model: &Model) -> Paint {
    match model.effort.as_str() {
        "low" => GREEN,
        "high" | "max" => ORANGE,
        _ => BLUE,
    }
}

fn timeline(view: &mut View, task: &Report, page: usize) {
    const PAGE: usize = 12;
    view.title("Task Timeline", Some(task.status));
    let mut entries: Vec<_> = task.timeline.iter().collect();
    entries.sort_by_key(|entry| (entry.started_us, entry.lane));
    let pages = entries.len().div_ceil(PAGE).max(1);
    let page = page.max(1).min(pages);
    for entry in entries.into_iter().skip((page - 1) * PAGE).take(PAGE) {
        let offset = duration(entry.started_us);
        let span = duration(entry.duration_us);
        let lane = if entry.lane == 0 {
            "主".into()
        } else {
            format!("并行 {}", entry.lane)
        };
        let color = if entry.error {
            RED
        } else if entry.unfinished {
            ORANGE
        } else if let Some(model) = &entry.model {
            model_color(model)
        } else if entry.phase == Phase::Compact {
            ORANGE
        } else if entry.phase == Phase::Retry {
            RED
        } else {
            GREEN
        };
        let hint = entry
            .model
            .as_ref()
            .map(|key| key.effort.as_str())
            .unwrap_or("");
        let unfinished = if entry.unfinished { " 未完成" } else { "" };
        let label = format!("{lane}  {} {hint}{unfinished}", entry.name);
        let mark = view.paint(if view.ascii { "*" } else { "●" }, color, false);
        let space = view.width.saturating_sub(offset.width() + span.width() + 5);
        let label = clip(&label, space);
        view.line(&format!(
            "{offset} {mark} {label}{}{span}",
            " ".repeat(space - label.width() + 2)
        ));
        view.line(&view.paint(if view.ascii { "      |" } else { "      │" }, RULE, false));
    }
    let (status, color) = status_label(task.status);
    view.line(&view.paint(
        &format!("{}  {status}", duration(task.wall_us)),
        color,
        true,
    ));
    view.line(&view.paint(
        &format!(
            "第 {page}/{pages} 页{}明细省略 {}",
            view.sep(),
            task.dropped
        ),
        GRAY,
        false,
    ));
}

pub(crate) fn report(
    history: &History,
    current: Option<&Report>,
    arg: &str,
    width: usize,
) -> String {
    render_with(history, current, arg, width, Look::detect())
}

pub(super) fn render_with(
    history: &History,
    current: Option<&Report>,
    arg: &str,
    width: usize,
    look: Look,
) -> String {
    let mut view = View::with(width, look);
    let args: Vec<_> = arg.split_whitespace().collect();
    if args.as_slice() == ["session"] {
        view.title("Session Performance", None);
        view.grid(&[
            ("任务数", history.tasks.to_string()),
            ("总耗时", elapsed(history.wall_us)),
            ("模型请求", history.requests.to_string()),
        ]);
        view.grid(&[
            ("工具调用", history.tools.to_string()),
            ("未完成任务", history.failed.to_string()),
        ]);
        view.grid(&[
            (
                "输入 Tokens",
                measured(history.input, history.usage_samples),
            ),
            (
                "输出 Tokens",
                measured(history.output, history.usage_samples),
            ),
        ]);
        view.line(&format!(
            "压缩 {} 次{}并行重叠 {}",
            history.compactions,
            view.sep(),
            duration(history.overlap_us)
        ));
        return view.out.trim_end().to_owned();
    }
    let picked = if args.as_slice() == ["current"] {
        current
    } else {
        history.latest()
    };
    let Some(task) = picked else {
        return if args.as_slice() == ["current"] {
            "当前没有正在采集的任务。".into()
        } else {
            "暂无任务性能记录。".into()
        };
    };
    match args.as_slice() {
        [] | ["current"] => overview(&mut view, task),
        ["tools"] | ["tools", "all"] => tools(&mut view, task, args.len() > 1),
        ["models"] => models(&mut view, task),
        ["timeline"] | ["timeline", _] => {
            timeline(
                &mut view,
                task,
                args.get(1).and_then(|n| n.parse().ok()).unwrap_or(1),
            );
        }
        _ => {
            let _ = write!(
                view.out,
                "/perf [current|session|tools [all]|models|timeline [页]|export]"
            );
        }
    }
    view.out.trim_end().to_owned()
}
