-- P1-06 云端 Agent（public.agents）与测试用例（public.test_cases）绑定至真机/宿主机 PC 驱动运行
-- 严格遵守租户隔离 FORCE RLS 与最小权限应用角色授权。

ALTER TABLE public.device_agent_runs
    ADD COLUMN IF NOT EXISTS agent_id TEXT,
    ADD COLUMN IF NOT EXISTS agent_name TEXT,
    ADD COLUMN IF NOT EXISTS test_case_id TEXT,
    ADD COLUMN IF NOT EXISTS test_case_title TEXT;

CREATE INDEX IF NOT EXISTS idx_device_agent_runs_agent
    ON public.device_agent_runs (tenant_id, project_id, agent_id, created_at DESC);

CREATE INDEX IF NOT EXISTS idx_device_agent_runs_case
    ON public.device_agent_runs (tenant_id, project_id, test_case_id, created_at DESC);
