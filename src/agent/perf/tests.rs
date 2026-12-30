use super::*;

#[test]
fn wall_categories_partition_time_without_counting_two_lanes_twice() {
    let observer = Observer::new(Some("rpc-task"));
    let mut state = crate::core::sync::lock(&observer.state);
    state.active[Phase::Waiting.index()] = 1;
    state.active_lanes.insert(0, 1);
    state.advance(100);
    state.active[Phase::Waiting.index()] = 0;
    state.active[Phase::Stream.index()] = 1;
    state.active[Phase::Background.index()] = 1;
    state.active_lanes.insert(1, 1);
    state.advance(200);
    state.active[Phase::Stream.index()] = 0;
    state.active[Phase::Background.index()] = 0;
    state.active_lanes.clear();
    state.active[Phase::Tool.index()] = 2;
    state.active_lanes.extend([(2, 1), (3, 1)]);
    state.advance(300);
    state.active = [0; N];
    state.active_lanes.clear();
    state.active[Phase::Approval.index()] = 1;
    state.advance(500);
    state.active[Phase::Approval.index()] = 0;
    state.active[Phase::Retry.index()] = 1;
    state.advance(550);
    state.active = [0; N];
    state.advance(600);
    let report = &state.report;
    assert_eq!(report.wall_us, 600);
    assert_eq!(report.wall, [50, 100, 100, 100, 0, 50, 200, 0]);
    assert_eq!(report.cumulative_us[Phase::Tool.index()], 200);
    assert_eq!(report.cumulative_us[Phase::Background.index()], 100);
    assert_eq!(report.overlap_us, 200);
}

#[test]
fn nested_retry_is_not_parallel_work() {
    let observer = Observer::new(None);
    let mut state = crate::core::sync::lock(&observer.state);
    state.active[Phase::Waiting.index()] = 1;
    state.active_lanes.insert(0, 1);
    state.advance(20);
    state.active[Phase::Retry.index()] = 1;
    state.active_lanes.insert(0, 2);
    state.advance(50);
    assert_eq!(state.report.wall[Phase::Retry.index()], 30);
    assert_eq!(state.report.overlap_us, 0);
}

#[test]
fn details_stay_bounded_and_keep_all_totals() {
    let observer = Observer::new(None);
    let _scope = attach(Some(observer.clone()));
    for _ in 0..(EVENT_LIMIT * 8) {
        drop(tool(
            "read",
            &serde_json::json!({"path":"private-argument"}),
        ));
    }
    let report = observer.finish(Status::Interrupted, None);
    assert_eq!(report.timeline.len(), EVENT_LIMIT);
    assert_eq!(report.dropped, (EVENT_LIMIT * 7) as u64);
    assert_eq!(report.tool_stats.calls, (EVENT_LIMIT * 8) as u64);
    assert_eq!(report.tool_stats.repeats, report.tool_stats.calls - 1);
    assert_eq!(report.status, Status::Interrupted);
    assert!(
        !serde_json::to_string(&report)
            .unwrap()
            .contains("private-argument")
    );
}

