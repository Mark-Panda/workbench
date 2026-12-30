use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;

use crate::error::{EngineError, EngineResult};

pub const VALID_AGENT_CATEGORIES: &[&str] = &[
    "prd",
    "data_prep",
    "test",
    "device",
    "dev",
    "ops",
    "general",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDto {
    pub id: String,
    pub name: String,
    pub category: String,
    pub description: String,
    pub system_prompt: String,
    pub model_id: Option<String>,
    pub model_label: String,
    pub temperature: f32,
    pub max_steps: i32,
    pub bound_skill_ids: Vec<String>,
    pub bound_mcp_ids: Vec<String>,
    /// 每个 Agent 最多绑定一个飞书机器人，且一个飞书机器人只能被一个 Agent 绑定。
    pub feishu_bot_id: Option<String>,
    pub feishu_bot_name: Option<String>,
    pub enabled: bool,
    pub is_builtin: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertAgentRequest {
    pub name: String,
    pub category: String,
    #[serde(default)]
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default = "default_temp")]
    pub temperature: f32,
    #[serde(default = "default_max_steps")]
    pub max_steps: i32,
    #[serde(default)]
    pub bound_skill_ids: Vec<String>,
    #[serde(default)]
    pub bound_mcp_ids: Vec<String>,
    #[serde(default)]
    pub feishu_bot_id: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_temp() -> f32 {
    0.2
}

fn default_max_steps() -> i32 {
    16
}

fn default_true() -> bool {
    true
}

#[derive(sqlx::FromRow)]
struct AgentJoinRow {
    id: String,
    name: String,
    category: String,
    description: String,
    system_prompt: String,
    model_id: Option<String>,
    model_name_label: Option<String>,
    temperature: f64,
    max_steps: i64,
    bound_skill_ids: String,
    bound_mcp_ids: String,
    feishu_bot_id: Option<String>,
    feishu_bot_name: Option<String>,
    enabled: i64,
    is_builtin: i64,
    created_at: String,
    updated_at: String,
}

impl From<AgentJoinRow> for AgentDto {
    fn from(r: AgentJoinRow) -> Self {
        let model_label = match (&r.model_id, &r.model_name_label) {
            (None, _) => "使用默认模型".to_string(),
            (Some(_), Some(label)) => label.clone(),
            (Some(_), None) => "绑定的模型已删除".to_string(),
        };
        Self {
            id: r.id,
            name: r.name,
            category: r.category,
            description: r.description,
            system_prompt: r.system_prompt,
            model_id: r.model_id,
            model_label,
            temperature: r.temperature as f32,
            max_steps: r.max_steps as i32,
            bound_skill_ids: serde_json::from_str(&r.bound_skill_ids).unwrap_or_default(),
            bound_mcp_ids: serde_json::from_str(&r.bound_mcp_ids).unwrap_or_default(),
            feishu_bot_id: r.feishu_bot_id,
            feishu_bot_name: r.feishu_bot_name,
            enabled: r.enabled != 0,
            is_builtin: r.is_builtin != 0,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }
    }
}

#[derive(Clone)]
pub struct AgentService {
    pool: SqlitePool,
}

impl AgentService {
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn list_agents(&self) -> EngineResult<Vec<AgentDto>> {
        let rows: Vec<AgentJoinRow> = sqlx::query_as(
            "SELECT a.id, a.name, a.category, a.description, a.system_prompt,
                    a.model_id, m.name AS model_name_label,
                    a.temperature, a.max_steps, a.bound_skill_ids, a.bound_mcp_ids,
                    a.feishu_bot_id, fb.name AS feishu_bot_name,
                    a.enabled, a.is_builtin, a.created_at, a.updated_at
             FROM agents a
             LEFT JOIN llm_models m ON m.id = a.model_id
             LEFT JOIN feishu_bots fb ON fb.id = a.feishu_bot_id
             ORDER BY a.enabled DESC, a.is_builtin DESC, a.updated_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(Into::into).collect())
    }

    pub async fn get_agent(&self, id: &str) -> EngineResult<AgentDto> {
        let row: Option<AgentJoinRow> = sqlx::query_as(
            "SELECT a.id, a.name, a.category, a.description, a.system_prompt,
                    a.model_id, m.name AS model_name_label,
                    a.temperature, a.max_steps, a.bound_skill_ids, a.bound_mcp_ids,
                    a.feishu_bot_id, fb.name AS feishu_bot_name,
                    a.enabled, a.is_builtin, a.created_at, a.updated_at
             FROM agents a
             LEFT JOIN llm_models m ON m.id = a.model_id
             LEFT JOIN feishu_bots fb ON fb.id = a.feishu_bot_id
             WHERE a.id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(Into::into)
            .ok_or_else(|| EngineError::NotFound("未找到指定的 Agent".to_string()))
    }

    pub async fn get_agent_by_feishu_bot(&self, bot_id: &str) -> EngineResult<Option<AgentDto>> {
        let row: Option<AgentJoinRow> = sqlx::query_as(
            "SELECT a.id, a.name, a.category, a.description, a.system_prompt,
                    a.model_id, m.name AS model_name_label,
                    a.temperature, a.max_steps, a.bound_skill_ids, a.bound_mcp_ids,
                    a.feishu_bot_id, fb.name AS feishu_bot_name,
                    a.enabled, a.is_builtin, a.created_at, a.updated_at
             FROM agents a
             LEFT JOIN llm_models m ON m.id = a.model_id
             LEFT JOIN feishu_bots fb ON fb.id = a.feishu_bot_id
             WHERE a.feishu_bot_id = ?",
        )
        .bind(bot_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(Into::into))
    }

    pub async fn create_agent(&self, req: UpsertAgentRequest) -> EngineResult<AgentDto> {
        validate_agent_request(&req)?;
        let feishu_bot_id = normalize_opt_id(req.feishu_bot_id.as_deref());
        let model_id = normalize_opt_id(req.model_id.as_deref());

        if let Some(ref bot_id) = feishu_bot_id {
            self.ensure_bot_bindable(bot_id, None).await?;
        }
        if let Some(ref mid) = model_id {
            self.ensure_model_exists(mid).await?;
        }

        let id = format!("agt_{}", ulid::Ulid::generate());
        let category = req.category.trim().to_string();
        let now = Utc::now().to_rfc3339();
        let skills_json = json!(req.bound_skill_ids).to_string();
        let mcps_json = json!(req.bound_mcp_ids).to_string();

        let mut tx = self.pool.begin().await?;
        if req.enabled {
            // 每种类型的 Agent 只能有一个生效：启用新 Agent 前自动停用同类型其他已生效项
            sqlx::query(
                "UPDATE agents SET enabled = 0, updated_at = ? WHERE category = ? AND enabled = 1",
            )
            .bind(&now)
            .bind(&category)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO agents
             (id, name, category, description, system_prompt, model_id, temperature, max_steps,
              bound_skill_ids, bound_mcp_ids, feishu_bot_id, enabled, is_builtin, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
        )
        .bind(&id)
        .bind(req.name.trim())
        .bind(&category)
        .bind(req.description.trim())
        .bind(&req.system_prompt)
        .bind(&model_id)
        .bind(req.temperature as f64)
        .bind(req.max_steps as i64)
        .bind(&skills_json)
        .bind(&mcps_json)
        .bind(&feishu_bot_id)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(map_unique_agent_err)?;
        tx.commit().await?;

        self.get_agent(&id).await
    }

    pub async fn update_agent(&self, id: &str, req: UpsertAgentRequest) -> EngineResult<AgentDto> {
        validate_agent_request(&req)?;
        let _ = self.get_agent(id).await?;
        let feishu_bot_id = normalize_opt_id(req.feishu_bot_id.as_deref());
        let model_id = normalize_opt_id(req.model_id.as_deref());

        if let Some(ref bot_id) = feishu_bot_id {
            self.ensure_bot_bindable(bot_id, Some(id)).await?;
        }
        if let Some(ref mid) = model_id {
            self.ensure_model_exists(mid).await?;
        }

        let category = req.category.trim().to_string();
        let now = Utc::now().to_rfc3339();
        let skills_json = json!(req.bound_skill_ids).to_string();
        let mcps_json = json!(req.bound_mcp_ids).to_string();

        let mut tx = self.pool.begin().await?;
        if req.enabled {
            // 每种类型的 Agent 只能有一个生效：按目标分类原子停用同类型其他已生效项
            sqlx::query(
                "UPDATE agents SET enabled = 0, updated_at = ? WHERE category = ? AND id != ? AND enabled = 1",
            )
            .bind(&now)
            .bind(&category)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE agents
             SET name = ?, category = ?, description = ?, system_prompt = ?, model_id = ?,
                 temperature = ?, max_steps = ?, bound_skill_ids = ?, bound_mcp_ids = ?,
                 feishu_bot_id = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(req.name.trim())
        .bind(&category)
        .bind(req.description.trim())
        .bind(&req.system_prompt)
        .bind(&model_id)
        .bind(req.temperature as f64)
        .bind(req.max_steps as i64)
        .bind(&skills_json)
        .bind(&mcps_json)
        .bind(&feishu_bot_id)
        .bind(if req.enabled { 1 } else { 0 })
        .bind(&now)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_unique_agent_err)?;
        tx.commit().await?;

        self.get_agent(id).await
    }

    /// 切换单个 Agent 的生效状态；启用时在事务内自动停用同类型其他已生效 Agent，保证每种类型唯一生效。
    pub async fn set_agent_enabled(&self, id: &str, enabled: bool) -> EngineResult<AgentDto> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        let category: Option<String> =
            sqlx::query_scalar("SELECT category FROM agents WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(category) = category else {
            return Err(EngineError::NotFound("未找到指定的 Agent".to_string()));
        };
        if enabled {
            sqlx::query(
                "UPDATE agents SET enabled = 0, updated_at = ? WHERE category = ? AND id != ? AND enabled = 1",
            )
            .bind(&now)
            .bind(&category)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query("UPDATE agents SET enabled = ?, updated_at = ? WHERE id = ?")
            .bind(if enabled { 1 } else { 0 })
            .bind(&now)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_unique_agent_err)?;
        tx.commit().await?;
        self.get_agent(id).await
    }

    /// 严格执行 1-to-1 绑定约束：
    /// - 每个 Agent 最多绑定一个飞书机器人；
    /// - 每个飞书机器人最多只能被一个 Agent 绑定（若已被其他 Agent 占用则拒绝并明确提示）。
    pub async fn bind_feishu_bot(
        &self,
        agent_id: &str,
        feishu_bot_id: Option<&str>,
    ) -> EngineResult<AgentDto> {
        let _ = self.get_agent(agent_id).await?;
        let normalized = normalize_opt_id(feishu_bot_id);
        if let Some(ref bot_id) = normalized {
            self.ensure_bot_bindable(bot_id, Some(agent_id)).await?;
        }
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE agents SET feishu_bot_id = ?, updated_at = ? WHERE id = ?")
            .bind(&normalized)
            .bind(&now)
            .bind(agent_id)
            .execute(&self.pool)
            .await
            .map_err(map_unique_agent_err)?;
        self.get_agent(agent_id).await
    }

    pub async fn clone_agent(&self, id: &str) -> EngineResult<AgentDto> {
        let src = self.get_agent(id).await?;
        let new_id = format!("agt_{}", ulid::Ulid::generate());
        let suffix = &new_id[new_id.len().saturating_sub(4)..];
        let new_name = format!("{} (副本 {suffix})", src.name);
        let now = Utc::now().to_rfc3339();

        // 克隆时不继承 feishu_bot_id 且默认停用（enabled = 0），
        // 避免破坏 1-to-1 飞书绑定及「同类型仅 1 个 Agent 生效」约束。
        sqlx::query(
            "INSERT INTO agents
             (id, name, category, description, system_prompt, model_id, temperature, max_steps,
              bound_skill_ids, bound_mcp_ids, feishu_bot_id, enabled, is_builtin, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, 0, 0, ?, ?)",
        )
        .bind(&new_id)
        .bind(&new_name)
        .bind(&src.category)
        .bind(&src.description)
        .bind(&src.system_prompt)
        .bind(&src.model_id)
        .bind(src.temperature as f64)
        .bind(src.max_steps as i64)
        .bind(json!(src.bound_skill_ids).to_string())
        .bind(json!(src.bound_mcp_ids).to_string())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        self.get_agent(&new_id).await
    }

    pub async fn delete_agent(&self, id: &str) -> EngineResult<()> {
        let res = sqlx::query("DELETE FROM agents WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        if res.rows_affected() == 0 {
            return Err(EngineError::NotFound("未找到指定的 Agent".to_string()));
        }
        Ok(())
    }

    async fn ensure_bot_bindable(
        &self,
        bot_id: &str,
        current_agent_id: Option<&str>,
    ) -> EngineResult<()> {
        let bot_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM feishu_bots WHERE id = ?")
            .bind(bot_id)
            .fetch_one(&self.pool)
            .await?;
        if bot_exists == 0 {
            return Err(EngineError::NotFound("指定的飞书机器人不存在".to_string()));
        }

        let holder: Option<(String, String)> = sqlx::query_as(
            "SELECT id, name FROM agents WHERE feishu_bot_id = ? LIMIT 1",
        )
        .bind(bot_id)
        .fetch_optional(&self.pool)
        .await?;

        if let Some((holder_id, holder_name)) = holder {
            if current_agent_id != Some(holder_id.as_str()) {
                return Err(EngineError::Conflict(format!(
                    "该飞书机器人已被 Agent「{holder_name}」绑定，一个飞书机器人只能绑定一个 Agent，请先解绑后再绑定"
                )));
            }
        }
        Ok(())
    }

    async fn ensure_model_exists(&self, model_id: &str) -> EngineResult<()> {
        let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_models WHERE id = ?")
            .bind(model_id)
            .fetch_one(&self.pool)
            .await?;
        if exists == 0 {
            return Err(EngineError::NotFound("指定的模型配置不存在".to_string()));
        }
        Ok(())
    }
}

fn normalize_opt_id(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn validate_agent_request(req: &UpsertAgentRequest) -> EngineResult<()> {
    if req.name.trim().is_empty() {
        return Err(EngineError::BadRequest("Agent 名称不能为空".to_string()));
    }
    if !VALID_AGENT_CATEGORIES.contains(&req.category.trim()) {
        return Err(EngineError::BadRequest("无效的 Agent 功能分类".to_string()));
    }
    if req.system_prompt.trim().is_empty() {
        return Err(EngineError::BadRequest("Agent 系统提示词不能为空".to_string()));
    }
    if !(0.0..=2.0).contains(&req.temperature) {
        return Err(EngineError::BadRequest("Temperature 须在 0.0 ~ 2.0 之间".to_string()));
    }
    if !(1..=60).contains(&req.max_steps) {
        return Err(EngineError::BadRequest("最大执行步数须在 1 ~ 60 之间".to_string()));
    }
    Ok(())
}

fn map_unique_agent_err(err: sqlx::Error) -> EngineError {
    let msg = err.to_string();
    if msg.contains("agents.feishu_bot_id") {
        EngineError::Conflict(
            "该飞书机器人已被其他 Agent 绑定，一个飞书机器人只能被一个 Agent 绑定".to_string(),
        )
    } else if msg.contains("idx_agents_one_enabled_per_category") || msg.contains("agents.category") {
        EngineError::Conflict("同类型 Agent 只能有一个处于生效状态，请先停用同类型其他 Agent 或重试".to_string())
    } else if msg.contains("UNIQUE constraint failed") {
        EngineError::Conflict("同名 Agent 已存在，请更换名称".to_string())
    } else {
        EngineError::Database(err)
    }
}
