-- 0006: 个人飞书机器人绑定/Step-Up/共享待办扩展 + 企业级模型管理检测与紧急吊销扩展
-- 严格保持全部租户表 FORCE ROW LEVEL SECURITY 与非特权 workbench_app 权限边界。

-- ============================================================================
-- 1. 个人飞书连接安全字段与 RLS 补齐
-- ============================================================================
ALTER TABLE personal_feishu_connections
    ADD COLUMN IF NOT EXISTS app_name TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS app_secret_encrypted TEXT,
    ADD COLUMN IF NOT EXISTS verification_token_encrypted TEXT,
    ADD COLUMN IF NOT EXISTS encrypt_key_encrypted TEXT,
    ADD COLUMN IF NOT EXISTS created_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ NOT NULL DEFAULT NOW();

ALTER TABLE personal_feishu_connections ENABLE ROW LEVEL SECURITY;
ALTER TABLE personal_feishu_connections FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_policy ON personal_feishu_connections;
CREATE POLICY tenant_isolation_policy ON personal_feishu_connections
    USING (workspace_tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (workspace_tenant_id = current_setting('app.current_tenant_id', true));

-- 仅用于 HTTPS 回调入口根据服务端登记的 connection_id 解析租户（不信任外部报文中的租户字段）
CREATE OR REPLACE FUNCTION public.feishu_resolve_connection_tenant(p_connection_id TEXT)
RETURNS TABLE(workspace_tenant_id TEXT, mode TEXT, status TEXT)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public
AS $$
    SELECT workspace_tenant_id, mode, status
    FROM public.personal_feishu_connections
    WHERE id = p_connection_id
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION public.feishu_resolve_connection_tenant(TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.feishu_resolve_connection_tenant(TEXT) TO workbench_app;

-- ============================================================================
-- 2. 近期身份再验证（Step-Up）与短时一次性绑定尝试表
-- ============================================================================
CREATE TABLE IF NOT EXISTS account_step_up_verifications (
    id          TEXT PRIMARY KEY,
    tenant_id   TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id     TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id  TEXT NOT NULL,
    purpose     TEXT NOT NULL CHECK (purpose IN ('personal_feishu_bind', 'credential_admin')),
    expires_at  TIMESTAMPTZ NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_step_up_lookup
    ON account_step_up_verifications(tenant_id, user_id, session_id, purpose, expires_at DESC);

CREATE TABLE IF NOT EXISTS personal_bot_bind_attempts (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id           TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id        TEXT NOT NULL,
    mode              TEXT NOT NULL CHECK (mode IN ('dedicated', 'tenant_shared')),
    connection_id     TEXT NOT NULL,
    challenge_hash    TEXT NOT NULL UNIQUE,
    state             TEXT NOT NULL DEFAULT 'waiting_chat'
        CHECK (state IN ('waiting_chat', 'verified', 'confirmed', 'expired', 'cancelled')),
    feishu_open_id    TEXT,
    private_chat_id   TEXT,
    feishu_tenant_key TEXT,
    expires_at        TIMESTAMPTZ NOT NULL,
    verified_at       TIMESTAMPTZ,
    confirmed_at      TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (tenant_id, connection_id, mode)
        REFERENCES personal_feishu_connections(workspace_tenant_id, id, mode) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_bind_attempts_owner
    ON personal_bot_bind_attempts(tenant_id, user_id, state, expires_at DESC);

-- ============================================================================
-- 3. 扩展 run_interventions 以同时支持 agent_runs 与 P0 test_runs 共享待办
-- ============================================================================
ALTER TABLE run_interventions
    ALTER COLUMN run_id DROP NOT NULL,
    ADD COLUMN IF NOT EXISTS project_id TEXT,
    ADD COLUMN IF NOT EXISTS test_run_id TEXT,
    ADD COLUMN IF NOT EXISTS prompt_summary TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS resolved_choice_id TEXT,
    ADD COLUMN IF NOT EXISTS resolved_by TEXT REFERENCES users(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS resolved_channel TEXT;

ALTER TABLE run_interventions
    DROP CONSTRAINT IF EXISTS ck_run_interventions_target;
ALTER TABLE run_interventions
    ADD CONSTRAINT ck_run_interventions_target CHECK (run_id IS NOT NULL OR test_run_id IS NOT NULL);

ALTER TABLE run_interventions
    DROP CONSTRAINT IF EXISTS fk_run_interventions_test_run;
ALTER TABLE run_interventions
    ADD CONSTRAINT fk_run_interventions_test_run
    FOREIGN KEY (tenant_id, project_id, test_run_id)
    REFERENCES test_runs(tenant_id, project_id, id) ON DELETE CASCADE;

ALTER TABLE personal_bot_outbox
    ADD COLUMN IF NOT EXISTS payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN IF NOT EXISTS created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN IF NOT EXISTS updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW();

-- ============================================================================
-- 4. 企业级模型管理：紧急吊销标记与异步连通/能力检测记录表
-- ============================================================================
ALTER TABLE llm_provider_configs
    ADD COLUMN IF NOT EXISTS revoked_at TIMESTAMPTZ;

CREATE TABLE IF NOT EXISTS llm_connection_checks (
    id                    TEXT PRIMARY KEY,
    tenant_id             TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    target_kind           TEXT NOT NULL CHECK (target_kind IN ('provider', 'model')),
    target_id             TEXT NOT NULL,
    target_config_version BIGINT NOT NULL,
    status                TEXT NOT NULL CHECK (status IN ('running', 'succeeded', 'failed')),
    reason_code           TEXT,
    latency_ms            INT,
    checked_at            TIMESTAMPTZ,
    created_by            TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_llm_checks_target
    ON llm_connection_checks(tenant_id, target_kind, target_id, created_at DESC);

-- ============================================================================
-- 5. 对所有新增含 tenant_id 表启用 FORCE RLS，并授予 workbench_app DML 权限
-- ============================================================================
DO $$
DECLARE
    tbl TEXT;
BEGIN
    FOREACH tbl IN ARRAY ARRAY[
        'account_step_up_verifications',
        'personal_bot_bind_attempts',
        'llm_connection_checks'
    ]
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY;', tbl);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY;', tbl);
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation_policy ON %I;', tbl);
        EXECUTE format(
            'CREATE POLICY tenant_isolation_policy ON %I USING (tenant_id = current_setting(''app.current_tenant_id'', true)) WITH CHECK (tenant_id = current_setting(''app.current_tenant_id'', true));',
            tbl
        );
    END LOOP;
END $$;

GRANT SELECT, INSERT, UPDATE, DELETE ON
    account_step_up_verifications,
    personal_bot_bind_attempts,
    llm_connection_checks
TO workbench_app;
