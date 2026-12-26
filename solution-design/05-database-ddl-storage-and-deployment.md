# 05. 多租户数据库 DDL、存储规范与部署方案（v3.12）

> **定位**：PostgreSQL 16+ 初始化 DDL、存量迁移说明、Redis 键与原子 Lua 脚本、S3 生命周期和 K8s 部署。新增设备观察、模型目录与模型路由表遵守相同的租户 RLS 策略。

---

## 一、PostgreSQL 16+ 初始化 DDL

```sql
CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pgcrypto;

-- ============================================================================
-- 1. 身份认证、多租户、项目空间与 CI API 密钥体系
-- ============================================================================

CREATE TABLE tenants (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    slug            TEXT NOT NULL UNIQUE,
    plan            TEXT NOT NULL DEFAULT 'standard',   -- 'free' | 'standard' | 'enterprise'
    authz_revision  BIGINT NOT NULL DEFAULT 1 CHECK (authz_revision > 0),
    quotas          JSONB NOT NULL DEFAULT '{"max_devices":20,"max_concurrent_runs":10,"monthly_token_limit":50000000,"max_run_cost_usd":2.0}',
    security_policy JSONB NOT NULL DEFAULT '{"pii_scrub_enabled":true,"require_four_eyes_prod":true}',
    kms_key_ref     TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE users (
    id              TEXT PRIMARY KEY,
    email           TEXT NOT NULL UNIQUE,
    display_name    TEXT NOT NULL,
    password_hash   TEXT,
    sso_provider    TEXT,                               -- 'oidc' | 'saml' | 'feishu' | 'gitlab'
    sso_issuer      TEXT,
    sso_subject     TEXT,
    totp_secret_enc TEXT,
    status          TEXT NOT NULL DEFAULT 'active',
    email_verified_at TIMESTAMPTZ,
    last_login_at   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((sso_provider IS NULL AND sso_issuer IS NULL AND sso_subject IS NULL)
        OR (sso_provider IS NOT NULL AND sso_issuer IS NOT NULL AND sso_subject IS NOT NULL))
);
CREATE UNIQUE INDEX idx_users_email_normalized ON users (lower(email));
CREATE UNIQUE INDEX idx_users_sso_identity ON users (sso_issuer, sso_subject) WHERE sso_issuer IS NOT NULL;

CREATE TABLE account_challenges (
    id             TEXT PRIMARY KEY,
    user_id        TEXT REFERENCES users(id) ON DELETE CASCADE,
    purpose        TEXT NOT NULL CHECK (purpose IN ('verify_email','reset_password','mfa_login')),
    verifier_ref   TEXT,                              -- 邮箱挑战校验摘要；MFA 使用受保护的账户因子
    attempts       INT NOT NULL DEFAULT 0,
    expires_at     TIMESTAMPTZ NOT NULL,
    consumed_at    TIMESTAMPTZ
);

CREATE TABLE account_sessions (
    id             TEXT PRIMARY KEY,
    family_id      TEXT NOT NULL,
    user_id        TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    refresh_verifier TEXT NOT NULL UNIQUE,
    client_kind    TEXT NOT NULL CHECK (client_kind IN ('web','desktop')),
    expires_at     TIMESTAMPTZ NOT NULL,
    replaced_at    TIMESTAMPTZ,
    revoked_at     TIMESTAMPTZ,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_account_session_owner ON account_sessions(user_id, family_id);

CREATE TABLE tenant_members (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_role     TEXT NOT NULL DEFAULT 'member',     -- 'owner' | 'admin' | 'member' | 'viewer'
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, user_id)
);

CREATE TABLE tenant_invitations (
    id             TEXT PRIMARY KEY,
    tenant_id      TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    email          TEXT NOT NULL,
    tenant_role    TEXT NOT NULL DEFAULT 'member',
    verifier_ref   TEXT NOT NULL UNIQUE,
    invited_by     TEXT NOT NULL REFERENCES users(id),
    expires_at     TIMESTAMPTZ NOT NULL,
    accepted_at    TIMESTAMPTZ,
    revoked_at     TIMESTAMPTZ
);

CREATE TABLE projects (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    key_code        TEXT NOT NULL,
    name            TEXT NOT NULL,
    description     TEXT,
    settings        JSONB NOT NULL DEFAULT '{}',
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, key_code),
    UNIQUE (tenant_id, id)
);

CREATE TABLE project_members (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    project_role    TEXT NOT NULL CHECK (project_role IN ('maintainer','developer','qa','sre','viewer')),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, user_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id,id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, user_id) REFERENCES tenant_members(tenant_id,user_id) ON DELETE CASCADE
);

CREATE TABLE project_user_permissions (
    tenant_id       TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    user_id         TEXT NOT NULL,
    permission_key  TEXT NOT NULL,                      -- 只允许服务端字典中的可委派项目动作
    effect          TEXT NOT NULL CHECK (effect IN ('allow','deny')),
    expires_at      TIMESTAMPTZ,                        -- 收紧或额外授予均可设过期，审计记入旧/新值
    changed_by      TEXT NOT NULL REFERENCES users(id),
    reason          TEXT NOT NULL CHECK (btrim(reason) <> ''),
    changed_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, user_id, permission_key),
    FOREIGN KEY (tenant_id, project_id, user_id)
        REFERENCES project_members(tenant_id,project_id,user_id) ON DELETE CASCADE
);

CREATE TABLE api_keys (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT REFERENCES projects(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    key_prefix      TEXT NOT NULL,
    key_hash        TEXT NOT NULL UNIQUE,
    scopes          JSONB NOT NULL DEFAULT '[]',        -- ["test:trigger","alert:ingest","pkg:upload","git:webhook"]
    expires_at      TIMESTAMPTZ,
    last_used_at    TIMESTAMPTZ,
    created_by      TEXT NOT NULL REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- ============================================================================
-- 2. 模型网关 (BYOK / 内网桥接)、边缘节点与代码工作区 (含增量 Repo-Map)
-- ============================================================================

CREATE TABLE llm_provider_configs (
    id                  TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    provider_type       TEXT NOT NULL,                  -- 'openai_compat' | 'anthropic' | 'gemini'
    access_mode         TEXT NOT NULL DEFAULT 'public' CHECK (access_mode IN ('public', 'cloud_vpc')),
    base_url            TEXT NOT NULL,
    api_key_encrypted   TEXT,
    config_version      BIGINT NOT NULL DEFAULT 1,
    last_check          JSONB NOT NULL DEFAULT '{}',    -- 只存状态、时间、耗时、归类；不存原始响应
    enabled             BOOLEAN NOT NULL DEFAULT TRUE,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id)
);

CREATE TABLE llm_models (
    id                   TEXT PRIMARY KEY,
    tenant_id            TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    provider_id          TEXT NOT NULL,
    upstream_model_id    TEXT NOT NULL,
    display_name         TEXT NOT NULL,
    capabilities         JSONB NOT NULL DEFAULT '[]',
    scope                TEXT NOT NULL DEFAULT 'tenant' CHECK (scope IN ('tenant', 'projects')),
    project_ids          JSONB NOT NULL DEFAULT '[]',
    embedding_dimensions INT CHECK (embedding_dimensions > 0),
    embedding_space_id   TEXT,
    config_version       BIGINT NOT NULL DEFAULT 1,
    verified_version     BIGINT,
    last_check           JSONB NOT NULL DEFAULT '{}',
    enabled              BOOLEAN NOT NULL DEFAULT FALSE,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id),
    UNIQUE (tenant_id, provider_id, upstream_model_id),
    FOREIGN KEY (tenant_id, provider_id) REFERENCES llm_provider_configs(tenant_id, id)
);

CREATE TABLE llm_routing (
    tenant_id           TEXT PRIMARY KEY REFERENCES tenants(id) ON DELETE CASCADE,
    version             BIGINT NOT NULL CHECK (version > 0),
    routes              JSONB NOT NULL DEFAULT '[]',     -- 整组发布，模型引用由服务在事务内校验
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE edge_agents (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT REFERENCES projects(id) ON DELETE SET NULL,
    owner_user_id   TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'owner_only' CHECK (visibility_scope IN ('owner_only','project','tenant')),
    agent_mode      TEXT NOT NULL DEFAULT 'desktop_gui',-- 'desktop_gui' | 'headless_daemon'
    hostname        TEXT NOT NULL,
    os_type         TEXT NOT NULL,                      -- 'macos' | 'windows' | 'linux'
    app_version     TEXT NOT NULL DEFAULT '3.2.0',
    token_hash      TEXT NOT NULL UNIQUE,
    capabilities    JSONB NOT NULL DEFAULT '[]',        -- ["android","ios","harmony","playwright_web","vm","local_git","device_inventory_v1"]
    inventory_epoch BIGINT NOT NULL DEFAULT 0,
    inventory_seq   BIGINT NOT NULL DEFAULT 0,          -- 0 表示当前代尚未完成快照对账
    network_policy  JSONB NOT NULL DEFAULT '{}',        -- {"web_allowed_domains":["*.test.corp.internal","localhost:*"]}
    status          TEXT NOT NULL DEFAULT 'offline',
    last_seen_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id)
);
CREATE INDEX idx_edge_agents_tenant_status ON edge_agents(tenant_id, status);

CREATE TABLE code_workspaces (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name            TEXT NOT NULL,
    owner_user_id   TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    mode            TEXT NOT NULL,                      -- 'edge_local' | 'cloud_sandbox'
    isolation_mode  TEXT NOT NULL DEFAULT 'git_worktree',-- 'git_worktree' | 'snapshot' | 'read_only' | 'gvisor_container'
    edge_agent_id   TEXT REFERENCES edge_agents(id) ON DELETE SET NULL,
    local_path      TEXT,
    git_remote_url  TEXT,
    default_branch  TEXT NOT NULL DEFAULT 'main',
    test_command    TEXT,
    repo_map_s3_uri TEXT,                               -- Git Push 增量构建的 AST/DDL Repo-Map 路径
    repo_map_commit TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_code_workspaces_tenant_proj ON code_workspaces(tenant_id, project_id, mode);

-- ============================================================================
-- 3. 云端 Agent 智能体、MCP 网关、SKILL 技能、运行实例与混合检索长期记忆
-- ============================================================================

CREATE TABLE mcp_servers (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT REFERENCES projects(id) ON DELETE CASCADE,
    owner_user_id   TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project','tenant')),
    name            TEXT NOT NULL,
    transport       TEXT NOT NULL,                      -- 'streamable_http' | 'edge_tunnel'
    config          JSONB NOT NULL,
    tool_policies   JSONB NOT NULL DEFAULT '{}',        -- {"k8s_rollout_restart":"critical_four_eyes","db_query":"read_only"}
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE skills (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT REFERENCES projects(id) ON DELETE CASCADE,
    owner_user_id   TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project','tenant')),
    name            TEXT NOT NULL,
    category        TEXT NOT NULL,                      -- 'test' | 'ops' | 'dev' | 'prd'
    description     TEXT NOT NULL,
    content_md      TEXT NOT NULL,
    required_mcps   JSONB NOT NULL DEFAULT '[]',
    eval_dataset    JSONB NOT NULL DEFAULT '[]',
    version         INT NOT NULL DEFAULT 1,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE agents (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id      TEXT REFERENCES projects(id) ON DELETE CASCADE,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project','tenant')),
    name            TEXT NOT NULL,
    category        TEXT NOT NULL,                      -- 'prd' | 'test' | 'dev' | 'ops' | 'general'
    description     TEXT NOT NULL DEFAULT '',
    system_prompt   TEXT NOT NULL,
    model_mode      TEXT NOT NULL DEFAULT 'default' CHECK (model_mode IN ('default', 'explicit')),
    primary_model_id TEXT,
    fallback_model_id TEXT,
    temperature     REAL NOT NULL DEFAULT 0.1,
    bound_skill_ids JSONB NOT NULL DEFAULT '[]',        -- 挂载的 skills.id 数组
    bound_mcp_ids   JSONB NOT NULL DEFAULT '[]',        -- 绑定的 mcp_servers.id 数组
    max_steps       INT NOT NULL DEFAULT 35,
    timeout_seconds INT NOT NULL DEFAULT 1800,
    approval_policy TEXT NOT NULL DEFAULT 'inherit_mcp_tool_matrix',
    is_builtin      BOOLEAN NOT NULL DEFAULT FALSE,
    version         INT NOT NULL DEFAULT 1,
    enabled         BOOLEAN NOT NULL DEFAULT TRUE,
    created_by      TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, name),
    FOREIGN KEY (tenant_id, primary_model_id) REFERENCES llm_models(tenant_id, id),
    FOREIGN KEY (tenant_id, fallback_model_id) REFERENCES llm_models(tenant_id, id),
    CHECK ((model_mode = 'default' AND primary_model_id IS NULL AND fallback_model_id IS NULL)
        OR (model_mode = 'explicit' AND primary_model_id IS NOT NULL AND
            (fallback_model_id IS NULL OR fallback_model_id <> primary_model_id)))
);
CREATE INDEX idx_agents_tenant_cat ON agents(tenant_id, project_id, category, enabled);

CREATE TABLE agent_runs (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT REFERENCES projects(id) ON DELETE SET NULL,
    agent_id          TEXT REFERENCES agents(id) ON DELETE SET NULL,
    user_id           TEXT NOT NULL,
    owner_user_id     TEXT REFERENCES users(id) ON DELETE SET NULL, -- 未指派的 CI/系统任务不发私聊
    visibility_scope  TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    session_id        TEXT NOT NULL,
    module            TEXT NOT NULL,                    -- 'test' | 'ops' | 'dev' | 'prd'
    trigger_ref_id    TEXT,
    status            TEXT NOT NULL,                    -- 'running'|'waiting_approval'|'waiting_model'|'waiting_user'|'manual_takeover'|'circuit_broken'|'completed'|'failed'
    model_snapshot    JSONB,                            -- 已解析的目录项、Agent 与路由版本；禁止快照化凭证
    checkpoint_state  JSONB,
    pending_approval  JSONB,
    token_usage       JSONB NOT NULL DEFAULT '{}',      -- {prompt_tokens, cached_prompt_tokens, completion_tokens, image_tokens, cost_usd}
    output_artifacts  JSONB NOT NULL DEFAULT '{}',
    error_message     TEXT,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id)
);
CREATE INDEX idx_agent_runs_tenant_status ON agent_runs(tenant_id, project_id, module, status);
CREATE INDEX idx_agent_runs_owner ON agent_runs(tenant_id, owner_user_id, updated_at DESC);

CREATE TABLE long_term_memories (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    scope             TEXT NOT NULL,                    -- 'tenant' | 'project' | 'user'
    scope_id          TEXT NOT NULL,
    module            TEXT NOT NULL,                    -- 'test' | 'ops' | 'dev' | 'prd' | 'global'
    memory_type       TEXT NOT NULL,                    -- 'episodic' | 'semantic' | 'procedural'
    content           TEXT NOT NULL,
    source_run_id     TEXT,
    embedding_model   TEXT NOT NULL DEFAULT 'text-embedding-3-small',
    embedding         halfvec(1536) NOT NULL,           -- 半精度向量省 50% HNSW 内存
    search_tsv        tsvector GENERATED ALWAYS AS (to_tsvector('simple', content)) STORED,
    importance_score  REAL NOT NULL DEFAULT 0.5,
    is_pinned         BOOLEAN NOT NULL DEFAULT FALSE,
    status            TEXT NOT NULL DEFAULT 'active',   -- 'active' | 'superseded' | 'archived'
    superseded_by     TEXT REFERENCES long_term_memories(id) ON DELETE SET NULL,
    access_count      INT NOT NULL DEFAULT 0,
    last_accessed_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_ltm_tenant_lookup ON long_term_memories(tenant_id, status, module, scope, scope_id);
CREATE INDEX idx_ltm_embedding_hnsw ON long_term_memories USING hnsw (embedding halfvec_cosine_ops);
CREATE INDEX idx_ltm_search_tsv_gin ON long_term_memories USING gin (search_tsv);

-- ============================================================================
-- 4. PRD 拆解与跨端 AI 测试平台（设备隐私策略、应用包、DDT、自愈缓存与分区证据表）
-- ============================================================================

CREATE TABLE prd_documents (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    title             TEXT NOT NULL,
    owner_user_id     TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope  TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    version           INT NOT NULL DEFAULT 1,
    parent_version_id TEXT REFERENCES prd_documents(id) ON DELETE SET NULL,
    source_type       TEXT NOT NULL,
    source_uri        TEXT,
    raw_content       TEXT NOT NULL,
    parsed_features   JSONB NOT NULL DEFAULT '[]',
    diff_summary      JSONB,
    tech_spec_md      TEXT,
    status            TEXT NOT NULL DEFAULT 'draft',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, project_id, id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id,id)
);

CREATE TABLE prd_draft_reviewers (
    tenant_id       TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    draft_id        TEXT NOT NULL,
    reviewer_id     TEXT NOT NULL,
    expires_at      TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, project_id, draft_id, reviewer_id),
    FOREIGN KEY (tenant_id, project_id, draft_id)
        REFERENCES prd_documents(tenant_id,project_id,id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, project_id, reviewer_id)
        REFERENCES project_members(tenant_id,project_id,user_id) ON DELETE CASCADE
);

CREATE TABLE devices (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT REFERENCES projects(id) ON DELETE SET NULL,
    edge_agent_id     TEXT NOT NULL,
    binding_generation BIGINT NOT NULL DEFAULT 1 CHECK (binding_generation > 0),
    device_uid        TEXT NOT NULL,
    name              TEXT NOT NULL,
    platform          TEXT NOT NULL,                    -- 'android' | 'ios' | 'harmony' | 'web' | 'vm'
    os_version        TEXT,
    specs             JSONB NOT NULL DEFAULT '{}',
    tags              JSONB NOT NULL DEFAULT '[]',
    visibility_scope  TEXT NOT NULL DEFAULT 'owner_only' CHECK (visibility_scope IN ('owner_only','project','tenant')),
    privacy_policy    JSONB NOT NULL DEFAULT '{"allowed_bundle_ids":[],"blur_on_escape":true,"clear_clipboard_on_release":true,"force_stop_on_release":true}',
    schedule_policy   JSONB NOT NULL DEFAULT '{}',      -- 可选 temp_limit_c、max_hold_seconds；缺省沿用租户策略
    allow_schedule    BOOLEAN NOT NULL DEFAULT TRUE,
    registry_state    TEXT NOT NULL DEFAULT 'pending'
        CHECK (registry_state IN ('pending', 'dismissed', 'registered', 'disabled', 'deregistered')),
    registration_source TEXT CHECK (registration_source IN ('discovery', 'manual', 'legacy')),
    discovery_session_id TEXT,                           -- 节点为本次接入分配的会话 ID，重复心跳不变
    owner_user_id     TEXT REFERENCES users(id) ON DELETE SET NULL,
    registered_by     TEXT REFERENCES users(id) ON DELETE SET NULL,
    registered_at     TIMESTAMPTZ,
    deregistered_at   TIMESTAMPTZ,
    config_version    BIGINT NOT NULL DEFAULT 1 CHECK (config_version > 0),
    status            TEXT NOT NULL DEFAULT 'offline',  -- 'online' | 'busy_auto' | 'busy_manual_lease' | 'offline' | 'protected'
    last_seen_at      TIMESTAMPTZ,
    UNIQUE (tenant_id, device_uid),
    FOREIGN KEY (tenant_id, edge_agent_id) REFERENCES edge_agents(tenant_id, id)
);
CREATE INDEX idx_devices_registry_scope ON devices(tenant_id, project_id, registry_state, platform, id);

CREATE TABLE edge_device_observations (
    id                TEXT PRIMARY KEY,                 -- discovery_id；接入会话内保持不变
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    edge_agent_id     TEXT NOT NULL,
    device_uid        TEXT NOT NULL,                    -- 与同租户注册记录对照；可以尚未注册
    edge_ref          TEXT NOT NULL,
    attach_session_id TEXT NOT NULL,
    connection_epoch  BIGINT NOT NULL,
    readiness         TEXT NOT NULL CHECK (readiness IN ('ready', 'needs_authorization', 'unavailable')),
    present           BOOLEAN NOT NULL DEFAULT TRUE,
    dismissed         BOOLEAN NOT NULL DEFAULT FALSE,
    details           JSONB NOT NULL DEFAULT '{}',      -- 平台、型号、系统版本、能力与健康；禁止写入凭证
    seen_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, edge_agent_id, edge_ref, attach_session_id),
    FOREIGN KEY (tenant_id, edge_agent_id) REFERENCES edge_agents(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_observations_device ON edge_device_observations(tenant_id, device_uid, edge_agent_id) WHERE present;

CREATE TABLE app_packages (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    platform          TEXT NOT NULL,
    bundle_id         TEXT NOT NULL,
    app_name          TEXT NOT NULL,
    version_name      TEXT NOT NULL,
    git_commit        TEXT,
    artifact_s3_uri   TEXT NOT NULL,
    sha256_checksum   TEXT NOT NULL,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE test_datasets (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name              TEXT NOT NULL,
    dataset_type      TEXT NOT NULL DEFAULT 'ddt_rows', -- 'ddt_rows' | 'account_pool'
    schema_fields     JSONB NOT NULL DEFAULT '[]',
    rows_data         JSONB NOT NULL DEFAULT '[]',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE test_cases (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    owner_user_id     TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope  TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    prd_id            TEXT REFERENCES prd_documents(id) ON DELETE SET NULL,
    prd_feature_id    TEXT,
    dataset_id        TEXT REFERENCES test_datasets(id) ON DELETE SET NULL,
    title             TEXT NOT NULL,
    platform          TEXT NOT NULL,
    preconditions     TEXT,
    steps_spec        JSONB NOT NULL,
    tags              JSONB NOT NULL DEFAULT '[]',
    sync_status       TEXT NOT NULL DEFAULT 'active',   -- 'active' | 'outdated_by_prd'
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_test_cases_proj_prd ON test_cases(tenant_id, project_id, prd_id);

CREATE TABLE test_action_caches (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    test_case_id      TEXT NOT NULL REFERENCES test_cases(id) ON DELETE CASCADE,
    platform          TEXT NOT NULL,
    cache_version     INT NOT NULL DEFAULT 1,
    steps_cache       JSONB NOT NULL,
    hit_count         INT NOT NULL DEFAULT 0,
    heal_count        INT NOT NULL DEFAULT 0,
    status            TEXT NOT NULL DEFAULT 'valid',
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (test_case_id, platform, cache_version)
);

CREATE TABLE test_suites (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name              TEXT NOT NULL,
    case_ids          JSONB NOT NULL DEFAULT '[]',
    device_selector   JSONB NOT NULL DEFAULT '{}',
    default_mode      TEXT NOT NULL DEFAULT 'cached_self_healing',
    cron_schedule     TEXT,
    ci_gate_policy    JSONB NOT NULL DEFAULT '{"min_pass_rate": 1.0}',
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE test_runs (
    id                  TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id          TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    suite_id            TEXT REFERENCES test_suites(id) ON DELETE SET NULL,
    app_package_id      TEXT REFERENCES app_packages(id) ON DELETE SET NULL,
    name                TEXT NOT NULL,
    owner_user_id       TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope    TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    trigger_type        TEXT NOT NULL,                  -- 'manual' | 'cron' | 'ci_webhook' | 'dev_verify'
    ci_metadata         JSONB,
    driver_mode         TEXT NOT NULL DEFAULT 'cached_self_healing',
    driver_config       JSONB NOT NULL DEFAULT '{}',
    status              TEXT NOT NULL,
    summary_metrics     JSONB NOT NULL DEFAULT '{}',
    report_artifact_uri TEXT,
    started_at          TIMESTAMPTZ,
    finished_at         TIMESTAMPTZ,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE test_case_executions (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    test_run_id      TEXT NOT NULL REFERENCES test_runs(id) ON DELETE CASCADE,
    test_case_id     TEXT NOT NULL REFERENCES test_cases(id) ON DELETE RESTRICT,
    ddt_row_index    INT,
    device_id        TEXT REFERENCES devices(id) ON DELETE SET NULL,
    agent_run_id     TEXT REFERENCES agent_runs(id) ON DELETE SET NULL,
    execution_path   TEXT NOT NULL DEFAULT 'llm_explore',
    status           TEXT NOT NULL,
    verdict_reason   TEXT,
    confidence_score REAL,
    video_uri        TEXT,
    perf_summary_uri TEXT,
    started_at       TIMESTAMPTZ,
    finished_at      TIMESTAMPTZ
);
CREATE INDEX idx_tce_tenant_run ON test_case_executions(tenant_id, test_run_id);

-- 按月声明式时间分区大表 1：测试步骤多维证据表
CREATE TABLE test_step_evidences (
    id                    TEXT NOT NULL,
    tenant_id             TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    execution_id          TEXT NOT NULL REFERENCES test_case_executions(id) ON DELETE CASCADE,
    step_index            INT NOT NULL,
    action_type           TEXT NOT NULL,
    action_payload        JSONB NOT NULL,
    used_cache            BOOLEAN NOT NULL DEFAULT FALSE,
    self_healed           BOOLEAN NOT NULL DEFAULT FALSE,
    before_screenshot_uri TEXT,
    after_screenshot_uri  TEXT,
    ui_tree_uri           TEXT,
    log_slice_uri         TEXT,
    har_slice_uri         TEXT,
    anomalies             JSONB NOT NULL DEFAULT '[]',
    llm_thought           TEXT,
    step_status           TEXT NOT NULL,
    duration_ms           INT NOT NULL DEFAULT 0,
    created_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (id, created_at)
) PARTITION BY RANGE (created_at);
CREATE TABLE test_step_evidences_default PARTITION OF test_step_evidences DEFAULT;
CREATE INDEX idx_tse_tenant_exec_step ON test_step_evidences(tenant_id, execution_id, step_index);

-- ============================================================================
-- 5. AIOps 告警工单、按月分区 AgentOps Span 表与按月分区防篡改审计表
-- ============================================================================

CREATE TABLE alert_incidents (
    id                  TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id          TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    fingerprint         TEXT NOT NULL,
    source              TEXT NOT NULL,
    severity            TEXT NOT NULL,
    title               TEXT NOT NULL,
    raw_payload         JSONB NOT NULL,
    occurrence_count    INT NOT NULL DEFAULT 1,
    triage_run_id       TEXT REFERENCES agent_runs(id) ON DELETE SET NULL,
    root_cause_summary  TEXT,
    pinned_evidences    JSONB NOT NULL DEFAULT '[]',
    postmortem_md       TEXT,
    status              TEXT NOT NULL DEFAULT 'triaging',
    first_fired_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_fired_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    resolved_at         TIMESTAMPTZ
);
CREATE INDEX idx_alerts_tenant_proj_status ON alert_incidents(tenant_id, project_id, status, last_fired_at DESC);

CREATE TABLE agent_trace_spans (
    id                  TEXT NOT NULL,
    tenant_id           TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    agent_run_id        TEXT NOT NULL REFERENCES agent_runs(id) ON DELETE CASCADE,
    parent_span_id      TEXT,
    span_kind           TEXT NOT NULL,
    name                TEXT NOT NULL,
    attributes          JSONB NOT NULL DEFAULT '{}',
    status              TEXT NOT NULL DEFAULT 'ok',
    started_at          TIMESTAMPTZ NOT NULL,
    ended_at            TIMESTAMPTZ NOT NULL,
    duration_ms         INT NOT NULL,
    PRIMARY KEY (id, started_at)
) PARTITION BY RANGE (started_at);
CREATE TABLE agent_trace_spans_default PARTITION OF agent_trace_spans DEFAULT;
CREATE INDEX idx_trace_spans_run ON agent_trace_spans(tenant_id, agent_run_id, started_at);

CREATE TABLE audit_logs (
    id                  TEXT NOT NULL,
    tenant_id           TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id          TEXT,
    actor_id            TEXT NOT NULL,
    actor_type          TEXT NOT NULL,
    action              TEXT NOT NULL,
    target_type         TEXT NOT NULL,
    target_id           TEXT NOT NULL,
    detail              JSONB NOT NULL DEFAULT '{}',
    client_ip           TEXT,
    prev_hash           TEXT NOT NULL,
    entry_hash          TEXT NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (id, created_at)
) PARTITION BY RANGE (created_at);
CREATE TABLE audit_logs_default PARTITION OF audit_logs DEFAULT;
CREATE INDEX idx_audit_tenant_time ON audit_logs(tenant_id, created_at DESC);

-- ============================================================================
-- 5B. 跨天级持久化长时任务引擎、飞书需求/用例双向映射与商业化计量账本 (v3.3 新增)
-- ============================================================================

-- 支撑连续数小时至数天 (7×24h) 运行的持久化工作流状态游标与 Worker 租约故障接管表
CREATE TABLE durable_workflows (
    id                      TEXT PRIMARY KEY,
    tenant_id               TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    workflow_kind           TEXT NOT NULL,              -- 'test_campaign' | 'soak_endurance_72h' | 'batch_prd_feishu'
    ref_target_id           TEXT NOT NULL,              -- 关联 test_runs.id 等
    status                  TEXT NOT NULL,              -- 'running' | 'paused_manual' | 'paused_waiting_device' | 'paused_waiting_model' | 'waiting_user' | 'waiting_reconcile' | 'completed' | 'failed'
    agent_run_id            TEXT,                       -- 新建工作流关联统一任务；保留旧记录兼容
    run_grant_hash          TEXT NOT NULL,              -- 脱离用户短效 JWT 的任务级长效凭证哈希
    total_episodes          INT NOT NULL DEFAULT 0,
    completed_episodes      INT NOT NULL DEFAULT 0,
    current_episode_cursor  JSONB NOT NULL DEFAULT '{}',-- 当前纪元游标与 <episode_handoff> 结构化摘要 (保证跑7天上下文恒定 O(1))
    lease_owner_pod         TEXT,                       -- 当前持有执行租约的云端 async-worker Pod
    lease_expires_at        TIMESTAMPTZ,
    failover_count          INT NOT NULL DEFAULT 0,     -- Worker 接管次数；设备重新分配另记事件
    failover_journal        JSONB NOT NULL DEFAULT '[]',
    feishu_digest_config    JSONB NOT NULL DEFAULT '{}',-- {"enabled":true,"interval_hours":4,"chat_id":"oc_xxx"}
    started_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at             TIMESTAMPTZ,
    FOREIGN KEY (tenant_id, agent_run_id) REFERENCES agent_runs(tenant_id, id)
);
CREATE INDEX idx_durable_wf_lease_scan ON durable_workflows(status, lease_expires_at);

-- 飞书需求文档 (Docx/Wiki) 与飞书测试用例 (多维表格 Base / 飞书项目 Meego / 飞书表格) 双向同步绑定表
CREATE TABLE feishu_bindings (
    id                      TEXT PRIMARY KEY,
    tenant_id               TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    local_entity_type       TEXT NOT NULL,              -- 'prd_document' | 'tech_spec' | 'test_suite' | 'test_case' | 'bug_ticket'
    local_entity_id         TEXT NOT NULL,
    feishu_carrier_type     TEXT NOT NULL,              -- 'docx' | 'wiki' | 'bitable_record' | 'meego_story' | 'meego_case' | 'meego_bug' | 'sheet_row'
    feishu_app_or_doc_token TEXT NOT NULL,              -- Docx token / Wiki token / Bitable app_token / Meego project_key
    feishu_table_id         TEXT,                       -- Bitable table_id 或 Sheet sub_id
    feishu_record_id        TEXT,                       -- Bitable record_id 或 Meego work_item_id
    feishu_url              TEXT NOT NULL,
    last_synced_revision    TEXT,                       -- 飞书文档 revision_id，用于修订 Diff 与过期用例标记
    auto_writeback          BOOLEAN NOT NULL DEFAULT TRUE,
    synced_at               TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, local_entity_type, local_entity_id, feishu_carrier_type)
);
CREATE INDEX idx_feishu_bindings_token ON feishu_bindings(tenant_id, feishu_app_or_doc_token, feishu_record_id);

-- 全维度不可变商业化与事业部成本分摊计量账本表 (按月时间分区)
CREATE TABLE usage_ledger (
    id                      TEXT NOT NULL,
    tenant_id               TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id              TEXT,
    resource_kind           TEXT NOT NULL,              -- 'llm_tokens_uncached'|'llm_tokens_kv_cached'|'sandbox_cpu_min'|'rack_device_min'|'turn_relay_gb'|'s3_gb_day'
    quantity                NUMERIC(18, 4) NOT NULL,
    unit_cost_usd           NUMERIC(12, 6) NOT NULL DEFAULT 0,
    ref_run_id              TEXT,
    recorded_at             TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (id, recorded_at)
) PARTITION BY RANGE (recorded_at);
CREATE TABLE usage_ledger_default PARTITION OF usage_ledger DEFAULT;
CREATE INDEX idx_usage_ledger_tenant_time ON usage_ledger(tenant_id, project_id, recorded_at DESC);

-- ============================================================================
-- 5C. 个人飞书机器人、任务待处理事项与可靠投递
-- ============================================================================
-- 全局入口路由：只授权接入服务，普通业务角色不能查；认证成功后才进入目标租户事务。
CREATE TABLE personal_feishu_connections (
    id                 TEXT PRIMARY KEY,
    workspace_tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    feishu_tenant_key   TEXT NOT NULL,
    app_id              TEXT NOT NULL,
    mode                TEXT NOT NULL CHECK (mode IN ('dedicated','tenant_shared')),
    credential_ref      TEXT NOT NULL,               -- Vault 引用，不存应用密钥
    status              TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','active','revoked')),
    UNIQUE (workspace_tenant_id,id,mode)
);
CREATE UNIQUE INDEX idx_personal_feishu_installation
    ON personal_feishu_connections(feishu_tenant_key,app_id) WHERE status <> 'revoked';

CREATE TABLE personal_feishu_bots (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id            TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    mode               TEXT NOT NULL CHECK (mode IN ('dedicated','tenant_shared')),
    connection_id      TEXT NOT NULL,
    feishu_open_id     TEXT,
    private_chat_id    TEXT,
    status             TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','active','revoked')),
    binding_version    BIGINT NOT NULL DEFAULT 1,      -- 仅身份启用、换绑或撤销时变化
    config_version     BIGINT NOT NULL DEFAULT 1,      -- 设置页 ETag，偏好修改不废弃现有卡片
    preferences        JSONB NOT NULL DEFAULT '{"blocked":true,"failed":true,"completed":false,"milestones":false}',
    activated_at       TIMESTAMPTZ,
    revoked_at         TIMESTAMPTZ,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id),
    FOREIGN KEY (tenant_id, connection_id, mode)
        REFERENCES personal_feishu_connections(workspace_tenant_id,id,mode) ON DELETE CASCADE,
    CHECK (status <> 'active' OR (feishu_open_id IS NOT NULL AND private_chat_id IS NOT NULL))
);
CREATE UNIQUE INDEX idx_personal_bot_user_active ON personal_feishu_bots(tenant_id,user_id) WHERE status = 'active';
CREATE UNIQUE INDEX idx_personal_bot_user_pending ON personal_feishu_bots(tenant_id,user_id) WHERE status = 'pending';
CREATE UNIQUE INDEX idx_personal_bot_identity_active ON personal_feishu_bots(connection_id,feishu_open_id) WHERE status = 'active';
CREATE UNIQUE INDEX idx_personal_bot_dedicated_app_active ON personal_feishu_bots(connection_id)
    WHERE status = 'active' AND mode = 'dedicated';

CREATE TABLE personal_bot_inbox (
    tenant_id          TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    connection_id      TEXT NOT NULL,
    connection_mode    TEXT NOT NULL,
    event_key          TEXT NOT NULL,
    normalized_event   JSONB NOT NULL,                -- 只存校验后的主体、白名单动作和必要引用；不存原始报文或绑定口令
    state              TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','processing','done','failed')),
    attempts           INT NOT NULL DEFAULT 0,
    next_attempt_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    lease_until        TIMESTAMPTZ,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id,connection_id,event_key),
    FOREIGN KEY (tenant_id, connection_id, connection_mode)
        REFERENCES personal_feishu_connections(workspace_tenant_id,id,mode) ON DELETE CASCADE
);
CREATE INDEX idx_personal_bot_inbox_ready ON personal_bot_inbox(tenant_id,next_attempt_at)
    WHERE state IN ('pending','processing');

CREATE TABLE run_interventions (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    run_id             TEXT NOT NULL,
    occurrence_key     TEXT NOT NULL,                 -- 同一阻塞重复上报使用同一业务键
    assignee_user_id   TEXT REFERENCES users(id) ON DELETE SET NULL,
    reason_code        TEXT NOT NULL,
    allowed_choices    JSONB NOT NULL DEFAULT '[]',   -- 存白名单选项标识；不存秘密
    state              TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open','resolved','cancelled','expired')),
    version            BIGINT NOT NULL DEFAULT 1,
    expires_at         TIMESTAMPTZ,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    resolved_at        TIMESTAMPTZ,
    UNIQUE (tenant_id, id),
    UNIQUE (tenant_id, run_id, occurrence_key),
    FOREIGN KEY (tenant_id, run_id) REFERENCES agent_runs(tenant_id, id) ON DELETE CASCADE
);

CREATE TABLE personal_chatops_actions (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    binding_id         TEXT NOT NULL,
    binding_version    BIGINT NOT NULL,
    actor_user_id      TEXT NOT NULL REFERENCES users(id),
    intervention_id    TEXT,
    target_ref         TEXT NOT NULL,
    expected_version   BIGINT NOT NULL,
    action_kind        TEXT NOT NULL,
    callback_event_id  TEXT,
    outcome            TEXT NOT NULL DEFAULT 'pending' CHECK (outcome IN ('pending','accepted','applied','rejected','expired')),
    expires_at         TIMESTAMPTZ NOT NULL,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, binding_id, callback_event_id),
    FOREIGN KEY (tenant_id, binding_id) REFERENCES personal_feishu_bots(tenant_id,id),
    FOREIGN KEY (tenant_id, intervention_id) REFERENCES run_interventions(tenant_id,id)
);

CREATE TABLE personal_bot_outbox (
    id                 TEXT PRIMARY KEY,
    tenant_id          TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    binding_id         TEXT NOT NULL,
    binding_version    BIGINT NOT NULL,
    event_key          TEXT NOT NULL,
    notice_kind        TEXT NOT NULL,
    run_id             TEXT,                           -- Worker 发出前重新读取任务和当前权限；测试消息可空
    intervention_id    TEXT,
    state              TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','sending','sent','failed','skipped')),
    attempts           INT NOT NULL DEFAULT 0,
    next_attempt_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    lease_until        TIMESTAMPTZ,
    message_id         TEXT,
    last_error_code    TEXT,
    UNIQUE (tenant_id,binding_id,binding_version,event_key,notice_kind),
    FOREIGN KEY (tenant_id, binding_id) REFERENCES personal_feishu_bots(tenant_id,id),
    FOREIGN KEY (tenant_id, run_id) REFERENCES agent_runs(tenant_id,id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, intervention_id) REFERENCES run_interventions(tenant_id,id) ON DELETE CASCADE
);
CREATE INDEX idx_personal_outbox_ready ON personal_bot_outbox(tenant_id,next_attempt_at) WHERE state IN ('pending','sending');

-- ============================================================================
-- 5D. 需求基线、质量门禁、版本化执行与项目同步（v3.11）
-- ============================================================================
ALTER TABLE test_runs ADD UNIQUE (tenant_id, project_id, id);
ALTER TABLE durable_workflows ADD UNIQUE (tenant_id, project_id, id);

CREATE TABLE requirement_baselines (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    baseline_no TEXT NOT NULL,
    source_revision TEXT NOT NULL,
    snapshot_ref TEXT NOT NULL,                          -- 受控不可覆盖对象：原文锚点、已评审验收项及关系
    status TEXT NOT NULL CHECK (status IN ('approved','superseded','withdrawn')),
    approved_by TEXT NOT NULL REFERENCES users(id),
    approved_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, id),
    UNIQUE (tenant_id, project_id, baseline_no),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id,id) ON DELETE CASCADE
);

CREATE TABLE release_candidates (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    id TEXT NOT NULL,
    registration_key TEXT NOT NULL,                     -- 可信流水线事件的稳定业务键
    baseline_id TEXT NOT NULL,
    manifest_ref TEXT NOT NULL,                          -- 不可变：仓库/提交/制品/目标环境/必测矩阵/策略版本
    evaluation_seq BIGINT NOT NULL DEFAULT 0,            -- 0 代表尚无门禁结果；服务以行锁更新决策序号
    revoked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, id),
    UNIQUE (tenant_id, project_id, registration_key),
    FOREIGN KEY (tenant_id, project_id, baseline_id)
        REFERENCES requirement_baselines(tenant_id,project_id,id)
);

ALTER TABLE test_runs
    ADD COLUMN release_candidate_id TEXT,
    ADD COLUMN input_snapshot_ref TEXT,
    ADD CONSTRAINT ck_test_run_release_snapshot CHECK (release_candidate_id IS NULL OR input_snapshot_ref IS NOT NULL),
    ADD FOREIGN KEY (tenant_id, project_id, release_candidate_id)
        REFERENCES release_candidates(tenant_id,project_id,id);

CREATE TABLE release_gate_evaluations (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    candidate_id TEXT NOT NULL,
    evaluation_seq BIGINT NOT NULL CHECK (evaluation_seq > 0),
    status TEXT NOT NULL CHECK (status IN ('pending','blocked','passed','waived')),
    evidence_ref TEXT NOT NULL,                          -- 已核验的测试批次、证据引用、检查项/原因/审批范围
    decided_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, candidate_id, evaluation_seq),
    FOREIGN KEY (tenant_id, project_id, candidate_id)
        REFERENCES release_candidates(tenant_id,project_id,id) ON DELETE CASCADE
);

CREATE TABLE release_deployment_checks (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    candidate_id TEXT NOT NULL,
    deployment_exec_id TEXT NOT NULL,                   -- 归一化的可信 CI/CD 部署执行标识
    evaluation_seq BIGINT NOT NULL,
    request_ref TEXT NOT NULL,                          -- 复核制品与环境事实，不含凭据
    checked_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, deployment_exec_id),
    FOREIGN KEY (tenant_id, project_id, candidate_id, evaluation_seq)
        REFERENCES release_gate_evaluations(tenant_id,project_id,candidate_id,evaluation_seq)
);

ALTER TABLE durable_workflows ADD COLUMN lease_epoch BIGINT NOT NULL DEFAULT 0;
CREATE TABLE workflow_step_journals (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    workflow_id TEXT NOT NULL,
    call_uid TEXT NOT NULL,
    execution_epoch BIGINT NOT NULL CHECK (execution_epoch > 0),
    state TEXT NOT NULL CHECK (state IN ('planned','dispatching','confirmed','not_executed','unknown')),
    command_ref TEXT NOT NULL,                          -- 冻结意图引用，不存执行凭据
    outcome_ref TEXT,                                   -- 外部收据或人工核对结果，未知时可以为空
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, workflow_id, call_uid),
    FOREIGN KEY (tenant_id, project_id, workflow_id)
        REFERENCES durable_workflows(tenant_id,project_id,id) ON DELETE CASCADE
);

CREATE TABLE project_sync_operations (
    tenant_id TEXT NOT NULL,
    project_id TEXT NOT NULL,
    connector_id TEXT NOT NULL,                         -- 已登记到项目的来源或出站适配器
    direction TEXT NOT NULL CHECK (direction IN ('inbound','outbound')),
    operation_key TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','processing','succeeded','retryable','conflict','unknown','failed')),
    reference JSONB NOT NULL,                           -- 实体键/基础版本/结果引用，不存回调原文或密钥
    attempts INT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    lease_until TIMESTAMPTZ,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, connector_id, direction, operation_key),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id,id) ON DELETE CASCADE
);
CREATE INDEX idx_project_sync_ready ON project_sync_operations(tenant_id, next_attempt_at)
    WHERE state IN ('pending','processing','retryable');

-- ============================================================================
-- 6. 批量启用并强制全部含 tenant_id 业务表的 Row Level Security (FORCE RLS)
-- ============================================================================
DO $$
DECLARE
    tbl TEXT;
BEGIN
    FOR tbl IN
        SELECT c.table_name
        FROM information_schema.columns c
        JOIN information_schema.tables t
          ON c.table_name = t.table_name AND c.table_schema = t.table_schema
        WHERE c.table_schema = 'public'
          AND c.column_name = 'tenant_id'
          AND t.table_type IN ('BASE TABLE', 'PARTITIONED TABLE')
    LOOP
        EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY;', tbl);
        EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY;', tbl);
        EXECUTE format(
            'CREATE POLICY tenant_isolation_policy ON %I USING (tenant_id = current_setting(''app.current_tenant_id'', true)) WITH CHECK (tenant_id = current_setting(''app.current_tenant_id'', true));',
            tbl
        );
    END LOOP;
END $$;
```

