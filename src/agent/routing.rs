//! DeepSeek Flash effort policy. The Low/High split and tool-error escalation
//! follow Neptune810/dsh-model-router's automatic effort policy.

use crate::providers::{Msg, ResolvedModel};
use serde::{Deserialize, Serialize};

pub(crate) const AUTO: &str = "auto";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Scope {
    Full,
    #[default]
    Thinking,
    Model,
    Off,
}

impl Scope {
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "full" | "模型+思考" | "模型＋思考" => Ok(Self::Full),
            "thinking" | "思考" => Ok(Self::Thinking),
            "model" | "模型" => Ok(Self::Model),
            "off" | "关闭" => Ok(Self::Off),
            _ => Err("Usage: /router scope full|thinking|model|off".into()),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Full => "模型＋思考",
            Self::Thinking => "思考",
            Self::Model => "模型",
            Self::Off => "关闭",
        }
    }

    pub(crate) fn controls_model(self) -> bool {
        matches!(self, Self::Full | Self::Model)
    }

    pub(crate) fn controls_thinking(self) -> bool {
        matches!(self, Self::Full | Self::Thinking)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Tier {
    Daily,
    Strong,
}

impl Tier {
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "daily" | "日常" => Ok(Self::Daily),
            "strong" | "攻坚" => Ok(Self::Strong),
            _ => Err("Expected daily (日常) or strong (攻坚).".into()),
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Daily => "日常",
            Self::Strong => "攻坚",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PoolEntry {
    pub(crate) model: String,
    pub(crate) tier: Tier,
    #[serde(default = "default_cost")]
    pub(crate) cost: u16,
}

fn default_cost() -> u16 {
    1
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub(crate) scope: Scope,
    pub(crate) thinking_model: Option<String>,
    pub(crate) pool: Vec<PoolEntry>,
    pub(crate) cross_provider: bool,
}

impl Config {
    pub(crate) fn from_root(root: &serde_json::Value) -> Result<Self, String> {
        let Some(value) = root.get("agent").and_then(|agent| agent.get("router")) else {
            return Ok(Self::default());
        };
        let config: Self = serde_json::from_value(value.clone())
            .map_err(|error| format!("Invalid agent.router: {error}"))?;
        let mut models = std::collections::HashSet::new();
        for entry in &config.pool {
            if !entry
                .model
                .split_once('/')
                .is_some_and(|(provider, model)| {
                    !provider.trim().is_empty() && !model.trim().is_empty()
                })
                || entry.cost == 0
                || !models.insert(entry.model.as_str())
            {
                return Err(format!(
                    "Invalid agent.router.pool entry {:?}: use a unique provider/model and a positive cost.",
                    entry.model
                ));
            }
        }
        Ok(config)
    }

    /// Keep the low-cost tier on simple tasks. A hard task can fall back to
    /// Daily when no Strong model can handle its input.
    pub(crate) fn candidates(&self, tier: Tier) -> Vec<&PoolEntry> {
        let mut candidates: Vec<_> = self
            .pool
            .iter()
            .filter(|entry| tier == Tier::Strong || entry.tier == Tier::Daily)
            .collect();
        candidates.sort_by_key(|entry| (entry.tier != tier, entry.cost));
        candidates
    }

    pub(crate) fn save(&self) -> Result<(), String> {
        crate::core::config::edit_agent_value(
            "router",
            Some(serde_json::to_value(self).expect("router config serializes")),
        )
        .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Decision {
    pub(crate) model: String,
    pub(crate) tier: Tier,
    pub(crate) automatic_thinking: bool,
    pub(crate) note: &'static str,
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) config: Config,
    pub(crate) model_paused: bool,
    pub(crate) thinking_paused: bool,
    pub(crate) last: Option<Decision>,
    pub(crate) history_model: Option<String>,
}

/// Opaque reasoning and active tool histories are tied to provider protocols.
pub(crate) fn is_portable(history: &[Msg]) -> bool {
    history.iter().all(|message| {
        !matches!(message, Msg::ToolResult { .. })
            && !matches!(message, Msg::Assistant { tool_calls, reasoning, reasoning_meta, .. }
                if !tool_calls.is_empty() || reasoning.is_some() || reasoning_meta.is_some())
    })
}

pub(crate) fn has_signed_history(history: &[Msg]) -> bool {
    history.iter().any(|message| {
        matches!(
            message,
            Msg::Assistant {
                reasoning_meta: Some(_),
                ..
            }
        )
    })
}

pub(crate) fn allowed_model(
    base: &ResolvedModel,
    candidate: &ResolvedModel,
    cross_provider: bool,
    history: &[Msg],
) -> bool {
    if base.qualified_id() == candidate.qualified_id() {
        return true;
    }
    if base.provider_name == candidate.provider_name {
        return !has_signed_history(history);
    }
    cross_provider && is_portable(history)
}

pub(crate) fn wire_effort(levels: &[String], high: bool) -> Option<&'static str> {
    let candidates = if high {
        ["high", "medium", "low", "minimal"]
    } else {
        ["low", "minimal", "medium", "high"]
    };
    candidates
        .into_iter()
        .find(|candidate| levels.iter().any(|level| level == candidate))
}

pub(crate) fn classify(prompt: &str) -> &'static str {
    // Bound the classifier's work for large pasted input.
    let mut chars = prompt.trim().chars();
    let sample: String = chars.by_ref().take(2_000).collect();
    if chars.next().is_some() {
        return "high";
    }

    const PHRASES: &[&str] = &[
        "write code",
        "write a script",
        "write a function",
        "write a program",
        "write a python",
        "fix the bug",
        "fix a bug",
        "design a system",
        "root cause",
        "step by step",
        "unit test",
        "pull request",
        "code review",
        "edge case",
        "写代码",
        "写个脚本",
        "写一个脚本",
        "写脚本",
        "写个函数",
        "写一个函数",
        "编写",
        "源代码",
        "改代码",
        "重构",
        "调试",
        "排查",
        "修复",
        "报错",
        "实现",
        "单元测试",
        "回归测试",
        "架构",
        "复杂",
        "多步骤",
        "逐步推导",
        "详细分析",
        "综合分析",
        "对比方案",
        "迁移",
        "并发",
        "性能优化",
    ];
    const WORDS: &[&str] = &[
        "debug",
        "refactor",
        "implement",
        "architecture",
        "migration",
        "regression",
        "repository",
        "compile",
        "race",
        "concurrency",
        "algorithm",
        "complex",
        "debugging",
        "refactoring",
    ];
    let lower = sample.to_ascii_lowercase();
    let words = lower.split(|ch: char| !ch.is_ascii_alphanumeric());
    let structured = sample.contains("\x60\x60\x60")
        || sample.lines().any(|line| {
            let line = line.trim_start();
            ["diff --git ", "+++ b/", "fn ", "fn(", "def ", "function "]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        });
    let coding_request =
        (lower.contains("写个") || lower.contains("写一个") || lower.contains("帮我写"))
            && ["脚本", "函数", "程序", "代码", "查询语句"]
                .iter()
                .any(|artifact| lower.contains(artifact));
    if structured
        || coding_request
        || PHRASES.iter().any(|phrase| lower.contains(phrase))
        || words.clone().any(|word| WORDS.contains(&word))
        || sample
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count()
            >= 12
        || words.filter(|word| !word.is_empty()).take(140).count() >= 140
        || sample
            .chars()
            .filter(|ch| matches!(ch, '\u{3400}'..='\u{9fff}'))
            .take(280)
            .count()
            >= 280
    {
        "high"
    } else {
        "low"
    }
}

/// An earlier non-thinking tool call cannot be replayed into a DeepSeek
/// thinking request when its required reasoning content is missing.
pub(crate) fn thinking_blocked(history: &[Msg]) -> bool {
    history.iter().any(|message| {
        matches!(message, Msg::Assistant { tool_calls, reasoning, .. }
            if !tool_calls.is_empty() && reasoning.as_deref().is_none_or(str::is_empty))
    })
}

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn simple_prompts_use_low() {
        for prompt in [
            "你好",
            "把这句翻译成英文",
            "总结这段话",
            "Explain JavaScript in one sentence",
        ] {
            // Language names identify engineering only when the request asks
            // for engineering work, so a short conceptual answer stays Low.
            assert_eq!(classify(prompt), "low", "{prompt}");
        }
    }

    #[test]
    fn engineering_and_dense_prompts_use_high() {
        for prompt in [
            "写个 Python 脚本遍历目录",
            "排查并发写入为什么丢数据",
            "Implement retries",
            "Review:\n\x60\x60\x60js\nconst x = 1;\n\x60\x60\x60",
        ] {
            assert_eq!(classify(prompt), "high", "{prompt}");
        }
        assert_eq!(classify(&"请比较约束".repeat(65)), "high");
    }
}
