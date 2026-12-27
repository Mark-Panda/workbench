-- 0016: 自动化测试多维度证明字段（执行人/账号/接口入参出参/归档文件）与飞书审批/报告外发扩展
-- 严格遵守 FORCE RLS 租户隔离、兼容列扩展原则，不修改存量行结构。

ALTER TABLE public.device_agent_runs
    ADD COLUMN IF NOT EXISTS evidence_summary JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE public.device_agent_steps
    ADD COLUMN IF NOT EXISTS input_payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    ADD COLUMN IF NOT EXISTS output_payload JSONB NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE public.device_agent_artifacts
    ADD COLUMN IF NOT EXISTS artifact_kind TEXT NOT NULL DEFAULT 'screenshot',
    ADD COLUMN IF NOT EXISTS file_name TEXT NOT NULL DEFAULT '';

ALTER TABLE public.personal_bot_outbox
    ADD COLUMN IF NOT EXISTS device_run_id TEXT;

CREATE INDEX IF NOT EXISTS idx_personal_chatops_actions_target_ref
    ON public.personal_chatops_actions (tenant_id, action_kind, target_ref)
    WHERE outcome = 'pending';
