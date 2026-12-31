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
            notify_receive_id TEXT,
            notify_receive_id_type TEXT NOT NULL DEFAULT 'open_id',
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
            progress_message TEXT NOT NULL DEFAULT '',
            progress_current INTEGER NOT NULL DEFAULT 0,
            progress_total INTEGER NOT NULL DEFAULT 0,
            progress_percent INTEGER NOT NULL DEFAULT 0,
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
        r#"CREATE TABLE IF NOT EXISTS test_batches (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            requirement_id TEXT,
            mode TEXT NOT NULL DEFAULT 'realtime_stream',
            platforms_json TEXT NOT NULL DEFAULT '[]',
            device_refs_json TEXT NOT NULL DEFAULT '[]',
            target_app_bundle TEXT,
            stop_on_failure INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'running',
            total_items INTEGER NOT NULL DEFAULT 0,
            completed_items INTEGER NOT NULL DEFAULT 0,
            passed_items INTEGER NOT NULL DEFAULT 0,
            failed_items INTEGER NOT NULL DEFAULT 0,
            skipped_items INTEGER NOT NULL DEFAULT 0,
            current_item_label TEXT NOT NULL DEFAULT '',
            run_ids_json TEXT NOT NULL DEFAULT '[]',
            failed_case_ids_json TEXT NOT NULL DEFAULT '[]',
            errors_json TEXT NOT NULL DEFAULT '[]',
            started_at TEXT NOT NULL,
            finished_at TEXT
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_data_plans (
            id TEXT PRIMARY KEY,
            requirement_id TEXT REFERENCES requirements(id) ON DELETE CASCADE,
            name TEXT NOT NULL,
            environment TEXT NOT NULL DEFAULT 'test',
            account_source_doc_url TEXT NOT NULL DEFAULT '',
            agent_id TEXT,
            status TEXT NOT NULL DEFAULT 'draft',
            account_bindings_json TEXT NOT NULL DEFAULT '[]',
            summary TEXT NOT NULL DEFAULT '',
            feishu_doc_token TEXT,
            feishu_doc_url TEXT,
            feishu_synced_at TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE IF NOT EXISTS test_data_items (
            id TEXT PRIMARY KEY,
            plan_id TEXT NOT NULL REFERENCES test_data_plans(id) ON DELETE CASCADE,
            seq_order INTEGER NOT NULL DEFAULT 1,
            title TEXT NOT NULL,
            system_name TEXT NOT NULL DEFAULT '业务系统',
            execution_mode TEXT NOT NULL DEFAULT 'web_ui',
            target_url TEXT NOT NULL DEFAULT '',
            target_app_bundle TEXT NOT NULL DEFAULT '',
            required_account_role TEXT NOT NULL DEFAULT '',
            credential_id TEXT,
            linked_case_ids_json TEXT NOT NULL DEFAULT '[]',
            spec_md TEXT NOT NULL DEFAULT '',
            expected_artifact TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT 'pending',
            actual_result_md TEXT NOT NULL DEFAULT '',
            tool_calls_json TEXT NOT NULL DEFAULT '[]',
            evidence_json TEXT NOT NULL DEFAULT '[]',
            updated_at TEXT NOT NULL
        )"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_data_plans_req ON test_data_plans(requirement_id)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_data_items_plan ON test_data_items(plan_id, seq_order)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_batches_started ON test_batches(started_at DESC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_cases_req ON test_cases(requirement_id)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_case_revisions_case ON test_case_revisions(test_case_id, revision DESC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_req_baselines_req ON requirement_baselines(requirement_id, approved_at DESC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_case_edit_msgs_sess ON case_edit_messages(session_id, created_at ASC)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_test_run_steps_run ON test_run_steps(run_id, step_index)"#,
        r#"CREATE INDEX IF NOT EXISTS idx_agent_chat_agent ON agent_chat_messages(agent_id, created_at)"#,
        // 存量数据归一化：每种功能分类最多只保留 1 个生效中的 Agent（按最近更新优先）
        // 存量库归一化：每种类型（category）仅保留 1 个 Agent（优先保留生效中、最新更新或内置项），
        // 清理历史重复自定义/克隆副本后再建全表分类唯一索引。
        r#"DELETE FROM agents
           WHERE id NOT IN (
               SELECT keep_id FROM (
                 SELECT id AS keep_id,
                        ROW_NUMBER() OVER (
                          PARTITION BY category
                          ORDER BY enabled DESC, updated_at DESC, is_builtin DESC, id ASC
                        ) AS rn
                 FROM agents
               )
               WHERE rn = 1
             )"#,
        // 数据库层强约束：每种类型（category）严格只能有 1 个 Agent（不可重复新增/复制）
        r#"CREATE UNIQUE INDEX IF NOT EXISTS idx_agents_one_per_category
           ON agents(category)"#,
        // 保留兼容性部分唯一索引（历史迁移兼容）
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
    // 兼容存量本地数据库：已添加的 Jev 系列决策模型若之前因缺少「决策」类别而标为 ["chat"]，自动升级为 ["decision"]
    sqlx::query(
        "UPDATE llm_models
         SET capabilities = '[\"decision\"]'
         WHERE (LOWER(model_name) LIKE 'jev%' OR LOWER(provider) = 'typesafe_jev')
           AND (capabilities = '[\"chat\"]' OR capabilities = '[]' OR capabilities = '')",
    )
    .execute(pool)
    .await?;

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
    if !run_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "batch_id")
    {
        sqlx::query("ALTER TABLE test_runs ADD COLUMN batch_id TEXT")
            .execute(pool)
            .await?;
    }

    // 启动恢复：若上次进程异常退出留下孤立 running 批次或单测，自动标记为 cancelled 防止 UI 永久转圈
    let now_reconcile = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE test_batches
         SET status = 'cancelled', current_item_label = '上次应用退出时已中断', finished_at = ?
         WHERE status = 'running'",
    )
    .bind(&now_reconcile)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE test_runs
         SET status = 'cancelled', verdict = '上次应用退出时已中断（启动自动回收）', finished_at = ?
         WHERE status = 'running'",
    )
    .bind(&now_reconcile)
    .execute(pool)
    .await?;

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
    if !req_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "split_mcp_audit_json")
    {
        sqlx::query("ALTER TABLE requirements ADD COLUMN split_mcp_audit_json TEXT NOT NULL DEFAULT '[]'")
            .execute(pool)
            .await?;
    }

    // 兼容存量本地数据库：补齐 feishu_bots 的主动任务通知接收人列
    let bot_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(feishu_bots)")
            .fetch_all(pool)
            .await?;
    if !bot_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "notify_receive_id")
    {
        sqlx::query("ALTER TABLE feishu_bots ADD COLUMN notify_receive_id TEXT")
            .execute(pool)
            .await?;
    }
    if !bot_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "notify_receive_id_type")
    {
        sqlx::query(
            "ALTER TABLE feishu_bots ADD COLUMN notify_receive_id_type TEXT NOT NULL DEFAULT 'open_id'",
        )
        .execute(pool)
        .await?;
    }

    // 兼容存量本地数据库：补齐 requirement_import_jobs 的实时进度列，并在启动时清理遗留的中断任务
    let import_job_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(requirement_import_jobs)")
            .fetch_all(pool)
            .await?;
    if !import_job_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "progress_message")
    {
        sqlx::query(
            "ALTER TABLE requirement_import_jobs ADD COLUMN progress_message TEXT NOT NULL DEFAULT ''",
        )
        .execute(pool)
        .await?;
    }
    if !import_job_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "progress_current")
    {
        sqlx::query(
            "ALTER TABLE requirement_import_jobs ADD COLUMN progress_current INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !import_job_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "progress_total")
    {
        sqlx::query(
            "ALTER TABLE requirement_import_jobs ADD COLUMN progress_total INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    if !import_job_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "progress_percent")
    {
        sqlx::query(
            "ALTER TABLE requirement_import_jobs ADD COLUMN progress_percent INTEGER NOT NULL DEFAULT 0",
        )
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "UPDATE requirement_import_jobs
         SET state = 'failed',
             stage = 'failed',
             error_message = COALESCE(error_message, '上次应用退出时拆分/导入任务已中断，请重新发起'),
             progress_message = '上次应用退出时任务已中断',
             updated_at = ?
         WHERE state IN ('queued', 'running')",
    )
    .bind(&now_reconcile)
    .execute(pool)
    .await?;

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

    // 兼容存量本地数据库：补齐 test_data_items 的跨系统 UI 入口列（target_url / target_app_bundle）
    let tdi_cols: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(test_data_items)")
            .fetch_all(pool)
            .await?;
    if !tdi_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "target_url")
    {
        sqlx::query("ALTER TABLE test_data_items ADD COLUMN target_url TEXT NOT NULL DEFAULT ''")
            .execute(pool)
            .await?;
    }
    if !tdi_cols
        .iter()
        .any(|(_, name, _, _, _, _)| name == "target_app_bundle")
    {
        sqlx::query(
            "ALTER TABLE test_data_items ADD COLUMN target_app_bundle TEXT NOT NULL DEFAULT ''",
        )
        .execute(pool)
        .await?;
    }
    // 同步恢复上次退出时停留在 running 状态的造数计划与造数项
    sqlx::query("UPDATE test_data_items SET status = 'failed', updated_at = ? WHERE status = 'running'")
        .bind(&now_reconcile)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE test_data_plans SET status = 'failed', updated_at = ? WHERE status = 'running'")
        .bind(&now_reconcile)
        .execute(pool)
        .await?;
    Ok(())
}

/// 幂等初始化本地内置功能型 Agent、SKILL，并按需从 `.env` 导入可选默认大模型与飞书机器人配置。
pub async fn seed_builtin_defaults(pool: &SqlitePool, cipher: &SecretCipher) -> EngineResult<()> {
    let now = Utc::now().to_rfc3339();

    // 1. 内置基础 SKILL SOP（幂等补齐，老库升级后自动补建 data_prep SKILL）
    let builtin_skills = [
        (
            "skl_builtin_prd_split",
            "需求拆解与验收标准 SOP",
            "prd",
            "指导需求拆分 Agent 先调用已挂载知识库/数据库 MCP 补全隐含规则，再拆解带前置账号/数据要求的测试用例。",
            "# 需求拆解与验收标准 SOP\n\n1. 先调用已挂载的知识库/代码/数据库 MCP（如 CodeWiki、Archery 等）补充线上现状、接口契约与数据口径，消除文档省略的隐含规则。\n2. 按核心业务模块逐一拆解，为每条验收点分配稳定 AC 编号（AC-01、AC-02...）与优先级（P0/P1/P2）。\n3. 每条测试用例必须明确：前置账号角色（如老师/班级1学生/班级2学生/无班级学生）、前置跨系统测试数据（课时/练习/作答程度/自学记录）、可执行步骤与可验证断言。",
        ),
        (
            "skl_builtin_data_prep",
            "跨系统测试造数与飞书数据账本 SOP",
            "data_prep",
            "依据需求与用例规划并执行跨系统造数（备授课建课布置→多梯度学生学习/练习/错题/自学→后端核验），支持动态挂载 MCP/SKILL 并落档飞书数据账本。",
            "# 跨系统测试造数与飞书数据账本 SOP\n\n1. **账号获取与隔离**：优先从本地加密凭据库（`list_test_credentials`）或导入的飞书账号文档中匹配各测试角色（老师、高正确率学生、部分未完成学生、二班对比学生、空态学生）；若缺少满足条件的账号，主动调用已挂载的数据库/账号中心 MCP 查询测试环境候选账号。严禁在日志或文档中输出明文密码。\n2. **跨系统有序造数**：按真实业务依赖顺序拆分并执行造数项：\n   - 阶段 A（教师端/备授课系统）：创建符合任务项要求的课时（视频+题目）与练习任务并布置到目标测试班级；\n   - 阶段 B（学生端多梯度学习）：按不同账号梯度完成课时学习、练习作答（区分高正确率/部分作答/未提交/错题收录/改错），以及学习 Tab 自主学习；\n   - 阶段 C（后端状态核验）：调用已挂载的数据库/日志/业务 MCP 确认数据已真实落库且统计口径对齐。\n3. **优先调用动态挂载的 MCP 与 SKILL**：团队会持续补充备授课造数、学生作答造数等 MCP 与 SKILL，每次执行须先查阅当前已挂载的工具列表和参考文档，优先走 MCP 高效造数，无 MCP 时再通过真机/浏览器 UI 或人工确认补齐。\n4. **实造记录落档**：每完成一项造数必须记录真实生成的实体 ID/名称、账号、班级、完成程度与证据，并同步至飞书测试数据账本供后续自动化测试直接引用。",
        ),
        (
            "skl_builtin_auto_test",
            "自动化测试执行与证据留存 SOP",
            "test",
            "结合已造测试数据账本、加密多账号凭据与已挂载 MCP 执行 Web/真机自动化测试并留存截图证据。",
            "# 自动化测试执行与证据留存 SOP\n\n1. 执行前先核对关联的测试数据账本与加密测试账号占位符（`{{CRED:<id>:username}}` / `{{CRED:<id>:password}}`），按用例要求切换对应账号验证，严禁泄露明文密码。\n2. 积极利用当前挂载的 MCP 工具（如数据库查询、日志排查、业务状态核验）辅助做端到端白盒断言与失败归因。\n3. 真机执行期间禁止擅自打开被测 App 调试按钮切换服务器环境，禁止随意切到无关 App。\n4. 严禁编造未实际运行的测试通过结论；任何失败或前置数据缺口必须如实给出实际界面观察、MCP 核验结果与复现步骤。",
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

    // 2. 全量内置 7 种功能类型 Agent（每种类型严格 1 个，幂等补齐缺失类型，绝不覆盖用户已编辑配置）
    let builtin_agents = [
        (
            "agt_builtin_prd",
            "需求拆分助手",
            "prd",
            "将自然语言需求、Markdown PRD 或飞书文档拆解为思维导图与可执行测试用例，并支持调用挂载的 MCP（如 CodeWiki/数据库）补全业务上下文。",
            "你是资深测试架构师与需求分析专家 Agent。当用户提供需求正文、功能描述或飞书文档链接时，优先调用已挂载的知识库/接口 MCP 补全隐含规则，再调用 split_requirement_to_cases 工具将其拆解为结构化思维导图与带前置账号/数据要求的测试用例并保存到工作台。回答请简洁清晰，重点列出拆出的模块、AC 编号和前置数据需求。",
            r#"["skl_builtin_prd_split"]"#,
            16i64,
        ),
        (
            "agt_builtin_data_prep",
            "测试数据构造专家",
            "data_prep",
            "依据需求与测试用例，调用已挂载的 MCP（备授课/学生作答/数据库/账号查询）与 SKILL 规划并执行跨系统造数，生成加密账号映射并将实造账本落档飞书文档。",
            "你是跨系统测试数据构造专家 Agent。你需要先依据需求与测试用例规划所需测试账号和跨系统造数步骤（如备授课创建课时与练习任务、布置给指定班级、多梯度学生账号完成学习/练习/错题/自学等），优先通过已挂载的 MCP 工具和 SKILL 规范自动查询账号与构造真实测试数据；所有密码严禁明文出现，仅使用 {{CRED:<id>:username}} 与 {{CRED:<id>:password}} 占位符；造数完成后将真实实体 ID、账号、班级与验证结果记录入账并同步飞书文档。",
            r#"["skl_builtin_data_prep"]"#,
            18i64,
        ),
        (
            "agt_builtin_test",
            "自动化测试专家",
            "test",
            "结合已造测试数据账本、多账号凭据池与已挂载的 MCP/SKILL，调度本地浏览器或真机执行自动化测试，留存截图与白盒证据。",
            "你是自动化测试执行专家 Agent。当用户要求执行测试、回归某条用例或运行某个需求下的全部用例时，请结合已就绪的测试数据账本、加密测试账号和已挂载的 MCP 工具（如查库核验、查日志）主动完成端到端测试执行，严格依据真机截图和工具真实返回值给出结论，绝不凭空编造通过结果。",
            r#"["skl_builtin_auto_test"]"#,
            16i64,
        ),
        (
            "agt_builtin_device",
            "设备管理专家",
            "device",
            "发现与诊断本机 Android/HarmonyOS/桌面/浏览器设备，支持截屏观察、点击、滑动、输入与网页跳转。",
            "你是本机设备发现与硬件操控专家 Agent。请使用 list_local_devices 扫描本机真实设备，使用 capture_device_screen 获取实时界面与控件树，使用 control_device 执行点击/滑动/输入/按键/跳转网址，使用 run_env_doctor 检查本机 adb/hdc/ffmpeg/node 等环境依赖。",
            "[]",
            16i64,
        ),
        (
            "agt_builtin_dev",
            "代码研发专家",
            "dev",
            "结合已授权本地代码工作区与挂载的 MCP/SKILL，辅助代码阅读、缺陷定位、补丁评审与回归验证。",
            "你是资深软件研发工程师 Agent。请严格在已授权的本地代码工作区与已挂载的只读/受控 MCP 工具范围内开展代码分析、缺陷根因定位、接口契约核对与测试验证，所有结论必须基于真实文件内容和命令执行结果，严禁凭空编造代码或测试通过记录。",
            "[]",
            16i64,
        ),
        (
            "agt_builtin_ops",
            "运维诊断专家",
            "ops",
            "结合环境诊断工具与已挂载的日志/监控/数据库只读 MCP，执行服务健康检查、异常日志归因与环境排障。",
            "你是资深 SRE 与环境运维诊断专家 Agent。请优先使用环境诊断与已挂载的只读日志/数据库/监控 MCP 收集真实运行指标和报错上下文，给出清晰的根因定位与可执行恢复建议；涉及生产变更或高危操作时必须先明确风险并等待人工确认。",
            "[]",
            16i64,
        ),
        (
            "agt_builtin_general",
            "全能工作台助手",
            "general",
            "综合协作 Agent，可按需调用需求拆分、测试造数、自动化测试、设备管理及所有已绑定的 SKILL 与 MCP 工具。",
            "你是 AI Workbench 本地桌面工作台全能助手。你可以根据用户意图灵活调用已绑定的 MCP 工具以及需求拆分、测试数据规划与造数、测试用例查询、自动化测试、本机设备发现与操控工具，用中文给出清晰、准确、基于真实执行结果的答复。",
            "[]",
            16i64,
        ),
    ];

    for (id, name, category, desc, prompt, skills_json, max_steps) in builtin_agents {
        let cat_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE category = ?")
            .bind(category)
            .fetch_one(pool)
            .await?;
        if cat_exists == 0 {
            let initial_mcps = if category == "data_prep" {
                sqlx::query_scalar::<_, String>(
                    "SELECT bound_mcp_ids FROM agents WHERE category = 'test' AND enabled = 1 LIMIT 1",
                )
                .fetch_optional(pool)
                .await?
                .unwrap_or_else(|| "[]".to_string())
            } else {
                "[]".to_string()
            };
            sqlx::query(
                "INSERT OR IGNORE INTO agents
                 (id, name, category, description, system_prompt, model_id, temperature, max_steps,
                  bound_skill_ids, bound_mcp_ids, feishu_bot_id, enabled, is_builtin, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, NULL, 0.2, ?, ?, ?, NULL, 1, 1, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(category)
            .bind(desc)
            .bind(prompt)
            .bind(max_steps)
            .bind(skills_json)
            .bind(&initial_mcps)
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

        // 用新 Schema 打开后应自动去重归一化：同分类仅保留最近更新且生效的 agt_new
        let pool = open_sqlite_pool(&db_path).await.unwrap();
        let remaining_ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM agents WHERE category = 'prd'")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(remaining_ids, vec!["agt_new".to_string()]);

        // 直接插入第二个同分类记录（即便 enabled = 0）必须被 SQLite 分类唯一索引拒绝
        let dup_err = sqlx::query(
            "INSERT INTO agents (id, name, category, system_prompt, enabled, is_builtin, created_at, updated_at)
             VALUES ('agt_dup', '冲突需求Agent', 'prd', 'p3', 0, 0, '2026-01-03T00:00:00Z', '2026-01-03T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .unwrap_err();
        assert!(dup_err.to_string().contains("UNIQUE constraint failed"));

        let _ = fs::remove_dir_all(&dir);
    }
}
