use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use anyhow::{Context, bail};

fn script_or_js_runtime(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    let stem = name.split('.').next().unwrap_or_default();
    const RUNTIMES: &[&str] = &[
        "node", "nodejs", "npm", "npx", "bun", "bunx", "deno", "qjs", "quickjs", "jsc", "jjs", "d8", "ts-node", "tsx",
        "wscript", "cscript",
    ];
    RUNTIMES.iter().any(|runtime| {
        stem == *runtime
            || stem.strip_prefix(runtime).is_some_and(|suffix| {
                suffix.starts_with(['-', '_'])
                    && suffix.trim_start_matches(['-', '_']).starts_with(|c: char| c.is_ascii_digit())
            })
    }) || path.extension().is_some_and(|extension| {
        ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "bat", "cmd", "ps1", "sh"]
            .iter()
            .any(|suffix| extension.eq_ignore_ascii_case(suffix))
    })
}

fn has_binary_header(file: &mut std::fs::File) -> std::io::Result<bool> {
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    match magic {
        [0x7f, b'E', b'L', b'F']
        | [0xfe, 0xed, 0xfa, 0xce | 0xcf]
        | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
        | [0xca, 0xfe, 0xba, 0xbe | 0xbf]
        | [0xbe | 0xbf, 0xba, 0xfe, 0xca] => Ok(true),
        [b'M', b'Z', ..] => {
            file.seek(SeekFrom::Start(0x3c))?;
            file.read_exact(&mut magic)?;
            file.seek(SeekFrom::Start(u64::from(u32::from_le_bytes(magic))))?;
            file.read_exact(&mut magic)?;
            Ok(magic == *b"PE\0\0")
        }
        _ => Ok(false),
    }
}

/// This rejects direct script/runtime launches, not behavior inside a native executable.
pub(crate) fn validate_native_program(path: &Path) -> anyhow::Result<()> {
    let canonical = path.canonicalize().with_context(|| format!("Resolving native program {}", path.display()))?;
    if script_or_js_runtime(path) || script_or_js_runtime(&canonical) {
        bail!("Native profile does not launch scripts or JavaScript runtimes: {}", path.display());
    }
    if !canonical.is_file() {
        bail!("Native program is not a regular file: {}", path.display());
    }
    let mut file = std::fs::File::open(canonical)?;
    match has_binary_header(&mut file) {
        Ok(true) => Ok(()),
        Ok(false) => bail!("Native profile requires an ELF, Mach-O, or PE binary: {}", path.display()),
        Err(error) => Err(error).with_context(|| format!("Reading binary header of {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_the_running_binary_and_rejects_scripts() {
        validate_native_program(&std::env::current_exe().unwrap()).unwrap();

        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("extension");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        assert!(validate_native_program(&program).unwrap_err().to_string().contains("requires an ELF"));

        let runtime = directory.path().join("deno-2.exe");
        std::fs::write(&runtime, b"\x7fELF").unwrap();
        assert!(validate_native_program(&runtime).unwrap_err().to_string().contains("JavaScript runtimes"));
    }

    #[cfg(unix)]
    #[test]
    fn checks_the_name_of_a_symlink_target() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("node");
        let symlink = directory.path().join("plugin");
        std::fs::write(&runtime, b"\x7fELF").unwrap();
        std::os::unix::fs::symlink(&runtime, &symlink).unwrap();
        assert!(validate_native_program(&symlink).unwrap_err().to_string().contains("JavaScript runtimes"));
    }
}
