-- 0008: 边缘节点令牌受控引导解析函数（X-Edge-Token 仅返回最小租户/节点身份，业务读写仍在目标租户 RLS 事务内完成）
CREATE OR REPLACE FUNCTION public.edge_resolve_agent_by_token_hash(p_token_hash TEXT)
RETURNS TABLE (
    agent_id   TEXT,
    tenant_id  TEXT,
    project_id TEXT,
    status     TEXT
)
LANGUAGE sql
SECURITY DEFINER
SET search_path = public, pg_temp
AS $$
    SELECT ea.id, ea.tenant_id, ea.project_id, ea.status
    FROM public.edge_agents ea
    WHERE ea.token_hash = p_token_hash
    LIMIT 1;
$$;

REVOKE ALL ON FUNCTION public.edge_resolve_agent_by_token_hash(TEXT) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION public.edge_resolve_agent_by_token_hash(TEXT) TO workbench_app;
