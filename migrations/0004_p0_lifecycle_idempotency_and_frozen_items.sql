-- P0-04: HTTP 请求幂等账本、冻结执行清单与尝试历史、执行槽/资源隔离租约
-- 全部新建表启用 FORCE RLS，保持 0001~0003 存量兼容与 workbench_app 最小权限约束。

-- 1. 受租户 RLS 保护的 HTTP 请求幂等账本（见 14 专册 §3，与工具 call_uid 严格分开）
CREATE TABLE IF NOT EXISTS public.request_idempotency_ledger (
    tenant_id           TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id          TEXT NOT NULL,
    actor_kind          TEXT NOT NULL CHECK (actor_kind IN ('user', 'ci')),
    actor_id            TEXT NOT NULL,
    operation           TEXT NOT NULL,
    target              TEXT NOT NULL,
    idempotency_key     TEXT NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 128),
    request_fingerprint TEXT NOT NULL,
    http_status         SMALLINT NOT NULL,
    test_run_id         TEXT,
    control_etag        TEXT,
    response_body       JSONB NOT NULL,
    retain_until        TIMESTAMPTZ NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, actor_kind, actor_id, operation, target, idempotency_key),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_req_idem_retain
    ON public.request_idempotency_ledger (tenant_id, retain_until);

ALTER TABLE public.request_idempotency_ledger ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.request_idempotency_ledger FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.request_idempotency_ledger
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 2. 冻结测试运行执行项（创建批次时同事务固化，后续外部用例修改不影响在途与历史运行）
CREATE TABLE IF NOT EXISTS public.test_run_frozen_items (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id      TEXT NOT NULL,
    test_run_id     TEXT NOT NULL,
    item_index      INT NOT NULL CHECK (item_index >= 0),
    test_case_id    TEXT NOT NULL,
    case_record_id  TEXT NOT NULL,
    case_revision   INT NOT NULL CHECK (case_revision > 0),
    acceptance_id   TEXT,
    title           TEXT NOT NULL,
    frozen_steps    JSONB NOT NULL,
    state           TEXT NOT NULL DEFAULT 'pending'
        CHECK (state IN ('pending', 'running', 'passed', 'failed', 'unknown', 'not_executed')),
    current_step    INT NOT NULL DEFAULT 0 CHECK (current_step >= 0),
    total_steps     INT NOT NULL DEFAULT 1 CHECK (total_steps > 0),
    first_outcome   TEXT CHECK (first_outcome IN ('passed', 'failed', 'unknown')),
    latest_outcome  TEXT CHECK (latest_outcome IN ('passed', 'failed', 'unknown')),
    attempt_count   INT NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, test_run_id, item_index),
    UNIQUE (tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id, test_run_id)
        REFERENCES public.test_runs(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_frozen_items_run
    ON public.test_run_frozen_items (tenant_id, project_id, test_run_id, item_index);

ALTER TABLE public.test_run_frozen_items ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.test_run_frozen_items FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.test_run_frozen_items
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 3. 执行项尝试历史（保留首次结果与重跑结果，重试不增加分母）
CREATE TABLE IF NOT EXISTS public.test_run_item_attempts (
    id                      TEXT PRIMARY KEY,
    tenant_id               TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL,
    test_run_id             TEXT NOT NULL,
    frozen_item_id          TEXT NOT NULL,
    attempt_no              INT NOT NULL CHECK (attempt_no > 0),
    call_uid                TEXT NOT NULL,
    outcome                 TEXT NOT NULL CHECK (outcome IN ('passed', 'failed', 'unknown')),
    verdict_reason          TEXT,
    environment_fingerprint JSONB,
    artifact_id             TEXT,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, frozen_item_id, attempt_no),
    FOREIGN KEY (tenant_id, project_id, frozen_item_id)
        REFERENCES public.test_run_frozen_items(tenant_id, project_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_item_attempts_run
    ON public.test_run_item_attempts (tenant_id, project_id, test_run_id, created_at);

ALTER TABLE public.test_run_item_attempts ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.test_run_item_attempts FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.test_run_item_attempts
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 4. 工作流资源/执行槽租约表（收尾超时进入 quarantined，在确认释放前数据库级禁止被其他任务借用）
CREATE TABLE IF NOT EXISTS public.workflow_resource_leases (
    tenant_id       TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id      TEXT NOT NULL,
    resource_key    TEXT NOT NULL,
    workflow_id     TEXT NOT NULL,
    execution_epoch BIGINT NOT NULL CHECK (execution_epoch > 0),
    state           TEXT NOT NULL CHECK (state IN ('held', 'releasing', 'quarantined', 'released')),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, resource_key, workflow_id),
    FOREIGN KEY (tenant_id, project_id, workflow_id)
        REFERENCES public.durable_workflows(tenant_id, project_id, id) ON DELETE CASCADE
);

-- 同一资源在 held / releasing / quarantined 期间绝对不可被第二个工作流租用
CREATE UNIQUE INDEX IF NOT EXISTS uq_workflow_resource_active_or_quarantined
    ON public.workflow_resource_leases (tenant_id, project_id, resource_key)
    WHERE state IN ('held', 'releasing', 'quarantined');

ALTER TABLE public.workflow_resource_leases ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.workflow_resource_leases FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation_policy ON public.workflow_resource_leases
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 5. 补充 test_cases 的评审版本字段（兼容旧记录，用于 P0-04 本地固定已审阅清单与后续 P0-03 Base 同步）
ALTER TABLE public.test_cases
    ADD COLUMN IF NOT EXISTS review_status TEXT NOT NULL DEFAULT 'draft'
        CHECK (review_status IN ('draft', 'reviewed', 'archived')),
    ADD COLUMN IF NOT EXISTS revision INT NOT NULL DEFAULT 1 CHECK (revision > 0),
    ADD COLUMN IF NOT EXISTS base_record_id TEXT,
    ADD COLUMN IF NOT EXISTS acceptance_id TEXT;

-- 6. 授予非特权角色 workbench_app 新表最小 DML 权限
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON
            public.request_idempotency_ledger,
            public.test_run_frozen_items,
            public.test_run_item_attempts,
            public.workflow_resource_leases
        TO workbench_app;
    END IF;
END $$;
