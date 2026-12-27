-- 0017: adk-rust 3.1 三梯队企业能力全量迁移
-- 包含：多 Agent 协作/护栏/渐进技能披露/沙箱配置、Graph 时间旅行步骤检查点、Agent/模型评测中心、ACP 编码 Agent 与 Realtime 实时多模态会话。
-- 严格执行 FORCE RLS 租户隔离、私有可见性默认值与 workbench_app 最小权限授权。

ALTER TABLE public.agents
    ADD COLUMN IF NOT EXISTS orchestration_mode TEXT NOT NULL DEFAULT 'single'
        CHECK (orchestration_mode IN ('single', 'sequential', 'parallel', 'loop', 'coordinator')),
    ADD COLUMN IF NOT EXISTS sub_agent_ids JSONB NOT NULL DEFAULT '[]'::jsonb,
    ADD COLUMN IF NOT EXISTS guardrail_policy JSONB NOT NULL DEFAULT '{"block_prompt_injection":true,"redact_pii":true,"redact_secrets":true,"block_harmful":true}'::jsonb,
    ADD COLUMN IF NOT EXISTS skill_disclosure_mode TEXT NOT NULL DEFAULT 'progressive'
        CHECK (skill_disclosure_mode IN ('inline', 'progressive')),
    ADD COLUMN IF NOT EXISTS sandbox_enabled BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS routing_strategy TEXT NOT NULL DEFAULT 'single'
        CHECK (routing_strategy IN ('single', 'fallback', 'routed_decision'));

ALTER TABLE public.agent_runs
    ADD COLUMN IF NOT EXISTS parent_run_id TEXT,
    ADD COLUMN IF NOT EXISTS forked_from_step INT,
    ADD COLUMN IF NOT EXISTS guardrail_events_count INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS orchestration_mode TEXT NOT NULL DEFAULT 'single';

