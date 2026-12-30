use super::Session;
use crate::agent::perf::{History, report};
use std::path::PathBuf;

impl Session {
    pub(super) fn performance_path(&self) -> Option<PathBuf> {
        self.store.as_ref()?;
        let id = self.conversation_id.as_deref()?;
        let id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        Some(
            self.usage_dir()
                .join("performance")
                .join(format!("{id}.json")),
        )
    }

    pub(super) fn load_performance(&mut self) {
        let current = self.conversation_id.as_deref();
        if self.performance.owner.as_deref() != current {
            self.performance = self
                .performance_path()
                .map(|path| History::load(&path, current))
                .unwrap_or_default();
        }
    }

    pub(crate) fn performance_command(&mut self, arg: &str) -> String {
        self.load_performance();
        if arg == "export" {
            let Some(task) = self.performance.latest() else {
                return "暂无任务性能记录。".into();
            };
            let path = self
                .cwd
                .join(format!("yak-perf-{}.json", crate::core::db::ulid()));
            let result = serde_json::to_vec_pretty(task)
                .map_err(std::io::Error::other)
                .and_then(|bytes| {
                    crate::core::fsx::write_atomic_synced(&path, &bytes, Some(0o600))
                });
            return match result {
                Ok(()) => format!("已导出 {}", path.display()),
                Err(error) => format!("性能报告导出失败 · {error}"),
            };
        }
        report(&self.performance, None, arg, crate::term::columns())
    }
}
