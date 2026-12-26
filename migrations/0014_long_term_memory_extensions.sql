-- 长期记忆（pgvector halfvec + CJK/BM25 混合检索 + 向量空间隔离 + 审阅归属与召回追踪）
-- 兼容扩展 0001_baseline_schema.sql 中的 public.long_term_memories（已启用 FORCE RLS 与 HNSW 索引）。

ALTER TABLE public.long_term_memories
    ADD COLUMN IF NOT EXISTS title                TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS tags                 JSONB NOT NULL DEFAULT '[]',
    ADD COLUMN IF NOT EXISTS embedding_space_id   TEXT NOT NULL DEFAULT 'default_v1',
    ADD COLUMN IF NOT EXISTS embedding_dimensions INT NOT NULL DEFAULT 1536 CHECK (embedding_dimensions > 0),
    ADD COLUMN IF NOT EXISTS embedding_provider   TEXT NOT NULL DEFAULT 'live_model',
    ADD COLUMN IF NOT EXISTS cjk_search_text      TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS source_run_type      TEXT,
    ADD COLUMN IF NOT EXISTS created_by           TEXT REFERENCES public.users(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS updated_by           TEXT REFERENCES public.users(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS content_hash         TEXT NOT NULL DEFAULT '';

-- 存储 CJK 双字切词 + 精确英文/错误码词元的 tsvector，弥补 PostgreSQL simple 分词器无法切分连续中文的短板
ALTER TABLE public.long_term_memories
    ADD COLUMN IF NOT EXISTS cjk_tsv tsvector
        GENERATED ALWAYS AS (to_tsvector('simple', cjk_search_text)) STORED;

CREATE INDEX IF NOT EXISTS idx_ltm_cjk_tsv_gin
    ON public.long_term_memories USING gin (cjk_tsv);

CREATE INDEX IF NOT EXISTS idx_ltm_authz_scope_order
    ON public.long_term_memories (tenant_id, status, scope, scope_id, is_pinned DESC, updated_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_ltm_space_active
    ON public.long_term_memories (tenant_id, embedding_space_id, status, scope, scope_id);

-- 记录设备 Agent 运行时实际召回并注入 Prompt 的长期记忆 ID，便于可观测与复盘追踪
ALTER TABLE public.device_agent_runs
    ADD COLUMN IF NOT EXISTS recalled_memory_ids JSONB NOT NULL DEFAULT '[]';

-- 再次确保非超级用户应用角色具备表级 DML 权限（FORCE RLS 维持生效）
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'workbench_app') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE public.long_term_memories TO workbench_app;
    END IF;
END $$;
