//! Execution audit trail: an append-only private JSONL file recording every
//! command execution and file modification (and every refusal), with the
//! outcome, the failure reason and the duration, so full-access mode stays
//! traceable without turning into an approval flow.
//!
//! Secrets never reach the log: API keys from config.json and common token
//! shapes are redacted before anything is written.

use std::io::Write;
use std::path::PathBuf;

use serde_json::Value;

/// `~/.yak/audit/audit.jsonl`.
#[cfg(not(test))]
pub fn audit_path() -> PathBuf {
    crate::core::config::user_dir()
        .join("audit")
        .join("audit.jsonl")
}

/// Unit tests run inside the user's real session process: keep their audit
/// trail in the temp directory so they never append to the operator's log.
#[cfg(test)]
pub fn audit_path() -> PathBuf {
    std::env::temp_dir()
        .join("yak-unit-audit")
        .join("audit.jsonl")
}

/// One audit record. `tool` is the tool name, `tier` its trust tier, `ok`
/// whether it succeeded, `detail` the failure reason or a short result note.
pub struct AuditRecord<'a> {
    pub tool: &'a str,
    pub tier: &'a str,
    pub preview: &'a str,
    pub args: &'a Value,
    pub cwd: &'a std::path::Path,
    pub ok: bool,
    pub denied: bool,
    pub detail: &'a str,
    pub duration_ms: u64,
}

/// Append one tool call record. Write failures are reported once per process
/// on stderr and otherwise ignored: an audit problem must never break a task.
pub fn record(entry: &AuditRecord<'_>) {
    let value = serde_json::json!({
        "ts": crate::core::db::now_turn_datetime(),
        "tool": entry.tool,
        "tier": entry.tier,
        "action": action_of(entry.tier, entry.tool),
        "cwd": entry.cwd.display().to_string(),
        "preview": redact(entry.preview),
        "args": redact_value(entry.args),
        "ok": entry.ok,
        "denied": entry.denied,
        "detail": redact(entry.detail),
        "duration_ms": entry.duration_ms,
    });
    let line = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
    append_line(&line);
}

fn action_of(tier: &str, tool: &str) -> &'static str {
    match tool {
        "write" | "edit" => "file_modify",
        "bash" => "command_exec",
        _ => match tier {
            "read" => "read",
            "write" => "file_modify",
            _ => "command_exec",
        },
    }
}

fn append_line(line: &str) {
    // Sub-agents append from worker threads too: serialize whole lines so a
    // concurrent write can never interleave into an unreadable record.
    static WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = crate::core::sync::lock(&WRITE_LOCK);
    let path = audit_path();
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            crate::core::fsx::create_private_dir_all(dir)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        file.write_all(&bytes)
    };
    if let Err(e) = write() {
        static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            let line = format!("Warning: cannot write audit log {}: {e}\n", path.display());
            crate::term::live::write_stderr(&line);
        }
    }
}

/// The most recent `limit` audit records as human-readable lines (used by
/// `/permission` and `/audit`).
pub fn recent(limit: usize) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(audit_path()) else {
        return Vec::new();
    };
    let lines: Vec<&str> = text.lines().rev().take(limit).collect();
    lines
        .into_iter()
        .rev()
        .map(|line| match serde_json::from_str::<Value>(line) {
            Ok(v) => {
                let ts = v["ts"].as_str().unwrap_or("");
                let short_ts = ts.get(11..19).unwrap_or(ts);
                let status = if v["ok"].as_bool().unwrap_or(false) {
                    "ok"
                } else if v["denied"].as_bool().unwrap_or(false) {
                    "denied"
                } else {
                    "failed"
                };
                let detail = v["detail"].as_str().unwrap_or("");
                let mut line = format!(
                    "{short_ts} {status:<6} {:<8} {}",
                    v["tool"].as_str().unwrap_or("?"),
                    truncate_line(v["preview"].as_str().unwrap_or(""), 80)
                );
                if !detail.is_empty() {
                    line.push_str(&format!(" — {}", truncate_line(detail, 120)));
                }
                line
            }
            Err(_) => format!("(unreadable audit line) {}", truncate_line(line, 60)),
        })
        .collect()
}

fn truncate_line(text: &str, max: usize) -> String {
    let flat = text.replace(['\n', '\r'], " ");
    if flat.chars().count() <= max {
        flat
    } else {
        format!("{}…", flat.chars().take(max).collect::<String>())
    }
}

/// Redact known API keys (the values in config.json providers) and common
/// secret token shapes from any text before it is written or displayed.
pub fn redact(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut out = text.to_string();
    for key in known_secrets() {
        if key.len() >= 6 && out.contains(&key) {
            out = out.replace(&key, "***REDACTED***");
        }
    }
    redact_patterns(&out)
}

