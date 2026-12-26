-- 每次边缘节点重连分配新的 connection_epoch 时同步重置 inventory_seq = 0，
-- 避免旧连接代的 inventory_seq = 1 导致新连接的首个 InventorySnapshot 被误判为重复序号而丢弃。
CREATE OR REPLACE FUNCTION public.edge_allocate_connection_epoch(p_token_hash text)
 RETURNS TABLE(agent_id text, tenant_id text, project_id text, connection_epoch bigint, hostname text)
 LANGUAGE plpgsql
 SECURITY DEFINER
 SET search_path TO 'public'
AS $function$
BEGIN
    RETURN QUERY
    UPDATE public.edge_agents ea
       SET inventory_epoch = ea.inventory_epoch + 1,
           inventory_seq = 0,
           status = 'online',
           last_seen_at = NOW()
     WHERE ea.token_hash = p_token_hash
       AND ea.status <> 'revoked'
    RETURNING ea.id, ea.tenant_id, ea.project_id, ea.inventory_epoch, ea.hostname;
END;
$function$;