#[test]
fn provider_wire_effort_usage_and_timing_are_kept_separate() {
    use crate::core::http::{Event, Usage};

    let observer = Observer::new(None);
    let _scope = attach(Some(observer.clone()));
    for (provider, name, effort, auto) in [
        ("one", "flash", "low", true),
        ("two", "flash", "high", true),
        ("two", "different", "disabled", false),
    ] {
        let _route = route(
            auto.then_some("auto"),
            if auto { "任务分类" } else { "手动档位" },
        );
        let mut request = model(provider, name, Some("none")).unwrap();
        let _wire = Wire::start(&request);
        wire(&serde_json::json!({"reasoning": {"effort":effort}}));
        request.event(
            &Event::ReasoningDelta {
                text: "first".into(),
                meta: None,
            },
            true,
        );
        request.event(&Event::Delta("visible".into()), true);
        if auto {
            request.event(
                &Event::Usage(Usage {
                    input: 71,
                    output: 5,
                    ..Usage::default()
                }),
                true,
            );
        }
        request.apply_wire();
    }
    let report = observer.finish(Status::Completed, Some("session"));
    assert_eq!(report.models.len(), 3);
    assert_eq!(report.requests.calls, 3);
    assert_eq!(report.requests.response_samples, 3);
    assert_eq!(report.requests.reasoning_samples, 3);
    assert_eq!(report.requests.text_samples, 3);
    assert_eq!(report.requests.stream_samples, 3);
    assert_eq!(report.requests.usage_samples, 2);
    assert_eq!(report.requests.input, 142);
    assert_eq!(report.models[0].0.effort, "low");
    assert_eq!(report.models[0].0.reason, "任务分类");
    assert_eq!(report.models[2].0.effort, "disabled");
    assert_eq!(report.models[2].0.reason, "手动档位");
    assert_ne!(report.models[0].0.provider, report.models[1].0.provider);
    assert_eq!(report.wall.iter().sum::<u64>(), report.wall_us);
    assert_eq!(report.active_requests, 0);
    let mut history = History::default();
    history.add(report);
    let models = report_with(&history, None, "models", 100, plain_ascii());
    assert!(models.contains("思考档位原因 任务分类"), "{models}");
    assert!(models.contains("思考档位原因 手动档位"), "{models}");
    assert!(models.contains("流式生成累计"), "{models}");
}

fn plain_ascii() -> super::render::Look {
    super::render::Look {
        ascii: true,
        color: false,
        basic: false,
        muted: false,
    }
}

fn report_with(
    history: &History,
    current: Option<&Report>,
    arg: &str,
    width: usize,
    look: super::render::Look,
) -> String {
    super::render::render_with(history, current, arg, width, look)
}

#[test]
fn running_snapshot_reports_in_flight_model_requests() {
    let observer = Observer::new(None);
    let _scope = attach(Some(observer.clone()));
    let request = model("mock", "m", Some("high")).unwrap();
    let running = observer.snapshot();
    assert_eq!(running.status, Status::Running);
    assert_eq!(running.requests.calls, 0);
    assert_eq!(running.active_requests, 1);
    let text = report_with(
        &History::default(),
        Some(&running),
        "current",
        80,
        plain_ascii(),
    );
    assert!(text.contains("在途请求 1"), "{text}");
    assert!(text.contains("0（在途 1）"), "{text}");
    drop(request);
    let done = observer.finish(Status::Completed, None);
    assert_eq!(done.active_requests, 0);
    assert_eq!(done.requests.calls, 1);
}

#[test]
fn finish_cancels_in_flight_requests_and_lane_accounting() {
    let observer = Observer::new(None);
    let _scope = attach_model(Some(observer.clone()), Some("model pool"));
    drop(model("mock", "completed", None).unwrap());
    let request = model("mock", "m", Some("high")).unwrap();
    {
        let _wire = Wire::start(&request);
        wire(&serde_json::json!({"reasoning_effort": "high"}));
    }
    let child = observer.child(false);
    let child_request = {
        let _child_scope = attach(Some(child));
        model("mock", "child", Some("auto")).unwrap()
    };
    let running = observer.snapshot();
    assert_eq!(running.active_requests, 2);
    let finished = observer.finish(Status::Cancelled, Some("session"));
    assert_eq!(finished.status, Status::Cancelled);
    assert_eq!(finished.active_requests, 0);
    assert_eq!(finished.requests.calls, 3);
    assert_eq!(finished.requests.unfinished, 2);
    assert_eq!(finished.models.len(), 3);
    let (model, stats) = finished
        .models
        .iter()
        .find(|(model, _)| model.model == "m")
        .unwrap();
    assert_eq!(model.effort, "high");
    assert_eq!(stats.unfinished, 1);
    let state = crate::core::sync::lock(&observer.state);
    assert_eq!(state.active, [0; N]);
    assert!(state.active_lanes.is_empty());
    assert!(state.pending.is_empty());
    drop(state);
    // Spans dropped after finish are ignored without underflowing counters.
    drop(request);
    drop(child_request);
    let after = observer.snapshot();
    assert_eq!(after.active_requests, 0);
    assert_eq!(after.requests.calls, 3);
    let mut history = History::default();
    history.add(finished);
    let text = report(&history, None, "", 80);
    assert!(text.contains("Cancelled"), "{text}");
    assert!(!text.contains("在途"), "{text}");
    let models = report(&history, None, "models", 80);
    assert!(models.contains("模型选择原因 从模型池选中"), "{models}");
    assert!(models.contains("任务结束时未完成 1 次"), "{models}");
}

