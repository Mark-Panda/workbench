-- P1-05 云端任务 Agent 驱动真机测试（图片+控件树 turn_based 与 Skydive 实时流 realtime_stream 双模式）
-- 严格执行租户隔离 FORCE RLS、默认私有可见性（owner_user_id）、复合外键与最小权限应用角色授权。

CREATE TABLE IF NOT EXISTS public.device_agent_runs (
    id                           TEXT PRIMARY KEY,
    tenant_id                    TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id                   TEXT NOT NULL,
    device_id                    TEXT NOT NULL,
    edge_agent_id                TEXT NOT NULL,
    owner_user_id                TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    visibility_scope             TEXT NOT NULL DEFAULT 'private'
        CHECK (visibility_scope IN ('private', 'project')),
    mode                         TEXT NOT NULL
        CHECK (mode IN ('turn_based', 'realtime_stream')),
    goal                         TEXT NOT NULL,
    max_steps                    INT NOT NULL DEFAULT 5 CHECK (max_steps BETWEEN 1 AND 30),
    status                       TEXT NOT NULL DEFAULT 'running'
        CHECK (status IN ('running', 'completed', 'failed', 'cancelled', 'circuit_broken')),
    verdict                      TEXT,
    model_name                   TEXT,
    stream_frames_observed       INT NOT NULL DEFAULT 0,
    stream_frames_skipped_static INT NOT NULL DEFAULT 0,
    started_at                   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at                  TIMESTAMPTZ,
    created_at                   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at                   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, edge_agent_id)
        REFERENCES public.edge_agents(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_device_agent_runs_scope
    ON public.device_agent_runs (tenant_id, project_id, owner_user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS public.device_agent_steps (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL,
    run_id            TEXT NOT NULL,
    step_index        INT NOT NULL CHECK (step_index >= 1),
    mode              TEXT NOT NULL CHECK (mode IN ('turn_based', 'realtime_stream')),
    thought           TEXT NOT NULL,
    action_type       TEXT NOT NULL,
    action_payload    JSONB NOT NULL DEFAULT '{}',
    receipt_ok        BOOLEAN NOT NULL DEFAULT TRUE,
    receipt_summary   TEXT NOT NULL DEFAULT '',
    dhash_hex         TEXT,
    changed_bits      INT NOT NULL DEFAULT 0,
    ui_nodes_count    INT NOT NULL DEFAULT 0,
    before_artifact_id TEXT,
    after_artifact_id  TEXT,
    duration_ms       INT NOT NULL DEFAULT 0,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, run_id, step_index),
    FOREIGN KEY (tenant_id, project_id, run_id)
        REFERENCES public.device_agent_runs(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_device_agent_steps_run
    ON public.device_agent_steps (tenant_id, run_id, step_index ASC);

CREATE TABLE IF NOT EXISTS public.device_agent_artifacts (
    id           TEXT PRIMARY KEY,
    tenant_id    TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id   TEXT NOT NULL,
    run_id       TEXT NOT NULL,
    object_key   TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes   BIGINT NOT NULL CHECK (size_bytes >= 0),
    sha256       TEXT NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id),
    FOREIGN KEY (tenant_id, project_id, run_id)
        REFERENCES public.device_agent_runs(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_device_agent_artifacts_run
    ON public.device_agent_artifacts (tenant_id, project_id, run_id, created_at ASC);

ALTER TABLE public.device_agent_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.device_agent_runs FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_policy ON public.device_agent_runs;
CREATE POLICY tenant_isolation_policy ON public.device_agent_runs
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

ALTER TABLE public.device_agent_steps ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.device_agent_steps FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_policy ON public.device_agent_steps;
CREATE POLICY tenant_isolation_policy ON public.device_agent_steps
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

ALTER TABLE public.device_agent_artifacts ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.device_agent_artifacts FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_policy ON public.device_agent_artifacts;
CREATE POLICY tenant_isolation_policy ON public.device_agent_artifacts
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

GRANT SELECT, INSERT, UPDATE, DELETE
    ON public.device_agent_runs, public.device_agent_steps, public.device_agent_artifacts
    TO workbench_app;
