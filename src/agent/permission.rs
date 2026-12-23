//! Core permission modes: full access by default, optional confirm and
//! readonly modes, plus the target sanity check that keeps irreversible
//! operations from aiming at obviously wrong paths or whole-device commands.
//!
//! Full access is the default because yak is a local tool the user drives
//! directly: ordinary development must not stop at an approval prompt for
//! every file write or command. It never elevates privileges — the OS, the
//! provider's own authentication and tool-level gates still apply. The
//! configured extension gates (`approval`, `blacklist`) keep working as
//! independent layers beneath this mode.

use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PermissionMode {
    /// read, write, execute — no prompts (default)
    #[default]
    Full,
    /// writes and commands ask for confirmation; reads run freely
    Confirm,
    /// analysis only: writes and commands are refused
    Readonly,
}

impl PermissionMode {
    pub fn parse(raw: &str) -> Result<PermissionMode, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "full" | "full-access" | "fullaccess" => Ok(PermissionMode::Full),
            "confirm" | "ask" => Ok(PermissionMode::Confirm),
            "readonly" | "read-only" | "ro" => Ok(PermissionMode::Readonly),
            other => Err(format!(
                "invalid permission mode '{other}' (want full, confirm or readonly)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PermissionMode::Full => "full",
            PermissionMode::Confirm => "confirm",
            PermissionMode::Readonly => "readonly",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PermissionMode::Full => "完整授权（默认，不逐条审批）",
            PermissionMode::Confirm => "敏感操作确认（写文件与执行命令前询问）",
            PermissionMode::Readonly => "只读分析（禁止写文件与执行命令）",
        }
    }

    /// `agent.permission` from the parsed config root. Absent means the
    /// default (`full`); a wrong value is a loud error rather than a silent
    /// fallback into a wider mode.
    pub fn from_config(root: &Value) -> Result<PermissionMode, String> {
        match root.get("agent").and_then(|a| a.get("permission")) {
            None | Some(Value::Null) => Ok(PermissionMode::Full),
            Some(Value::String(s)) => PermissionMode::parse(s),
            Some(_) => Err("agent.permission must be \"full\", \"confirm\" or \"readonly\"".into()),
        }
    }
}

/// What the core permission layer decided for one tool call.
pub enum Verdict {
    Allow,
    Deny(String),
    Ask(String),
}

/// The core permission decision for a call: `tool` name, its tier
/// (`read`/`write`/`exec`) and the tool's own read-only property. In
/// `readonly` the built-in `read` and other read-tier tools run, everything
/// that mutates or executes is refused; the `subagents` coordinator is allowed
/// to run only because children inherit the same readonly ceiling and cannot
/// write or execute either. In `confirm` writes and execution ask.
pub fn verdict(mode: PermissionMode, tool: &str, tier: &str) -> Verdict {
    // Trust only the tool's declared tier: an extension tool that happens to
    // be named `read`/`grep`/`ls` while mutating must not bypass a mode.
    if tier == "read" {
        return Verdict::Allow;
    }
    match mode {
        PermissionMode::Full => Verdict::Allow,
        PermissionMode::Readonly => {
            if tool == crate::agent::multi::SUBAGENT_TOOL {
                Verdict::Allow
            } else {
                Verdict::Deny(format!(
                    "当前为 readonly 只读分析模式，已拒绝 {} 级操作 '{tool}'；如需修改请用 /permission full 或 /permission confirm 切换",
                    tier
                ))
            }
        }
        PermissionMode::Confirm => {
            Verdict::Ask(format!("permission=confirm：'{tool}'（{tier}）需要确认"))
        }
    }
}