### 账号、模型与设备既有数据迁移

- **v3.13 P0 生命周期**：在本册基线之后应用[生命周期增量 SQL](./contracts/p0-workflow-lifecycle.sql)，不能给旧任务伪造截止、终态或归属。按[任务生命周期](./14-task-lifecycle-and-recovery.md)实现事务认领、截止查询、幂等动作和版本化投影；按[首期验收](./13-p0-implementation-and-acceptance.md)运行空库、已存数据升级及非特权角色隔离测试。
- **v3.12 用户授权**：`project_members` 同时引用本租户项目和本租户成员；`project_user_permissions` 不可能单独把非项目成员引入项目。事务内校验角色、可委派动作和资源归属并更新 `tenants.authz_revision`，写审计后触发权限变更通知。列级/资源级授权在授权组件及仓储完成，不能仅凭当前 `tenant_id` 对项目表裸查询。测试输出与 Trace 按父运行取最窄访问范围；本地工作区内容仅限机主，项目目录即使显示也不传播路径和本机读取权。
- **存量收敛**：先核对项目成员与租户归属，孤立成员待修复后再启用外键，不从租户角色推断项目授权。可从可信发起者或归属正确回填所有者；已确认发布或共享的项目业务保留原范围，其他旧私人数据保持私有，归属不明的数据暂不可读且列入修复队列。个人设备默认仅本人，旧设备显式共享配置保留。项目级业务记录中不允许用空项目 ID 表示隐式全租户共享。临时评审人仅能读当前对象指定的审阅字段，变更草稿修订或撤权时撤销原评审记录。
- **v3.11 交付与恢复**：外部环境设置与门禁策略采用显式版本发布，首期复用项目受控配置并在候选清单固化；部署事件写入既有项目同步操作账本并投影当前部署状态。快照、门禁评估、已授权复核记录追加保存，Repository 仅允许更新明确的状态列。新表沿用租户 RLS，跨表项目关系使用组合外键；同租户不同项目内的可见性仍由项目权限和服务端谓词强制执行。关停项目须先按留存策略归档，不在线批量删除候选、证据和复核记录。
- **存量兼容**：历史测试不回填未经核实的制品或快照，继续可读，不能当门禁证据；新候选不复用旧套件中只有通过率的策略。旧飞书 Sheets 绑定需核对稳定 ID，再开放自动出站。旧运行须排空或停在已确认检查点后切到 `lease_epoch`；无法证明结果的旧在途动作标记待人工核对，不能用空日志判断动作没发生。
- **持久化顺序**：认领工作流、下发状态迁移和完成态提交须验证 PostgreSQL 持有者、有效期及 `lease_epoch`。`workflow_step_journals` 保留至少覆盖任务最大生命周期、核对窗口和重试期；Redis 缓存到期不改变动作状态。门禁评估、当前决策版本及对应出站事件同事务提交，部署重试仍实时核对候选是否撤销。详细语义见[交付质量与可靠性](./11-delivery-quality-and-reliability.md)。

