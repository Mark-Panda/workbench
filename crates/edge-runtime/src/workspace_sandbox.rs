use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};
use shared_protocol::AuthorizedCodeWorkspace;

/// 本地代码目录授权与安全边界校验（04 专册 §3.5）：
/// - `canonicalize()` 消除软链逃逸；
/// - 校验隔离模式仅允许 `git_worktree | snapshot | read_only`；
/// - 统计 `.aiignore` 规则条目，防止密钥文件暴露给后续本地工具。
pub fn validate_and_register_workspace(
    raw_path: &Path,
    isolation_mode: &str,
) -> Result<AuthorizedCodeWorkspace> {
    if !matches!(isolation_mode, "git_worktree" | "snapshot" | "read_only") {
        bail!("unsupported isolation_mode '{isolation_mode}'");
    }
    let canonical = std::fs::canonicalize(raw_path)
        .with_context(|| format!("workspace path does not exist: {}", raw_path.display()))?;
    if !canonical.is_dir() {
        bail!("authorized workspace path must be a directory");
    }

    let git_branch = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&canonical)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            Command::new("git")
                .args(["symbolic-ref", "--short", "HEAD"])
                .current_dir(&canonical)
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty())
        });

    if isolation_mode == "git_worktree" && git_branch.is_none() {
        bail!("git_worktree isolation requires a valid git repository");
    }

    let aiignore_path = canonical.join(".aiignore");
    let aiignore_count = std::fs::read_to_string(&aiignore_path)
        .map(|text| {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .count()
        })
        .unwrap_or(0);

    Ok(AuthorizedCodeWorkspace {
        workspace_path: canonical.to_string_lossy().to_string(),
        isolation_mode: isolation_mode.to_string(),
        git_branch,
        aiignore_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_isolation_mode_and_nonexistent_path() {
        assert!(validate_and_register_workspace(Path::new("/tmp"), "direct_write").is_err());
        assert!(
            validate_and_register_workspace(Path::new("/nonexistent/path/xyz"), "read_only")
                .is_err()
        );
    }

    #[test]
    fn validates_read_only_directory() {
        let dir = std::env::temp_dir();
        let res = validate_and_register_workspace(&dir, "read_only").expect("temp dir valid");
        assert_eq!(res.isolation_mode, "read_only");
        assert!(!res.workspace_path.is_empty());
    }
}
