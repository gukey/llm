//! DeepSeek Flash effort policy. The Low/High split and tool-error escalation
//! follow Neptune810/dsh-model-router's automatic effort policy.

use crate::providers::Msg;

pub(crate) const AUTO: &str = "auto";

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
