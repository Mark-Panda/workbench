-- P0-02 授权、证据资源表、最小权限应用角色授权与受控身份引导函数
-- 保持 0001/0002 FORCE RLS 不变，仅为跨租户进入点提供严格收窄的 SECURITY DEFINER 引导查询。

-- 1. 兼容扩展：邀请可携带显式分配的项目角色列表 [{project_id, project_role}]
ALTER TABLE public.tenant_invitations
    ADD COLUMN IF NOT EXISTS project_assignments JSONB NOT NULL DEFAULT '[]';

-- 2. 测试运行受控证据资源表（按 artifact_id 授权解析对象键，禁止客户端直接传入 S3 路径）
CREATE TABLE IF NOT EXISTS public.run_artifacts (
    id           TEXT PRIMARY KEY,
    tenant_id    TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id   TEXT NOT NULL,
    test_run_id  TEXT NOT NULL,
    object_key   TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size_bytes   BIGINT NOT NULL CHECK (size_bytes >= 0),
    sha256       TEXT NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id),
    FOREIGN KEY (tenant_id, project_id, test_run_id)
        REFERENCES public.test_runs(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_run_artifacts_scope
    ON public.run_artifacts (tenant_id, project_id, test_run_id, created_at);

ALTER TABLE public.run_artifacts ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.run_artifacts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.run_artifacts
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 3. 围绕授权谓词和分页访问路径的索引
CREATE INDEX IF NOT EXISTS idx_test_runs_authz_list
    ON public.test_runs (tenant_id, project_id, created_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_test_runs_owner_scope
    ON public.test_runs (tenant_id, project_id, visibility_scope, owner_user_id);
CREATE INDEX IF NOT EXISTS idx_audit_logs_tenant_chain
    ON public.audit_logs (tenant_id, created_at DESC, id DESC);

-- 4. 对 tenants 表同样施加 FORCE RLS（仅当前租户事务可见自身租户行）
ALTER TABLE public.tenants ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.tenants FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_self_isolation_policy ON public.tenants
    USING (id = current_setting('app.current_tenant_id', true))
    WITH CHECK (id = current_setting('app.current_tenant_id', true));

-- 5. 受控跨租户引导函数（SECURITY DEFINER，仅返回身份进入目标租户事务所需的最小字段）
-- 5.1 查询已认证用户所属的租户清单（不返回项目或业务数据）
CREATE OR REPLACE FUNCTION public.auth_list_user_tenants(p_user_id TEXT)
RETURNS TABLE (
    tenant_id      TEXT,
    tenant_name    TEXT,
    tenant_slug    TEXT,
    tenant_role    TEXT,
    authz_revision BIGINT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT t.id, t.name, t.slug, tm.tenant_role, t.authz_revision
    FROM public.tenant_members tm
    JOIN public.tenants t ON t.id = tm.tenant_id
    WHERE tm.user_id = p_user_id
    ORDER BY t.created_at ASC, t.id ASC;
$$;

-- 5.2 按邀请码摘要定位目标租户 ID（用于随后在目标租户 RLS 事务内校验邮箱并原子接受）
CREATE OR REPLACE FUNCTION public.auth_resolve_invitation_tenant(p_verifier_ref TEXT)
RETURNS TEXT
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT ti.tenant_id
    FROM public.tenant_invitations ti
    WHERE ti.verifier_ref = p_verifier_ref
    LIMIT 1;
$$;

-- 5.3 按已认证用户与请求项目 ID 解析租户 ID；仅当用户同时属于该租户且项目存在时返回，否则返回 NULL（跨租户不可发现）
CREATE OR REPLACE FUNCTION public.auth_resolve_user_project_tenant(p_user_id TEXT, p_project_id TEXT)
RETURNS TEXT
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT p.tenant_id
    FROM public.projects p
    JOIN public.tenant_members tm
      ON tm.tenant_id = p.tenant_id
     AND tm.user_id = p_user_id
    WHERE p.id = p_project_id
    LIMIT 1;
$$;

-- 5.4 按 CI / Webhook API Key 摘要定位目标租户（仅返回鉴权最小集，业务校验仍在目标租户 RLS 事务内完成）
CREATE OR REPLACE FUNCTION public.auth_resolve_api_key(p_key_hash TEXT)
RETURNS TABLE (
    api_key_id TEXT,
    tenant_id  TEXT,
    project_id TEXT,
    scopes     JSONB,
    expires_at TIMESTAMPTZ
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT k.id, k.tenant_id, k.project_id, k.scopes, k.expires_at
    FROM public.api_keys k
    WHERE k.key_hash = p_key_hash
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION public.auth_list_user_tenants(TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.auth_resolve_invitation_tenant(TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.auth_resolve_user_project_tenant(TEXT, TEXT) FROM PUBLIC;
REVOKE ALL ON FUNCTION public.auth_resolve_api_key(TEXT) FROM PUBLIC;

-- 6. 授予非超级用户、无 BYPASSRLS 的应用角色 workbench_app 最小 DML 与引导函数执行权限
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT USAGE ON SCHEMA public TO workbench_app;
        GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO workbench_app;
        REVOKE ALL ON TABLE public.personal_feishu_connections FROM workbench_app;
        GRANT EXECUTE ON FUNCTION public.auth_list_user_tenants(TEXT) TO workbench_app;
        GRANT EXECUTE ON FUNCTION public.auth_resolve_invitation_tenant(TEXT) TO workbench_app;
        GRANT EXECUTE ON FUNCTION public.auth_resolve_user_project_tenant(TEXT, TEXT) TO workbench_app;
        GRANT EXECUTE ON FUNCTION public.auth_resolve_api_key(TEXT) TO workbench_app;
        ALTER DEFAULT PRIVILEGES IN SCHEMA public
            GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO workbench_app;
    END IF;
END $$;
