ALTER TABLE public.device_control_leases
    ADD CONSTRAINT device_control_leases_run_binding_key
        UNIQUE (tenant_id, project_id, device_id, id, lease_epoch);

ALTER TABLE public.device_agent_runs
    DROP CONSTRAINT device_agent_runs_status_check,
    ADD CONSTRAINT device_agent_runs_status_check CHECK
        (status IN ('queued', 'running', 'completed', 'failed', 'cancelled',
                    'circuit_broken', 'needs_reconciliation')),
    ADD COLUMN execution_spec JSONB,
    ADD COLUMN control_lease_id TEXT,
    ADD COLUMN control_lease_epoch BIGINT,
    ADD COLUMN cancel_requested_at TIMESTAMPTZ,
    ADD CONSTRAINT device_agent_runs_control_lease_fk
        FOREIGN KEY (tenant_id, project_id, device_id, control_lease_id, control_lease_epoch)
        REFERENCES public.device_control_leases (tenant_id, project_id, device_id, id, lease_epoch),
    ADD CONSTRAINT device_agent_runs_control_lease_pair CHECK
        ((control_lease_id IS NULL) = (control_lease_epoch IS NULL));

CREATE UNIQUE INDEX device_agent_runs_control_lease_idx
    ON public.device_agent_runs(control_lease_id) WHERE control_lease_id IS NOT NULL;
CREATE INDEX device_agent_runs_device_queue_idx
    ON public.device_agent_runs(tenant_id, device_id, created_at, id) WHERE status = 'queued';

-- The API-role scheduler only needs scope discovery. It reads work and checks
-- user permissions inside a scoped RLS transaction.
CREATE FUNCTION public.device_agent_scheduler_scopes()
RETURNS TABLE (tenant_id TEXT, project_id TEXT)
LANGUAGE sql STABLE SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
    SELECT DISTINCT r.tenant_id, r.project_id
    FROM public.device_agent_runs r
    WHERE r.status = 'queued'
       OR (r.status = 'running' AND r.execution_deadline_at IS NOT NULL)
       OR EXISTS (
           SELECT 1 FROM public.device_control_leases l
           WHERE l.id = r.control_lease_id AND l.tenant_id = r.tenant_id
             AND l.state IN ('active', 'releasing')
       );
$$;
REVOKE ALL ON FUNCTION public.device_agent_scheduler_scopes() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.device_agent_scheduler_scopes() TO workbench_app;

-- A model verdict and a screen capture are useful observations, but cannot
-- attest coverage or the identity of the installed artifact.
CREATE OR REPLACE FUNCTION public.device_agent_acceptance_outcome(
    p_tenant TEXT, p_project TEXT, p_run TEXT, p_status TEXT, p_model_name TEXT
)
RETURNS TEXT
LANGUAGE sql STABLE SECURITY INVOKER
SET search_path = pg_catalog, public
AS $$
    SELECT CASE WHEN p_status IN ('queued', 'running') THEN 'pending' ELSE 'unverified' END;
$$;
