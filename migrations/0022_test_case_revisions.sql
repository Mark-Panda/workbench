-- 用例修订历史：每次人工/Agent/飞书修改生成不可变快照，当前头仍保存在 test_cases。
-- 历史冻结运行继续引用 test_run_frozen_items.case_revision，不受后续修订影响。

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM pg_constraint
        WHERE conname = 'test_cases_tenant_project_id_key'
          AND conrelid = 'public.test_cases'::regclass
    ) THEN
        ALTER TABLE public.test_cases
            ADD CONSTRAINT test_cases_tenant_project_id_key UNIQUE (tenant_id, project_id, id);
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS public.test_case_revisions (
    tenant_id     TEXT NOT NULL,
    project_id    TEXT NOT NULL,
    case_id       TEXT NOT NULL,
    revision      INT NOT NULL CHECK (revision > 0),
    title         TEXT NOT NULL,
    acceptance_id TEXT,
    module_path   TEXT,
    platform      TEXT NOT NULL,
    preconditions TEXT,
    steps_spec    JSONB NOT NULL,
    source        TEXT NOT NULL DEFAULT 'initial'
        CHECK (source IN ('initial', 'draft_generation', 'human_edit', 'agent_edit', 'feishu_import')),
    change_reason TEXT,
    created_by    TEXT REFERENCES public.users(id) ON DELETE SET NULL,
    agent_run_id  TEXT,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, project_id, case_id, revision),
    FOREIGN KEY (tenant_id, project_id, case_id)
        REFERENCES public.test_cases(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_test_case_revisions_case
    ON public.test_case_revisions (tenant_id, project_id, case_id, revision DESC);

ALTER TABLE public.test_case_revisions ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.test_case_revisions FORCE ROW LEVEL SECURITY;
CREATE POLICY test_case_revision_scope ON public.test_case_revisions
    USING (tenant_id = current_setting('app.current_tenant_id', true)
           AND project_id = current_setting('app.current_project_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true)
                AND project_id = current_setting('app.current_project_id', true));

-- 修订记录对应用角色只追加不可改：仅授予 SELECT / INSERT。
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT ON public.test_case_revisions TO workbench_app;
    END IF;
END $$;

-- 兼容存量数据：为当前每条用例回填一条当前修订快照。
INSERT INTO public.test_case_revisions
    (tenant_id, project_id, case_id, revision, title, acceptance_id, module_path,
     platform, preconditions, steps_spec, source, change_reason, created_by, created_at)
SELECT tc.tenant_id,
       tc.project_id,
       tc.id,
       tc.revision,
       tc.title,
       tc.acceptance_id,
       tc.module_path,
       tc.platform,
       tc.preconditions,
       tc.steps_spec,
       'initial',
       'backfilled from existing test_cases row',
       tc.owner_user_id,
       tc.updated_at
FROM public.test_cases tc
ON CONFLICT (tenant_id, project_id, case_id, revision) DO NOTHING;
