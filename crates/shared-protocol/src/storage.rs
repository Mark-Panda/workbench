use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const DEFAULT_STORAGE_DIR_NAME: &str = "ai-workbench";
pub const STORAGE_HOME_ENV_VAR: &str = "WORKBENCH_HOME";
const MARKER_FILE_NAME: &str = ".ai-workbench-root";

/// 客户端统一受控存储路径快照（用于向桌面 UI 展示当前存储根与各子目录）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePathsInfo {
    pub root_dir: String,
    pub data_dir: String,
    pub artifacts_dir: String,
    pub scripts_builtin_dir: String,
    pub scripts_custom_dir: String,
    pub skills_dir: String,
    pub exports_dir: String,
    pub tmp_dir: String,
    pub workspace_dir: String,
}

/// 纯本地客户端唯一受控存储边界（默认 `~/ai-workbench`，测试可通过 `WORKBENCH_HOME` 覆盖）。
///
/// 目录分层：
/// - `data/`            SQLite 数据库（引擎独占，禁止 Agent/脚本读写）
/// - `artifacts/`       自动化测试截图与证据
/// - `scripts/builtin/` 客户端内置脚本（如 Playwright runner，自动同步）
/// - `scripts/custom/`  用户与 Agent 生成的自定义脚本
/// - `skills/`          通过压缩包导入的 SKILL 资源包（附带脚本/参考文档等）
/// - `exports/`         导出的思维导图、测试报告等
/// - `tmp/`             设备截屏/控件树临时缓存（自动清理）
/// - `workspace/`       唯一允许授权本地代码目录与 Agent 文件读写的沙箱区
#[derive(Debug, Clone)]
pub struct WorkbenchStoragePaths {
    root: PathBuf,
}

impl WorkbenchStoragePaths {
    /// 解析默认客户端存储根目录：优先读取 `WORKBENCH_HOME`（非空），否则固定为 `~/ai-workbench`。
    pub fn default_home() -> Result<Self, String> {
        if let Ok(override_dir) = std::env::var(STORAGE_HOME_ENV_VAR) {
            let trimmed = override_dir.trim();
            if !trimmed.is_empty() {
                return Self::from_root(PathBuf::from(trimmed));
            }
        }
        let home = resolve_user_home_dir()
            .ok_or_else(|| "无法解析当前用户主目录（HOME / USERPROFILE 未设置）".to_string())?;
        Self::from_root(home.join(DEFAULT_STORAGE_DIR_NAME))
    }

    /// 以指定目录构造受控存储根（自动创建分层子目录、根目录标记及 `.gitignore` 并 canonicalize）。
    pub fn from_root(root: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&root)
            .map_err(|e| format!("无法创建存储根目录 {}: {e}", root.display()))?;
        let canonical_root = fs::canonicalize(&root)
            .map_err(|e| format!("无法规范化存储根目录 {}: {e}", root.display()))?;