#[test]
fn ascii_rendering_avoids_unicode_decoration_and_color_emits_no_escape() {
    let observer = Observer::new(None);
    let _scope = attach(Some(observer.clone()));
    let mut task = model("mock", "m", Some("auto")).unwrap();
    let _wire = Wire::start(&task);
    wire(&serde_json::json!({"reasoning_effort":"high"}));
    task.event(&crate::core::http::Event::Delta("visible".into()), true);
    task.apply_wire();
    drop(task);
    let _request = model("mock", "m", Some("high")).unwrap();
    let running = observer.snapshot();
    let mut history = History::default();
    history.add(observer.finish(Status::Running, Some("session")));
    let decorations = ['─', '█', '●', '│', '✓', '—', '·'];
    for arg in [
        "",
        "tools",
        "tools all",
        "models",
        "timeline",
        "session",
        "current",
    ] {
        let text = report_with(&history, Some(&running), arg, 100, plain_ascii());
        assert!(!text.contains('\x1b'), "{arg}: {text}");
        for mark in decorations {
            assert!(!text.contains(mark), "{arg} kept {mark}: {text}");
        }
    }

    let colored = super::render::Look {
        ascii: false,
        color: true,
        basic: false,
        muted: false,
    };
    let text = report_with(&history, Some(&running), "", 100, colored);
    assert!(
        text.contains('\x1b') || crate::theme::err().reset.is_empty(),
        "color was requested but the palette is non-empty and no escape was emitted"
    );
}

#[test]
fn sidecar_is_atomic_and_old_or_invalid_files_degrade_to_empty() {
    let dir = crate::core::testutil::scratch_dir("perf-sidecar");
    let path = dir.join("new").join("thread.json");
    let mut history = History::load(&path, Some("thread"));
    assert!(history.latest().is_none());
    let observer = Observer::new(None);
    history.add(observer.finish(Status::Failed, Some("thread")));
    history.save(&path).unwrap();
    let restored = History::load(&path, Some("thread"));
    assert_eq!(restored.tasks, 1);
    assert_eq!(restored.latest().unwrap().status, Status::Failed);
    assert!(History::load(&path, Some("different")).latest().is_none());
    assert!(history.save(&path.join("cannot-replace")).is_err());
    assert_eq!(History::load(&path, Some("thread")).tasks, 1);
    std::fs::write(&path, b"legacy thread without metrics").unwrap();
    assert!(History::load(&path, Some("thread")).latest().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn views_fit_chinese_at_all_supported_console_widths() {
    use unicode_width::UnicodeWidthStr;
    let observer = Observer::new(None);
    let _scope = attach(Some(observer.clone()));
    let tool_names = ["bash", "read", "查找文件", "测试编译", "edit", "write"];
    for name in tool_names {
        let mut task = tool(name, &serde_json::json!({"path": "x"})).unwrap();
        task.error(name == "bash");
    }
    let mut task = model("deepseek", "flash", Some("auto")).unwrap();
    let _wire = Wire::start(&task);
    wire(&serde_json::json!({"reasoning_effort":"high"}));
    task.apply_wire();
    drop(task);
    let running = observer.snapshot();
    let mut history = History::default();
    history.add(observer.finish(Status::Completed, Some("session")));
    for width in [60, 80, 100, 120, 160] {
        for arg in [
            "",
            "tools",
            "tools all",
            "models",
            "timeline 2",
            "session",
            "current",
        ] {
            let text = report(&history, Some(&running), arg, width);
            assert!(!text.is_empty());
            for line in text.lines() {
                let plain = crate::core::text::strip_ansi(line);
                assert!(plain.width() < width, "{arg} at {width}: {line}");
            }
        }
    }
    assert!(report(&history, Some(&running), "current", 60).contains("Running"));
}
