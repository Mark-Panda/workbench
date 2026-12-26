-- P0-03 & P0-05: 需求基线扩展、发布候选不可变事实、项目交付配置表
-- 全部新建表启用 FORCE RLS，并授予非特权应用角色 workbench_app 最小 DML 权限。

-- 1. 需求基线补充可追溯验收项快照与撤回审计字段（兼容 0001 基线）
ALTER TABLE public.requirement_baselines
    ADD COLUMN IF NOT EXISTS prd_document_id TEXT,
    ADD COLUMN IF NOT EXISTS acceptance_items JSONB NOT NULL DEFAULT '[]',
    ADD COLUMN IF NOT EXISTS withdrawn_reason TEXT,
    ADD COLUMN IF NOT EXISTS withdrawn_by TEXT REFERENCES public.users(id),
    ADD COLUMN IF NOT EXISTS withdrawn_at TIMESTAMPTZ;

-- 2. 发布候选补充不可变提交、制品摘要、目标环境、必测矩阵与独立部署状态（报告不冒充部署）
ALTER TABLE public.release_candidates
    ADD COLUMN IF NOT EXISTS repo_id TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS pipeline_id TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS commit_sha TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS artifact_digest TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS environment_version TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS policy_version TEXT NOT NULL DEFAULT 'v1',
    ADD COLUMN IF NOT EXISTS required_case_ids JSONB NOT NULL DEFAULT '[]',
    ADD COLUMN IF NOT EXISTS gate_mode TEXT NOT NULL DEFAULT 'report_only'
        CHECK (gate_mode IN ('report_only', 'enforced')),
    ADD COLUMN IF NOT EXISTS deployed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS deployed_exec_id TEXT;

-- 3. 项目交付配置表（环境版本、主飞书载体、CI 映射与门禁策略）
CREATE TABLE IF NOT EXISTS public.project_delivery_configs (
    tenant_id            TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id           TEXT NOT NULL,
    config_version       BIGINT NOT NULL DEFAULT 1 CHECK (config_version > 0),
    environment_versions JSONB NOT NULL DEFAULT '["test-v1"]',
    primary_carrier      JSONB NOT NULL DEFAULT '{"type":"feishu_bitable"}',
    ci_mapping           JSONB NOT NULL DEFAULT '{}',
    gate_policy          JSONB NOT NULL DEFAULT '{"require_first_attempt_pass":true,"require_evidence_artifact":true,"gate_mode":"report_only"}',
    updated_by           TEXT REFERENCES public.users(id),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE public.project_delivery_configs ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.project_delivery_configs FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.project_delivery_configs
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 4. 授予非特权角色 workbench_app 新表最小 DML 权限
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON
            public.project_delivery_configs
        TO workbench_app;
    END IF;
END $$;