- 先检查存量大小写等价邮箱的冲突，再创建规范化唯一索引；不自动合并账号。已有账号仅从可信验证历史回填 `email_verified_at`，企业 SSO 按已验证的签发方配置回填 `sso_issuer`；缺失或冲突记录安排补验，不伪造。`users` / `account_sessions` / `account_challenges` 只授权身份服务角色；`personal_feishu_connections` 是回调进入租户事务前所需的应用路由，只授权机器人接入服务，不给项目业务角色直接读写。租户邀请、绑定、事件收件箱和通知出箱按 `tenant_id` 纳入 RLS。
- 既有任务仅从明确的人类负责人或可信创建记录回填 `owner_user_id`；系统、CI 与不明归属保持空。原 `feishu_bindings` 继续服务文档/用例，不自动转成个人机器人。历史群通知目标不自动转成个人收件人。
- 个人绑定挑战在 Redis 中按绑定尝试缓存短期校验状态（含已证实的两端身份与过期时间），单次消费；生效、换绑、撤销和 Worker 投递以 PostgreSQL 绑定状态与版本为准。应用凭证仅以 Vault 引用落库，解绑停用专属凭证并回收旧引用。通知状态和任务操作的留存按租户策略清理，不能先清理尚在重试窗口的幂等记录。

