-- 0009: 设备独占控制租约（03 §3.5 / 04 §1.1 / 08 §2-3 / 12 专册）
-- 数据库级强制单机互斥租约 + 释放洗消确认状态机 + 隧道连接代原子递增函数。

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM pg_constraint
        WHERE conname = 'devices_tenant_id_id_key'
          AND conrelid = 'public.devices'::regclass
    ) THEN
        ALTER TABLE public.devices
            ADD CONSTRAINT devices_tenant_id_id_key UNIQUE (tenant_id, id);
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS public.device_control_leases (
    id                   TEXT PRIMARY KEY,
    tenant_id            TEXT NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    project_id           TEXT NOT NULL,
    device_id            TEXT NOT NULL,
    edge_agent_id        TEXT NOT NULL,
    binding_generation   BIGINT NOT NULL CHECK (binding_generation > 0),
    lease_epoch          BIGINT NOT NULL CHECK (lease_epoch > 0),
    holder_user_id       TEXT NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    purpose              TEXT NOT NULL DEFAULT 'manual_takeover'
        CHECK (purpose IN ('manual_takeover', 'test_execution')),
    state                TEXT NOT NULL
        CHECK (state IN ('active', 'releasing', 'quarantined', 'released', 'expired')),
    acquired_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at           TIMESTAMPTZ NOT NULL,
    released_at          TIMESTAMPTZ,
    hygiene_confirmed_at TIMESTAMPTZ,
    hygiene_detail       TEXT,
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (tenant_id, project_id) REFERENCES public.projects(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, device_id) REFERENCES public.devices(tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, edge_agent_id) REFERENCES public.edge_agents(tenant_id, id) ON DELETE CASCADE
);

-- 同一台设备在 active / releasing / quarantined 期间数据库级严禁出现第二个独占控制租约
CREATE UNIQUE INDEX IF NOT EXISTS uq_device_control_lease_exclusive
    ON public.device_control_leases (tenant_id, device_id)
    WHERE state IN ('active', 'releasing', 'quarantined');

CREATE INDEX IF NOT EXISTS idx_device_control_leases_lookup
    ON public.device_control_leases (tenant_id, project_id, device_id, lease_epoch DESC);

ALTER TABLE public.device_control_leases ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.device_control_leases FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_policy ON public.device_control_leases;
CREATE POLICY tenant_isolation_policy ON public.device_control_leases
    USING (tenant_id = current_setting('app.current_tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.current_tenant_id', true));

-- 隧道网关连接握手时原子校验 Edge Token 哈希并分配递增 connection_epoch（防旧连接覆盖新连接）
CREATE OR REPLACE FUNCTION public.edge_allocate_connection_epoch(p_token_hash TEXT)
RETURNS TABLE(
    agent_id         TEXT,
    tenant_id        TEXT,
    project_id       TEXT,
    connection_epoch BIGINT,
    hostname         TEXT
)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public
AS $$
BEGIN
    RETURN QUERY
    UPDATE public.edge_agents ea
       SET inventory_epoch = ea.inventory_epoch + 1,
           status = 'online',
           last_seen_at = NOW()
     WHERE ea.token_hash = p_token_hash
       AND ea.status <> 'revoked'
    RETURNING ea.id, ea.tenant_id, ea.project_id, ea.inventory_epoch, ea.hostname;
END;
$$;

-- 仅当连接代仍匹配当前活跃连接代时才标记节点离线，避免已取代的旧连接关闭时误把新连接标离线
CREATE OR REPLACE FUNCTION public.edge_mark_agent_offline(
    p_tenant_id      TEXT,
    p_agent_id       TEXT,
    p_expected_epoch BIGINT
)
RETURNS BOOLEAN
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = public
AS $$
DECLARE
    v_updated INT;
BEGIN
    UPDATE public.edge_agents ea
       SET status = 'offline'
     WHERE ea.tenant_id = p_tenant_id
       AND ea.id = p_agent_id
       AND ea.inventory_epoch = p_expected_epoch
       AND ea.status <> 'revoked';
    GET DIAGNOSTICS v_updated = ROW_COUNT;
    RETURN v_updated > 0;
END;
$$;

DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.device_control_leases TO workbench_app;
        GRANT EXECUTE ON FUNCTION public.edge_allocate_connection_epoch(TEXT) TO workbench_app;
        GRANT EXECUTE ON FUNCTION public.edge_mark_agent_offline(TEXT, TEXT, BIGINT) TO workbench_app;
    END IF;
END $$;
