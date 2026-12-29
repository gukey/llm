//! Per-conversation preferences that live beside the append-only thread file.
//!
//! The thinking effort chosen inside one conversation is a property of that
//! conversation: resuming the thread must restore it even if the global
//! default changed elsewhere. The thread turns also record the effective
//! effort in their options as a fallback for reloads; this small sidecar
//! table keeps an idle `/thinking` change before the next turn.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn table_path() -> PathBuf {
    crate::core::threads::prefs_path()
}

/// One conversation's saved thinking preference and, for records written by
/// this version, the qualified model it belongs to. A missing `model` marks a
/// legacy record whose ownership is inferred from the last persisted turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThinkingPref {
    /// `None` records an explicit model default; `Some(level)` a chosen level.
    pub thinking: Option<String>,
    /// Qualified `provider/model` owning this preference, when known.
    pub model: Option<String>,
}

/// The saved preference for `thread`, including its owning model when known.
pub fn thinking_pref(thread: &str) -> Result<Option<ThinkingPref>, String> {
    let table = read_table_at(&table_path())?;
    Ok(decode_pref(&table, thread))
}

pub(crate) fn router_pauses(thread: &str) -> Result<Option<(bool, bool)>, String> {
    let table = read_table_at(&table_path())?;
    Ok(table.get(thread).and_then(|entry| {
        let value = entry.get("router_pause")?;
        Some((value.contains('m'), value.contains('t')))
    }))
}

pub(crate) fn set_router_pauses(thread: &str, model: bool, thinking: bool) -> Result<(), String> {
    let path = table_path();
    let mut table = read_table_at(&path)?;
    let entry = table.entry(thread.to_string()).or_default();
    let value = format!(
        "{}{}",
        if model { "m" } else { "" },
        if thinking { "t" } else { "" }
    );
    if entry.get("router_pause") == Some(&value) {
        return Ok(());
    }
    entry.insert("router_pause".into(), value);
    write_table_at(&path, &table)
}

fn decode_pref(
    table: &BTreeMap<String, BTreeMap<String, String>>,
    thread: &str,
) -> Option<ThinkingPref> {
    let entry = table.get(thread)?;
    let raw = entry.get("thinking")?;
    Some(ThinkingPref {
        thinking: if raw.is_empty() {
            None
        } else {
            Some(raw.clone())
        },
        model: entry
            .get("model")
            .filter(|model| !model.is_empty())
            .cloned(),
    })
}

/// Persist one conversation's model-owned thinking preference. An empty level
/// records the explicit model default so it overrides a newer global default.
pub fn set_thinking(thread: &str, level: Option<&str>, model: Option<&str>) -> Result<(), String> {
    set_preference(
        thread,
        &ThinkingPref {
            thinking: level.map(str::to_string),
            model: model.filter(|name| !name.is_empty()).map(str::to_string),
        },
    )
}

/// Persist a complete preference, preserving the owning model when known.
pub fn set_preference(thread: &str, pref: &ThinkingPref) -> Result<(), String> {
    let path = table_path();
    let mut table = read_table_at(&path)?;
    let entry = table.entry(thread.to_string()).or_default();
    entry.insert(
        "thinking".to_string(),
        pref.thinking.clone().unwrap_or_default(),
    );
    if let Some(model) = pref.model.as_deref().filter(|name| !name.is_empty()) {
        entry.insert("model".to_string(), model.to_string());
    } else {
        entry.remove("model");
    }
    write_table_at(&path, &table)
}

fn read_table_at(path: &Path) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(&raw).map_err(|e| {
        format!(
            "{} does not hold a valid thread preferences table: {e}",
            path.display()
        )
    })
}

fn write_table_at(
    path: &Path,
    table: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<(), String> {
    let body =
        crate::jsonfmt::dumps_indent(&serde_json::to_value(table).expect("map serializes"), 2)
            + "\n";
    if let Some(dir) = path.parent() {
        crate::core::fsx::create_private_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    crate::core::fsx::write_atomic(path, body.as_bytes(), Some(0o600))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_thinking_round_trips_levels_and_explicit_defaults() {
        let dir = crate::core::testutil::scratch_dir("thread-prefs");
        let table = dir.join("thread-prefs.json");
        assert_eq!(read_table_at(&table).unwrap().len(), 0);

        let mut map = BTreeMap::new();
        map.entry("thread-a".to_string())
            .or_insert_with(BTreeMap::new)
            .insert("thinking".to_string(), "high".to_string());
        map.entry("thread-b".to_string())
            .or_insert_with(BTreeMap::new)
            .insert("thinking".to_string(), String::new());
        map.entry("thread-c".to_string())
            .or_insert_with(BTreeMap::new)
            .insert("thinking".to_string(), "low".to_string());
        map.get_mut("thread-c")
            .unwrap()
            .insert("model".to_string(), "mock/wide".to_string());
        write_table_at(&table, &map).unwrap();

        let read = read_table_at(&table).unwrap();
        assert_eq!(
            decode_pref(&read, "thread-a").map(|pref| pref.thinking),
            Some(Some("high".into()))
        );
        assert_eq!(
            decode_pref(&read, "thread-b").map(|pref| pref.thinking),
            Some(None)
        );
        assert_eq!(decode_pref(&read, "thread-d"), None);
        assert_eq!(
            decode_pref(&read, "thread-c"),
            Some(ThinkingPref {
                thinking: Some("low".into()),
                model: Some("mock/wide".into()),
            })
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bound_preferences_round_trip_and_legacy_records_stay_unbound() {
        let dir = crate::core::testutil::scratch_dir("thread-prefs-model");
        let table = dir.join("thread-prefs.json");
        std::fs::write(&table, r#"{"legacy":{"thinking":"high"}}"#).unwrap();
        assert_eq!(
            decode_pref(&read_table_at(&table).unwrap(), "legacy"),
            Some(ThinkingPref {
                thinking: Some("high".into()),
                model: None,
            })
        );

        // Writing a bound preference records its model; an explicit default
        // (None) keeps the binding while an unbound write removes stale model.
        let mut pref = ThinkingPref {
            thinking: Some("low".into()),
            model: Some("mock/m".into()),
        };
        set_preference("thread-a", &pref).unwrap();
        assert_eq!(
            thinking_pref("thread-a").unwrap(),
            Some(ThinkingPref {
                thinking: Some("low".into()),
                model: Some("mock/m".into()),
            })
        );
        pref.thinking = None;
        set_preference("thread-a", &pref).unwrap();
        assert_eq!(
            thinking_pref("thread-a").unwrap().map(|p| p.thinking),
            Some(None)
        );
        set_thinking("thread-a", Some("high"), None).unwrap();
        assert_eq!(
            thinking_pref("thread-a").unwrap(),
            Some(ThinkingPref {
                thinking: Some("high".into()),
                model: None,
            })
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
