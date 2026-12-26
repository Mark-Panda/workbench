-- 1. 飞书需求表补充拆分 Agent 追踪、思维导图树结构与真实飞书思维导图画板链接
ALTER TABLE public.prd_documents
    ADD COLUMN IF NOT EXISTS split_agent_id TEXT,
    ADD COLUMN IF NOT EXISTS split_agent_name TEXT,
    ADD COLUMN IF NOT EXISTS mindmap_json JSONB,
    ADD COLUMN IF NOT EXISTS mindmap_feishu_url TEXT,
    ADD COLUMN IF NOT EXISTS mindmap_whiteboard_token TEXT;

-- 2. 用例表补充所属模块路径（用于思维导图 <-> 多维表格双向映射展示）
ALTER TABLE public.test_cases
    ADD COLUMN IF NOT EXISTS module_path TEXT;

-- 3. 云端 Agent 执行记录补充关联需求与加密测试凭据引用
ALTER TABLE public.device_agent_runs
    ADD COLUMN IF NOT EXISTS prd_document_id TEXT,
    ADD COLUMN IF NOT EXISTS credential_ids JSONB NOT NULL DEFAULT '[]'::jsonb;

-- 4. 项目加密测试账号凭据库（密码仅 AES-256-GCM 密文落库，严禁进入日志、前端态或模型上下文）
CREATE TABLE IF NOT EXISTS public.project_test_credentials (
    id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    owner_user_id TEXT NOT NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private', 'project')),
    label TEXT NOT NULL,
    target_scope TEXT NOT NULL DEFAULT '',
    username TEXT NOT NULL,
    password_encrypted TEXT NOT NULL,
    notes TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_project_test_credentials_scope
    ON public.project_test_credentials (tenant_id, project_id, updated_at DESC);

ALTER TABLE public.project_test_credentials ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.project_test_credentials FORCE ROW LEVEL SECURITY;

DROP POLICY IF EXISTS tenant_isolation_project_test_credentials ON public.project_test_credentials;
CREATE POLICY tenant_isolation_project_test_credentials ON public.project_test_credentials
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

GRANT SELECT, INSERT, UPDATE, DELETE ON public.project_test_credentials TO workbench_app;
