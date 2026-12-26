-- 0007: personal_feishu_connections 已在 0006 启用 workspace_tenant_id FORCE RLS，现重新授予 workbench_app 受控 DML 权限。
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.personal_feishu_connections TO workbench_app;
    END IF;
END $$;
