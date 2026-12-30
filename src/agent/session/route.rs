use super::Session;
use crate::agent::routing::{self, Decision, PoolEntry, Scope, Tier};
use crate::providers::{Attachment, Msg, ResolvedModel};

/// The chosen provider stays in place for the whole tool loop. The session's
/// manually selected model and thinking preference remain the resume targets.
pub(super) struct RoutedTask<'a> {
    pub(super) prompt: &'a str,
    pub(super) attachments: Vec<Attachment>,
    pub(super) model: ResolvedModel,
    pub(super) thinking: Option<String>,
    pub(super) base_model: Option<String>,
    pub(super) model_reason: &'static str,
    pub(super) reset_cache_anchor: bool,
}

impl Session {
    pub(super) fn route_task<'a>(
        &mut self,
        prompt: &'a str,
        attachments: Vec<Attachment>,
    ) -> Result<RoutedTask<'a>, String> {
        self.extensions.ensure_required()?;
        let base = self
            .model
            .as_ref()
            .ok_or("No model configured. Use /model to pick one.")?;
        let tier = if routing::classify(prompt) == "high" {
            Tier::Strong
        } else {
            Tier::Daily
        };
        let config = &self.router.config;
        let fixed = self
            .thinking
            .as_deref()
            .filter(|level| *level != routing::AUTO);
        let qualified_base = base.qualified_id();
        let history_owner = self.router.history_model.as_deref().filter(|last| {
            !self.router.model_paused
                && *last != qualified_base
                && (routing::has_signed_history(&self.seed)
                    || (last.split_once('/').map(|(provider, _)| provider)
                        != Some(base.provider_name.as_str())
                        && !routing::is_portable(&self.seed)))
        });
        let route_model = config.scope.controls_model() && !self.router.model_paused;
        let automatic_allowed = config.scope.controls_thinking() && !self.router.thinking_paused;
        let mut note = "session model";
        let mut model = base.clone();
        if let Some(owner) = history_owner {
            model = crate::providers::resolve_model_by_id(owner)?;
            self.extensions.attach_model_provider(&mut model)?;
            note = "kept model for provider-specific history";
        } else if route_model {
            let needs_images = attachments.iter().any(is_image)
                || self.seed.iter().any(|message| match message {
                    Msg::User { attachments, .. } | Msg::ToolResult { attachments, .. } => {
                        attachments.iter().any(is_image)
                    }
                    _ => false,
                });
            note = "no eligible pooled model";
            for entry in config.candidates(tier) {
                let mut candidate = match crate::providers::resolve_model_by_id(&entry.model) {
                    Ok(candidate) => candidate,
                    Err(error) => {
                        crate::term::live::write_stderr(&format!(
                            "Route skipped {}: {error}\n",
                            entry.model
                        ));
                        continue;
                    }
                };
                if !routing::allowed_model(base, &candidate, config.cross_provider, &self.seed)
                    || (needs_images && !candidate.supports_images())
                    || (!automatic_allowed
                        && fixed.is_some_and(|level| {
                            candidate.has_thinking_profile()
                                && candidate.parse_thinking(level).is_err()
                        }))
                {
                    continue;
                }
                if candidate.qualified_id() == base.qualified_id() {
                    note = "model pool";
                    break;
                }
                if let Err(error) = self.extensions.attach_model_provider(&mut candidate) {
                    crate::term::live::write_stderr(&format!(
                        "Route skipped {}: {error}\n",
                        entry.model
                    ));
                    continue;
                }
                model = candidate;
                note = "model pool";
                break;
            }
        }
        let id = model.qualified_id();
        let wants_automatic = automatic_allowed
            && (config.scope == Scope::Full
                || config
                    .thinking_model
                    .as_deref()
                    .map_or(self.thinking.as_deref() == Some(routing::AUTO), |bound| {
                        bound == id
                    }));
        let automatic_thinking =
            wants_automatic && routing::wire_effort(&model.thinking_levels(), false).is_some();
        let thinking = if automatic_thinking {
            Some(routing::AUTO.to_string())
        } else {
            fixed
                .filter(|level| {
                    !model.has_thinking_profile() || model.parse_thinking(level).is_ok()
                })
                .map(str::to_string)
        };
        let reset_cache_anchor = self
            .router
            .history_model
            .as_deref()
            .unwrap_or(&qualified_base)
            != id;
        self.router.last = Some(Decision {
            model: id.clone(),
            tier,
            automatic_thinking,
            note,
        });
        Ok(RoutedTask {
            prompt,
            attachments,
            model,
            thinking,
            base_model: (qualified_base != id).then_some(qualified_base),
            model_reason: note,
            reset_cache_anchor,
        })
    }

    pub(crate) fn mark_manual_thinking(&mut self) {
        self.router.thinking_paused = self.thinking.as_deref() != Some(routing::AUTO);
        self.persist_router_pauses();
    }

    pub(super) fn persist_router_pauses(&self) {
        if let Some(thread) = self.conversation_id.as_deref()
            && let Err(error) = crate::agent::thread_prefs::set_router_pauses(
                thread,
                self.router.model_paused,
                self.router.thinking_paused,
            )
        {
            crate::term::live::write_stderr(&format!(
                "Warning: could not save router state: {error}\n"
            ));
        }
    }

    pub(crate) fn router_command(&mut self, arg: &str) -> Result<String, String> {
        let args: Vec<_> = arg.split_whitespace().collect();
        let mut config = self.router.config.clone();
        match args.as_slice() {
            [] | ["status"] | ["pool"] => return Ok(self.router_status()),
            ["scope"] => {
                let scopes = [Scope::Full, Scope::Thinking, Scope::Model, Scope::Off];
                let choices: Vec<_> = scopes
                    .iter()
                    .map(|scope| format!(
                        "{}{}",
                        scope.label(),
                        if *scope == config.scope { " ←" } else { "" }
                    ))
                    .collect();
                let Some(index) = crate::term::lineedit::pick("控制范围:", &choices, false) else {
                    return Ok(self.router_status());
                };
                config.scope = scopes[index];
                config.save()?;
                self.router.config = config;
                self.resume_router()?;
            }
            ["scope", value] => {
                config.scope = Scope::parse(value)?;
                config.save()?;
                self.router.config = config;
                self.resume_router()?;
            }
            ["pool", "add", tier, model] | ["pool", "add", tier, model, _] => {
                let tier = Tier::parse(tier)?;
                let model = crate::providers::resolve_model_by_id(model)?.qualified_id();
                let cost = match args.get(4) {
                    Some(value) => value
                        .parse::<u16>()
                        .ok()
                        .filter(|cost| *cost > 0)
                        .ok_or("Cost must be a positive integer.")?,
                    None if tier == Tier::Strong => 8,
                    None => 1,
                };
                config.pool.retain(|entry| entry.model != model);
                config.pool.push(PoolEntry { model, tier, cost });
                config.save()?;
                self.router.config = config;
            }
            ["pool", "remove", model] => {
                let original_len = config.pool.len();
                config.pool.retain(|entry| entry.model != *model);
                if config.pool.len() == original_len {
                    return Err(format!("{model} is not in the model pool. Use its provider/model ID."));
                }
                config.save()?;
                self.router.config = config;
            }
            ["bind"] | ["bind", _] => {
                let target = if let Some(value) = args.get(1) {
                    crate::providers::resolve_model_by_id(value)?
                } else {
                    self.model.clone().ok_or("Select a session model first.")?
                };
                if routing::wire_effort(&target.thinking_levels(), false).is_none() {
                    return Err(format!("{} has no supported automatic effort.", target.qualified_id()));
                }
                config.thinking_model = Some(target.qualified_id());
                config.save()?;
                self.router.config = config;
                self.router.thinking_paused = false;
            }
            ["unbind"] => {
                config.thinking_model = None;
                config.save()?;
                self.router.config = config;
            }
            ["cross", policy @ ("allow" | "off")] => {
                config.cross_provider = *policy == "allow";
                config.save()?;
                self.router.config = config;
            }
            ["resume"] => self.resume_router()?,
            _ => return Err("Usage: /router [status|scope full|thinking|model|off|pool add <daily|strong> <provider/model> [cost]|pool remove <provider/model>|bind [provider/model]|unbind|cross allow|off|resume]".into()),
        }
        self.persist_router_pauses();
        self.refresh_extension_context();
        Ok(self.router_status())
    }

    fn resume_router(&mut self) -> Result<(), String> {
        self.router.model_paused = false;
        self.router.thinking_paused = false;
        if self.router.config.scope.controls_thinking()
            && self
                .model
                .as_ref()
                .is_some_and(|model| model.default_thinking().is_some())
        {
            self.thinking = Some(routing::AUTO.into());
            self.persist_thread_thinking()?;
        }
        Ok(())
    }

    fn router_status(&self) -> String {
        let config = &self.router.config;
        let model = self.model.as_ref().map(ResolvedModel::qualified_id);
        let mut lines = vec![
            format!("控制范围  {}", config.scope.label()),
            format!("会话模型  {}", model.as_deref().unwrap_or("未选择")),
            format!(
                "模型接管  {}  ·  思考接管  {}  ·  跨服务商  {}",
                takeover(config.scope.controls_model(), self.router.model_paused),
                takeover(
                    config.scope.controls_thinking(),
                    self.router.thinking_paused
                ),
                if config.cross_provider {
                    "允许兼容的对话"
                } else {
                    "关闭"
                },
            ),
            format!(
                "绑定思考模型  {}",
                config
                    .thinking_model
                    .as_deref()
                    .unwrap_or("当前 Flash 的 Auto"),
            ),
        ];
        if config.pool.is_empty() {
            lines.push("模型池为空。用 /router pool add daily <provider/model> 添加。".into());
        } else {
            lines.extend(config.pool.iter().map(|entry| {
                format!(
                    "{}  {}  成本 {}",
                    entry.tier.label(),
                    entry.model,
                    entry.cost
                )
            }));
        }
        if let Some(last) = &self.router.last {
            lines.push(format!(
                "上一次  {}  ·  {}  ·  思考 {}  ·  {}",
                last.model,
                last.tier.label(),
                if last.automatic_thinking {
                    "Auto"
                } else {
                    "会话档位"
                },
                last.note,
            ));
        }
        lines.join("\n")
    }
}

fn takeover(enabled: bool, paused: bool) -> &'static str {
    match (enabled, paused) {
        (false, _) => "关闭",
        (true, true) => "手动暂停",
        (true, false) => "已启用",
    }
}

fn is_image(attachment: &Attachment) -> bool {
    attachment.mime_type.starts_with("image/")
}
