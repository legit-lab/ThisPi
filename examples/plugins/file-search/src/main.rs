use std::path::Path;
use std::process::ExitCode;

use pi_ext_sdk::Error;
use pi_ext_sdk::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Search {
    name: String,
}

fn allowed_directory(name: &str) -> bool {
    !matches!(name, ".git" | "target" | "node_modules")
}

fn find(root: &Path, query: &str, cancelled: impl Fn() -> bool) -> pi_ext_sdk::Result<String> {
    let query = query.trim().to_lowercase();
    if query.is_empty() || query.len() > 256 {
        return Err(Error::invalid_params("Enter a filename substring of 1–256 bytes"));
    }
    let mut directories = vec![root.to_path_buf()];
    let mut matches = Vec::new();
    let mut visited = 0;
    let mut limited = false;
    'search: while let Some(dir) = directories.pop() {
        for entry in std::fs::read_dir(&dir)? {
            if cancelled() {
                return Err(Error::cancelled());
            }
            visited += 1;
            if visited > 5_000 || matches.len() >= 50 {
                limited = true;
                break 'search;
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            let file_name = entry.file_name();
            let name = file_name.to_string_lossy();
            if kind.is_dir() && allowed_directory(&name) {
                directories.push(entry.path());
            } else if kind.is_file() && name.to_lowercase().contains(&query) {
                matches.push(entry.path().strip_prefix(root)?.display().to_string());
            }
        }
    }
    matches.sort();
    if matches.is_empty() {
        matches.push("No matching filenames.".into());
    }
    if limited {
        matches.push("Search reached the entry or result limit.".into());
    }
    Ok(matches.join("\n"))
}

fn main() -> ExitCode {
    Extension::new("file-search")
        .tool(
            ToolSpec::new("thispi_find_file", "Find filenames in this workspace").parameters(json!({
                "type":"object", "required":["name"], "properties":{"name":{"type":"string"}}
            })),
            |args: Search, ctx: ToolCtx| async move {
                let root = ctx.host().cwd();
                tokio::task::spawn_blocking(move || find(&root, &args.name, || ctx.is_cancelled())).await?
            },
        )
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_real_files_and_validates_the_query() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(find(root, "readme.md", || false).unwrap().contains("README.md"));
        assert_eq!(find(root, " ", || false).unwrap_err().code(), -32602);
        assert!(find(root, "readme", || true).unwrap_err().is_cancelled());
        assert!(!allowed_directory("node_modules"));
    }
}
