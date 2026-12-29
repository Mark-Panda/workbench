use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Component, Path};

use base64::Engine as _;
use chrono::Utc;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::json;
use shared_protocol::WorkbenchStoragePaths;
use sqlx::SqlitePool;

use crate::agents::VALID_AGENT_CATEGORIES;
use crate::error::{EngineError, EngineResult};

const MAX_ARCHIVE_BYTES: usize = 50 * 1024 * 1024; // 50 MiB 压缩包上限
const MAX_EXTRACTED_TOTAL_BYTES: usize = 100 * 1024 * 1024; // 100 MiB 解压总上限
const MAX_ARCHIVE_ENTRIES: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDto {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub content_md: String,
    pub required_mcps: Vec<String>,
    pub bundle_dir: Option<String>,
    pub bundled_files: Vec<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertSkillRequest {
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub description: String,
    pub content_md: String,
    #[serde(default)]
    pub required_mcps: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportSkillArchiveResult {
    pub archive_name: String,
    pub imported: Vec<SkillDto>,
    pub updated: Vec<SkillDto>,
    pub skipped: Vec<String>,
}

fn default_true() -> bool {
    true
}

#[derive(sqlx::FromRow)]
struct SkillRow {
    id: String,
    name: String,
    category: String,
    description: String,
    content_md: String,
    required_mcps: String,
    bundle_dir: Option<String>,
    bundled_files: String,
    enabled: i64,
    created_at: String,
    updated_at: String,
}

impl From<SkillRow> for SkillDto {
    fn from(r: SkillRow) -> Self {
        Self {
            id: r.id,
            name: r.name,
            category: r.category,
            description: r.description,
            content_md: r.content_md,
            required_mcps: serde_json::from_str(&r.required_mcps).unwrap_or_default(),
            bundle_dir: r.bundle_dir,
            bundled_files: serde_json::from_str(&r.bundled_files).unwrap_or_default(),
            enabled: r.enabled != 0,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Debug, Clone)]
struct ArchiveFileEntry {
    rel_path: String,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct ParsedSkillPackage {
    name: String,
    category: String,
    description: String,
    content_md: String,
    required_mcps: Vec<String>,
    files: Vec<ArchiveFileEntry>,
}

#[derive(Clone)]
pub struct SkillService {
    pool: SqlitePool,
    storage: WorkbenchStoragePaths,
}

impl SkillService {
    pub fn new(pool: SqlitePool, storage: WorkbenchStoragePaths) -> Self {
        Self { pool, storage }
    }

    pub async fn list_skills(&self) -> EngineResult<Vec<SkillDto>> {
        let rows: Vec<SkillRow> = sqlx::query_as(
            "SELECT id, name, category, description, content_md, required_mcps, bundle_dir, bundled_files, enabled, created_at, updated_at
             FROM skills
             ORDER BY updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn get_skills_by_ids(&self, ids: &[String]) -> EngineResult<Vec<SkillDto>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let all = self.list_skills().await?;
        Ok(all
            .into_iter()
            .filter(|s| s.enabled && ids.iter().any(|id| id == &s.id))
            .collect())
    }

    pub async fn create_skill(&self, req: UpsertSkillRequest) -> EngineResult<SkillDto> {
        validate_skill(&req)?;
        let id = format!("skl_{}", ulid::Ulid::generate());
        let now = Utc::now().to_rfc3339();
        let req_mcps = json!(req.required_mcps).to_string();

        sqlx::query(
            "INSERT INTO skills (id, name, category, description, content_md, required_mcps, bundle_dir, bundled_files, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, NULL, '[]', ?, ?, ?)",
        )
        .bind(&id)
        .bind(req.name.trim())
        .bind(req.category.trim())
        .bind(req.description.trim())
        .bind(&req.content_md)
        .bind(&req_mcps)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .map_err(map_unique_skill_err)?;

        self.get_skill(&id).await
    }

    pub async fn update_skill(&self, id: &str, req: UpsertSkillRequest) -> EngineResult<SkillDto> {
        validate_skill(&req)?;
        let now = Utc::now().to_rfc3339();
        let req_mcps = json!(req.required_mcps).to_string();

        let res = sqlx::query(
            "UPDATE skills
             SET name = ?, category = ?, description = ?, content_md = ?, required_mcps = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(req.name.trim())
        .bind(req.category.trim())
        .bind(req.description.trim())
        .bind(&req.content_md)
        .bind(&req_mcps)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await
        .map_err(map_unique_skill_err)?;

        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的 SKILL".to_string()));
        }
        self.get_skill(id).await
    }

    pub async fn delete_skill(&self, id: &str) -> EngineResult<()> {
        let bundle_dir: Option<Option<String>> =
            sqlx::query_scalar("SELECT bundle_dir FROM skills WHERE id = ?")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        let Some(bundle_dir) = bundle_dir else {
            return Err(EngineError::NotFound("未找到指定的 SKILL".to_string()));
        };

        sqlx::query("DELETE FROM skills WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;

        // 仅允许清理严格位于 ~/ai-workbench/skills/ 下的对应资源目录
        if let Some(dir_str) = bundle_dir {
            if let Ok(validated) = self
                .storage
                .validate_existing_inside(&self.storage.skills_dir(), Path::new(&dir_str))
            {
                if validated != self.storage.skills_dir() {
                    let _ = fs::remove_dir_all(&validated);
                }
            }
        }
        Ok(())
    }

    pub async fn get_skill(&self, id: &str) -> EngineResult<SkillDto> {
        let row: Option<SkillRow> = sqlx::query_as(
            "SELECT id, name, category, description, content_md, required_mcps, bundle_dir, bundled_files, enabled, created_at, updated_at
             FROM skills WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(Into::into)
            .ok_or_else(|| EngineError::NotFound("未找到指定的 SKILL".to_string()))
    }

    /// 从本地文件路径导入 SKILL 压缩包（支持 `.zip` / `.skill` / `.tar.gz` / `.tgz` / `.tar`）。
    pub async fn import_archive_path(
        &self,
        archive_path: &Path,
        default_category: Option<&str>,
        overwrite_existing: bool,
    ) -> EngineResult<ImportSkillArchiveResult> {
        let meta = fs::metadata(archive_path)
            .map_err(|e| EngineError::BadRequest(format!("无法读取压缩包文件: {e}")))?;
        if !meta.is_file() {
            return Err(EngineError::BadRequest("所选路径不是有效文件".to_string()));
        }
        if meta.len() as usize > MAX_ARCHIVE_BYTES {
            return Err(EngineError::BadRequest(format!(
                "压缩包体积超过 {}MB 上限，请精简后再导入",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            )));
        }
        let filename = archive_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("skill-archive.zip")
            .to_string();
        let bytes = fs::read(archive_path)
            .map_err(|e| EngineError::BadRequest(format!("读取压缩包失败: {e}")))?;
        self.import_archive_bytes(&filename, &bytes, default_category, overwrite_existing)
            .await
    }

    /// 从 Base64 编码字节流导入 SKILL 压缩包（用于前端拖拽上传）。
    pub async fn import_archive_base64(
        &self,
        archive_name: &str,
        data_b64: &str,
        default_category: Option<&str>,
        overwrite_existing: bool,
    ) -> EngineResult<ImportSkillArchiveResult> {
        let trimmed = data_b64.trim();
        let max_b64_len = (MAX_ARCHIVE_BYTES * 4 / 3) + 64;
        if trimmed.len() > max_b64_len {
            return Err(EngineError::BadRequest(format!(
                "压缩包体积超过 {}MB 上限，请精简后再导入",
                MAX_ARCHIVE_BYTES / (1024 * 1024)
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|_| EngineError::BadRequest("压缩包 Base64 数据无效".to_string()))?;
        self.import_archive_bytes(archive_name, &bytes, default_category, overwrite_existing)
            .await
    }

    /// 从内存字节流导入 SKILL 压缩包（支持单 SKILL 或批量多 SKILL 压缩包），
    /// 全部附带资源严格解压落盘在 `~/ai-workbench/skills/<skill_id>/` 下。
    pub async fn import_archive_bytes(
        &self,
        archive_name: &str,
        bytes: &[u8],
        default_category: Option<&str>,
        overwrite_existing: bool,
    ) -> EngineResult<ImportSkillArchiveResult> {
        let entries = extract_archive_entries(archive_name, bytes)?;
        let packages = discover_skills_from_entries(archive_name, entries, default_category)?;

        let mut imported = Vec::new();
        let mut updated = Vec::new();
        let mut skipped = Vec::new();

        for pkg in packages {
            let existing_id: Option<String> =
                sqlx::query_scalar("SELECT id FROM skills WHERE name = ?")
                    .bind(&pkg.name)
                    .fetch_optional(&self.pool)
                    .await?;

            if let Some(exist_id) = existing_id {
                if !overwrite_existing {
                    skipped.push(pkg.name);
                    continue;
                }
                let (bundle_dir_str, bundled_files) =
                    self.write_skill_bundle(&exist_id, &pkg.files)?;
                let now = Utc::now().to_rfc3339();
                let req_mcps = json!(pkg.required_mcps).to_string();
                let files_json = json!(bundled_files).to_string();

                sqlx::query(
                    "UPDATE skills
                     SET category = ?, description = ?, content_md = ?, required_mcps = ?,
                         bundle_dir = ?, bundled_files = ?, enabled = 1, updated_at = ?
                     WHERE id = ?",
                )
                .bind(&pkg.category)
                .bind(&pkg.description)
                .bind(&pkg.content_md)
                .bind(&req_mcps)
                .bind(&bundle_dir_str)
                .bind(&files_json)
                .bind(&now)
                .bind(&exist_id)
                .execute(&self.pool)
                .await?;

                updated.push(self.get_skill(&exist_id).await?);
            } else {
                let new_id = format!("skl_{}", ulid::Ulid::generate());
                let (bundle_dir_str, bundled_files) =
                    self.write_skill_bundle(&new_id, &pkg.files)?;
                let now = Utc::now().to_rfc3339();
                let req_mcps = json!(pkg.required_mcps).to_string();
                let files_json = json!(bundled_files).to_string();

                let insert_res = sqlx::query(
                    "INSERT INTO skills
                     (id, name, category, description, content_md, required_mcps, bundle_dir, bundled_files, enabled, created_at, updated_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
                )
                .bind(&new_id)
                .bind(&pkg.name)
                .bind(&pkg.category)
                .bind(&pkg.description)
                .bind(&pkg.content_md)
                .bind(&req_mcps)
                .bind(&bundle_dir_str)
                .bind(&files_json)
                .bind(&now)
                .bind(&now)
                .execute(&self.pool)
                .await;

                if let Err(err) = insert_res {
                    let _ = fs::remove_dir_all(&bundle_dir_str);
                    return Err(map_unique_skill_err(err));
                }
                imported.push(self.get_skill(&new_id).await?);
            }
        }

        Ok(ImportSkillArchiveResult {
            archive_name: archive_name.to_string(),
            imported,
            updated,
            skipped,
        })
    }

    fn write_skill_bundle(
        &self,
        skill_id: &str,
        files: &[ArchiveFileEntry],
    ) -> EngineResult<(String, Vec<String>)> {
        let bundle_dir = self
            .storage
            .resolve_skill_bundle_dir(skill_id)
            .map_err(EngineError::BadRequest)?;
        if bundle_dir.exists() {
            // 覆盖更新前清空旧目录，确保无残留过期文件
            let validated = self
                .storage
                .validate_existing_inside(&self.storage.skills_dir(), &bundle_dir)
                .map_err(EngineError::BadRequest)?;
            if validated != self.storage.skills_dir() {
                fs::remove_dir_all(&validated)
                    .map_err(|e| EngineError::Internal(format!("清理旧 SKILL 资源目录失败: {e}")))?;
            }
        }
        fs::create_dir_all(&bundle_dir)
            .map_err(|e| EngineError::Internal(format!("创建 SKILL 资源目录失败: {e}")))?;

        let mut saved_paths = Vec::with_capacity(files.len());
        for entry in files {
            let dest = self
                .storage
                .resolve_write_path(&bundle_dir, &entry.rel_path)
                .map_err(EngineError::BadRequest)?;
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| EngineError::Internal(format!("创建 SKILL 子目录失败: {e}")))?;
            }
            fs::write(&dest, &entry.bytes)
                .map_err(|e| EngineError::Internal(format!("写入 SKILL 文件失败: {e}")))?;
            saved_paths.push(entry.rel_path.clone());
        }
        saved_paths.sort();

        Ok((bundle_dir.to_string_lossy().to_string(), saved_paths))
    }
}

fn validate_skill(req: &UpsertSkillRequest) -> EngineResult<()> {
    if req.name.trim().is_empty() {
        return Err(EngineError::BadRequest("SKILL 名称不能为空".to_string()));
    }
    if req.content_md.trim().is_empty() {
        return Err(EngineError::BadRequest("SKILL Markdown 正文不能为空".to_string()));
    }
    Ok(())
}

fn map_unique_skill_err(err: sqlx::Error) -> EngineError {
    if err.to_string().contains("UNIQUE constraint failed") {
        EngineError::Conflict("同名 SKILL 已存在，请更换名称".to_string())
    } else {
        EngineError::Database(err)
    }
}

fn extract_archive_entries(archive_name: &str, bytes: &[u8]) -> EngineResult<Vec<ArchiveFileEntry>> {
    if bytes.is_empty() {
        return Err(EngineError::BadRequest("压缩包文件为空".to_string()));
    }
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(EngineError::BadRequest(format!(
            "压缩包体积超过 {}MB 上限",
            MAX_ARCHIVE_BYTES / (1024 * 1024)
        )));
    }

    let lower = archive_name.to_ascii_lowercase();
    let is_zip_magic = bytes.len() >= 4
        && ((bytes[0] == 0x50 && bytes[1] == 0x4b && bytes[2] == 0x03 && bytes[3] == 0x04)
            || (bytes[0] == 0x50 && bytes[1] == 0x4b && bytes[2] == 0x05 && bytes[3] == 0x06));
    let is_gzip_magic = bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b;
    let is_tar_magic = bytes.len() > 262 && &bytes[257..262] == b"ustar";

    if is_zip_magic || lower.ends_with(".zip") || lower.ends_with(".skill") {
        extract_zip_entries(bytes)
    } else if is_gzip_magic || lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let gz = GzDecoder::new(Cursor::new(bytes));
        extract_tar_entries(gz)
    } else if is_tar_magic || lower.ends_with(".tar") {
        extract_tar_entries(Cursor::new(bytes))
    } else {
        Err(EngineError::BadRequest(
            "不支持的压缩包格式，仅支持 .zip / .skill / .tar.gz / .tgz / .tar".to_string(),
        ))
    }
}

fn extract_zip_entries(bytes: &[u8]) -> EngineResult<Vec<ArchiveFileEntry>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| EngineError::BadRequest(format!("ZIP 压缩包格式无效或已损坏: {e}")))?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        return Err(EngineError::BadRequest(format!(
            "压缩包内文件数量超过安全上限（{MAX_ARCHIVE_ENTRIES}）"
        )));
    }

    let mut entries = Vec::new();
    let mut total_bytes: usize = 0;

    for idx in 0..archive.len() {
        let mut entry = archive
            .by_index(idx)
            .map_err(|e| EngineError::BadRequest(format!("读取 ZIP 条目失败: {e}")))?;

        if let Some(mode) = entry.unix_mode() {
            if (mode & 0o170000) == 0o120000 {
                return Err(EngineError::BadRequest(
                    "安全校验失败：压缩包包含符号链接，已拒绝导入".to_string(),
                ));
            }
        }

        let raw_name = entry.name().to_string();
        if entry.is_dir() {
            // 目录条目同样做路径安全校验，防止恶意目录名
            let _ = sanitize_archive_rel_path(&raw_name)?;
            continue;
        }

        let Some(rel_path) = sanitize_archive_rel_path(&raw_name)? else {
            continue;
        };

        let remaining = MAX_EXTRACTED_TOTAL_BYTES.saturating_sub(total_bytes);
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take((remaining as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| EngineError::BadRequest(format!("解压文件 {rel_path} 失败: {e}")))?;

        if buf.len() > remaining {
            return Err(EngineError::BadRequest(format!(
                "解压后总体积超过 {}MB 安全上限，已中止导入",
                MAX_EXTRACTED_TOTAL_BYTES / (1024 * 1024)
            )));
        }
        total_bytes += buf.len();
        entries.push(ArchiveFileEntry {
            rel_path,
            bytes: buf,
        });
    }

    Ok(entries)
}

fn extract_tar_entries<R: Read>(reader: R) -> EngineResult<Vec<ArchiveFileEntry>> {
    let mut archive = tar::Archive::new(reader);
    let tar_entries = archive
        .entries()
        .map_err(|e| EngineError::BadRequest(format!("TAR 压缩包格式无效或已损坏: {e}")))?;

    let mut entries = Vec::new();
    let mut total_bytes: usize = 0;
    let mut seen_count: usize = 0;

    for item in tar_entries {
        seen_count += 1;
        if seen_count > MAX_ARCHIVE_ENTRIES {
            return Err(EngineError::BadRequest(format!(
                "压缩包内文件数量超过安全上限（{MAX_ARCHIVE_ENTRIES}）"
            )));
        }
        let mut entry =
            item.map_err(|e| EngineError::BadRequest(format!("读取 TAR 条目失败: {e}")))?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err(EngineError::BadRequest(
                "安全校验失败：压缩包包含符号链接或硬链接，已拒绝导入".to_string(),
            ));
        }

        let raw_path = entry
            .path()
            .map_err(|e| EngineError::BadRequest(format!("TAR 路径编码无效: {e}")))?
            .to_string_lossy()
            .to_string();

        if entry_type.is_dir() {
            let _ = sanitize_archive_rel_path(&raw_path)?;
            continue;
        }
        if !entry_type.is_file() {
            continue;
        }

        let Some(rel_path) = sanitize_archive_rel_path(&raw_path)? else {
            continue;
        };

        let remaining = MAX_EXTRACTED_TOTAL_BYTES.saturating_sub(total_bytes);
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take((remaining as u64) + 1)
            .read_to_end(&mut buf)
            .map_err(|e| EngineError::BadRequest(format!("解压文件 {rel_path} 失败: {e}")))?;

        if buf.len() > remaining {
            return Err(EngineError::BadRequest(format!(
                "解压后总体积超过 {}MB 安全上限，已中止导入",
                MAX_EXTRACTED_TOTAL_BYTES / (1024 * 1024)
            )));
        }
        total_bytes += buf.len();
        entries.push(ArchiveFileEntry {
            rel_path,
            bytes: buf,
        });
    }

    Ok(entries)
}

/// 严格校验归档内路径，拦截 Zip Slip (`..`、绝对路径、盘符、NUL 字节) 并自动忽略 macOS/Windows 元数据垃圾文件。
fn sanitize_archive_rel_path(raw: &str) -> EngineResult<Option<String>> {
    if raw.contains('\0') {
        return Err(EngineError::BadRequest(
            "安全校验失败：压缩包路径包含非法空字节".to_string(),
        ));
    }
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == "./" {
        return Ok(None);
    }
    if trimmed.starts_with('/') || (trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':') {
        return Err(EngineError::BadRequest(format!(
            "安全校验失败：压缩包包含非法绝对路径 {raw}"
        )));
    }

    let mut clean_parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => {
                let s = part.to_string_lossy().to_string();
                if s.is_empty() {
                    continue;
                }
                clean_parts.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(EngineError::BadRequest(format!(
                    "安全校验失败：压缩包包含越界路径 {raw}，已拦截"
                )));
            }
        }
    }

    if clean_parts.is_empty() {
        return Ok(None);
    }
    // 自动过滤 macOS/Windows 打包时常见的系统元数据垃圾文件
    if clean_parts[0] == "__MACOSX" {
        return Ok(None);
    }
    if let Some(file_name) = clean_parts.last() {
        if file_name == ".DS_Store"
            || file_name == "Thumbs.db"
            || file_name.starts_with("._")
        {
            return Ok(None);
        }
    }

    Ok(Some(clean_parts.join("/")))
}

fn discover_skills_from_entries(
    archive_name: &str,
    entries: Vec<ArchiveFileEntry>,
    default_category: Option<&str>,
) -> EngineResult<Vec<ParsedSkillPackage>> {
    if entries.is_empty() {
        return Err(EngineError::BadRequest(
            "压缩包内没有可导入的有效文件".to_string(),
        ));
    }

    let archive_stem = strip_archive_extension(archive_name);

    // 1. 优先发现标准 SKILL.md（支持单包与批量多 SKILL 包）
    let mut skill_md_roots: Vec<(String, usize)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let file_name = entry.rel_path.rsplit('/').next().unwrap_or(&entry.rel_path);
        if file_name.eq_ignore_ascii_case("skill.md") {
            let root_prefix = match entry.rel_path.rfind('/') {
                Some(pos) => entry.rel_path[..pos].to_string(),
                None => String::new(),
            };
            skill_md_roots.push((root_prefix, idx));
        }
    }

    let mut packages = Vec::new();

    if !skill_md_roots.is_empty() {
        // 按前缀长度降序匹配，确保文件归属到最内层 SKILL.md 目录
        let mut sorted_roots: Vec<String> =
            skill_md_roots.iter().map(|(p, _)| p.clone()).collect();
        sorted_roots.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        sorted_roots.dedup();

        let mut grouped_files: HashMap<String, Vec<ArchiveFileEntry>> = HashMap::new();
        for entry in &entries {
            if let Some(owner_root) = sorted_roots.iter().find(|root| {
                root.is_empty()
                    || entry.rel_path == **root
                    || entry
                        .rel_path
                        .starts_with(&format!("{root}/"))
            }) {
                let rel_inside = if owner_root.is_empty() {
                    entry.rel_path.clone()
                } else {
                    entry.rel_path[owner_root.len() + 1..].to_string()
                };
                if !rel_inside.is_empty() {
                    grouped_files
                        .entry(owner_root.clone())
                        .or_default()
                        .push(ArchiveFileEntry {
                            rel_path: rel_inside,
                            bytes: entry.bytes.clone(),
                        });
                }
            }
        }

        // 按目录名升序产出稳定顺序
        skill_md_roots.sort_by(|a, b| a.0.cmp(&b.0));
        for (root_prefix, md_idx) in skill_md_roots {
            let md_entry = &entries[md_idx];
            let raw_md = std::str::from_utf8(&md_entry.bytes).map_err(|_| {
                EngineError::BadRequest(format!(
                    "SKILL 文件 {} 不是有效的 UTF-8 文本",
                    md_entry.rel_path
                ))
            })?;
            let fallback_name = if root_prefix.is_empty() {
                archive_stem.clone()
            } else {
                root_prefix
                    .rsplit('/')
                    .next()
                    .unwrap_or(&archive_stem)
                    .to_string()
            };
            let files = grouped_files.remove(&root_prefix).unwrap_or_default();
            let parsed =
                parse_skill_markdown(raw_md, &fallback_name, default_category, files)?;
            packages.push(parsed);
        }
    } else {
        // 2. 兜底：无 SKILL.md 时扫描归档内的 .md 文件
        let md_entries: Vec<&ArchiveFileEntry> = entries
            .iter()
            .filter(|e| e.rel_path.to_ascii_lowercase().ends_with(".md"))
            .collect();
        let non_readme_count = md_entries
            .iter()
            .filter(|e| {
                let fname = e.rel_path.rsplit('/').next().unwrap_or(&e.rel_path);
                !fname.eq_ignore_ascii_case("readme.md")
            })
            .count();

        for entry in md_entries {
            let fname = entry.rel_path.rsplit('/').next().unwrap_or(&entry.rel_path);
            if non_readme_count > 0 && fname.eq_ignore_ascii_case("readme.md") {
                continue;
            }
            let raw_md = std::str::from_utf8(&entry.bytes).map_err(|_| {
                EngineError::BadRequest(format!(
                    "Markdown 文件 {} 不是有效的 UTF-8 文本",
                    entry.rel_path
                ))
            })?;
            let stem = fname
                .strip_suffix(".md")
                .or_else(|| fname.strip_suffix(".MD"))
                .unwrap_or(fname)
                .to_string();
            let parsed = parse_skill_markdown(
                raw_md,
                &stem,
                default_category,
                vec![ArchiveFileEntry {
                    rel_path: fname.to_string(),
                    bytes: entry.bytes.clone(),
                }],
            )?;
            packages.push(parsed);
        }
    }

    if packages.is_empty() {
        return Err(EngineError::BadRequest(
            "压缩包内未找到 SKILL.md 或有效的 Markdown 技能文件".to_string(),
        ));
    }

    // 同一压缩包内若意外出现同名 SKILL，自动追加序号避免互相冲突
    let mut used_names = HashSet::new();
    for pkg in &mut packages {
        if !used_names.insert(pkg.name.clone()) {
            let mut n = 2usize;
            loop {
                let candidate = format!("{} ({n})", pkg.name);
                if used_names.insert(candidate.clone()) {
                    pkg.name = candidate;
                    break;
                }
                n += 1;
            }
        }
    }

    Ok(packages)
}

#[derive(Default)]
struct FrontmatterMeta {
    name: Option<String>,
    description: Option<String>,
    category: Option<String>,
    required_mcps: Vec<String>,
}

fn parse_skill_markdown(
    raw: &str,
    fallback_name: &str,
    default_category: Option<&str>,
    files: Vec<ArchiveFileEntry>,
) -> EngineResult<ParsedSkillPackage> {
    let cleaned = raw.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (meta, body) = split_yaml_frontmatter(&cleaned);
    let content_md = if body.trim().is_empty() {
        cleaned.trim().to_string()
    } else {
        body.trim().to_string()
    };
    if content_md.is_empty() {
        return Err(EngineError::BadRequest(format!(
            "SKILL「{fallback_name}」的 Markdown 正文为空"
        )));
    }

    let first_heading = content_md
        .lines()
        .map(str::trim)
        .find_map(|l| l.strip_prefix("# ").map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let name = meta
        .name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let fb = fallback_name.trim();
            if !fb.is_empty() {
                Some(fb.to_string())
            } else {
                None
            }
        })
        .or(first_heading)
        .unwrap_or_else(|| "导入的 SKILL".to_string());

    let description = meta
        .description
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| extract_summary_paragraph(&content_md));

    let category = resolve_skill_category(
        meta.category.as_deref(),
        default_category,
        &name,
        &description,
    );

    Ok(ParsedSkillPackage {
        name: name.trim().to_string(),
        category,
        description: description.trim().to_string(),
        content_md,
        required_mcps: meta.required_mcps,
        files,
    })
}

