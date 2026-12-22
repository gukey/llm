//! Built-in copies of the plugins upstream 0.7.0 moved out of the core.
//!
//! Upstream 0.7.0 moved provider login and conversation export out of the
//! core into the optional `providers` and `export` plugins, so a binary-only
//! update came up without `/login`, `/logout` or `/export`. This fork
//! embeds the matching plugin sources in the executable and seeds them into
//! the user extension home before discovery. A clean install therefore has
//! these plugins enabled by default while keeping the normal discovery
//! rules: a project-local copy still wins and `extensions.disabled` can
//! still turn a plugin off.
//!
//! Only files this binary wrote and nobody edited are replaced. A directory
//! holding a different plugin of the same name is left untouched rather than
//! overwritten or mixed with bundled files.

use super::*;
use std::collections::BTreeMap;

const MARKER: &str = ".yak-bundled.json";

struct BundledFile {
    name: &'static str,
    bytes: &'static [u8],
}

struct BundledPlugin {
    name: &'static str,
    files: &'static [BundledFile],
}

const PROVIDERS: &[BundledFile] = &[
    BundledFile {
        name: "chatgpt.py",
        bytes: include_bytes!("../../../extensions/providers/chatgpt.py"),
    },
    BundledFile {
        name: "gemini.py",
        bytes: include_bytes!("../../../extensions/providers/gemini.py"),
    },
    BundledFile {
        name: "main.py",
        bytes: include_bytes!("../../../extensions/providers/main.py"),
    },
    BundledFile {
        name: "main.yak.json",
        bytes: include_bytes!("../../../extensions/providers/main.yak.json"),
    },
    BundledFile {
        name: "presets.json",
        bytes: include_bytes!("../../../extensions/providers/presets.json"),
    },
];

const EXPORT: &[BundledFile] = &[
    BundledFile {
        name: "main.py",
        bytes: include_bytes!("../../../extensions/export/main.py"),
    },
    BundledFile {
        name: "main.yak.json",
        bytes: include_bytes!("../../../extensions/export/main.yak.json"),
    },
];

