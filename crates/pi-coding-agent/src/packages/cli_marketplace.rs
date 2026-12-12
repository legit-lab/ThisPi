use super::cli::PackageCommandOptions;
use super::cli_support::Io;
use super::marketplace::{InstalledPackage, Marketplace, MarketplaceCatalog, MarketplaceEntry, validate_name};

pub(super) async fn run(action: &str, args: &[String], options: &PackageCommandOptions, io: &Io) -> i32 {
    let valid = args.len() <= 1 && (action != "info" || args.len() == 1);
    if !valid || args.first().is_some_and(|arg| arg.starts_with('-')) {
        io.error(if action == "info" {
            "Usage: pi extensions info <name>[@<tag>]"
        } else {
            "Usage: pi extensions search [query]"
        });
        return 1;
    }
    let marketplace = Marketplace::new(
        options.agent_dir.clone(),
        options.http_client.clone().unwrap_or_else(pi_ai::http::no_redirect_client),
        options.offline.unwrap_or_else(super::is_offline_mode_enabled),
    );
    match browse(&marketplace, action, args.first().map(String::as_str)).await {
        Ok(text) => {
            io.line(&text);
            0
        }
        Err(error) => {
            io.error(&format!("Error: {error:#}"));
            1
        }
    }
}

async fn browse(marketplace: &Marketplace, action: &str, query: Option<&str>) -> anyhow::Result<String> {
    let query = query.unwrap_or_default();
    if action == "info" {
        let spec = query.strip_prefix("marketplace:").unwrap_or(query);
        let (name, tag) = spec.split_once('@').map_or((spec, None), |(name, tag)| (name, Some(tag)));
        validate_name("extension", name)?;
        return render_info(&marketplace.browse(tag).await?, name, tag);
    }
    let catalog = marketplace.browse(None).await?;
    Ok(render_search(&catalog.index.extensions, &catalog.installed, query))
}

fn render_info(catalog: &MarketplaceCatalog, name: &str, tag: Option<&str>) -> anyhow::Result<String> {
    let index = &catalog.index;
    let entry = index.entry(name).ok_or_else(|| anyhow::anyhow!("Marketplace extension not found: {name}"))?;
    let installed = catalog.installed(name).map_or_else(
        || "no".to_string(),
        |package| format!("{} ({})", package.tag, if package.pinned { "pinned" } else { "tracks latest" }),
    );
    let available: Vec<_> =
        entry.platforms.iter().map(String::as_str).filter(|target| index.asset(entry, target).is_some()).collect();
    let platforms = if available.is_empty() { "none".to_string() } else { available.join(", ") };
    let host = catalog.target.map_or_else(
        || "unsupported".to_string(),
        |target| {
            let status = if available.contains(&target) { "available" } else { "unavailable" };
            format!("{target} ({status})")
        },
    );
    let mut lines = vec![
        format!("{} ({name})", entry.display_name),
        entry.description.clone(),
        format!("Version: {}", entry.version),
        format!("Repository: {}", index.repository),
    ];
    if let Some(publisher) = &entry.publisher {
        lines.push(format!("Publisher: {publisher}"));
    }
    lines.extend([
        format!("Release: {}", index.tag),
        format!("Protocol: {}", index.protocol_version),
        format!("Minimum pi version: {}", index.min_pi_version),
        "Index signature: verified (Ed25519)".to_string(),
        format!("Installed: {installed}"),
        format!("Platforms: {platforms}"),
        format!("This platform: {host}"),
        format!("Tags: {}", entry.tags.join(", ")),
    ]);
    if !index.release_history.is_empty() {
        lines.push(format!("Release history: {}", index.release_history.join(", ")));
    }
    let spec = tag.map_or_else(|| name.to_string(), |tag| format!("{name}@{tag}"));
    lines.push(format!("Install: pi install marketplace:{spec}"));
    Ok(lines.join("\n"))
}