-- 1. Graph 时间旅行步骤级检查点表（支持从任意历史步 Fork 分叉重跑）
CREATE TABLE IF NOT EXISTS public.agent_run_checkpoints (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id       TEXT NOT NULL,
    agent_run_id     TEXT NOT NULL,
    step_index       INT NOT NULL CHECK (step_index >= 0),
    node_name        TEXT NOT NULL DEFAULT 'react_step',
    checkpoint_state JSONB NOT NULL DEFAULT '{}'::jsonb,
    summary          TEXT NOT NULL DEFAULT '',
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, agent_run_id, step_index),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, agent_run_id)
        REFERENCES public.agent_runs(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_agent_run_checkpoints_run
    ON public.agent_run_checkpoints (tenant_id, agent_run_id, step_index ASC);

-- 2. Agent 与模型自动化评测中心（adk-eval）
CREATE TABLE IF NOT EXISTS public.eval_suites (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id       TEXT NOT NULL,
    owner_user_id    TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    visibility_scope TEXT NOT NULL DEFAULT 'private'
        CHECK (visibility_scope IN ('private', 'project')),
    name             TEXT NOT NULL,
    description      TEXT NOT NULL DEFAULT '',
    target_type      TEXT NOT NULL DEFAULT 'agent'
        CHECK (target_type IN ('agent', 'model')),
    cases_json       JSONB NOT NULL DEFAULT '[]'::jsonb,
    pass_threshold   DOUBLE PRECISION NOT NULL DEFAULT 0.8
        CHECK (pass_threshold >= 0.0 AND pass_threshold <= 1.0),
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_eval_suites_project
    ON public.eval_suites (tenant_id, project_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS public.eval_runs (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id         TEXT NOT NULL,
    suite_id           TEXT NOT NULL,
    owner_user_id      TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    visibility_scope   TEXT NOT NULL DEFAULT 'private'
        CHECK (visibility_scope IN ('private', 'project')),
    target_agent_id    TEXT,
    target_model_id    TEXT,
    target_label       TEXT NOT NULL DEFAULT '',
    judge_mode         TEXT NOT NULL DEFAULT 'adk_eval_hybrid',
    status             TEXT NOT NULL DEFAULT 'running'
        CHECK (status IN ('running', 'completed', 'failed')),
    total_cases        INT NOT NULL DEFAULT 0,
    passed_cases       INT NOT NULL DEFAULT 0,
    pass_rate          DOUBLE PRECISION NOT NULL DEFAULT 0.0,
    avg_score          DOUBLE PRECISION NOT NULL DEFAULT 0.0,
    avg_latency_ms     BIGINT NOT NULL DEFAULT 0,
    total_tokens       BIGINT NOT NULL DEFAULT 0,
    estimated_cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0.0,
    results_json       JSONB NOT NULL DEFAULT '[]'::jsonb,
    error_message      TEXT,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at       TIMESTAMPTZ,
    FOREIGN KEY (tenant_id, project_id, suite_id)
        REFERENCES public.eval_suites(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_eval_runs_suite
    ON public.eval_runs (tenant_id, project_id, suite_id, created_at DESC);

-- 3. 受控 ACP 外部编码 Agent 注册表（adk-acp）
CREATE TABLE IF NOT EXISTS public.acp_coding_agents (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL,
    owner_user_id     TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    visibility_scope  TEXT NOT NULL DEFAULT 'private'
        CHECK (visibility_scope IN ('private', 'project')),
    name              TEXT NOT NULL,
    command_line      TEXT NOT NULL,
    working_dir       TEXT NOT NULL DEFAULT '',
    permission_policy TEXT NOT NULL DEFAULT 'read_only'
        CHECK (permission_policy IN ('read_only', 'confirm_writes', 'disabled')),
    description       TEXT NOT NULL DEFAULT '',
    enabled           BOOLEAN NOT NULL DEFAULT TRUE,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_acp_agents_project
    ON public.acp_coding_agents (tenant_id, project_id, updated_at DESC);

-- 4. Realtime 实时多模态双向流会话表（adk-realtime + realtime-recovery）
CREATE TABLE IF NOT EXISTS public.realtime_multimodal_sessions (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id       TEXT NOT NULL,
    owner_user_id    TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    visibility_scope TEXT NOT NULL DEFAULT 'private'
        CHECK (visibility_scope IN ('private', 'project')),
    device_id        TEXT,
    model_id         TEXT,
    model_label      TEXT NOT NULL DEFAULT '',
    provider_kind    TEXT NOT NULL DEFAULT 'openai_realtime'
        CHECK (provider_kind IN ('gemini_live', 'openai_realtime', 'multimodal_bridge')),
    status           TEXT NOT NULL DEFAULT 'active'
        CHECK (status IN ('active', 'reconnecting', 'completed', 'failed')),
    reconnect_count  INT NOT NULL DEFAULT 0,
    frames_streamed  INT NOT NULL DEFAULT 0,
    transcript_json  JSONB NOT NULL DEFAULT '[]'::jsonb,
    summary          TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ended_at         TIMESTAMPTZ,
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_realtime_sessions_project
    ON public.realtime_multimodal_sessions (tenant_id, project_id, created_at DESC);

-- 统一开启 FORCE RLS 租户围栏
DO $$
DECLARE
    tbl TEXT;
BEGIN
    FOREACH tbl IN ARRAY ARRAY[
        'agent_run_checkpoints',
        'eval_suites',
        'eval_runs',
        'acp_coding_agents',
        'realtime_multimodal_sessions'
    ] LOOP
        EXECUTE format('ALTER TABLE public.%I ENABLE ROW LEVEL SECURITY', tbl);
        EXECUTE format('ALTER TABLE public.%I FORCE ROW LEVEL SECURITY', tbl);
        EXECUTE format('DROP POLICY IF EXISTS tenant_isolation_policy ON public.%I', tbl);
        EXECUTE format(
            'CREATE POLICY tenant_isolation_policy ON public.%I USING (tenant_id = current_setting(''app.current_tenant_id'', true)) WITH CHECK (tenant_id = current_setting(''app.current_tenant_id'', true))',
            tbl
        );
    END LOOP;

    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE
            ON public.agent_run_checkpoints,
               public.eval_suites,
               public.eval_runs,
               public.acp_coding_agents,
               public.realtime_multimodal_sessions
            TO workbench_app;
    END IF;
END $$;