- 先保留原供应商、Agent 字段与已有运行记录，新增模型目录和版本化路由；自动匹配旧模型名只允许唯一且已确认的同租户上游模型，歧义须管理员处理。将匹配成功的运行配置固化为 ID，未匹配的旧 Agent 标待修复，不静默换成默认模型。旧边缘桥接供应商须更换为企业云私有端点并重新验证。按租户灰度切换后再下线旧字段；进行中的旧运行保留其可解析的原绑定，无法解析则等待人工修复。

- `devices` 是注册主记录；同一租户的同一规范化 `device_uid` 始终使用同一主记录。新版候选与忽略状态存 `edge_device_observations`（旧版 `pending` / `dismissed` 可读兼容）；观察同一设备的两个节点可以同时有记录，但只有已确认的绑定可被调度。节点凭证吊销仅标记节点不可用，不删除行。
- 锁定节点行后，在同一事务提交库存快照/增量、当前代序号与受影响的设备可用状态。只有当前代的观察可用于调度；更新 `devices.status` 必须匹配当前绑定节点。已离场且过留存窗口的观察可清理，不影响注册历史；同一接入会话的忽略记录保留到离场。
- 确认候选或手动验证成功后写入 `registered`、注册来源、注册人及时间；停用和启用仅在 `registered` 与 `disabled` 间切换。注销在确认无租约且洗消完成后写入 `deregistered`。注册、启停、配置更新及注销在租户事务中校验写者权限、并发版本和节点归属；`config_version` 仅随管理写入递增，心跳不更新它。新调度或租借须再次检查可用状态及占用锁。
- 已有 `devices` 数据升级时，先添加新字段并将存量设备标记为 `registered`、来源标记为 `legacy`，保留原在线状态、共享和调度配置，再切换新记录默认值为 `pending` 并启用新筛选条件。个人归属从可信节点所有者映射回填；无可信归属的私有设备不扩大可见范围，不伪造历史注册人或时间。

