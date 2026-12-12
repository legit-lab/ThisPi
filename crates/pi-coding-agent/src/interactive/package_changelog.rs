use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::agent_session::AgentSession;
use crate::packages::manifest::{contained_package_file, read_package_json};
use crate::platform::changelog::{get_new_entries, parse_changelog};
use crate::resources::{SourceInfo, SourceOrigin, SourceScope};
use crate::settings::SettingsManager;

const VERSIONS_KEY: &str = "extensionChangelogVersions";

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Update {
    pub name: String,
    pub version: String,
    pub markdown: String,
}

pub(super) fn startup_updates(session: &AgentSession) -> Vec<Update> {
    if session.with_state(|state| !state.messages.is_empty()) {
        return Vec::new();
    }
    let Some(runner) = session.extension_runner() else { return Vec::new() };
    let sources: Vec<_> = runner
        .registry()
        .extensions
        .iter()
        .filter_map(|extension| SourceInfo::deserialize(&extension.source_info).ok())
        .collect();
    package_updates(session.settings(), &sources)
}

fn package_updates(settings: &SettingsManager, sources: &[SourceInfo]) -> Vec<Update> {
    let settings_snapshot = settings.settings();
    let saved = settings_snapshot.extra.get(VERSIONS_KEY).and_then(Value::as_object);
    let mut seen = HashSet::new();
    let mut updates = Vec::new();
    for source in sources {
        if source.origin != SourceOrigin::Package || source.scope == SourceScope::Temporary {
            continue;
        }
        let (Some(root), Some(path)) = (source.base_dir.as_deref(), source.changelog_path.as_deref()) else {
            continue;
        };
        if !seen.insert((source.source.as_str(), source.scope)) {
            continue;
        }
        let root = Path::new(root);
        let Some(path) = contained_package_file(root, Path::new(path)) else { continue };
        let key = source.package_key();
        let Some(package) = read_package_json(&root.join("package.json")) else { continue };
        let Some(version) = package.get("version").and_then(nonempty_string) else { continue };
        let previous = saved.and_then(|versions| versions.get(&key)).and_then(nonempty_string);
        let previous = previous.and_then(version_prefix);
        if let Some(previous) = previous {
            let Ok(text) = std::fs::read_to_string(path) else { continue };
            let entries = get_new_entries(&parse_changelog(&text), previous);
            if entries.is_empty() {
                continue;
            }
            let name = package.get("name").and_then(nonempty_string).unwrap_or(&source.source);
            let sections: Vec<_> = entries
                .iter()
                .filter_map(|entry| entry.content.strip_prefix("## "))
                .map(|section| format!("## {name} {}", section.trim_start()))
                .collect();
            updates.push(Update { name: name.into(), version: version.into(), markdown: sections.join("\n\n") });
        }
        settings.set_global_nested(VERSIONS_KEY, &key, Some(Value::from(version)));
    }
    updates
}

fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn version_prefix(value: &str) -> Option<&str> {
    let value = value.trim();
    let value = value.strip_prefix('v').unwrap_or(value);
    let (major, rest) = value.split_once('.')?;
    let (minor, patch) = rest.split_once('.')?;
    if !major.bytes().chain(minor.bytes()).all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let patch_len = patch.bytes().take_while(u8::is_ascii_digit).count();
    let end = major.len() + minor.len() + patch_len + 2;
    major.parse::<u64>().ok()?;
    minor.parse::<u64>().ok()?;
    patch[..patch_len].parse::<u64>().ok()?;
    Some(&value[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resources::source_info::{PathMetadata, create_source_info};
    use serde_json::json;

    #[test]
    fn package_changelog_versions_are_scoped_and_reread() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("CHANGELOG.md");
        let manifest = root.path().join("package.json");
        std::fs::write(&path, "## [1.0.0]\n\n- First release").unwrap();
        let write_version = |version: &str| {
            std::fs::write(&manifest, json!({"name":"demo", "version":version}).to_string()).unwrap();
        };
        write_version("1.0.0");
        let mut metadata =
            PathMetadata::new(r"a\b", SourceScope::User, SourceOrigin::Package).with_base_dir(root.path());
        metadata.changelog_path = Some(path.clone());
        let user = create_source_info("native:demo/one", &metadata);
        let duplicate = create_source_info("native:demo/two", &metadata);
        let project = SourceInfo { scope: SourceScope::Project, ..user.clone() };
        let temporary = SourceInfo { scope: SourceScope::Temporary, ..user.clone() };
        let top_level = SourceInfo { source: "local".into(), origin: SourceOrigin::TopLevel, ..user.clone() };
        let settings = SettingsManager::in_memory(json!({"extensionChangelogVersions":{"other":"2.0.0"}}));
        let keys = (user.package_key(), project.package_key());
        assert_eq!(keys.0, r#"{"source":"a\\b","scope":"user"}"#);
        let sources = [user, duplicate, project, temporary, top_level];
        assert!(package_updates(&settings, &sources).is_empty());
        let saved = || settings.global_settings().extra[VERSIONS_KEY].clone();
        assert_eq!(saved(), json!({(keys.0.as_str()):"1.0.0", (keys.1.as_str()):"1.0.0", "other":"2.0.0"}));

        write_version("1.1.0-20261020.7");
        std::fs::write(&path, "## [1.1.0]\n\n- Added a feature\n\n## [1.0.0]\n\n- First release").unwrap();
        let updates = package_updates(&settings, &sources);
        assert_eq!(updates.len(), 2, "one notice for each scope");
        assert!(updates.iter().all(|update| update.markdown == "## demo [1.1.0]\n\n- Added a feature"));
        assert_eq!(saved()[&keys.0], "1.1.0-20261020.7");
        assert!(package_updates(&settings, &sources).is_empty());

        settings.set_global_nested(VERSIONS_KEY, &keys.0, Some(json!("latest")));
        assert!(package_updates(&settings, &sources).is_empty());
        assert_eq!(saved()[&keys.0], "1.1.0-20261020.7");
        write_version("1.2.0");
        assert!(package_updates(&settings, &sources).is_empty());
        assert_eq!(saved()[&keys.0], "1.1.0-20261020.7");
    }
}
