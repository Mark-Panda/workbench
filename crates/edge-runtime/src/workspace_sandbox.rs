use std::path::Path;
use std::process::Command;

use anyhow::{anyhow, bail, Result};
use shared_protocol::{AuthorizedCodeWorkspace, WorkbenchStoragePaths};

/// 本地代码目录授权与安全边界校验：
/// - 仅允许选择 `~/ai-workbench/workspace` 下的子目录（经 canonicalize 彻底阻断软链与 `..` 逃逸）；
/// - 校验隔离模式仅允许 `git_worktree | snapshot | read_only`；
/// - 统计 `.aiignore` 规则条目，防止敏感文件暴露。
pub fn validate_and_register_workspace(
    storage: &WorkbenchStoragePaths,
    raw_path: &Path,
    isolation_mode: &str,
) -> Result<AuthorizedCodeWorkspace> {
    if !matches!(isolation_mode, "git_worktree" | "snapshot" | "read_only") {
        bail!("不支持的隔离模式 '{isolation_mode}'");
    }
    let canonical = storage
        .validate_authorized_workspace_dir(raw_path)
        .map_err(|msg| anyhow!("{msg}"))?;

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
        bail!("git_worktree 隔离模式要求目标目录是一个有效的 Git 仓库");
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
    fn rejects_paths_outside_workbench_workspace_and_invalid_modes() {
        let base = std::env::temp_dir().join(format!("aiw_ws_test_{}", ulid::Ulid::generate()));
        let outside =
            std::env::temp_dir().join(format!("aiw_ws_outside_{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&outside).unwrap();

        let storage = WorkbenchStoragePaths::from_root(base.clone()).unwrap();
        let inside = storage.workspace_dir().join("demo-app");
        std::fs::create_dir_all(&inside).unwrap();

        // 合法子目录 + read_only 放行
        let res = validate_and_register_workspace(&storage, &inside, "read_only")
            .expect("dir inside workspace should be allowed");
        assert_eq!(res.isolation_mode, "read_only");
        assert!(Path::new(&res.workspace_path).starts_with(storage.workspace_dir()));

        // 非法模式拒绝
        assert!(validate_and_register_workspace(&storage, &inside, "direct_write").is_err());

        // 外部目录与受保护的 data/ 目录必须拒绝
        assert!(validate_and_register_workspace(&storage, &outside, "read_only").is_err());
        assert!(
            validate_and_register_workspace(&storage, &storage.data_dir(), "read_only").is_err()
        );

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