---

## 二、多租户 Redis Key 完整矩阵与原子 Lua 脚本

### 2.1 Redis 命名空间矩阵（强制经 `TenantRedisClient` 注入 `t:{tid}:`）

| Key 模式 | 类型 | TTL | 核心用途 |
| :--- | :--- | :--- | :--- |
| `t:{tid}:edge:online:{agent_id}` | `Hash` | `30s` | 记录边缘节点连接的 `tunnel-gateway` `grpc_endpoint`、`rtt_ms` |
| `t:{tid}:device:heartbeat:{uid}` | `String` | `30s` | 设备在线存活心跳 |
| `t:{tid}:device:lock:{uid}` | `Hash` | `60s` | 设备独占锁 `{owner_type: "auto_exec"\|"manual_lease", holder_id, user_id}` |
| `t:{tid}:dataset:acct_lease:{dataset_id}` | `Set` | `3600s` | 并发互斥测试账号池当前已借出账号索引集合 |
| `t:{tid}:viewport:ctrl:{uid}` | `String` | `120s` | 多人同时围观投屏时的唯一操控权持有者 `user_id` |
| `t:{tid}:alert:dedup:{fingerprint}` | `String` | `600s` | 10 分钟窗口内相同线上告警指纹防风暴合并 `incident_id` |
| `t:{tid}:queue:test:runs` / `t:{tid}:queue:ops:triage` | `Stream` | `MAXLEN 10000` | 异步测试调度队列与线上告警自动预排障消费流 |
| `t:{tid}:stream:ui:{run_id}` | `Stream` | `2h` (`MAXLEN 2000`) | **UI 事件溯源流**：支撑前端 SSE `Last-Event-ID` 无损续订（严禁传视频字节） |
| `t:{tid}:mem:short:{session_id}` | `List` | `86400s` | 24 小时会话短期工作记忆窗口 |
| `t:{tid}:repomap:{workspace_id}:{branch}` | `String` | `86400s` | 代码库增量 `Repo-Map` 热缓存 |
| `t:{tid}:quota:tokens:{yyyymm}` / `t:{tid}:run:cost:{run_id}` | `String` | `35d` / `24h` | 月度 Token 配额与单次运行美元成本累加器 |
| `t:{tid}:idem:approval:{run_id}:{step}` | `String` | `300s` | 高危审批与四眼签名幂等防重锁 |
| `t:{tid}:idem:tool:{call_uid}` | `String` | `1800s` | 已确认工具结果热点缓存：未命中先查持久化动作账本，不代表动作未执行 |
| `t:{tid}:wf:lease:{workflow_id}` | `String` | `45s` (15s续期) | 兼容键，作为心跳/调度提示；认领权与执行代以 PostgreSQL 为准 |

