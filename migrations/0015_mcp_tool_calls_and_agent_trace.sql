-- 0015: 扩展 agent_runs 链路追踪汇总字段并新增 MCP 工具级审批记录表（严格强制 RLS + 参数哈希防篡改）

ALTER TABLE public.agent_runs
    ADD COLUMN IF NOT EXISTS agent_name TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS user_prompt TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS final_response TEXT,
    ADD COLUMN IF NOT EXISTS execution_mode TEXT NOT NULL DEFAULT 'live',
    ADD COLUMN IF NOT EXISTS step_count INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS max_steps INT NOT NULL DEFAULT 12,
    ADD COLUMN IF NOT EXISTS tool_call_count INT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS total_duration_ms BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS loop_breaker_triggered BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS completed_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_agent_runs_project_created
    ON public.agent_runs (tenant_id, project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS public.agent_tool_approvals (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id         TEXT NOT NULL REFERENCES public.projects(id) ON DELETE CASCADE,
    agent_run_id       TEXT NOT NULL,
    call_uid           TEXT NOT NULL,
    mcp_server_id      TEXT NOT NULL,
    mcp_server_name    TEXT NOT NULL,
    tool_name          TEXT NOT NULL,
    arguments_json     JSONB NOT NULL DEFAULT '{}'::jsonb,
    arguments_hash     TEXT NOT NULL,
    policy             TEXT NOT NULL CHECK (policy IN ('mutating_single', 'critical_four_eyes')),
    required_approvals INT NOT NULL CHECK (required_approvals IN (1, 2)),
    approvals_json     JSONB NOT NULL DEFAULT '[]'::jsonb,
    status             TEXT NOT NULL DEFAULT 'pending'
                       CHECK (status IN ('pending', 'approved', 'rejected', 'executed', 'expired')),
    requested_by       TEXT NOT NULL,
    reason             TEXT NOT NULL DEFAULT '',
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (tenant_id, agent_run_id)
        REFERENCES public.agent_runs(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_agent_tool_approvals_run
    ON public.agent_tool_approvals (tenant_id, agent_run_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_agent_tool_approvals_pending
    ON public.agent_tool_approvals (tenant_id, project_id, status, created_at DESC);

ALTER TABLE public.agent_tool_approvals ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.agent_tool_approvals FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_policy ON public.agent_tool_approvals;
CREATE POLICY tenant_isolation_policy ON public.agent_tool_approvals
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE
            ON public.agent_tool_approvals, public.agent_runs, public.agent_trace_spans
            TO workbench_app;
    END IF;
END $$;
