//! Custom update commands run only from the user's environment or global settings.

use std::io::Write;
use std::time::Duration;

use super::{SelfUpdateOptions, SelfUpdateOutcome, plan_self_update};
use crate::packages::{CommandRunner, CommandSpec, ProcessRunner};
use crate::resources::brand::APP_NAME;

pub(crate) fn configured_argv(env: Option<&str>, setting: Option<Vec<String>>) -> Option<Vec<String>> {
    let env: Vec<String> = env.unwrap_or_default().split_whitespace().map(str::to_owned).collect();
    if env.is_empty() { setting.filter(|args| !args.is_empty()) } else { Some(env) }
}

fn update_spec(argv: Vec<String>, version: &str) -> anyhow::Result<CommandSpec> {
    let package = env!("CARGO_PKG_NAME");
    let install_spec = format!("{package}@{version}");
    let expand = |arg: String| {
        arg.replace("{packageName}", package).replace("{version}", version).replace("{installSpec}", &install_spec)
    };
    let mut args = argv.into_iter().map(expand);
    let program = args
        .next()
        .filter(|program| !program.is_empty())
        .ok_or_else(|| anyhow::anyhow!("Empty self-update command"))?;
    Ok(CommandSpec::new(program, args))
}

async fn installed_version(runner: &dyn CommandRunner, program: &str) -> Option<String> {
    let spec = CommandSpec::new(program, ["--version"]).with_timeout(Duration::from_secs(10));
    runner.capture(&spec).await.ok().filter(|version| !version.is_empty())
}

pub(super) async fn run_with(
    options: &SelfUpdateOptions,
    argv: Vec<String>,
    runner: &dyn CommandRunner,
    out: &mut (dyn Write + Send),
) -> anyhow::Result<()> {
    let plan = plan_self_update(&options.source, &options.current_version, options.force, &options.cancel).await?;
    if !plan.should_run {
        writeln!(out, "{}", SelfUpdateOutcome::UpToDate { version: plan.current_version }.message())?;
        return Ok(());
    }
    if let Some(note) = plan.notes().filter(|note| !note.trim().is_empty()) {
        writeln!(out, "{note}")?;
    }
    let target = plan.latest_version();
    let spec = update_spec(argv, target)?;
    let display = spec.display();
    writeln!(out, "Updating {APP_NAME} with {display}...")?;
    out.flush()?;
    tokio::select! {
        biased;
        () = options.cancel.cancelled() => return Err(super::UpdateError::Cancelled.into()),
        result = runner.run(&spec) => result?,
    }
    let installed = match installed_version(runner, &options.executable.to_string_lossy()).await {
        Some(installed) if installed == target => Some(installed),
        _ => installed_version(runner, APP_NAME).await,
    };
    if installed.as_deref() == Some(target) {
        writeln!(out, "Updated {APP_NAME} from {} to {target}", options.current_version)?;
    } else {
        let installed = installed.as_deref().unwrap_or("no version");
        writeln!(out, "Ran {display}, but `{APP_NAME} --version` reports {installed}, not {target}.")?;
    }
    Ok(())
}

pub(crate) async fn run(
    options: &SelfUpdateOptions,
    argv: Vec<String>,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
) -> i32 {
    match run_with(options, argv, &ProcessRunner::default(), out).await {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(err, "Error: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_arguments_and_prefers_environment() {
        let setting = vec!["local updater".into(), "dir with spaces".into()];
        assert_eq!(
            configured_argv(Some("  wrapped\t{installSpec} "), Some(setting.clone())),
            Some(vec!["wrapped".into(), "{installSpec}".into()])
        );
        assert_eq!(configured_argv(Some("  "), Some(setting.clone())), Some(setting.clone()));
        assert_eq!(update_spec(setting, "1.2.3").unwrap().args, ["dir with spaces"]);
        assert_eq!(
            update_spec(vec!["cmd".into(), "{installSpec}".into(), "v{version}".into()], "1.2.3").unwrap().args,
            ["pi-coding-agent@1.2.3", "v1.2.3"]
        );
    }
}
