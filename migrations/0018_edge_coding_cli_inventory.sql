-- Desktop-owned ACP candidates are metadata on the already-paired node.
-- Reuse edge_agents RLS and expose the inventory only through the owner projection.
ALTER TABLE public.edge_agents
    ADD COLUMN coding_cli_inventory JSONB NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(coding_cli_inventory) = 'array'
           AND jsonb_array_length(coding_cli_inventory) <= 4);
