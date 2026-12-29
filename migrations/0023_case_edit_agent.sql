-- 用例修改对话 Agent：会话、消息与待人工确认的变更提案。
-- 提案只保存差异与基线修订，不直接改写 test_cases；应用时由服务端重新校验权限与修订。

CREATE TABLE IF NOT EXISTS public.case_edit_sessions (
    id             TEXT PRIMARY KEY,
    tenant_id      TEXT NOT NULL,
    project_id     TEXT NOT NULL,
    prd_id         TEXT NOT NULL,
    owner_user_id  TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    agent_id       TEXT,
    agent_name     TEXT,
    title          TEXT NOT NULL DEFAULT '',
    scope_case_ids JSONB NOT NULL DEFAULT '[]',
    status         TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'closed')),
    created_at     TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, project_id, prd_id)
        REFERENCES public.prd_documents(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_case_edit_sessions_owner
    ON public.case_edit_sessions (tenant_id, project_id, owner_user_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS public.case_change_proposals (
    id            TEXT PRIMARY KEY,
    tenant_id     TEXT NOT NULL,
    project_id    TEXT NOT NULL,
    prd_id        TEXT NOT NULL,
    session_id    TEXT NOT NULL REFERENCES public.case_edit_sessions(id) ON DELETE CASCADE,
    owner_user_id TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    status        TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'partially_applied', 'applied', 'rejected', 'superseded')),
    summary       TEXT NOT NULL DEFAULT '',
    items         JSONB NOT NULL DEFAULT '[]',
    model_info    JSONB NOT NULL DEFAULT '{}',
    created_at    TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    applied_at    TIMESTAMPTZ,
    applied_by    TEXT REFERENCES public.users(id) ON DELETE SET NULL
);

CREATE INDEX IF NOT EXISTS idx_case_change_proposals_session
    ON public.case_change_proposals (tenant_id, project_id, session_id, created_at DESC);

CREATE TABLE IF NOT EXISTS public.case_edit_messages (
    id          TEXT PRIMARY KEY,
    tenant_id   TEXT NOT NULL,
    project_id  TEXT NOT NULL,
    session_id  TEXT NOT NULL REFERENCES public.case_edit_sessions(id) ON DELETE CASCADE,
    role        TEXT NOT NULL CHECK (role IN ('user', 'assistant')),
    content     TEXT NOT NULL,
    proposal_id TEXT,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);

CREATE INDEX IF NOT EXISTS idx_case_edit_messages_session
    ON public.case_edit_messages (tenant_id, project_id, session_id, created_at ASC);

ALTER TABLE public.case_edit_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.case_edit_sessions FORCE ROW LEVEL SECURITY;
CREATE POLICY case_edit_session_scope ON public.case_edit_sessions
    USING (tenant_id = current_setting('app.current_tenant_id', true)
           AND project_id = current_setting('app.current_project_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true)
                AND project_id = current_setting('app.current_project_id', true));

ALTER TABLE public.case_change_proposals ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.case_change_proposals FORCE ROW LEVEL SECURITY;
CREATE POLICY case_change_proposal_scope ON public.case_change_proposals
    USING (tenant_id = current_setting('app.current_tenant_id', true)
           AND project_id = current_setting('app.current_project_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true)
                AND project_id = current_setting('app.current_project_id', true));

ALTER TABLE public.case_edit_messages ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.case_edit_messages FORCE ROW LEVEL SECURITY;
CREATE POLICY case_edit_message_scope ON public.case_edit_messages
    USING (tenant_id = current_setting('app.current_tenant_id', true)
           AND project_id = current_setting('app.current_project_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true)
                AND project_id = current_setting('app.current_project_id', true));

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE ON
            public.case_edit_sessions,
            public.case_change_proposals
        TO workbench_app;
        GRANT SELECT, INSERT ON public.case_edit_messages TO workbench_app;
    END IF;
END $$;