fn split_yaml_frontmatter(text: &str) -> (FrontmatterMeta, String) {
    let mut meta = FrontmatterMeta::default();
    let Some(rest) = text.strip_prefix("---\n") else {
        return (meta, text.to_string());
    };
    let Some(end_idx) = rest.find("\n---") else {
        return (meta, text.to_string());
    };
    let fm_block = &rest[..end_idx];
    let after = &rest[end_idx + 4..];
    let body = after.strip_prefix('\n').unwrap_or(after).to_string();

    let lines: Vec<&str> = fm_block.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            i += 1;
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once(':') else {
            i += 1;
            continue;
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = raw_val.trim();

        match key.as_str() {
            "name" | "title" => {
                let parsed = unquote_yaml(val);
                if !parsed.is_empty() {
                    meta.name = Some(parsed);
                }
                i += 1;
            }
            "description" | "desc" | "summary" => {
                if matches!(val, "|" | "|-" | ">" | ">-") {
                    let mut desc_lines = Vec::new();
                    i += 1;
                    while i < lines.len()
                        && (lines[i].starts_with(' ') || lines[i].starts_with('\t') || lines[i].trim().is_empty())
                    {
                        let t = lines[i].trim();
                        if !t.is_empty() {
                            desc_lines.push(t);
                        }
                        i += 1;
                    }
                    let joined = desc_lines.join(" ");
                    if !joined.is_empty() {
                        meta.description = Some(joined);
                    }
                } else {
                    let parsed = unquote_yaml(val);
                    if !parsed.is_empty() {
                        meta.description = Some(parsed);
                    }
                    i += 1;
                }
            }
            "category" => {
                let parsed = unquote_yaml(val).to_ascii_lowercase();
                if !parsed.is_empty() {
                    meta.category = Some(parsed);
                }
                i += 1;
            }
            "required_mcps" | "mcps" => {
                if !val.is_empty() {
                    let inner = val.trim_start_matches('[').trim_end_matches(']');
                    for part in inner.split(',') {
                        let item = unquote_yaml(part.trim());
                        if !item.is_empty() {
                            meta.required_mcps.push(item);
                        }
                    }
                    i += 1;
                } else {
                    i += 1;
                    while i < lines.len() {
                        let t = lines[i].trim();
                        if let Some(item) = t.strip_prefix("- ") {
                            let parsed = unquote_yaml(item.trim());
                            if !parsed.is_empty() {
                                meta.required_mcps.push(parsed);
                            }
                            i += 1;
                        } else if t.is_empty() {
                            i += 1;
                        } else {
                            break;
                        }
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    (meta, body)
}

fn unquote_yaml(raw: &str) -> String {
    let trimmed = raw.trim();
    if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        trimmed[1..trimmed.len() - 1].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn extract_summary_paragraph(md: &str) -> String {
    for line in md.lines() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with('#')
            || t.starts_with("```")
            || t.starts_with("---")
        {
            continue;
        }
        let cleaned = t.trim_start_matches("- ").trim_start_matches("* ").trim();
        if !cleaned.is_empty() {
            return cleaned.chars().take(160).collect();
        }
    }
    String::new()
}

fn resolve_skill_category(
    fm_category: Option<&str>,
    default_category: Option<&str>,
    name: &str,
    description: &str,
) -> String {
    if let Some(cat) = fm_category.map(str::trim) {
        if VALID_AGENT_CATEGORIES.contains(&cat) {
            return cat.to_string();
        }
    }
    if let Some(cat) = default_category.map(str::trim) {
        if !cat.is_empty() && cat != "auto" && VALID_AGENT_CATEGORIES.contains(&cat) {
            return cat.to_string();
        }
    }

    let combined = format!("{name} {description}").to_ascii_lowercase();
    if combined.contains("prd") || combined.contains("需求") || combined.contains("产品") {
        "prd".to_string()
    } else if combined.contains("test")
        || combined.contains("测试")
        || combined.contains("playwright")
        || combined.contains("qa")
    {
        "test".to_string()
    } else if combined.contains("device")
        || combined.contains("设备")
        || combined.contains("adb")
        || combined.contains("hdc")
        || combined.contains("android")
        || combined.contains("ios")
    {
        "device".to_string()
    } else if combined.contains("ops")
        || combined.contains("运维")
        || combined.contains("日志")
        || combined.contains("诊断")
    {
        "ops".to_string()
    } else if combined.contains("dev")
        || combined.contains("code")
        || combined.contains("代码")
        || combined.contains("研发")
        || combined.contains("review")
    {
        "dev".to_string()
    } else {
        "general".to_string()
    }
}

fn strip_archive_extension(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let lower = base.to_ascii_lowercase();
    for suffix in [".tar.gz", ".tgz", ".zip", ".skill", ".tar"] {
        if lower.ends_with(suffix) && base.len() > suffix.len() {
            return base[..base.len() - suffix.len()].to_string();
        }
    }
    base.to_string()
}
