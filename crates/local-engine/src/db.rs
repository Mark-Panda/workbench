use std::fs;
use std::path::Path;
use std::str::FromStr;

use chrono::Utc;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;

use crate::crypto::SecretCipher;
use crate::error::{EngineError, EngineResult};

pub async fn open_sqlite_pool(db_path: &Path) -> EngineResult<SqlitePool> {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| EngineError::Internal(format!("无法创建本地数据目录: {e}")))?;
    }

    let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))
        .map_err(|e| EngineError::Internal(format!("SQLite 连接路径无效: {e}")))?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal);

    let pool = SqlitePoolOptions::new()
        .max_connections(8)
        .connect_with(options)
        .await?;

    init_schema(&pool).await?;
    Ok(pool)
}

pub async fn open_in_memory_pool() -> EngineResult<SqlitePool> {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .map_err(|e| EngineError::Internal(e.to_string()))?
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    init_schema(&pool).await?;
    Ok(pool)
}

async fn init_schema(pool: &SqlitePool) -> EngineResult<()> {
    let ddl_statements = [
        r#"CREATE TABLE IF NOT EXISTS llm_models (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            provider TEXT NOT NULL,
            base_url TEXT NOT NULL,
            model_name TEXT NOT NULL,
            api_key_enc TEXT,
            supports_vision INTEGER NOT NULL DEFAULT 0,
            is_default INTEGER NOT NULL DEFAULT 0,
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS feishu_bots (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            description TEXT NOT NULL DEFAULT '',
            app_id TEXT NOT NULL UNIQUE,
            app_secret_enc TEXT NOT NULL,
            api_base TEXT NOT NULL DEFAULT 'https://open.feishu.cn',
            bot_name TEXT,
            bot_open_id TEXT,
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS agents (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            category TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            system_prompt TEXT NOT NULL,
            model_id TEXT REFERENCES llm_models(id) ON DELETE SET NULL,
            temperature REAL NOT NULL DEFAULT 0.2,
            max_steps INTEGER NOT NULL DEFAULT 16,
            bound_skill_ids TEXT NOT NULL DEFAULT '[]',
            bound_mcp_ids TEXT NOT NULL DEFAULT '[]',
            feishu_bot_id TEXT UNIQUE REFERENCES feishu_bots(id) ON DELETE SET NULL,
            enabled INTEGER NOT NULL DEFAULT 1,
            is_builtin INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS skills (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            category TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            content_md TEXT NOT NULL,
            required_mcps TEXT NOT NULL DEFAULT '[]',
            bundle_dir TEXT,
            bundled_files TEXT NOT NULL DEFAULT '[]',
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS mcp_servers (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            transport TEXT NOT NULL DEFAULT 'streamable_http',
            endpoint_url TEXT NOT NULL,
            credential_enc TEXT,
            tool_policies TEXT NOT NULL DEFAULT '{}',
            discovered_tools TEXT NOT NULL DEFAULT '[]',
            enabled INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS requirements (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            source_type TEXT NOT NULL DEFAULT 'manual',
            source_uri TEXT,
            content_md TEXT NOT NULL,
            mindmap_json TEXT,
            status TEXT NOT NULL DEFAULT 'draft',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_cases (
            id TEXT PRIMARY KEY,
            requirement_id TEXT REFERENCES requirements(id) ON DELETE CASCADE,
            acceptance_id TEXT NOT NULL DEFAULT '',
            module_path TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL,
            platform TEXT NOT NULL DEFAULT 'web',
            priority TEXT NOT NULL DEFAULT 'P1',
            preconditions TEXT NOT NULL DEFAULT '',
            target_url TEXT NOT NULL DEFAULT '',
            steps_json TEXT NOT NULL DEFAULT '[]',
            assertion_spec TEXT NOT NULL DEFAULT 'status_ok',
            review_status TEXT NOT NULL DEFAULT 'draft',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_runs (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            requirement_id TEXT,
            test_case_id TEXT REFERENCES test_cases(id) ON DELETE SET NULL,
            agent_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
            runner_type TEXT NOT NULL,
            device_ref TEXT,
            device_name TEXT,
            goal TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL,
            verdict TEXT NOT NULL DEFAULT '',
            total_cases INTEGER NOT NULL DEFAULT 1,
            passed_cases INTEGER NOT NULL DEFAULT 0,
            failed_cases INTEGER NOT NULL DEFAULT 0,
            started_at TEXT NOT NULL,
            finished_at TEXT
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_run_steps (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES test_runs(id) ON DELETE CASCADE,
            step_index INTEGER NOT NULL,
            test_case_id TEXT,
            title TEXT NOT NULL,
            action_summary TEXT NOT NULL,
            outcome TEXT NOT NULL,
            detail TEXT NOT NULL DEFAULT '',
            screenshot_path TEXT,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS agent_chat_messages (
            id TEXT PRIMARY KEY,
            agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            source TEXT NOT NULL DEFAULT 'desktop',
            feishu_chat_id TEXT,
            feishu_sender_name TEXT,
            tool_calls_json TEXT,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS feishu_inbox_events (
            bot_id TEXT NOT NULL,
            event_id TEXT NOT NULL,
            received_at TEXT NOT NULL,
            PRIMARY KEY (bot_id, event_id)
        )"#,
        r#"CREATE TABLE IF NOT EXISTS model_benchmarks (
            id TEXT PRIMARY KEY,
            model_id TEXT NOT NULL REFERENCES llm_models(id) ON DELETE CASCADE,
            suite_version TEXT NOT NULL,
            passed_cases INTEGER NOT NULL DEFAULT 0,
            total_cases INTEGER NOT NULL DEFAULT 3,
            avg_latency_ms INTEGER NOT NULL DEFAULT 0,
            result_json TEXT NOT NULL,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_case_revisions (
            id TEXT PRIMARY KEY,
            test_case_id TEXT NOT NULL REFERENCES test_cases(id) ON DELETE CASCADE,
            revision INTEGER NOT NULL,
            title TEXT NOT NULL,
            acceptance_id TEXT NOT NULL DEFAULT '',
            module_path TEXT NOT NULL DEFAULT '',
            platform TEXT NOT NULL DEFAULT 'web',
            priority TEXT NOT NULL DEFAULT 'P1',
            preconditions TEXT NOT NULL DEFAULT '',
            target_url TEXT NOT NULL DEFAULT '',
            steps_json TEXT NOT NULL DEFAULT '[]',
            assertion_spec TEXT NOT NULL DEFAULT 'status_ok',
            source TEXT NOT NULL DEFAULT 'human_edit',
            change_reason TEXT,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS requirement_baselines (
            id TEXT PRIMARY KEY,
            requirement_id TEXT NOT NULL REFERENCES requirements(id) ON DELETE CASCADE,
            baseline_no TEXT NOT NULL,
            source_revision TEXT NOT NULL DEFAULT 'rev-1',
            status TEXT NOT NULL DEFAULT 'approved',
            base_app_token TEXT NOT NULL DEFAULT '',
            base_table_id TEXT NOT NULL DEFAULT '',
            withdraw_reason TEXT,
            approved_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS requirement_import_jobs (
            id TEXT PRIMARY KEY,
            source_ref TEXT NOT NULL,
            source_type TEXT NOT NULL DEFAULT 'feishu_docx',
            revision TEXT NOT NULL DEFAULT 'rev-1',
            platforms_json TEXT NOT NULL DEFAULT '["web"]',
            default_target_url TEXT NOT NULL DEFAULT '',
            feishu_bot_id TEXT,
            agent_id TEXT,
            state TEXT NOT NULL DEFAULT 'queued',
            stage TEXT NOT NULL DEFAULT 'queued',
            error_message TEXT,
            requirement_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS sync_operations (
            operation_key TEXT PRIMARY KEY,
            requirement_id TEXT,
            test_case_id TEXT,
            connector_id TEXT NOT NULL DEFAULT 'feishu_bitable',
            direction TEXT NOT NULL DEFAULT 'outbound',
            state TEXT NOT NULL DEFAULT 'pending',
            attempts INTEGER NOT NULL DEFAULT 1,
            base_app_token TEXT NOT NULL DEFAULT '',
            base_table_id TEXT NOT NULL DEFAULT '',
            detail TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS case_edit_sessions (
            id TEXT PRIMARY KEY,
            requirement_id TEXT NOT NULL REFERENCES requirements(id) ON DELETE CASCADE,
            agent_id TEXT,
            scope_case_ids_json TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS case_edit_messages (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES case_edit_sessions(id) ON DELETE CASCADE,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS case_change_proposals (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES case_edit_sessions(id) ON DELETE CASCADE,
            requirement_id TEXT NOT NULL REFERENCES requirements(id) ON DELETE CASCADE,
            summary TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'pending',
            items_json TEXT NOT NULL DEFAULT '[]',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_credentials (
            id TEXT PRIMARY KEY,
            label TEXT NOT NULL UNIQUE,
            target_scope TEXT NOT NULL DEFAULT '',
            username TEXT NOT NULL,
            password_enc TEXT NOT NULL,
            notes TEXT NOT NULL DEFAULT '',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_cases_req ON test_cases(requirement_id)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_case_revisions_case ON test_case_revisions(test_case_id, revision DESC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_req_baselines_req ON requirement_baselines(requirement_id, approved_at DESC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_case_edit_msgs_sess ON case_edit_messages(session_id, created_at ASC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_run_steps_run ON test_run_steps(run_id, step_index)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_agent_chat_agent ON agent_chat_messages(agent_id, created_at)"#,
        // 存量数据归一化：每种功能分类最多只保留 1 个生效中的 Agent（按最近更新优先）
        r#"UPDATE agents
           SET enabled = 0
           WHERE enabled = 1
             AND id NOT IN (
               SELECT keep_id FROM (
                 SELECT id AS keep_id,
                        ROW_NUMBER() OVER (
                          PARTITION BY category
                          ORDER BY updated_at DESC, is_builtin DESC, id ASC
                        ) AS rn
                 FROM agents
                 WHERE enabled = 1
               )
               WHERE rn = 1
             )"#,
        // 数据库层强约束：每种类型（category）只能有一个 Agent 处于生效状态（enabled = 1）
        r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_agents_one_enabled_per_category
           ON agents(category)
           WHERE enabled = 1"#,
    ];

    for sql in ddl_statements {
        sqlx::query(sql).execute(pool).await?;
    }

    // 兼容存量本地数据库：若旧 skills 表缺少压缩包资源列则自动补齐
    let skill_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(skills)")
            .fetch_all(pool)
            .await?;
    if !skill_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "bundle_dir")
    {
        sqlx::query("ALTER TABLE skills ADD COLUMN bundle_dir TEXT")
            .execute(pool)
            .await?;
    }
    if !skill_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "bundled_files")
    {
        sqlx::query("ALTER TABLE skills ADD COLUMN bundled_files TEXT NOT NULL DEFAULT '[]'")
            .execute(pool)
            .await?;
    }

    // 兼容存量本地数据库：补齐 llm_models 能力标签与向量字段
    let model_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(llm_models)")
            .fetch_all(pool)
            .await?;
    if !model_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "capabilities")
    {
        sqlx::query("ALTER TABLE llm_models ADD COLUMN capabilities TEXT NOT NULL DEFAULT '[\"chat\"]'")
            .execute(pool)
            .await?;
    }
    if !model_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "embedding_dimensions")
    {
        sqlx::query("ALTER TABLE llm_models ADD COLUMN embedding_dimensions INTEGER")
            .execute(pool)
            .await?;
    }
    if !model_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "embedding_space_key")
    {
        sqlx::query("ALTER TABLE llm_models ADD COLUMN embedding_space_key TEXT")
            .execute(pool)
            .await?;
    }

    // 兼容存量本地数据库：补齐 test_runs 与 test_run_steps 的 Skydive / 耗时 / 控件树指标列
    let run_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(test_runs)")
            .fetch_all(pool)
            .await?;
    if !run_cols.iter().any(|(_, name, _, _, _, _)| name == "mode") {
        sqlx::query("ALTER TABLE test_runs ADD COLUMN mode TEXT NOT NULL DEFAULT 'turn_based'")
            .execute(pool)
            .await?;
    }
    if !run_cols.iter().any(|(_, name, _, _, _, _)| name == "platform") {
        sqlx::query("ALTER TABLE test_runs ADD COLUMN platform TEXT NOT NULL DEFAULT ''")
            .execute(pool)
            .await?;
    }
    if !run_cols.iter().any(|(_, name, _, _, _, _)| name == "model_name") {
        sqlx::query("ALTER TABLE test_runs ADD COLUMN model_name TEXT")
            .execute(pool)
            .await?;
    }
    if !run_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "stream_frames_observed")
    {
        sqlx::query("ALTER TABLE test_runs ADD COLUMN stream_frames_observed INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    if !run_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "stream_frames_skipped_static")
    {
        sqlx::query(
            "ALTER TABLE test_runs ADD COLUMN stream_frames_skipped_static INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }

    let step_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(test_run_steps)")
            .fetch_all(pool)
            .await?;
    if !step_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "duration_ms")
    {
        sqlx::query("ALTER TABLE test_run_steps ADD COLUMN duration_ms INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    if !step_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "ui_nodes_count")
    {
        sqlx::query("ALTER TABLE test_run_steps ADD COLUMN ui_nodes_count INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    if !step_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "dhash_hex")
    {
        sqlx::query("ALTER TABLE test_run_steps ADD COLUMN dhash_hex TEXT")
            .execute(pool)
            .await?;
    }
    if !step_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "changed_bits")
    {
        sqlx::query("ALTER TABLE test_run_steps ADD COLUMN changed_bits INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }

    // 兼容存量本地数据库：补齐 requirements 与 test_cases 的修订/飞书映射/归档/拆分 Agent 列
    let req_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(requirements)")
            .fetch_all(pool)
            .await?;
    if !req_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "source_revision")
    {
        sqlx::query("ALTER TABLE requirements ADD COLUMN source_revision TEXT NOT NULL DEFAULT 'rev-1'")
            .execute(pool)
            .await?;
    }
    if !req_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "split_agent_id")
    {
        sqlx::query("ALTER TABLE requirements ADD COLUMN split_agent_id TEXT")
            .execute(pool)
            .await?;
    }
    if !req_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "split_agent_name")
    {
        sqlx::query("ALTER TABLE requirements ADD COLUMN split_agent_name TEXT")
            .execute(pool)
            .await?;
    }
    if !req_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "mindmap_feishu_url")
    {
        sqlx::query("ALTER TABLE requirements ADD COLUMN mindmap_feishu_url TEXT")
            .execute(pool)
            .await?;
    }

    let tc_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(test_cases)")
            .fetch_all(pool)
            .await?;
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "revision")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN revision INTEGER NOT NULL DEFAULT 1")
            .execute(pool)
            .await?;
    }
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "archived")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN archived INTEGER NOT NULL DEFAULT 0")
            .execute(pool)
            .await?;
    }
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "base_app_token")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN base_app_token TEXT")
            .execute(pool)
            .await?;
    }
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "base_table_id")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN base_table_id TEXT")
            .execute(pool)
            .await?;
    }
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "base_record_id")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN base_record_id TEXT")
            .execute(pool)
            .await?;
    }
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "feishu_record_url")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN feishu_record_url TEXT")
            .execute(pool)
            .await?;
    }
    if !tc_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "sync_state")
    {
        sqlx::query("ALTER TABLE test_cases ADD COLUMN sync_state TEXT")
            .execute(pool)
            .await?;
    }
    Ok(())
}

/// 幂等初始化本地内置功能型 Agent、SKILL，并按需从 `.env` 导入可选默认大模型与飞书机器人配置。
pub async fn seed_builtin_defaults(pool: &SqlitePool, cipher: &SecretCipher) -> EngineResult<()> {
    let now = Utc::now().to_rfc3339();

    // 1. 内置 2 个基础 SKILL SOP
    let builtin_skills = [
        (
            "skl_builtin_prd_split",
            "需求拆解与验收标准 SOP",
            "prd",
            "指导需求拆分 Agent 按模块、场景、验收标准（AC）与正反用例完整覆盖需求。",
            "# 需求拆解与验收标准 SOP\n\n1. 先识别业务模块、核心用户角色与状态流转。\n2. 为每个功能点拆分正常路径、边界条件、异常/容错路径。\n3. 每条测试用例必须包含清晰的验收编号（AC-01...）、前置条件、操作步骤和可验证断言。\n4. 对 Web 类用例优先给出可执行的确定性断言（status_ok / title_equals / visible_text / url_contains）。",
        ),
        (
            "skl_builtin_auto_test",
            "自动化测试执行与证据留存 SOP",
            "test",
            "指导测试自动化 Agent 先确认目标用例与设备状态，执行后基于真实回执和截图给出严谨结论。",
            "# 自动化测试执行与证据留存 SOP\n\n1. 执行前先列出待测用例与本机在线设备。\n2. Web 用例调用 Playwright 执行，真机或桌面用例通过本机硬件驱动执行并采集截图。\n3. 严禁编造未实际运行的测试通过结论；任何失败必须给出具体错误原因和复现步骤。",
        ),
    ];

    for (id, name, category, desc, content_md) in builtin_skills {
        sqlx::query(
            "INSERT OR IGNORE INTO skills (id, name, category, description, content_md, required_mcps, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, '[]', 1, ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(category)
        .bind(desc)
        .bind(content_md)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await?;
    }

    // 2. 内置 4 个功能型 Agent（仅当 agents 表为空时写入，允许用户后续自由编辑或删除）
    let existing_agents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents")
        .fetch_one(pool)
        .await?;
    if existing_agents == 0 {
        let builtin_agents = [
            (
                "agt_builtin_prd",
                "需求拆分助手",
                "prd",
                "将自然语言需求、Markdown PRD 或飞书文档拆解为思维导图与可执行测试用例，并直接写入本地用例库。",
                "你是资深测试架构师与需求分析专家 Agent。当用户提供需求正文、功能描述或飞书文档链接时，优先调用 split_requirement_to_cases 工具将其拆解为结构化思维导图与测试用例并保存到工作台；也可以调用 list_requirements / list_test_cases 查询已有需求与用例。回答请简洁清晰，重点列出拆出的模块、AC 编号和可执行建议。",
                r#"["skl_builtin_prd_split"]"#,
            ),
            (
                "agt_builtin_test",
                "自动化测试专家",
                "test",
                "调度本地 Playwright 浏览器或真机/桌面端执行测试用例自动化测试，留存截图证据并输出测试报告。",
                "你是自动化测试执行专家 Agent。当用户要求执行测试、回归某条用例、测试某个网址或运行某个需求下的全部用例时，请主动调用 list_test_cases、list_local_devices、run_web_test、run_device_test 或 list_test_runs 等真实工具完成执行，并严格依据工具返回的真实通过/失败结果与截图证据进行汇报，绝不凭空编造测试结果。",
                r#"["skl_builtin_auto_test"]"#,
            ),
            (
                "agt_builtin_device",
                "设备管理专家",
                "device",
                "发现与诊断本机 Android/HarmonyOS/桌面/浏览器设备，支持截屏观察、点击、滑动、输入与网页跳转。",
                "你是本机设备发现与硬件操控专家 Agent。请使用 list_local_devices 扫描本机真实设备，使用 capture_device_screen 获取实时界面与控件树，使用 control_device 执行点击/滑动/输入/按键/跳转网址，使用 run_env_doctor 检查本机 adb/hdc/ffmpeg/node 等环境依赖。",
                "[]",
            ),
            (
                "agt_builtin_general",
                "全能工作台助手",
                "general",
                "综合协作 Agent，可按需调用设备、需求拆分、自动化测试及所有已绑定的 SKILL 与 MCP 工具。",
                "你是 AI Workbench 本地桌面工作台全能助手。你可以根据用户意图灵活调用已绑定的 MCP 工具以及需求拆分、测试用例查询、自动化测试、本机设备发现与操控工具，用中文给出清晰、准确、基于真实执行结果的答复。",
                "[]",
            ),
        ];

        for (id, name, category, desc, prompt, skills_json) in builtin_agents {
            sqlx::query(
                "INSERT OR IGNORE INTO agents
                 (id, name, category, description, system_prompt, model_id, temperature, max_steps,
                  bound_skill_ids, bound_mcp_ids, feishu_bot_id, enabled, is_builtin, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, NULL, 0.2, 16, ?, '[]', NULL, 1, 1, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(category)
            .bind(desc)
            .bind(prompt)
            .bind(skills_json)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
    }

    // 3. 若本地尚无模型配置且环境变量设置了 LLM_URL + LLM_MODEL，则自动加密导入为默认模型
    let existing_models: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_models")
        .fetch_one(pool)
        .await?;
    if existing_models == 0 {
        let env_url = std::env::var("LLM_URL").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let env_model = std::env::var("LLM_MODEL").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let env_key = std::env::var("LLM_API_KEY").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        if let (Some(base_url), Some(model_name)) = (env_url, env_model) {
            let provider = infer_provider_from_url(&base_url, &model_name);
            let api_key_enc = env_key
                .as_deref()
                .map(|k| cipher.encrypt(k))
                .transpose()
                .map_err(|e| EngineError::Internal(e.to_string()))?;
            let inferred = crate::models::classify_discovered_model(
                model_name.clone(),
                None,
                Vec::new(),
                false,
            );
            let supports_vision = if inferred.capabilities.iter().any(|c| c == "vision") {
                1
            } else {
                0
            };
            let caps_json = serde_json::to_string(&inferred.capabilities)
                .unwrap_or_else(|_| "[\"chat\"]".to_string());
            sqlx::query(
                "INSERT OR IGNORE INTO llm_models
                 (id, name, provider, base_url, model_name, api_key_enc, supports_vision, capabilities, is_default, enabled, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, 1, ?, ?)",
            )
            .bind("mdl_env_default")
            .bind(format!("环境默认模型 ({model_name})"))
            .bind(provider)
            .bind(base_url)
            .bind(model_name)
            .bind(api_key_enc)
            .bind(supports_vision)
            .bind(caps_json)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
    }

    // 4. 若本地尚无飞书机器人且环境变量设置了 FEISHU_APP_ID + FEISHU_APP_SECRET，则加密导入（默认禁用，由用户在管理页启用与绑定 Agent）
    let existing_bots: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM feishu_bots")
        .fetch_one(pool)
        .await?;
    if existing_bots == 0 {
        let app_id = std::env::var("FEISHU_APP_ID").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let app_secret = std::env::var("FEISHU_APP_SECRET").ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let api_base = std::env::var("FEISHU_API_BASE")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "https://open.feishu.cn".to_string());
        if let (Some(aid), Some(secret)) = (app_id, app_secret) {
            let secret_enc = cipher
                .encrypt(&secret)
                .map_err(|e| EngineError::Internal(e.to_string()))?;
            sqlx::query(
                "INSERT OR IGNORE INTO feishu_bots
                 (id, name, description, app_id, app_secret_enc, api_base, bot_name, bot_open_id, enabled, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, NULL, NULL, 1, ?, ?)",
            )
            .bind("fbot_env_imported")
            .bind("环境默认飞书机器人")
            .bind("从本地 .env 自动导入，已开启官方 WebSocket 长连接，可直接绑定到指定 Agent。")
            .bind(aid)
            .bind(secret_enc)
            .bind(api_base)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await?;
        }
    }

    Ok(())
}

fn infer_provider_from_url(base_url: &str, model_name: &str) -> &'static str {
    let lower_url = base_url.to_ascii_lowercase();
    let lower_model = model_name.to_ascii_lowercase();
    if lower_url.contains("deepseek") || lower_model.contains("deepseek") {
        "deepseek"
    } else if lower_url.contains("anthropic") || lower_model.contains("claude") {
        "anthropic"
    } else if lower_url.contains("generativelanguage.googleapis.com") || lower_model.contains("gemini") {
        "gemini"
    } else if lower_url.contains("11434") || lower_url.contains("ollama") {
        "ollama"
    } else {
        "openai_compatible"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn normalizes_duplicate_enabled_agents_and_enforces_partial_unique_index() {
        let dir = std::env::temp_dir().join(format!("aiw_db_norm_{}", ulid::Ulid::generate()));
        let db_path = dir.join("workbench.db");
        fs::create_dir_all(&dir).unwrap();

        // 模拟旧版本数据库：无部分唯一索引，同分类 prd 存在 2 个 enabled = 1 的 Agent
        {
            let opts = SqliteConnectOptions::from_str(&format!("sqlite://{}", db_path.display()))
                .unwrap()
                .create_if_missing(true);
            let raw_pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(opts)
                .await
                .unwrap();
            sqlx::query(
                r#"CREATE TABLE agents (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL UNIQUE,
                    category TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    system_prompt TEXT NOT NULL,
                    model_id TEXT,
                    temperature REAL NOT NULL DEFAULT 0.2,
                    max_steps INTEGER NOT NULL DEFAULT 16,
                    bound_skill_ids TEXT NOT NULL DEFAULT '[]',
                    bound_mcp_ids TEXT NOT NULL DEFAULT '[]',
                    feishu_bot_id TEXT UNIQUE,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    is_builtin INTEGER NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )"#,
            )
            .execute(&raw_pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO agents (id, name, category, system_prompt, enabled, is_builtin, created_at, updated_at)
                 VALUES
                 ('agt_old', '旧需求Agent', 'prd', 'p1', 1, 1, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'),
                 ('agt_new', '新需求Agent', 'prd', 'p2', 1, 0, '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z')",
            )
            .execute(&raw_pool)
            .await
            .unwrap();
        }

        // 用新 Schema 打开后应自动归一化：仅保留最近更新的 agt_new 为 enabled = 1
        let pool = open_sqlite_pool(&db_path).await.unwrap();
        let old_enabled: i64 =
            sqlx::query_scalar("SELECT enabled FROM agents WHERE id = 'agt_old'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let new_enabled: i64 =
            sqlx::query_scalar("SELECT enabled FROM agents WHERE id = 'agt_new'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(old_enabled, 0);
        assert_eq!(new_enabled, 1);

        // 直接插入第二个同分类 enabled = 1 记录必须被 SQLite 唯一部分索引拒绝
        let dup_err = sqlx::query(
            "INSERT INTO agents (id, name, category, system_prompt, enabled, is_builtin, created_at, updated_at)
             VALUES ('agt_dup', '冲突需求Agent', 'prd', 'p3', 1, 0, '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(dup_err.to_string().contains("UNIQUE constraint failed"));

        let _ = fs::remove_dir_all(&dir);
    }
}