/// Sanity-check the target of an irreversible operation so a model mistake
/// cannot aim a write or a destructive command at the wrong scope. This is a
/// guard against obviously wrong targets (roots, system dirs, whole-device
/// commands), never an approval flow: in `full` mode it refuses with a clear
/// reason and the model can correct the call.
pub fn validate_target(tool: &str, args: &Value, cwd: &std::path::Path) -> Result<(), String> {
    match tool {
        "write" | "edit" => {
            let Some(raw) = args["path"].as_str().filter(|p| !p.trim().is_empty()) else {
                return Ok(());
            };
            let target = crate::agent::tools::resolve_path(cwd, raw);
            validate_write_path(&target)
        }
        "bash" => {
            if let Some(command) = args["command"].as_str() {
                validate_command(command)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn validate_write_path(path: &std::path::Path) -> Result<(), String> {
    if path.exists() && path.is_dir() {
        return Err(format!(
            "refusing to write to a directory: {}",
            path.display()
        ));
    }
    // Fold `.` / `..` before matching, so `src/../../Windows/System32/...`
    // cannot slip past the protected-prefix list. This is deliberately a
    // lexical check: it does not follow symlinks, but it catches the obvious
    // traversal the model can generate.
    let raw = path.to_string_lossy().replace('\\', "/");
    let (prefix, rest) = if raw.len() >= 2 && raw.as_bytes()[1] == b':' {
        (&raw[..2], &raw[2..])
    } else {
        ("", raw.as_str())
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        return Err(format!(
            "refusing to write to filesystem root or drive root: {}",
            path.display()
        ));
    }
    let text = format!("{prefix}/{}", parts.join("/")).to_ascii_lowercase();
    // drop a Windows drive prefix (`c:/...` → `/...`) so both platforms share
    // one protected-prefix list
    let text = match text.find(":/") {
        // `c:/windows/...` -> `/windows/...`: ":/" begins at the colon
        // (index 1), so the slash after the drive prefix is index 2.
        Some(1) => text[2..].to_string(),
        _ => text.clone(),
    };
    const PROTECTED: &[&str] = &[
        "/windows/system32",
        "/windows/syswow64",
        "/program files/",
        "/program files (x86)/",
        "/etc/",
        "/usr/bin/",
        "/usr/sbin/",
        "/bin/",
        "/sbin/",
        "/boot/",
        "/dev/",
    ];
    for prefix in PROTECTED {
        let is_dir_prefix = prefix.ends_with('/');
        let matched = if is_dir_prefix {
            text.starts_with(prefix)
        } else {
            text == *prefix || text.starts_with(&format!("{prefix}/"))
        };
        if matched {
            return Err(format!(
                "refusing to modify a system location: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Obvious whole-device or root-wipe command shapes. The optional `blacklist`
/// gate covers far more; this core baseline refuses the irreversible shapes
/// even when no plugin is installed. Matching is word-level so ordinary
/// cleanup like `rm -rf /tmp/build` stays untouched.
fn validate_command(command: &str) -> Result<(), String> {
    let lower = command.to_ascii_lowercase();
    let compact = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let tokens: Vec<String> = lower
        .split_whitespace()
        .map(|t| t.trim_matches(|c| c == '\'' || c == '"').to_string())
        .collect();
    let deny = |why: &str| {
        Err(format!(
            "refusing irreversible command ({why}): {}",
            crate::agent::tools::short(command)
        ))
    };
    let is_drive_root = |token: &str| -> bool {
        let t = token.trim_end_matches('/');
        let bytes = t.as_bytes();
        (bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
            || (bytes.len() == 3
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\')
            || (bytes.len() == 4
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && bytes[2] == b'\\'
                && bytes[3] == b'*')
    };
    // root / home / system-drive wipes: `rm -rf /`, `rm -rf /*`, `rm -rf ~/*`
    let root_targets = [
        "/",
        "/*",
        "~",
        "~/",
        "~/*",
        "$home",
        "$home/",
        "$home/*",
        "${home}",
        "${home}/",
        "${home}/*",
        "c:\\",
        "c:\\*",
        "c:/",
        "c:/*",
        "c:\\users",
        "c:\\users\\*",
        "/home",
        "/home/*",
        "/users",
        "/users/*",
    ];
    for (i, token) in tokens.iter().enumerate() {
        if token == "rm" || token == "rmdir" || token == "remove-item" {
            let recursive = tokens[i + 1..]
                .iter()
                .take_while(|t| t.starts_with('-'))
                .any(|t| t.contains('r') || t.contains("recurse"));
            if recursive {
                for target in tokens.iter().skip(i + 1) {
                    if target.starts_with('-') {
                        continue;
                    }
                    if root_targets.contains(&target.as_str()) || is_drive_root(target) {
                        return deny("recursive delete of the filesystem root or home directory");
                    }
                }
            }
        }
        // windows whole-drive deletes: `del /f /s /q c:\`, `rd /s /q c:\`
        if matches!(token.as_str(), "del" | "rd" | "rmdir")
            && tokens.iter().skip(i + 1).any(|t| t == "/s")
            && tokens
                .iter()
                .skip(i + 1)
                .any(|t| is_drive_root(t) || root_targets.contains(&t.as_str()))
        {
            return deny("recursive delete of the system drive");
        }
    }
    // whole-device commands and shutdown shapes
    const DENY_FRAGMENTS: &[(&str, &str)] = &[
        ("format c:", "formatting the system drive"),
        ("mkfs.", "formatting a filesystem"),
        ("mkfs ", "formatting a filesystem"),
        ("dd if=/dev/zero of=/dev/", "overwriting a block device"),
        ("of=/dev/", "overwriting a block device"),
        ("shutdown /s", "shutting down the machine"),
        ("shutdown /r", "restarting the machine"),
        ("shutdown /p", "shutting down the machine"),
        ("shutdown -h", "shutting down the machine"),
        ("shutdown -r", "restarting the machine"),
        ("> /dev/sda", "overwriting a block device"),
    ];
    for (needle, why) in DENY_FRAGMENTS {
        if compact.contains(needle) {
            return deny(why);
        }
    }
    if tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "reboot" | "poweroff" | "halt" | "stop-computer" | "restart-computer"
        )
    }) {
        return deny("rebooting or powering off the machine");
    }
    Ok(())
}

/// Read the configured mode and persist a switch into config.json
/// (`agent.permission`), preserving every other key.
pub fn try_set(mode: PermissionMode) -> std::io::Result<()> {
    crate::core::config::edit_agent_value("permission", Some(Value::String(mode.as_str().into())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn default_mode_is_full_and_parses_all_three() {
        assert_eq!(PermissionMode::default(), PermissionMode::Full);
        assert_eq!(
            PermissionMode::from_config(&json!({})).unwrap(),
            PermissionMode::Full
        );
        assert_eq!(
            PermissionMode::from_config(&json!({"agent": {"permission": "readonly"}})).unwrap(),
            PermissionMode::Readonly
        );
        assert_eq!(
            PermissionMode::from_config(&json!({"agent": {"permission": "confirm"}})).unwrap(),
            PermissionMode::Confirm
        );
        assert!(PermissionMode::from_config(&json!({"agent": {"permission": "yolo"}})).is_err());
    }

    #[test]
    fn full_mode_allows_every_tier_without_asking() {
        for tier in ["read", "write", "exec"] {
            assert!(matches!(
                verdict(PermissionMode::Full, "bash", tier),
                Verdict::Allow
            ));
        }
    }

    #[test]
    fn readonly_refuses_writes_and_commands_but_allows_reads_and_builtin_subagents() {
        assert!(matches!(
            verdict(PermissionMode::Readonly, "read", "read"),
            Verdict::Allow
        ));
        assert!(matches!(
            verdict(PermissionMode::Readonly, "write", "write"),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            verdict(PermissionMode::Readonly, "bash", "exec"),
            Verdict::Deny(_)
        ));
        assert!(matches!(
            verdict(PermissionMode::Readonly, "subagents", "exec"),
            Verdict::Allow
        ));
        // the optional Python `subagent` plugin spawns an unrestricted child
        // process, so readonly must not treat it as the in-process coordinator
        assert!(matches!(
            verdict(PermissionMode::Readonly, "subagent", "exec"),
            Verdict::Deny(_)
        ));
    }

    #[test]
    fn confirm_asks_for_writes_and_exec_only() {
        assert!(matches!(
            verdict(PermissionMode::Confirm, "read", "read"),
            Verdict::Allow
        ));
        assert!(matches!(
            verdict(PermissionMode::Confirm, "edit", "write"),
            Verdict::Ask(_)
        ));
        assert!(matches!(
            verdict(PermissionMode::Confirm, "bash", "exec"),
            Verdict::Ask(_)
        ));
    }

    #[test]
    fn write_target_sanity_refuses_roots_directories_and_system_dirs() {
        let cwd = std::path::Path::new("C:\\work\\proj");
        assert!(validate_target("write", &json!({"path": "src/lib.rs"}), cwd).is_ok());
        assert!(validate_target("write", &json!({"path": "/"}), cwd).is_err());
        let dir = crate::core::testutil::scratch_dir("perm-dir-target");
        assert!(
            validate_target("write", &json!({"path": dir.display().to_string()}), cwd).is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
        #[cfg(target_os = "windows")]
        assert!(
            validate_target(
                "write",
                &json!({"path": "C:\\Windows\\System32\\drivers\\etc\\hosts"}),
                cwd
            )
            .is_err()
        );
        #[cfg(target_os = "windows")]
        assert!(
            validate_target(
                "write",
                &json!({"path": "C:\\work\\proj\\..\\..\\Windows\\System32\\drivers\\etc\\hosts"}),
                cwd
            )
            .is_err(),
            "`..` traversal must not bypass the protected directory check"
        );
        #[cfg(not(target_os = "windows"))]
        assert!(validate_target("write", &json!({"path": "/etc/passwd"}), cwd).is_err());
        #[cfg(not(target_os = "windows"))]
        assert!(
            validate_target("write", &json!({"path": "/tmp/../etc/passwd"}), cwd).is_err(),
            "`..` traversal must not bypass the protected directory check"
        );
    }

    #[test]
    fn destructive_command_shapes_are_refused_in_every_mode() {
        assert!(
            validate_target(
                "bash",
                &json!({"command": "echo hi"}),
                std::path::Path::new(".")
            )
            .is_ok()
        );
        assert!(
            validate_target(
                "bash",
                &json!({"command": "rm -rf / --no-preserve-root"}),
                std::path::Path::new(".")
            )
            .is_err()
        );
        assert!(
            validate_target(
                "bash",
                &json!({"command": "mkfs.ext4 /dev/sda1"}),
                std::path::Path::new(".")
            )
            .is_err()
        );
        // ordinary cleanup is untouched
        assert!(
            validate_target(
                "bash",
                &json!({"command": "rm -rf /tmp/build"}),
                std::path::Path::new(".")
            )
            .is_ok()
        );
        for destructive in [
            "Remove-Item -Recurse -Force C:\\",
            "rm -rf ~/*",
            "rm -rf $HOME/",
            "rm -rf C:\\Users",
            "shutdown /r",
            "Restart-Computer -Force",
        ] {
            assert!(
                validate_target(
                    "bash",
                    &json!({"command": destructive}),
                    std::path::Path::new(".")
                )
                .is_err(),
                "{destructive} must be refused"
            );
        }
    }
}