        let instance = Self {
            root: canonical_root,
        };
        instance.ensure_layout()?;
        Ok(instance)
    }

    fn ensure_layout(&self) -> Result<(), String> {
        for dir in [
            self.data_dir(),
            self.artifacts_dir(),
            self.scripts_builtin_dir(),
            self.scripts_custom_dir(),
            self.skills_dir(),
            self.exports_dir(),
            self.tmp_dir(),
            self.workspace_dir(),
        ] {
            fs::create_dir_all(&dir)
                .map_err(|e| format!("无法初始化目录 {}: {e}", dir.display()))?;
        }

        let marker = self.root.join(MARKER_FILE_NAME);
        if !marker.exists() {
            let _ = fs::write(
                &marker,
                "AI Workbench local storage root. Managed by AI Workbench desktop client.\n",
            );
        }

        let gitignore = self.root.join(".gitignore");
        if !gitignore.exists() {
            let _ = fs::write(&gitignore, "data/\ntmp/\n*.db\n*.db-wal\n*.db-shm\n");
        }
        Ok(())
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    pub fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir().join("workbench.db")
    }

    pub fn artifacts_dir(&self) -> PathBuf {
        self.root.join("artifacts")
    }

    pub fn scripts_dir(&self) -> PathBuf {
        self.root.join("scripts")
    }

    pub fn scripts_builtin_dir(&self) -> PathBuf {
        self.scripts_dir().join("builtin")
    }

    pub fn scripts_custom_dir(&self) -> PathBuf {
        self.scripts_dir().join("custom")
    }

    pub fn skills_dir(&self) -> PathBuf {
        self.root.join("skills")
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.root.join("exports")
    }

    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn workspace_dir(&self) -> PathBuf {
        self.root.join("workspace")
    }

    pub fn info(&self) -> StoragePathsInfo {
        StoragePathsInfo {
            root_dir: self.root.to_string_lossy().to_string(),
            data_dir: self.data_dir().to_string_lossy().to_string(),
            artifacts_dir: self.artifacts_dir().to_string_lossy().to_string(),
            scripts_builtin_dir: self.scripts_builtin_dir().to_string_lossy().to_string(),
            scripts_custom_dir: self.scripts_custom_dir().to_string_lossy().to_string(),
            skills_dir: self.skills_dir().to_string_lossy().to_string(),
            exports_dir: self.exports_dir().to_string_lossy().to_string(),
            tmp_dir: self.tmp_dir().to_string_lossy().to_string(),
            workspace_dir: self.workspace_dir().to_string_lossy().to_string(),
        }
    }

    /// 校验并解析一个「已存在」路径是否严格位于指定允许子目录内（通过 canonicalize 阻断软链与 `..` 逃逸）。
    pub fn validate_existing_inside(&self, allowed_base: &Path, candidate: &Path) -> Result<PathBuf, String> {
        let canonical_base = fs::canonicalize(allowed_base)
            .map_err(|e| format!("存储基准目录不可访问 {}: {e}", allowed_base.display()))?;
        if !canonical_base.starts_with(&self.root) {
            return Err("安全校验失败：基准目录超出受控存储根范围".to_string());
        }
        let canonical_target = fs::canonicalize(candidate)
            .map_err(|_| format!("目标路径不存在或不可访问: {}", candidate.display()))?;
        if !canonical_target.starts_with(&canonical_base) {
            return Err(format!(
                "路径越界被拒绝：仅允许访问 {} 目录下的内容",
                canonical_base.display()
            ));
        }
        Ok(canonical_target)
    }

    /// 校验并解析一个「待写入」相对路径，确保它严格位于 `allowed_base` 下（禁止绝对路径、`..` 与软链逃逸）。
    pub fn resolve_write_path(&self, allowed_base: &Path, relative_path: &str) -> Result<PathBuf, String> {
        let trimmed = relative_path.trim();
        if trimmed.is_empty() {
            return Err("相对路径不能为空".to_string());
        }
        let rel = Path::new(trimmed);
        if rel.is_absolute() {
            return Err("安全策略禁止使用绝对路径，请传入相对路径".to_string());
        }
        let mut clean_rel = PathBuf::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(part) => clean_rel.push(part),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err("路径包含非法上级跳转或根前缀，已拦截".to_string());
                }
            }
        }
        if clean_rel.as_os_str().is_empty() {
            return Err("目标文件名不能为空".to_string());
        }

        let canonical_base = fs::canonicalize(allowed_base)
            .map_err(|e| format!("存储基准目录不可访问 {}: {e}", allowed_base.display()))?;
        if !canonical_base.starts_with(&self.root) {
            return Err("安全校验失败：写入基准目录超出 ~/ai-workbench 范围".to_string());
        }

        let target = canonical_base.join(&clean_rel);
        // 逐级检查已存在的祖先路径，防止中间目录是外部软链接
        let mut check = target.clone();
        while !check.exists() {
            let Some(parent) = check.parent() else {
                break;
            };
            check = parent.to_path_buf();
        }
        let canonical_ancestor = fs::canonicalize(&check)
            .map_err(|e| format!("无法校验目标父目录 {}: {e}", check.display()))?;
        if !canonical_ancestor.starts_with(&canonical_base) {
            return Err(format!(
                "检测到符号链接越界：禁止写入 {} 之外的目录",
                canonical_base.display()
            ));
        }

        // 若目标文件本身已存在且是软链接，同样拦截指向外部的软链
        if target.exists() {
            let canonical_target = fs::canonicalize(&target)
                .map_err(|e| format!("无法校验目标路径 {}: {e}", target.display()))?;
            if !canonical_target.starts_with(&canonical_base) {
                return Err(format!(
                    "目标文件通过符号链接指向受控目录外，已拦截: {}",
                    target.display()
                ));
            }
        }

        Ok(target)
    }

    /// 校验一个已存在目录是否严格位于 `~/ai-workbench/workspace` 下（用于「本地授权代码工作区」）。
    pub fn validate_authorized_workspace_dir(&self, candidate: &Path) -> Result<PathBuf, String> {
        let resolved = self.validate_existing_inside(&self.workspace_dir(), candidate)?;
        if !resolved.is_dir() {
            return Err("授权工作区必须是一个目录".to_string());
        }
        Ok(resolved)
    }

    /// 校验某个路径（如截屏产物）是否严格位于 `~/ai-workbench/artifacts` 内。
    pub fn validate_artifact_path(&self, candidate: &Path) -> Result<PathBuf, String> {
        self.validate_existing_inside(&self.artifacts_dir(), candidate)
    }

    /// 在 `~/ai-workbench/exports/` 下安全生成待写入文件路径。
    pub fn resolve_export_file(&self, filename: &str) -> Result<PathBuf, String> {
        let sanitized = sanitize_filename(filename);
        if sanitized.is_empty() {
            return Err("导出文件名无效".to_string());
        }
        self.resolve_write_path(&self.exports_dir(), &sanitized)
    }

    /// 在 `~/ai-workbench/scripts/custom/` 下安全解析自定义脚本路径（禁止触碰 `data/` 或 `scripts/builtin/`）。
    pub fn resolve_custom_script(&self, relative_path: &str) -> Result<PathBuf, String> {
        self.resolve_write_path(&self.scripts_custom_dir(), relative_path)
    }

    /// 在 `~/ai-workbench/skills/` 下安全解析某个导入 SKILL 的专属资源目录。
    pub fn resolve_skill_bundle_dir(&self, skill_id: &str) -> Result<PathBuf, String> {
        let safe_id = sanitize_filename(skill_id);
        if safe_id.is_empty() {
            return Err("SKILL 目录标识无效".to_string());
        }
        self.resolve_write_path(&self.skills_dir(), &safe_id)
    }

    /// 在 `~/ai-workbench/workspace/` 下安全解析工作区文件路径（供 Agent 文件工具使用）。
    pub fn resolve_workspace_file(&self, relative_path: &str) -> Result<PathBuf, String> {
        self.resolve_write_path(&self.workspace_dir(), relative_path)
    }

    /// 清理 `~/ai-workbench/tmp/` 下残留的临时文件。
    pub fn clean_tmp_dir(&self) {
        if let Ok(entries) = fs::read_dir(self.tmp_dir()) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let _ = fs::remove_file(p);
                } else if p.is_dir() {
                    let _ = fs::remove_dir_all(p);
                }
            }
        }
    }
}

