use super::edit::change_hunks;
use super::*;

pub(super) struct WriteTool;

impl Tool for WriteTool {
    fn name(&self) -> &str {
        "write"
    }
    fn tier(&self) -> Tier {
        Tier::Write
    }
    fn description(&self) -> &str {
        "Write content to a file. Creates the file if it doesn't exist, overwrites if it does. \
         Automatically creates parent directories."
    }
    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the file to write (relative or absolute)"},
                "content": {"type": "string", "description": "Content to write to the file"}
            },
            "required": ["path", "content"]
        })
    }
    fn preview(&self, args: &Value) -> String {
        let bytes = args["content"].as_str().map(|c| c.len()).unwrap_or(0);
        format!("{} ({} bytes)", args["path"].as_str().unwrap_or("?"), bytes)
    }
    fn diff(&self, args: &Value, cwd: &Path) -> Option<String> {
        let path = resolve_path(cwd, args["path"].as_str().unwrap_or(""));
        let new = args["content"].as_str().unwrap_or("");
        match std::fs::read_to_string(&path) {
            // overwriting: one whole-file hunk
            Ok(original) => Some(change_hunks(
                &original,
                &[(0, original.len(), new)],
                2,
                DIFF_MAX_LINES,
            )),
            // a new file: the incoming content as additions
            Err(_) => {
                let mut out: Vec<String> = Vec::new();
                for l in new.split('\n').take(DIFF_MAX_LINES) {
                    out.push(format!("+ {l}"));
                }
                if new.split('\n').count() > DIFF_MAX_LINES {
                    out.push("  · more lines not shown".to_string());
                }
                Some(out.join("\n"))
            }
        }
    }
    fn execute(&self, args: &Value, cwd: &Path, _log: &mut dyn FnMut(ToolProgress)) -> ToolOutput {
        let path = resolve_path(cwd, args["path"].as_str().unwrap_or(""));
        let content = args["content"].as_str().unwrap_or("");
        if crate::core::http::interrupted() {
            return ToolOutput::err("write cancelled before execution; no file was modified");
        }
        // Arbitrary shells take the exclusive side of this gate for their
        // whole process tree; a path write waits for them and then holds the
        // shared side until the atomic replace finishes.
        let _workspace_gate = crate::agent::tools::write_gate::shared();
        // concurrent sub-agents never write the same file at once
        if let Err(e) = crate::agent::multi::check_file_claim(cwd, &path) {
            return ToolOutput::err(e);
        }
        // Cancellation can land while waiting for the claim or between planning
        // and the side effects below; re-check immediately before touching disk.
        if crate::core::http::interrupted() {
            return ToolOutput::err(
                "write cancelled before modifying the file; no change was made",
            );
        }
        if let Some(parent) = path.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            return ToolOutput::err(format!("cannot create {}: {e}", parent.display()));
        }
        match crate::core::fsx::write_atomic(&path, content.as_bytes(), None) {
            Ok(()) => ToolOutput::ok(format!(
                "wrote {} bytes to {}",
                content.len(),
                path.display()
            )),
            Err(e) => ToolOutput::err(format!("write failed: {e}")),
        }
    }
}
