use std::collections::HashSet;
use std::path::{Path, PathBuf};

use shared_protocol::{CodingCliCandidate, CodingCliKind};

const INVENTORY: [(CodingCliKind, &str, &str); 4] = [
    (CodingCliKind::ClaudeCode, "claude", "claude-agent-acp"),
    (CodingCliKind::Codex, "codex", "codex-acp"),
    (CodingCliKind::GeminiCli, "gemini", "gemini"),
    (CodingCliKind::OpenCode, "opencode", "opencode"),
];

/// Inspect known executable names only; discovery never executes binaries, reads
/// their settings or logs, or attaches a local path to a cloud payload.
pub fn discover_coding_clis() -> Vec<CodingCliCandidate> {
    let mut paths: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    #[cfg(unix)]
    {
        paths.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            paths.extend(
                [".local/bin", ".cargo/bin", ".bun/bin", ".opencode/bin"].map(|p| home.join(p)),
            );
        }
    }
    #[cfg(windows)]
    if let Some(home) = std::env::var_os("APPDATA").map(PathBuf::from) {
        paths.push(home.join("npm"));
    }
    let mut seen = HashSet::new();
    paths.retain(|p| p.is_absolute() && seen.insert(p.clone()));
    discover_in(&paths)
}

fn discover_in(paths: &[PathBuf]) -> Vec<CodingCliCandidate> {
    INVENTORY
        .into_iter()
        .filter_map(|(kind, cli, acp)| {
            let installed = paths.iter().any(|dir| command_exists(dir, cli));
            let entrypoint = paths.iter().any(|dir| command_exists(dir, acp));
            (installed || entrypoint).then_some(CodingCliCandidate {
                kind,
                acp_entrypoint_detected: entrypoint,
            })
        })
        .collect()
}

fn command_exists(dir: &Path, name: &str) -> bool {
    #[cfg(windows)]
    {
        ["exe", "cmd", "bat"]
            .into_iter()
            .any(|ext| dir.join(format!("{name}.{ext}")).is_file())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        dir.join(name)
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    #[test]
    fn discovers_adapter_only_and_never_runs_any_binary() {
        let dir = std::env::temp_dir().join(format!("wb-cli-{}", ulid::Ulid::generate()));
        fs::create_dir(&dir).unwrap();
        let codex = dir.join("codex-acp");
        fs::write(&codex, "not a valid executable").unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o700)).unwrap();
        let claude = dir.join("claude");
        fs::write(&claude, "not executable").unwrap();
        assert_eq!(
            discover_in(std::slice::from_ref(&dir)),
            [CodingCliCandidate {
                kind: CodingCliKind::Codex,
                acp_entrypoint_detected: true
            }],
        );
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            discover_in(std::slice::from_ref(&dir))[0],
            CodingCliCandidate {
                kind: CodingCliKind::ClaudeCode,
                acp_entrypoint_detected: false
            },
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
