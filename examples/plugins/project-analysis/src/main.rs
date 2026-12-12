use std::io::ErrorKind;
use std::path::Path;
use std::process::ExitCode;

use pi_ext_sdk::prelude::*;

const MARKERS: &[(&str, &str)] = &[
    ("Cargo.toml", "Rust (Cargo)"),
    ("Cargo.lock", "Cargo lockfile"),
    ("package.json", "JavaScript package"),
    ("package-lock.json", "npm lockfile"),
    ("pnpm-lock.yaml", "pnpm lockfile"),
    ("yarn.lock", "Yarn lockfile"),
    ("pyproject.toml", "Python project"),
    ("uv.lock", "uv lockfile"),
    ("go.mod", "Go module"),
    ("go.sum", "Go sum file"),
    ("CMakeLists.txt", "CMake project"),
    ("Directory.Build.props", ".NET build properties"),
];

fn analyze(root: &Path) -> std::io::Result<String> {
    if !std::fs::metadata(root)?.is_dir() {
        return Err(std::io::Error::new(ErrorKind::NotADirectory, "Workspace root must be a directory"));
    }
    let mut markers = Vec::new();
    for (file, kind) in MARKERS {
        match std::fs::symlink_metadata(root.join(file)) {
            Ok(metadata) if metadata.is_file() => markers.push(format!("{kind}: {file}")),
            Ok(_) => (),
            Err(error) if error.kind() == ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
    }
    Ok(if markers.is_empty() {
        "No recognized build markers in the workspace root.".into()
    } else {
        markers.join("\n")
    })
}

fn main() -> ExitCode {
    Extension::new("project-analysis")
        .tool(
            ToolSpec::new("thispi_project_analysis", "Identify workspace build systems and lockfiles"),
            |_args: Value, ctx: ToolCtx| async move {
                let root = ctx.host().cwd();
                Ok(tokio::task::spawn_blocking(move || analyze(&root)).await??)
            },
        )
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_build_files_and_requires_a_directory() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let result = analyze(root).unwrap();
        assert!(result.contains("Rust (Cargo): Cargo.toml"));
        assert!(result.contains("JavaScript package: package.json"));
        assert!(analyze(&root.join("README.md")).is_err());
    }
}
