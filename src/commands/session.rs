//! Shared startup for terminal, one-shot and RPC sessions.

use std::path::PathBuf;

use crate::agent::session::Session;
use crate::agent::settings::AgentSettings;
use crate::core::args::ParsedArgs;
use crate::core::threads;
use crate::providers::{Attachment, Msg};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Interactive,
    OneShot,
    Json,
    Rpc,
}

pub(super) struct OpenedSession {
    pub session: Session,
    pub attachments: Vec<Attachment>,
    pub settings: AgentSettings,
}

/// A stored explicit model default (inner None) stops the fallback chain.
fn requested_thinking(
    cli: Option<&str>,
    session: Option<Option<String>>,
    pinned: Option<Option<String>>,
    configured: Option<&str>,
) -> Option<String> {
    cli.map(str::to_string)
        .map(Some)
        .or(session)
        .or(pinned)
        .unwrap_or_else(|| configured.map(str::to_string))
}

pub(super) fn open(args: &ParsedArgs, mode: Mode) -> Result<OpenedSession, String> {
    let cwd: PathBuf = std::env::current_dir().map_err(|e| e.to_string())?;
    let cwd_str = cwd.display().to_string();
    // housekeeping: the editor's scratch dir (pasted images, ctrl+g buffers)
    // has no other reaper, so every agent start sweeps it
    crate::core::tmp::prune_user_tmp();
    // This fork embeds the `providers` and `export` plugins, so a clean
    // install has `/login`, `/logout`, the provider presets and `/export`
    // without a manual copy. Seed them before discovery; an extraction
    // failure must not hide the ordinary config/manual-plugin path.
    if let Err(e) = crate::agent::ext::ensure_bundled_plugins() {
        eprintln!("Warning: could not install the bundled plugins: {e}");
    }
    let root = crate::core::config::read_root_or_die();
    let router_config = crate::agent::routing::Config::from_root(&root)?;
    let settings = crate::agent::settings::from_value(&root);
    settings.validate()?;
    let permission = crate::agent::permission::PermissionMode::from_config(&root)?;
    // validate agent.subagents at load: a wrong value fails loudly here
    crate::agent::multi::SubAgentConfig::from_root(&root)?;
    let config = crate::core::config::from_root(&root);

    // attachments: -a path|URL|- ride the first task
    let loaded = if mode == Mode::Rpc {
        Vec::new()
    } else {
        crate::core::attachments::load_args(args)?
    };
    let mut attachments: Vec<crate::providers::Attachment> =
        loaded.into_iter().map(|l| l.request()).collect();
    // Snapshot images given via `-a` into the managed session attachment
    // directory for durable history/resume; the user's source file is never
    // modified or deleted.
    for attachment in &mut attachments {
        if attachment.is_image()
            && let Some(path) = attachment.path.clone()
            && let Ok(owned) = crate::core::attachment_store::adopt_image(
                std::path::Path::new(&path),
                &attachment.mime_type,
            )
        {
            attachment.path = Some(owned.display().to_string());
        }
    }

    // session continuation: -c = most recent (this directory's, else the
    // newest anywhere), --session/--cid = given id
    let mut conversation_id: Option<String> = None;
    let mut seed: Vec<Msg> = Vec::new();
    // a continued thread is projected down once its Session exists (the
    // window comes from the resolved model's settings)
    let mut resumed = false;
    let mut conv_system: Option<String> = None;
    let mut conv_model: Option<String> = None;
    let mut history_model: Option<String> = None;
    // The continued conversation's sidecar preference (thinking plus optional
    // owning model) and the last recorded turn effort. They are resolved
    // separately after the active model is known so an idle /model switch's
    // saved effort follows its owner rather than the last turn's model.
    let mut conv_pref: Option<crate::agent::thread_prefs::ThinkingPref> = None;
    let mut conv_recorded_thinking: Option<Option<String>> = None;
    // what the continued thread already spent, so the session's usage totals
    // (and `/status`) describe the conversation, not this process
    let mut conv_usage = crate::core::http::Usage::default();
    let store = if args.flag(&["no-session"]) {
        None
    } else {
        let store = threads::Store::open()?;
        // Housekeeping before any conversation is read: remove sidecars whose
        // writer is gone (OS lock free) and that carry a recognized record or
        // the legacy empty format. Active locks, unknown/damaged/future
        // formats and every thread JSONL stay untouched; the report is
        // conservative about what was left behind.
        let report = store.cleanup_stale_locks();
        if report.kept_unknown > 0 || report.skipped > 0 {
            eprintln!(
                "Warning: left {} unrecognized/corrupt and {} unverified thread lock file(s) untouched",
                report.kept_unknown, report.skipped
            );
        }
        Some(store)
    };
    if let Some(raw) = args.opt(&["session", "cid", "sess"]) {
        let store = store
            .as_ref()
            .ok_or("--session requires a store (remove --no-session)?")?;
        // an ambiguous prefix offers its candidates rather than guessing:
        // picked when a terminal can answer, named in the error otherwise
        let cid = if mode == Mode::Interactive {
            crate::commands::threads::resolve_or_pick(store, &cwd, raw)?
        } else {
            crate::commands::threads::resolve_or_explain(store, &cwd, raw)?
        };
        let turns = store.read_thread(&cid)?;
        // only the active branch rebuilds: a thread that jumped branches
        // carries its abandoned siblings too, and resuming must land on
        // the branch the thread ended on
        let rebuilt = crate::agent::session::rebuild_turns(&turns)?;
        conv_pref = crate::agent::thread_prefs::thinking_pref(&cid)?;
        conv_recorded_thinking = rebuilt.thinking;
        seed = rebuilt.messages;
        conv_system = rebuilt.system;
        conv_usage = rebuilt.usage;
        conv_model = rebuilt.model;
        history_model = rebuilt.history_model;
        conversation_id = Some(cid);
        resumed = true;
    } else if args.flag(&["continue"])
        && let Some(store) = store.as_ref()
    {
        let local = store.latest_thread(Some(&cwd_str)).ok().flatten();
        let from_here = local.is_some();
        // no history in this directory: the newest anywhere, said out loud so
        // a stray `-c` cannot silently continue another project's session
        if let Some(cid) = local.or_else(|| store.latest_thread(None).ok().flatten()) {
            let turns = store.read_thread(&cid)?;
            if !from_here {
                let p = crate::theme::err();
                let from = turns
                    .last()
                    .and_then(|t| t.cwd.as_deref())
                    .unwrap_or("another directory");
                eprintln!(
                    "{}continuing {} from {from}{}",
                    p.dim,
                    &cid[..cid.len().min(6)],
                    p.reset
                );
            }
            let rebuilt = crate::agent::session::rebuild_turns(&turns)?;
            conv_pref = crate::agent::thread_prefs::thinking_pref(&cid)?;
            conv_recorded_thinking = rebuilt.thinking;
            seed = rebuilt.messages;
            conv_system = rebuilt.system;
            conv_usage = rebuilt.usage;
            conv_model = rebuilt.model;
            history_model = rebuilt.history_model;
            conversation_id = Some(cid);
            resumed = true;
        }
    }

    let saved_router = conversation_id
        .as_deref()
        .map(crate::agent::thread_prefs::router_pauses)
        .transpose()?
        .flatten();

    // --fork: branch the loaded session onto a fresh thread id sharing the
    // same turns so far; the original keeps its own from here on
    if args.flag(&["fork"]) {
        let store = store
            .as_ref()
            .ok_or("--fork requires a store (remove --no-session)?")?;
        let source = conversation_id
            .take()
            .ok_or("--fork found no session to fork")?;
        let forked = store
            .fork_thread(&source)?
            .ok_or_else(|| format!("cannot fork session {source}"))?;
        if mode != Mode::Rpc {
            eprintln!(
                "{}forked {} → {}{}",
                crate::theme::err().dim,
                &source[..source.len().min(10)],
                &forked[..forked.len().min(10)],
                crate::theme::err().reset
            );
        }
        if let Some(pref) = &conv_pref {
            let _ = crate::agent::thread_prefs::set_preference(&forked, pref);
        }
        if let Some((model, thinking)) = saved_router {
            crate::agent::thread_prefs::set_router_pauses(&forked, model, thinking)?;
        }
        conversation_id = Some(forked);
    }

    // model resolution: -m > YAK_MODEL > session's model > the default. A
    // bare interactive start with none of those still opens the REPL: /model
    // lives there, and failing here would dead-end a fresh install before it
    // could pick a provider/model.
    let (mut model, pin_thinking) =
        match crate::providers::resolve_run_model(args, conv_model.clone(), &config, &cwd) {
            Ok(run) => (Some(run.model), run.pin_thinking),
            Err(e) => {
                let bare_interactive = mode == Mode::Interactive
                    && args.opt(&["model"]).is_none()
                    && std::env::var_os("YAK_MODEL").is_none()
                    && conv_model.is_none();
                if !bare_interactive {
                    return Err(e);
                }
                eprintln!(
                    "{}no model configured — use /model to pick one{}",
                    crate::theme::err().dim,
                    crate::theme::err().reset
                );
                (None, None)
            }
        };

    // --approval allow: the unattended answer for approval prompts (a
    // subagent child has no terminal to answer one). Only the ask layer is
    // answered — the gate plugins run first and their deny/ask verdicts
    // hold whatever this flag says
    let unattended_allow = match args.opt(&["approval"]) {
        None => false,
        Some("allow") => true,
        Some(mode) => return Err(format!("invalid --approval '{mode}' (want allow)")),
    };

    // one request body's ceiling: a gateway in front of the model may refuse
    // far less than the provider documents, so the local pre-flight can be
    // tightened per run (the flag beats the config key)
    let max_request_bytes: usize = args
        .opt(&["max-request-bytes"])
        .map(|s| s.parse::<usize>())
        .transpose()
        .map_err(|e| format!("invalid --max-request-bytes: {e}"))?
        .or(settings.max_request_bytes)
        .unwrap_or(crate::core::http::MAX_REQUEST_BYTES);

    // hard caps on one run: the round cap is settable per run (the flag
    // beats the config key), the token budget comes from config
    let round_cap = args.opt(&["max-rounds"]);
    let max_rounds: Option<usize> = match round_cap {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n > 0 => Some(n),
            _ => {
                return Err(format!(
                    "invalid --max-rounds '{raw}' (want a positive integer)"
                ));
            }
        },
        None => settings.max_rounds,
    };

    // Only start resident extensions once startup has a valid request plan.
    // Early model/configuration errors must not leave spawned Python processes
    // holding the launcher pipes on Windows.
    let extensions_connecting = crate::agent::ext::Extensions::connect_async(&cwd)?;

    // heavy attachments are the one thing that reaches that ceiling: say so
    // now, while the fix is still in the user's hands
    if let Some(warning) = crate::providers::attachment_weight(&attachments, max_request_bytes) {
        eprintln!("Warning: {warning}");
    }

    let same_session_model = model.as_ref().is_some_and(|model| {
        conv_model
            .as_deref()
            .is_some_and(|saved| crate::providers::matches_model_id(&config, model, saved))
    });
    let active_model = model.as_ref().map(|model| model.qualified_id());
    let pref_thinking = conv_pref
        .as_ref()
        .filter(|pref| match pref.model.as_deref() {
            Some(owner) => active_model.as_deref() == Some(owner),
            None => same_session_model,
        })
        .map(|pref| pref.thinking.clone());
    let recorded_thinking = if same_session_model {
        conv_recorded_thinking
    } else {
        None
    };
    let conv_thinking = pref_thinking.or(recorded_thinking);
    let cli_thinking = args.opt(&["thinking"]);
    let explicit_thinking = cli_thinking.is_some()
        || conv_thinking.is_some()
        || pin_thinking.is_some()
        || settings.default_thinking.is_some();
    let using_pin = cli_thinking.is_none() && conv_thinking.is_none() && pin_thinking.is_some();
    let requested_thinking = requested_thinking(
        cli_thinking,
        conv_thinking,
        pin_thinking,
        settings
            .default_thinking
            .as_deref()
            .or_else(|| model.as_ref().and_then(|model| model.default_thinking())),
    );

    // The background extension connection joins here. A failed
    // extension warns and mounts nothing, never aborting the session. The
    // system prompt waits for the join: a plugin may contribute a section
    // (the skills plugin's <available_skills> block), and the prompt must
    // embed what actually mounted
    let wanted: Option<Vec<&str>> = args.opt(&["tools"]).map(|csv| {
        csv.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect()
    });
    let mut extensions = extensions_connecting.join();
    // `extensions.required` is the user's hard dependency list: a missing,
    // disabled or failed plugin stops the session here, before the system
    // prompt is built or any request is made. Its marks then gate the task
    // boundary and every tool call, so a later `/reload` that breaks one
    // cannot be worked around.
    extensions.set_required()?;
    if let Some(model) = model.as_mut() {
        extensions.attach_model_provider(model)?;
        // manual capacity override (agent.context_window) when neither the
        // per-model option, provider metadata nor the catalog knows it
        if model.context_window.is_none() {
            model.context_window = settings.context_window;
        }
        if requested_thinking
            .as_deref()
            .is_some_and(|level| !matches!(level, "off" | "default" | crate::agent::routing::AUTO))
        {
            model.refresh_thinking_levels();
        }
    }
    let parse_effort = |level: &str| match model.as_ref().filter(|m| m.has_thinking_profile()) {
        Some(model) => model.parse_thinking(level),
        None => crate::providers::parse_thinking_level(level),
    };
    let thinking = match requested_thinking.as_deref().map(parse_effort).transpose() {
        Ok(level) => level.flatten(),
        Err(error) if cli_thinking.is_some() => return Err(error),
        Err(error) if using_pin => {
            eprintln!("Warning: invalid pinned thinking: {error}");
            match settings
                .default_thinking
                .as_deref()
                .map(parse_effort)
                .transpose()
            {
                Ok(level) => level.flatten(),
                Err(error) => {
                    eprintln!("Warning: {error}; using model default");
                    None
                }
            }
        }
        Err(error) => {
            eprintln!("Warning: {error}; using model default");
            None
        }
    };
    let system = crate::agent::system_prompt::build_system_prompt(
        &cwd,
        args.opt(&["system-prompt"]),
        args.opt(&["append-system-prompt"]),
        conv_system.as_deref(),
        &extensions.system_sections(),
    );
    let usage_dir = crate::agent::usage::dir_for_store(store.as_ref());
    let usage_stats = conversation_id
        .as_deref()
        .map(|cid| crate::agent::usage::load_in(&usage_dir, cid))
        .unwrap_or_default();

    let mut session = crate::agent::session::Session {
        max_request_bytes,
        max_rounds,
        max_tokens: settings.max_tokens,
        // the auto-compaction trigger (agent.compact_at_tokens, used only when
        // the window is unknown) and the tail each compaction keeps: a provider
        // that refuses a prompt still forces one
        compact: settings.compact_config(),
        // how long the provider holds this conversation's cache entries
        // (agent.cache_ttl); None leaves its own default in place
        cache_ttl: settings.cache_ttl(),
        unattended_allow,
        model,
        tools: Vec::new(),
        tool_filter: None,
        system,
        cwd,
        stream: !args.flag(&["no-stream"]),
        store,
        cache_key: conversation_id
            .clone()
            .unwrap_or_else(crate::core::db::ulid),
        conversation_id,
        thread_lock: None,
        branch_parent: None,
        seed,
        performance: Default::default(),
        router: crate::agent::routing::State {
            config: router_config,
            model_paused: args.opt(&["model"]).is_some()
                || std::env::var_os("YAK_MODEL").is_some()
                || saved_router.is_some_and(|(model, _)| model),
            thinking_paused: if cli_thinking.is_some() {
                thinking.as_deref() != Some(crate::agent::routing::AUTO)
            } else {
                saved_router.map_or(
                    explicit_thinking && thinking.as_deref() != Some(crate::agent::routing::AUTO),
                    |(_, thinking)| thinking,
                )
            },
            last: None,
            history_model,
        },
        thinking,
        extensions,
        usage: conv_usage,
        last_usage: None,
        context_marker: None,
        json: matches!(mode, Mode::Json | Mode::Rpc),
        persist_error: None,
        last_turn: None,
        permission,
        usage_stats,
    };

    // a resumed or forked conversation has a writer identity now: claim it
    // before any task can append a round; a fresh session locks its first
    // persisted thread automatically
    session.acquire_thread_lock()?;
    // a continued thread may already exceed its window: project it down
    // before the first request so the first turn does not have to
    if resumed {
        session.prune_seed_to_fit();
    }

    // built-ins plus plugin tools, all through the shared rebuild path;
    // --tools selects the subset: plain names/patterns replace the registry,
    // +name/-name entries edit it (the --tools semantics). Lazy tool names
    // join the selectable list: picking one mounts the generic dispatcher
    // and search too, restricted to the selected targets.
    session.rebuild_tools();
    if let Some(wanted) = &wanted {
        let mut available: Vec<String> =
            session.tools.iter().map(|t| t.name().to_string()).collect();
        let lazy = session.extensions.lazy_tool_names();
        available.extend(lazy.iter().cloned());
        let wanted_owned: Vec<String> = wanted.iter().map(|s| s.to_string()).collect();
        let mut keep = crate::agent::tools::select_tools(&available, &wanted_owned)?;
        // an explicitly selected lazy target needs the dispatcher to be
        // reachable, and the search beside it to expose that target's schema;
        // an explicit `-surface` still wins
        let denied: Vec<String> = wanted
            .iter()
            .filter_map(|entry| entry.strip_prefix('-').map(str::to_string))
            .collect();
        crate::agent::tools::mount_delegated_surfaces(&session.tools, &mut keep, &lazy, &denied);
        // Resolve the lazy side across all three aliases, not from the name
        // list: `-webfetch` leaves `webfetch__webfetch` in `keep`, and that
        // alias must not re-permit the target.
        let modifier = wanted
            .iter()
            .any(|entry| entry.starts_with('+') || entry.starts_with('-'));
        let (lazy_targets, restrict) = session
            .extensions
            .resolve_lazy_selection(&wanted_owned, modifier);
        session.tool_filter = Some(crate::agent::session::ToolFilter {
            keep,
            lazy_targets,
            restrict,
        });
        session.apply_tool_filter();
    }
    // residents see the live session (thread id, model, usage) on their
    // first tool call already; kept fresh per round from here
    session.refresh_extension_context();

    Ok(OpenedSession {
        session,
        attachments,
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_thinking_priority_preserves_explicit_model_defaults() {
        let global = Some("high");
        let pin = Some(Some("medium".into()));
        let saved = Some(Some("low".into()));
        assert_eq!(
            requested_thinking(Some("off"), saved.clone(), pin.clone(), global).as_deref(),
            Some("off")
        );
        assert_eq!(
            requested_thinking(None, saved, pin.clone(), global).as_deref(),
            Some("low")
        );
        assert_eq!(
            requested_thinking(None, Some(None), pin.clone(), global),
            None
        );
        assert_eq!(
            requested_thinking(None, None, pin, global).as_deref(),
            Some("medium")
        );
        assert_eq!(requested_thinking(None, None, Some(None), global), None);
        assert_eq!(
            requested_thinking(None, None, None, global).as_deref(),
            Some("high")
        );
        assert_eq!(requested_thinking(None, None, None, None), None);
    }
}