fn render_search(entries: &[MarketplaceEntry], installed: &[InstalledPackage], query: &str) -> String {
    let query = query.to_lowercase();
    let lines: Vec<_> = entries
        .iter()
        .filter(|entry| {
            [&entry.name, &entry.display_name, &entry.description]
                .into_iter()
                .chain(entry.tags.iter())
                .chain(entry.publisher.iter())
                .any(|text| text.to_lowercase().contains(&query))
        })
        .map(|entry| {
            let state = installed
                .iter()
                .find(|package| package.name == entry.name)
                .map_or(String::new(), |package| format!(" [installed: {}]", package.tag));
            format!("{} ({}){state}\n  {}", entry.name, entry.version, entry.description)
        })
        .collect();
    if lines.is_empty() { "No marketplace extensions found.".into() } else { lines.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packages::{CommandOutput, run_config_command, run_package_command};

    #[tokio::test]
    async fn marketplace_commands_validate_arguments_and_honor_offline() {
        let dir = tempfile::tempdir().unwrap();
        let mut options = PackageCommandOptions::new(dir.path().join("project"), dir.path().join("agent"));
        options.offline = Some(true);
        options.home = dir.path().into();
        let (stderr, errors) = CommandOutput::capture();
        options.stderr = stderr;
        options.stdout = CommandOutput::capture().0;
        for args in [
            vec!["extensions", "info"],
            vec!["extensions", "search", "a", "b"],
            vec!["extensions", "info", "--unknown"],
        ] {
            let args = args.into_iter().map(String::from).collect::<Vec<_>>();
            assert_eq!(run_config_command(&args, &options, None).await, Some(1));
            assert!(String::from_utf8(std::mem::take(&mut *errors.lock().unwrap())).unwrap().contains("Usage:"));
        }
        for args in [
            vec!["extensions", "search"],
            vec!["extensions", "info", "todo"],
            vec!["extensions", "install", "marketplace:todo"],
            vec!["install", "marketplace:todo"],
        ] {
            let args = args.into_iter().map(String::from).collect::<Vec<_>>();
            let code = if args[0] == "extensions" {
                run_config_command(&args, &options, None).await
            } else {
                run_package_command(&args, &options).await
            };
            assert_eq!(code, Some(1));
            let error = String::from_utf8(std::mem::take(&mut *errors.lock().unwrap())).unwrap();
            assert!(error.to_lowercase().contains("offline"), "{error}");
        }
        assert!(!options.agent_dir.join("marketplace/packages/todo/package.json").exists());
    }

    #[test]
    fn search_matches_name_description_and_tags() {
        let entries: Vec<MarketplaceEntry> = serde_json::from_value(serde_json::json!([
            {"name":"todo", "displayName":"Todo", "description":"Manage tasks", "version":"1.0.0",
             "publisher":"Community", "binary":"pi-rust-ext", "args":["todo"], "tags":["productivity"], "platforms":[]}
        ]))
        .unwrap();
        for query in ["TODO", "tasks", "PRODUCTIVITY", "community", ""] {
            assert!(render_search(&entries, &[], query).contains("todo (1.0.0)"));
        }
        assert_eq!(render_search(&entries, &[], "unmatched"), "No marketplace extensions found.");
    }

    #[tokio::test]
    async fn info_shows_signed_registry_metadata_and_inspects_a_pinned_release() {
        use crate::packages::marketplace_test_support::MockMarketplace;
        use serde_json::json;

        let mock = MockMarketplace::start().await;
        let dir = tempfile::tempdir().unwrap();
        let marketplace = mock.marketplace(dir.path(), false);
        mock.publish(&mock.release("v1.0.0", &["todo"], "v1"), false);
        marketplace.install("todo", Some("v1.0.0")).await.unwrap();
        let mut latest = mock.release("v2.0.0", &["todo"], "v2");
        latest["repository"] = json!("community/plugins");
        latest["extensions"][0]["publisher"] = json!("Community");
        latest["releaseHistory"] = json!(["v2.0.0", "v1.0.0"]);
        mock.publish(&latest, true);

        let info = browse(&marketplace, "info", Some("todo")).await.unwrap();
        for line in [
            "Repository: community/plugins",
            "Publisher: Community",
            "Protocol: 1",
            "Minimum pi version: 0.1.0",
            "Index signature: verified (Ed25519)",
            "Installed: v1.0.0 (pinned)",
            "Release history: v2.0.0, v1.0.0",
            "Install: pi install marketplace:todo",
        ] {
            assert!(info.lines().any(|actual| actual == line), "{info}");
        }
        let host = crate::packages::marketplace::host_target().unwrap();
        assert!(info.contains(&format!("This platform: {host} (available)")), "{info}");
        let pinned = browse(&marketplace, "info", Some("marketplace:todo@v1.0.0")).await.unwrap();
        assert!(pinned.contains("Release: v1.0.0\n"), "{pinned}");
        assert!(pinned.ends_with("Install: pi install marketplace:todo@v1.0.0"), "{pinned}");
    }
}
