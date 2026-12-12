use anyhow::{Context, ensure};

use super::cli::{PackageCommandOptions, run_package_command};
use super::cli_support::Io;
use super::marketplace::{Marketplace, UpdateOutcome};
use super::plugin_local::{ActionArgs, local_action, one, require_trust};
use super::plugin_manifest::validate_id;
use super::source::{ParsedSource, parse_source};
use crate::resources::brand::APP_NAME;

fn help() -> String {
    format!(
        "Usage: {APP_NAME} plugin <command>\n\n\
        create <id>                       Scaffold a Rust plugin\n\
        build|test [directory]            Run Cargo build --release or Cargo test\n\
        validate|inspect [path]           Check or print a manifest or bundle\n\
        package [directory] [--binary <path>]\n\
        install|update <path|marketplace:spec> --trust [--binary <path>]\n\
        remove <id|marketplace:spec>      Remove a plugin\n\
        list | enable|disable <id>        Manage extension activation\n\
        search [query] | info <spec>      Browse the signed marketplace\n\
        --version                         Show the protocol and scaffold SDK versions"
    )
}

pub(super) async fn run(args: &[String], options: &PackageCommandOptions, io: &Io) -> i32 {
    let Some((action, rest)) = args.split_first() else {
        io.line(&help());
        return 0;
    };
    if args.iter().any(|arg| matches!(arg.as_str(), "--help" | "-h")) {
        io.line(&help());
        return 0;
    }
    match run_action(action, rest, options, io).await {
        Ok(code) => code,
        Err(error) => {
            io.error(&format!("Error: {error:#}"));
            1
        }
    }
}

async fn run_action(action: &str, args: &[String], options: &PackageCommandOptions, io: &Io) -> anyhow::Result<i32> {
    if matches!(action, "list" | "enable" | "disable") {
        let mut translated = if action == "list" {
            ensure!(args.is_empty(), "Usage: {APP_NAME} plugin list");
            vec!["--extensions".into()]
        } else {
            let id = one(args).context("Expected a plugin ID")?;
            let plugin = options.agent_dir.join("plugins").join(id).join("package.json");
            let managed = validate_id(id).is_ok() && tokio::fs::try_exists(plugin).await?;
            let reference = if managed { format!("native:{id}/{id}") } else { id.to_string() };
            vec!["--extensions".into(), format!("--{action}"), reference]
        };
        translated.push("--no-approve".into());
        let local_options = PackageCommandOptions { offline: Some(true), ..options.clone() };
        return Ok(super::config_cmd::run(&translated, &local_options, None, io).await);
    }
    if matches!(action, "search" | "info") {
        return Ok(super::cli_marketplace::run(action, args, options, io).await);
    }
    if matches!(action, "install" | "update" | "remove") && args.iter().any(|arg| arg.starts_with("marketplace:")) {
        let parsed = ActionArgs::parse(args)?;
        if action != "remove" {
            require_trust(&parsed)?;
        }
        ensure!(parsed.binary.is_none(), "--binary is for local plugins");
        let source = parsed.path.context("Expected marketplace:<name>[@<tag>]")?;
        ensure!(source.starts_with("marketplace:"), "Expected marketplace:<name>[@<tag>]");
        if action == "update" {
            let ParsedSource::Marketplace { name, tag } = parse_source(source) else {
                anyhow::bail!("Invalid marketplace source {source:?}");
            };
            ensure!(tag.is_none(), "Update takes an unpinned marketplace source. Use install to select a release tag.");
            let marketplace = Marketplace::new(
                options.agent_dir.clone(),
                options.http_client.clone().unwrap_or_else(pi_ai::http::no_redirect_client),
                options.offline.unwrap_or_else(super::is_offline_mode_enabled),
            );
            let message = match marketplace.update(&name).await? {
                UpdateOutcome::Updated(_) => format!("Updated {name}.{}", super::APPLY_HINT),
                UpdateOutcome::UpToDate(_) => format!("{name} is up to date"),
                UpdateOutcome::Pinned { tag, .. } => format!("{name} is pinned to {tag}"),
            };
            io.line(&message);
            return Ok(0);
        }
        return Ok(run_package_command(&[action.into(), source.into(), "--no-approve".into()], options)
            .await
            .unwrap_or(1));
    }
    let (action, args, options) = (action.to_owned(), args.to_vec(), options.clone());
    let message = tokio::task::spawn_blocking(move || local_action(&action, &args, &options.cwd, &options)).await??;
    if let Some(message) = message {
        io.line(&message);
    }
    Ok(0)
}
