-- Historical approvals were not verified against a configuration revision.
-- Existing "executed" records must not be interpreted as confirmed receipts.
ALTER TABLE public.agent_tool_approvals
    ADD COLUMN mcp_config_revision TIMESTAMPTZ,
    ADD COLUMN execution_outcome TEXT
        CHECK (execution_outcome IN ('dispatching', 'succeeded', 'failed', 'not_run', 'outcome_unknown'));

ALTER TABLE public.agent_runs ADD COLUMN execution_deadline_at TIMESTAMPTZ;
ALTER TABLE public.device_agent_runs ADD COLUMN execution_deadline_at TIMESTAMPTZ;
ALTER TABLE public.device_agent_runs DROP CONSTRAINT device_agent_runs_status_check;
ALTER TABLE public.device_agent_runs ADD CHECK
    (status IN ('running', 'completed', 'failed', 'cancelled', 'circuit_broken', 'needs_reconciliation'));

CREATE TABLE public.device_agent_action_journal (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    step_index INTEGER NOT NULL CHECK (step_index > 0),
    call_uid TEXT NOT NULL UNIQUE,
    lease_id TEXT NOT NULL,
    lease_epoch BIGINT NOT NULL,
    action_type TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('dispatching', 'acknowledged', 'rejected', 'outcome_unknown')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, run_id, step_index),
    FOREIGN KEY (tenant_id, project_id, run_id)
        REFERENCES public.device_agent_runs(tenant_id, project_id, id) ON DELETE CASCADE
);
ALTER TABLE public.device_agent_action_journal ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.device_agent_action_journal FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.device_agent_action_journal
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));
GRANT SELECT, INSERT, UPDATE ON public.device_agent_action_journal TO workbench_app;

CREATE INDEX agent_runs_reconcile_idx ON public.agent_runs (tenant_id, project_id, execution_deadline_at)
    WHERE status = 'running' AND execution_deadline_at IS NOT NULL;
CREATE INDEX device_agent_runs_reconcile_idx ON public.device_agent_runs (tenant_id, project_id, execution_deadline_at)
    WHERE status = 'running' AND execution_deadline_at IS NOT NULL;

-- This is a read-time projection: never infer a pass from prose or a legacy terminal status.
-- SECURITY INVOKER preserves the caller's tenant RLS context.
CREATE FUNCTION public.device_agent_acceptance_outcome(
    p_tenant TEXT, p_project TEXT, p_run TEXT, p_status TEXT, p_model_name TEXT
)
RETURNS TEXT
LANGUAGE sql STABLE SECURITY INVOKER
SET search_path = pg_catalog, public
AS $$
    SELECT CASE
        WHEN p_status = 'running' THEN 'pending'
        WHEN p_status = 'needs_reconciliation' THEN 'unverified'
        WHEN p_model_name IS NULL OR p_model_name = 'stub-deterministic-vision-planner' THEN 'unverified'
        WHEN terminal_step.action_type = 'assert_fail' AND p_status = 'failed' THEN 'failed'
        WHEN p_status = 'completed'
             AND terminal_step.action_type = 'assert_done' AND terminal_step.receipt_ok
             AND EXISTS (
                 SELECT 1 FROM public.device_agent_artifacts a
                 WHERE a.tenant_id = p_tenant AND a.project_id = p_project AND a.run_id = p_run
                   AND a.id = terminal_step.before_artifact_id
                   AND a.content_type LIKE 'image/%' AND a.size_bytes > 0
             ) THEN 'passed'
        ELSE 'unverified'
    END
    FROM (SELECT 1) AS base
    LEFT JOIN LATERAL (
        SELECT action_type, receipt_ok, before_artifact_id
        FROM public.device_agent_steps s
        WHERE s.tenant_id = p_tenant AND s.project_id = p_project AND s.run_id = p_run
        ORDER BY s.step_index DESC LIMIT 1
    ) terminal_step ON TRUE;
$$;