fn redact_value(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(truncate_line(&redact(s), 2000)),
        Value::Array(items) => Value::Array(items.iter().map(redact_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    let sensitive = matches!(
                        k.to_ascii_lowercase().as_str(),
                        "api_key" | "apikey" | "authorization" | "token" | "secret" | "password"
                    );
                    (
                        k.clone(),
                        if sensitive && v.is_string() {
                            Value::String("***REDACTED***".to_string())
                        } else {
                            redact_value(v)
                        },
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Every configured provider API key plus `auth.json` tokens.
fn known_secrets() -> Vec<String> {
    let mut secrets = Vec::new();
    if let Ok(text) = std::fs::read_to_string(crate::core::config::config_path())
        && let Ok(root) = serde_json::from_str::<Value>(&text)
        && let Some(providers) = root.get("providers").and_then(|p| p.as_object())
    {
        for provider in providers.values() {
            if let Some(key) = provider.get("api_key").and_then(|k| k.as_str()) {
                let expanded = crate::core::config::expand_env(key);
                if !expanded.is_empty() {
                    secrets.push(expanded);
                }
            }
            if let Some(headers) = provider.get("headers").and_then(|h| h.as_object()) {
                for value in headers.values().filter_map(|v| v.as_str()) {
                    let expanded = crate::core::config::expand_env(value);
                    if expanded.len() >= 12 {
                        secrets.push(expanded);
                    }
                }
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string(crate::core::config::user_dir().join("auth.json"))
        && let Ok(root) = serde_json::from_str::<Value>(&text)
        && let Some(entries) = root.as_object()
    {
        for entry in entries.values() {
            for field in ["access", "refresh"] {
                if let Some(token) = entry.get(field).and_then(|t| t.as_str()) {
                    secrets.push(token.to_string());
                }
            }
        }
    }
    secrets
}

/// Regex-free shape scrub: `sk-…`, `Bearer …`, `x-api-key: …`.
fn redact_patterns(text: &str) -> String {
    let mut out = text.to_string();
    // token prefixes (OpenAI/DeepSeek/Anthropic, GitHub, Slack, Google, AWS)
    for prefix in [
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AIza",
        "AKIA",
    ] {
        out = scrub_token_prefix(&out, prefix);
    }
    // header values and common inline credential markers
    for marker in [
        "bearer ",
        "x-api-key: ",
        "api-key: ",
        "x-auth-token: ",
        "authorization: basic ",
        "token=",
    ] {
        out = scrub_after_marker(&out, marker);
    }
    out
}

fn scrub_token_prefix(text: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        let end = tail
            .char_indices()
            .find(|&(i, c)| {
                i > prefix.len() && !(c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
            .map(|(i, _)| i)
            .unwrap_or(tail.len());
        if end >= prefix.len() + 8 {
            out.push_str(prefix);
            out.push_str("***REDACTED***");
        } else {
            out.push_str(&tail[..end]);
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn scrub_after_marker(text: &str, marker: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find(marker) {
        let start = cursor + rel + marker.len();
        let tail = &text[start..];
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '"' || c == '\'')
            .unwrap_or(tail.len());
        if end >= 8 {
            out.push_str(&text[cursor..start]);
            out.push_str("***REDACTED***");
            cursor = start + end;
        } else {
            out.push_str(&text[cursor..start]);
            cursor = start;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_shaped_tokens_are_redacted() {
        let text = "curl -H 'Authorization: Bearer abcdef1234567890' https://x sk-1234567890abcdef";
        let redacted = redact(text);
        assert!(!redacted.contains("abcdef1234567890"), "{redacted}");
        assert!(!redacted.contains("sk-1234567890abcdef"), "{redacted}");
        assert!(redacted.contains("***REDACTED***"));
        let headers = "curl -H 'x-api-key: plainsecret12345' -H 'X-Auth-Token: anothersecret67890'";
        let redacted = redact(headers);
        assert!(!redacted.contains("plainsecret12345"), "{redacted}");
        assert!(!redacted.contains("anothersecret67890"), "{redacted}");
        let gh = "git clone https://ghp_1234567890abcdef@github.com/x/y";
        assert!(!redact(gh).contains("ghp_1234567890abcdef"));
    }

    #[test]
    fn short_hyphenated_words_survive_redaction() {
        let text = "task-runner sk-1 uses fast-path";
        assert_eq!(redact(text), text);
    }

    #[test]
    fn sensitive_argument_fields_are_masked() {
        let masked = redact_value(&serde_json::json!({
            "command": "echo ok",
            "api_key": "plain-secret-value"
        }));
        assert_eq!(masked["api_key"], "***REDACTED***");
        assert_eq!(masked["command"], "echo ok");
    }
}