### 2.2 核心原子 Lua 脚本

#### 1. 设备独占锁安全续期与释放
```lua
-- KEYS[1] = t:{tid}:device:lock:{uid}, ARGV[1] = expected_holder_id, ARGV[2] = 'renew'|'release', ARGV[3] = ttl_sec
if redis.call('HGET', KEYS[1], 'holder_id') ~= ARGV[1] then return 0 end
if ARGV[2] == 'renew' then return redis.call('EXPIRE', KEYS[1], tonumber(ARGV[3]))
else return redis.call('DEL', KEYS[1]) end
```

#### 2. 租户月度 Token 配额原子预扣与校验
```lua
-- KEYS[1] = t:{tid}:quota:tokens:{yyyymm}, ARGV[1] = reserve_tokens, ARGV[2] = monthly_limit
local current = tonumber(redis.call('GET', KEYS[1]) or '0')
local reserve = tonumber(ARGV[1])
if current + reserve > tonumber(ARGV[2]) then return -1 end
local next_val = redis.call('INCRBY', KEYS[1], reserve)
if current == 0 then redis.call('EXPIRE', KEYS[1], 3024000) end
return next_val
```

---

## 三、S3 / MinIO 对象存储路径规范

### 3.1 桶与对象路径

```text
tenants/{tenant_id}/artifacts/
├── packages/{project_id}/{app_package_id}/app_release.apk|ipa
├── action_caches/{test_case_id}/v{version}_step_{seq}_crop.webp
├── repo_maps/{workspace_id}/{branch}_repomap.json
├── test_runs/{test_run_id}/
│   ├── report.html & report.pdf
│   └── executions/{execution_id}/
│       ├── video.mp4                                  # 边缘本地 H.264 免重编码直传
│       ├── perf_metrics.json
│       └── steps/001_before.webp | 001_after.webp | 001_ui_tree.json | 001_logs.jsonl | 001_network.har.json
├── context_offload/{agent_run_id}/tool_call_{seq}_payload.txt
├── sandboxes/{workspace_id}/{run_id}/suspended_patch.diff
├── incidents/{incident_id}/postmortem_coe.md
└── prd/{prd_id}/v{version}_source_original.pdf
```

