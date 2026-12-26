-- P0 设计迁移：在 05 专册基线和 lease_epoch 增量之后执行一次。
-- 迁移工具负责事务；旧任务 policy 为 NULL，不回填截止或变更状态。
ALTER TABLE public.test_runs
    ADD CONSTRAINT test_runs_tenant_project_id_key UNIQUE (tenant_id, project_id, id);

ALTER TABLE public.durable_workflows
    ADD COLUMN lifecycle_policy_version SMALLINT,
    ADD COLUMN test_run_id TEXT,
    ADD COLUMN accepted_at TIMESTAMPTZ,
    ADD COLUMN deadline_at TIMESTAMPTZ,
    ADD COLUMN initial_queue_deadline_at TIMESTAMPTZ,
    ADD COLUMN first_step_at TIMESTAMPTZ,
    ADD COLUMN wait_deadline_at TIMESTAMPTZ,
    ADD COLUMN control_version BIGINT NOT NULL DEFAULT 1 CHECK (control_version > 0),
    ADD COLUMN projection_version BIGINT NOT NULL DEFAULT 1 CHECK (projection_version > 0),
    ADD COLUMN pause_after_reconcile BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN stop_reason TEXT,
    ADD COLUMN stop_requested_at TIMESTAMPTZ,
    ADD COLUMN cleanup_deadline_at TIMESTAMPTZ,
    ADD COLUMN cleanup_pending BOOLEAN NOT NULL DEFAULT FALSE,
    ADD CONSTRAINT durable_workflows_test_scope_fk
        FOREIGN KEY (tenant_id, project_id, test_run_id)
        REFERENCES public.test_runs (tenant_id, project_id, id),
    ADD CONSTRAINT durable_workflows_p0_policy_check CHECK (
        lifecycle_policy_version IS NULL OR (
            lifecycle_policy_version = 1
            AND test_run_id IS NOT NULL AND test_run_id = ref_target_id
            AND accepted_at IS NOT NULL AND deadline_at IS NOT NULL
            AND initial_queue_deadline_at IS NOT NULL
            AND deadline_at > accepted_at
            AND initial_queue_deadline_at > accepted_at
            AND initial_queue_deadline_at <= deadline_at
            AND (wait_deadline_at IS NULL OR wait_deadline_at <= deadline_at)
            AND (first_step_at IS NULL OR (first_step_at >= accepted_at AND first_step_at < deadline_at))
            AND status IN (
                'queued', 'running', 'pausing', 'paused_manual',
                'paused_waiting_device', 'paused_waiting_model', 'waiting_user', 'waiting_reconcile',
                'stopping', 'completed', 'failed', 'cancelled', 'timed_out'
            )
            AND (
                (stop_reason IS NULL AND stop_requested_at IS NULL AND cleanup_deadline_at IS NULL
                    AND status NOT IN ('stopping', 'cancelled', 'timed_out') AND NOT cleanup_pending)
                OR (
                    stop_reason IS NOT NULL AND stop_requested_at IS NOT NULL
                    AND cleanup_deadline_at IS NOT NULL AND cleanup_deadline_at > stop_requested_at
                    AND (
                        (status = 'stopping' AND stop_reason IN (
                            'cancel_requested', 'deadline_exceeded', 'queue_timeout',
                            'device_wait_timeout', 'budget_exhausted', 'authorization_revoked', 'execution_failed'
                        ))
                        OR (status = 'cancelled' AND stop_reason = 'cancel_requested')
                        OR (status = 'timed_out' AND stop_reason IN ('deadline_exceeded', 'queue_timeout', 'device_wait_timeout'))
                        OR (status = 'failed' AND stop_reason IN ('budget_exhausted', 'authorization_revoked', 'execution_failed'))
                    )
                )
            )
            AND (
                (status IN ('completed', 'failed', 'cancelled', 'timed_out') AND finished_at IS NOT NULL)
                OR (status NOT IN ('completed', 'failed', 'cancelled', 'timed_out') AND finished_at IS NULL)
            )
        )
    );

CREATE UNIQUE INDEX durable_workflows_test_run_unique
    ON public.durable_workflows (tenant_id, project_id, test_run_id)
    WHERE test_run_id IS NOT NULL;
CREATE INDEX durable_workflows_p0_deadline_scan
    ON public.durable_workflows (tenant_id, deadline_at)
    WHERE lifecycle_policy_version = 1 AND finished_at IS NULL;

-- Repository 负责在一次事务内写入新运行、冻结输入与工作流，
-- 并执行带控制版本、租约代、授权范围和数据库时间的条件状态转换。
-- 本增量不新增业务表；不得改变基线 FORCE RLS 或把旧行改为更宽可见。
