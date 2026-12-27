CREATE TABLE public.requirement_import_jobs (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    owner_user_id TEXT NOT NULL REFERENCES public.users(id),
    source_ref TEXT NOT NULL,
    source_key TEXT NOT NULL,
    revision TEXT NOT NULL,
    agent_id TEXT,
    agent_fingerprint TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued'
        CHECK (state IN ('queued', 'running', 'succeeded', 'failed', 'needs_reconciliation')),
    stage TEXT NOT NULL DEFAULT 'queued'
        CHECK (stage IN ('queued', 'reading', 'drafting', 'publishing', 'saving', 'done')),
    error_message TEXT,
    prd_document_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    deadline_at TIMESTAMPTZ NOT NULL DEFAULT (clock_timestamp() + interval '30 minutes'),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, project_id, prd_document_id)
        REFERENCES public.prd_documents(tenant_id, project_id, id) ON DELETE SET NULL (prd_document_id)
);

ALTER TABLE public.requirement_import_jobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.requirement_import_jobs FORCE ROW LEVEL SECURITY;
CREATE POLICY requirement_import_job_scope ON public.requirement_import_jobs
    USING (tenant_id = current_setting('app.current_tenant_id', true)
           AND project_id = current_setting('app.current_project_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true)
                AND project_id = current_setting('app.current_project_id', true));
GRANT SELECT, INSERT, UPDATE ON public.requirement_import_jobs TO workbench_app;

CREATE UNIQUE INDEX requirement_import_jobs_active_source
    ON public.requirement_import_jobs (tenant_id, project_id, owner_user_id, source_key, revision)
    WHERE state IN ('queued', 'running', 'needs_reconciliation');
CREATE INDEX requirement_import_jobs_dispatch
    ON public.requirement_import_jobs (tenant_id, project_id, created_at, id)
    WHERE state IN ('queued', 'running');
CREATE UNIQUE INDEX requirement_import_jobs_one_writer
    ON public.requirement_import_jobs (tenant_id, project_id, source_key, revision)
    WHERE state IN ('running', 'needs_reconciliation');
CREATE INDEX requirement_import_jobs_owner
    ON public.requirement_import_jobs (tenant_id, project_id, owner_user_id, created_at DESC, id DESC);

-- Only scheduling scopes are discoverable without a scoped application transaction.
CREATE FUNCTION public.requirement_import_job_scopes()
RETURNS TABLE (tenant_id TEXT, project_id TEXT)
LANGUAGE sql STABLE SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
    SELECT j.tenant_id, j.project_id
    FROM public.requirement_import_jobs j
    WHERE j.state = 'queued' OR (j.state = 'running' AND j.deadline_at <= now())
    GROUP BY j.tenant_id, j.project_id
    ORDER BY min(j.created_at);
$$;
REVOKE ALL ON FUNCTION public.requirement_import_job_scopes() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.requirement_import_job_scopes() TO workbench_app;