### 3.2 本地开发：Docker MinIO 与分阶段联调

在服务尚未全部实现时，默认在开发机上测试已实现的模块，不依赖生产环境、共享云环境或完整服务启动。本地对象存储使用 **Docker Compose 运行 MinIO，Docker 命名卷 `minio-data` 挂载到容器的 `/data`**。对象内容保存在开发机 Docker 管理的卷里，停止、重启或重建容器仍保留数据；只有明确需要清空测试数据时才删除卷。

| 配置项 | 本地开发约定 |
| --- | --- |
| 存储地址 | 宿主机上的后端或同机上传端默认用 `http://localhost:9000`，仅供同机测试。容器内后端连接同一 Compose 网络中的 `http://minio:9000`。 |
| 桶与对象 | MinIO 就绪后幂等初始化私有桶 `ai-workbench-dev`。沿用 §3.1 的对象路径；不同测试使用独立租户或运行 ID。 |
| 后端配置 | 启动时读取存储地址、桶及开发凭据；凭据不入库、不提交 Git、不下发给浏览器或边缘。生产与私有化环境仍使用各自的存储配置，本地环境不自动回退到生产桶。 |
| 直传地址 | 后端生成短期上传 URL 时，使用**实际上传端可访问的地址**。不要签发 Compose 内部主机名给宿主机浏览器，也不要签发 `localhost` 给另一台设备；跨设备联调时按需开放开发机局域网入口。签发后不能替换 URL 的主机名。浏览器跨源直传时验证本地来源的上传和预检请求。 |