const BUNDLED_PLUGINS: &[BundledPlugin] = &[
    BundledPlugin {
        name: "providers",
        files: PROVIDERS,
    },
    BundledPlugin {
        name: "export",
        files: EXPORT,
    },
];

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let digest = crate::core::sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// The file hashes recorded when this binary last installed the plugin. An
/// empty map means the directory is user-owned or the marker is unreadable,
/// in which case existing bundled-name files are never replaced.
fn managed_files(dir: &Path) -> BTreeMap<String, String> {
    let Ok(text) = std::fs::read_to_string(dir.join(MARKER)) else {
        return BTreeMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    value
        .get("files")
        .and_then(Value::as_object)
        .map(|files| {
            files
                .iter()
                .filter_map(|(name, hash)| hash.as_str().map(|h| (name.clone(), h.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn write_bundled(path: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::core::fsx::write_atomic(path, bytes, Some(0o644))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Seed or upgrade one bundled plugin under `home` (the yak user directory).
/// Returns whether anything was written.
fn ensure_plugin_in(home: &Path, plugin: &BundledPlugin) -> Result<bool, String> {
    let dir = home.join("extensions").join(plugin.name);
    let marker_path = dir.join(MARKER);
    let managed = managed_files(&dir);

    // Without a valid marker, adopt a plugin directory only when every
    // bundled filename it already has is byte-identical to the embedded one.
    // That covers an earlier manual install of this same plugin; anything
    // else is the user's own copy and must not be mixed with bundled files.
    if managed.is_empty() && dir.exists() {
        for file in plugin.files {
            let path = dir.join(file.name);
            match std::fs::read(&path) {
                Ok(existing) if existing.as_slice() != file.bytes => return Ok(false),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
            }
        }
    }

    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    let mut next = managed.clone();
    let mut changed = false;
    for file in plugin.files {
        let path = dir.join(file.name);
        let embedded_hash = sha256_hex(file.bytes);
        let existing = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let untouched_bundle = existing.as_deref().is_some_and(|bytes| {
            managed
                .get(file.name)
                .is_some_and(|old| old == &sha256_hex(bytes))
        });
        let up_to_date = existing.as_deref() == Some(file.bytes);
        let write = match existing.as_deref() {
            None => true,
            Some(bytes) if bytes == file.bytes => false,
            Some(_) => untouched_bundle,
        };
        if write && !up_to_date {
            write_bundled(&path, file.bytes)?;
            changed = true;
        }
        if write || up_to_date {
            if next.get(file.name).map(String::as_str) != Some(embedded_hash.as_str()) {
                next.insert(file.name.to_string(), embedded_hash);
                changed = true;
            }
        } else {
            // User-owned or user-edited: leave it alone and stop claiming it.
            next.remove(file.name);
        }
    }

    if !next.is_empty() {
        let marker = json!({ "version": 1, "files": next });
        let mut bytes = serde_json::to_vec_pretty(&marker)
            .map_err(|e| format!("cannot encode bundled plugin marker: {e}"))?;
        bytes.push(b'\n');
        if std::fs::read(&marker_path).ok().as_deref() != Some(bytes.as_slice()) {
            write_bundled(&marker_path, &bytes)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Make every embedded plugin available in the active user extension home
/// before extension discovery runs.
pub fn ensure_bundled_plugins() -> Result<(), String> {
    let home = crate::core::config::user_dir();
    for plugin in BUNDLED_PLUGINS {
        ensure_plugin_in(&home, plugin)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled_dir(home: &Path, plugin: &BundledPlugin) -> PathBuf {
        home.join("extensions").join(plugin.name)
    }

    fn plugin(name: &str) -> &'static BundledPlugin {
        BUNDLED_PLUGINS
            .iter()
            .find(|plugin| plugin.name == name)
            .unwrap()
    }

    #[test]
    fn a_fresh_home_receives_every_bundled_file_and_the_second_run_is_a_no_op() {
        let home = crate::core::testutil::scratch_dir("bundled-plugins-fresh");
        for plugin in BUNDLED_PLUGINS {
            assert!(ensure_plugin_in(&home, plugin).unwrap());
            let dir = bundled_dir(&home, plugin);
            for file in plugin.files {
                assert_eq!(
                    std::fs::read(dir.join(file.name)).unwrap(),
                    file.bytes,
                    "{}/{}",
                    plugin.name,
                    file.name
                );
            }
            assert!(dir.join(MARKER).is_file());
            assert!(!ensure_plugin_in(&home, plugin).unwrap());
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn an_existing_identical_copy_is_adopted_without_rewriting_its_files() {
        let home = crate::core::testutil::scratch_dir("bundled-plugins-adopt");
        for plugin in BUNDLED_PLUGINS {
            let dir = bundled_dir(&home, plugin);
            std::fs::create_dir_all(&dir).unwrap();
            for file in plugin.files {
                std::fs::write(dir.join(file.name), file.bytes).unwrap();
            }
            assert!(ensure_plugin_in(&home, plugin).unwrap());
            assert!(dir.join(MARKER).is_file());
            assert!(!ensure_plugin_in(&home, plugin).unwrap());
        }
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn an_existing_user_maintained_plugin_is_left_completely_untouched() {
        let home = crate::core::testutil::scratch_dir("bundled-plugins-user-owned");
        let providers = plugin("providers");
        let dir = bundled_dir(&home, providers);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.py"), b"# my own providers plugin\n").unwrap();
        std::fs::write(dir.join("notes.txt"), b"keep me\n").unwrap();
        assert!(!ensure_plugin_in(&home, providers).unwrap());
        assert_eq!(
            std::fs::read(dir.join("main.py")).unwrap(),
            b"# my own providers plugin\n"
        );
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"keep me\n");
        assert!(!dir.join("chatgpt.py").exists());
        assert!(!dir.join(MARKER).exists());
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn an_untouched_old_bundle_is_upgraded_while_a_user_edited_file_is_preserved() {
        let home = crate::core::testutil::scratch_dir("bundled-plugins-upgrade");
        let providers = plugin("providers");
        assert!(ensure_plugin_in(&home, providers).unwrap());
        let dir = bundled_dir(&home, providers);

        // Simulate an older bundled release whose recorded hash for
        // presets.json differs from the file now embedded in this binary.
        let stale = b"old bundled presets\n";
        std::fs::write(dir.join("presets.json"), stale).unwrap();
        let marker_path = dir.join(MARKER);
        let mut marker: Value =
            serde_json::from_str(&std::fs::read_to_string(&marker_path).unwrap()).unwrap();
        marker["files"]["presets.json"] = json!(sha256_hex(stale));
        std::fs::write(&marker_path, serde_json::to_vec_pretty(&marker).unwrap()).unwrap();

        // The user edits main.py; another managed file disappears.
        std::fs::write(dir.join("main.py"), b"# user edited main.py\n").unwrap();
        std::fs::remove_file(dir.join("chatgpt.py")).unwrap();

        assert!(ensure_plugin_in(&home, providers).unwrap());
        assert_eq!(
            std::fs::read(dir.join("main.py")).unwrap(),
            b"# user edited main.py\n"
        );
        let presets = PROVIDERS
            .iter()
            .find(|file| file.name == "presets.json")
            .unwrap();
        assert_eq!(
            std::fs::read(dir.join("presets.json")).unwrap(),
            presets.bytes
        );
        let chatgpt = PROVIDERS
            .iter()
            .find(|file| file.name == "chatgpt.py")
            .unwrap();
        assert_eq!(
            std::fs::read(dir.join("chatgpt.py")).unwrap(),
            chatgpt.bytes
        );

        let marker: Value =
            serde_json::from_str(&std::fs::read_to_string(&marker_path).unwrap()).unwrap();
        let files = marker["files"].as_object().unwrap();
        assert!(!files.contains_key("main.py"));
        assert!(files.contains_key("presets.json"));
        assert!(files.contains_key("chatgpt.py"));

        // The edited file is no longer claimed and stays untouched on later runs.
        assert!(!ensure_plugin_in(&home, providers).unwrap());
        assert_eq!(
            std::fs::read(dir.join("main.py")).unwrap(),
            b"# user edited main.py\n"
        );
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn export_is_bundled_alongside_providers_without_touching_a_user_export_plugin() {
        let home = crate::core::testutil::scratch_dir("bundled-plugins-export");
        let export = plugin("export");
        let dir = bundled_dir(&home, export);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.py"), b"# custom export\n").unwrap();
        assert!(!ensure_plugin_in(&home, export).unwrap());
        assert_eq!(
            std::fs::read(dir.join("main.py")).unwrap(),
            b"# custom export\n"
        );
        assert!(!dir.join("main.yak.json").exists());
        assert_eq!(BUNDLED_PLUGINS.len(), 2);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