pub fn resolve_user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw.trim())
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    base.chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == '\0' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_matches('.')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_strict_layered_layout_and_blocks_traversal_and_symlinks() {
        let base = std::env::temp_dir().join(format!(
            "aiw_storage_guard_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let outside = std::env::temp_dir().join(format!(
            "aiw_outside_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&outside).unwrap();

        let paths = WorkbenchStoragePaths::from_root(base.clone()).unwrap();
        assert!(paths.data_dir().is_dir());
        assert!(paths.artifacts_dir().is_dir());
        assert!(paths.scripts_builtin_dir().is_dir());
        assert!(paths.scripts_custom_dir().is_dir());
        assert!(paths.skills_dir().is_dir());
        assert!(paths.exports_dir().is_dir());
        assert!(paths.tmp_dir().is_dir());
        assert!(paths.workspace_dir().is_dir());

        // 1. 合法相对写入路径放行
        let ok_ws = paths.resolve_workspace_file("demo/app.txt").unwrap();
        assert!(ok_ws.starts_with(paths.workspace_dir()));
        let ok_script = paths.resolve_custom_script("check.mjs").unwrap();
        assert!(ok_script.starts_with(paths.scripts_custom_dir()));
        let ok_export = paths.resolve_export_file("测试导图.mm").unwrap();
        assert!(ok_export.starts_with(paths.exports_dir()));

        // 2. 拦截 ../ 上级逃逸、绝对路径、以及企图跨到 data/
        assert!(paths.resolve_workspace_file("../data/workbench.db").is_err());
        assert!(paths.resolve_custom_script("../builtin/run-case.mjs").is_err());
        assert!(paths.resolve_workspace_file("/etc/passwd").is_err());

        // 3. 拦截外部目录作为授权工作区
        assert!(paths.validate_authorized_workspace_dir(&outside).is_err());
        assert!(paths.validate_authorized_workspace_dir(&paths.data_dir()).is_err());

        let valid_repo = paths.workspace_dir().join("my-project");
        fs::create_dir_all(&valid_repo).unwrap();
        assert!(paths.validate_authorized_workspace_dir(&valid_repo).is_ok());

        // 4. 拦截通过符号链接逃逸出 workspace/
        #[cfg(unix)]
        {
            let link_path = paths.workspace_dir().join("escape_link");
            std::os::unix::fs::symlink(&outside, &link_path).unwrap();
            assert!(paths.validate_authorized_workspace_dir(&link_path).is_err());
            assert!(paths.resolve_workspace_file("escape_link/evil.txt").is_err());
        }

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&outside);
    }
}