按功能启用所需依赖：对象存储适配器可直接连真实本地 MinIO，不必等 Worker、网关或 UI 完成；业务链路再按需增加 PostgreSQL、Redis 和已实现的云端角色。尚未实现的邻接服务、飞书、模型等依赖用遵循接口契约的桩或固定样例覆盖，明确记录模拟范围。

对象存储联调至少验证：写入测试对象 → 按对象 ID 进行授权读取 → 重建 MinIO 容器后重新读取同一对象。直传与补传接口实现后，再从实际浏览器或边缘端验证签发地址可达、断线续签、过期票据和未授权读取被拒绝。联调不需要 AWS 或 OSS 账号。

---

## 四、Kubernetes 生产高可用与全离线私有化部署架构

### 4.1 K8s 三角色独立扩缩容部署配置建议

| K8s 组件 | 副本与扩缩容策略 | 资源与部署要点 |
| :--- | :--- | :--- |
| **`tunnel-gateway`** | `3~10` Pods（基于活跃连接数 HPA，优雅终止 `terminationGracePeriodSeconds: 120`） | 仅在协议层变更时低频发布；Ingress 开启 WebSocket KeepAlive `3600s` |
| **`api-orchestrator`** | `3~20` Pods（基于 CPU 65% / QPS HPA） | 独立于长连接网关滚动发布；量测连接恢复、业务请求和任务推进的中断窗口 |
| **`async-worker`** | `2~16` Pods（基于 KEDA 监听 Redis Streams 积压深度自动扩缩） | 隔离告警预排障、`Repo-Map` 解析与报告渲染峰值算力 |
| **`gvisor-sandbox-pool`** | `RuntimeClass: runsc` 独立节点池，常驻 `5~10` Warm Pods | NetworkPolicy 禁绝内网横向探测，仅放通正向 Egress 白名单代理 |
| **`coturn / SFU`** | `2+` 边缘公网 UDP 节点 | 仅在浏览器与真机跨公网无法建立局域网 WebRTC P2P 时兜底中继 |
| **`PgBouncer + PG16`** | 1 主 2 只读从 + PgBouncer (`pool_mode = transaction`) | `pg_partman` 定时预建下月分区并归档 90 天前冷分区至 S3 Parquet |

### 4.2 全离线内网私有化一键交付模式
对于金融、政企与涉密研发网，提供统一 Helm Chart 将 `cloud-engine`（三角色）、PostgreSQL 16 (`pgvector`)、Redis、MinIO、`coturn` 与企业内网 `vLLM`（托管 `Qwen2.5-VL` + `DeepSeek-Coder` + `BGE-M3`）整套部署于企业私有 K8s 集群；桌面端与机柜 `edge-daemon` 配置内网网关域名即可实现**代码、日志、截图 100% 物理不出内网**。

### 4.3 上线前安全加固验收清单
- [ ] 验收：数据库连接账号 `workbench_app` 非 Superuser、无 `BYPASSRLS`；新增业务表和既有表均需通过跨租户隔离集成测试；
- [ ] S3 私有桶禁止匿名遍历；上传票据的类型、大小限制按实际供应商支持方式验证；
- [ ] 验证排障 SQL 网关只允许授权的只读查询；告警自动预排障保持 `StrictlyReadOnly`；
- [ ] 验证边缘 `mcp-dev` 的路径隔离与 `.aiignore`，以及 `playwright-web-mcp` 的域名白名单和协议限制；
- [ ] 验证共享真机切出隐私白名单时的打码与触控锁定、机主物理强退与实际耗时；
- [ ] 验证 Tauri v2 桌面包的 macOS 公证、Windows 代码签名与 OTA 签名校验。对应模块交付时验收，不将未实施项勾记为通过。
