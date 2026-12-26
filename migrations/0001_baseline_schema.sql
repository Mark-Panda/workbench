-- AI Workbench PostgreSQL 16+ Baseline Schema (v3.12)
-- Source: solution-design/05-database-ddl-storage-and-deployment.md

CREATE EXTENSION IF NOT EXISTS vector;
CREATE EXTENSION IF NOT EXISTS pgcrypto;

-- ============================================================================
-- 1. 身份认证、多租户、项目空间与 CI API 密钥体系
-- ============================================================================

CREATE TABLE tenants (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    slug            TEXT NOT NULL UNIQUE,
    plan            TEXT NOT NULL DEFAULT 'standard',
    authz_revision  BIGINT NOT NULL DEFAULT 1 CHECK (authz_revision > 0),
    quotas          JSONB NOT NULL DEFAULT '{"max_devices":20,"max_concurrent_runs":10,"monthly_token_limit":50000000,"max_run_cost_usd":2.0}',
    security_policy JSONB NOT NULL DEFAULT '{"pii_scrub_enabled":true,"require_four_eyes_prod":true}',
    kms_key_ref     TEXT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE users (
    id                TEXT PRIMARY KEY,
    email             TEXT NOT NULL UNIQUE,
    display_name      TEXT NOT NULL,
    password_hash     TEXT,
    sso_provider      TEXT,
    sso_issuer        TEXT,
    sso_subject       TEXT,
    totp_secret_enc   TEXT,
    status            TEXT NOT NULL DEFAULT 'active',
    email_verified_at TIMESTAMPTZ,
    last_login_at     TIMESTAMPTZ,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((sso_provider IS NULL AND sso_issuer IS NULL AND sso_subject IS NULL)
        OR (sso_provider IS NOT NULL AND sso_issuer IS NOT NULL AND sso_subject IS NOT NULL))
);
CREATE UNIQUE INDEX idx_users_email_normalized ON users (lower(email));
CREATE UNIQUE INDEX idx_users_sso_identity ON users (sso_issuer, sso_subject) WHERE sso_issuer IS NOT NULL;

CREATE TABLE account_challenges (
    id             TEXT PRIMARY KEY,
    user_id        TEXT REFERENCES users(id) ON DELETE CASCADE,
    purpose        TEXT NOT NULL CHECK (purpose IN ('verify_email','reset_password','mfa_login')),
    verifier_ref   TEXT,
    attempts       INT NOT NULL DEFAULT 0,
    expires_at     TIMESTAMPTZ NOT NULL,
    consumed_at    TIMESTAMPTZ
);

CREATE TABLE account_sessions (
    id               TEXT PRIMARY KEY,
    family_id        TEXT NOT NULL,
    user_id          TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    refresh_verifier TEXT NOT NULL UNIQUE,
    client_kind      TEXT NOT NULL CHECK (client_kind IN ('web','desktop')),
    expires_at       TIMESTAMPTZ NOT NULL,
    replaced_at      TIMESTAMPTZ,
    revoked_at       TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_account_session_owner ON account_sessions(user_id, family_id);

CREATE TABLE tenant_members (
    id              TEXT PRIMARY KEY,
    tenant_id       TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_role     TEXT NOT NULL DEFAULT 'member',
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
    permission_key  TEXT NOT NULL,
    effect          TEXT NOT NULL CHECK (effect IN ('allow','deny')),
    expires_at      TIMESTAMPTZ,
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
    scopes          JSONB NOT NULL DEFAULT '[]',
    expires_at      TIMESTAMPTZ,
    last_used_at    TIMESTAMPTZ,
    created_by      TEXT NOT NULL REFERENCES users(id),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- ============================================================================
-- 2. 模型网关 (BYOK / 内网桥接)、边缘节点与代码工作区
-- ============================================================================

CREATE TABLE llm_provider_configs (
    id                  TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    name                TEXT NOT NULL,
    provider_type       TEXT NOT NULL,
    access_mode         TEXT NOT NULL DEFAULT 'public' CHECK (access_mode IN ('public', 'cloud_vpc')),
    base_url            TEXT NOT NULL,
    api_key_encrypted   TEXT,
    config_version      BIGINT NOT NULL DEFAULT 1,
    last_check          JSONB NOT NULL DEFAULT '{}',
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
    routes              JSONB NOT NULL DEFAULT '[]',
    updated_at          TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE edge_agents (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id       TEXT REFERENCES projects(id) ON DELETE SET NULL,
    owner_user_id    TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'owner_only' CHECK (visibility_scope IN ('owner_only','project','tenant')),
    agent_mode       TEXT NOT NULL DEFAULT 'desktop_gui',
    hostname         TEXT NOT NULL,
    os_type          TEXT NOT NULL,
    app_version      TEXT NOT NULL DEFAULT '3.2.0',
    token_hash       TEXT NOT NULL UNIQUE,
    capabilities     JSONB NOT NULL DEFAULT '[]',
    inventory_epoch  BIGINT NOT NULL DEFAULT 0,
    inventory_seq    BIGINT NOT NULL DEFAULT 0,
    network_policy   JSONB NOT NULL DEFAULT '{}',
    status           TEXT NOT NULL DEFAULT 'offline',
    last_seen_at     TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, id)
);
CREATE INDEX idx_edge_agents_tenant_status ON edge_agents(tenant_id, status);

CREATE TABLE code_workspaces (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id       TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    name             TEXT NOT NULL,
    owner_user_id    TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    mode             TEXT NOT NULL,
    isolation_mode   TEXT NOT NULL DEFAULT 'git_worktree',
    edge_agent_id    TEXT REFERENCES edge_agents(id) ON DELETE SET NULL,
    local_path       TEXT,
    git_remote_url   TEXT,
    default_branch   TEXT NOT NULL DEFAULT 'main',
    test_command     TEXT,
    repo_map_s3_uri  TEXT,
    repo_map_commit  TEXT,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_code_workspaces_tenant_proj ON code_workspaces(tenant_id, project_id, mode);

-- ============================================================================
-- 3. 云端 Agent 智能体、MCP 网关、SKILL 技能、运行实例与混合检索长期记忆
-- ============================================================================

CREATE TABLE mcp_servers (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id       TEXT REFERENCES projects(id) ON DELETE CASCADE,
    owner_user_id    TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project','tenant')),
    name             TEXT NOT NULL,
    transport        TEXT NOT NULL,
    config           JSONB NOT NULL,
    tool_policies    JSONB NOT NULL DEFAULT '{}',
    enabled          BOOLEAN NOT NULL DEFAULT TRUE,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE skills (
    id               TEXT PRIMARY KEY,
    tenant_id        TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id       TEXT REFERENCES projects(id) ON DELETE CASCADE,
    owner_user_id    TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project','tenant')),
    name             TEXT NOT NULL,
    category         TEXT NOT NULL,
    description      TEXT NOT NULL,
    content_md       TEXT NOT NULL,
    required_mcps    JSONB NOT NULL DEFAULT '[]',
    eval_dataset     JSONB NOT NULL DEFAULT '[]',
    version          INT NOT NULL DEFAULT 1,
    enabled          BOOLEAN NOT NULL DEFAULT TRUE,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE agents (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id        TEXT REFERENCES projects(id) ON DELETE CASCADE,
    visibility_scope  TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project','tenant')),
    name              TEXT NOT NULL,
    category          TEXT NOT NULL,
    description       TEXT NOT NULL DEFAULT '',
    system_prompt     TEXT NOT NULL,
    model_mode        TEXT NOT NULL DEFAULT 'default' CHECK (model_mode IN ('default', 'explicit')),
    primary_model_id  TEXT,
    fallback_model_id TEXT,
    temperature       REAL NOT NULL DEFAULT 0.1,
    bound_skill_ids   JSONB NOT NULL DEFAULT '[]',
    bound_mcp_ids     JSONB NOT NULL DEFAULT '[]',
    max_steps         INT NOT NULL DEFAULT 35,
    timeout_seconds   INT NOT NULL DEFAULT 1800,
    approval_policy   TEXT NOT NULL DEFAULT 'inherit_mcp_tool_matrix',
    is_builtin        BOOLEAN NOT NULL DEFAULT FALSE,
    version           INT NOT NULL DEFAULT 1,
    enabled           BOOLEAN NOT NULL DEFAULT TRUE,
    created_by        TEXT REFERENCES users(id) ON DELETE SET NULL,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT NOW(),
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
    owner_user_id     TEXT REFERENCES users(id) ON DELETE SET NULL,
    visibility_scope  TEXT NOT NULL DEFAULT 'private' CHECK (visibility_scope IN ('private','project')),
    session_id        TEXT NOT NULL,
    module            TEXT NOT NULL,
    trigger_ref_id    TEXT,
    status            TEXT NOT NULL,
    model_snapshot    JSONB,
    checkpoint_state  JSONB,
    pending_approval  JSONB,
    token_usage       JSONB NOT NULL DEFAULT '{}',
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
    scope             TEXT NOT NULL,
    scope_id          TEXT NOT NULL,
    module            TEXT NOT NULL,
    memory_type       TEXT NOT NULL,
    content           TEXT NOT NULL,
    source_run_id     TEXT,
    embedding_model   TEXT NOT NULL DEFAULT 'text-embedding-3-small',
    embedding         halfvec(1536) NOT NULL,
    search_tsv        tsvector GENERATED ALWAYS AS (to_tsvector('simple', content)) STORED,
    importance_score  REAL NOT NULL DEFAULT 0.5,
    is_pinned         BOOLEAN NOT NULL DEFAULT FALSE,
    status            TEXT NOT NULL DEFAULT 'active',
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
-- 4. PRD 拆解与跨端 AI 测试平台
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
    id                   TEXT PRIMARY KEY,
    tenant_id            TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id           TEXT REFERENCES projects(id) ON DELETE SET NULL,
    edge_agent_id        TEXT NOT NULL,
    binding_generation   BIGINT NOT NULL DEFAULT 1 CHECK (binding_generation > 0),
    device_uid           TEXT NOT NULL,
    name                 TEXT NOT NULL,
    platform             TEXT NOT NULL,
    os_version           TEXT,
    specs                JSONB NOT NULL DEFAULT '{}',
    tags                 JSONB NOT NULL DEFAULT '[]',
    visibility_scope     TEXT NOT NULL DEFAULT 'owner_only' CHECK (visibility_scope IN ('owner_only','project','tenant')),
    privacy_policy       JSONB NOT NULL DEFAULT '{"allowed_bundle_ids":[],"blur_on_escape":true,"clear_clipboard_on_release":true,"force_stop_on_release":true}',
    schedule_policy      JSONB NOT NULL DEFAULT '{}',
    allow_schedule       BOOLEAN NOT NULL DEFAULT TRUE,
    registry_state       TEXT NOT NULL DEFAULT 'pending'
        CHECK (registry_state IN ('pending', 'dismissed', 'registered', 'disabled', 'deregistered')),
    registration_source  TEXT CHECK (registration_source IN ('discovery', 'manual', 'legacy')),
    discovery_session_id TEXT,
    owner_user_id        TEXT REFERENCES users(id) ON DELETE SET NULL,
    registered_by        TEXT REFERENCES users(id) ON DELETE SET NULL,
    registered_at        TIMESTAMPTZ,
    deregistered_at      TIMESTAMPTZ,
    config_version       BIGINT NOT NULL DEFAULT 1 CHECK (config_version > 0),
    status               TEXT NOT NULL DEFAULT 'offline',
    last_seen_at         TIMESTAMPTZ,
    UNIQUE (tenant_id, device_uid),
    FOREIGN KEY (tenant_id, edge_agent_id) REFERENCES edge_agents(tenant_id, id)
);
CREATE INDEX idx_devices_registry_scope ON devices(tenant_id, project_id, registry_state, platform, id);

CREATE TABLE edge_device_observations (
    id                TEXT PRIMARY KEY,
    tenant_id         TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    edge_agent_id     TEXT NOT NULL,
    device_uid        TEXT NOT NULL,
    edge_ref          TEXT NOT NULL,
    attach_session_id TEXT NOT NULL,
    connection_epoch  BIGINT NOT NULL,
    readiness         TEXT NOT NULL CHECK (readiness IN ('ready', 'needs_authorization', 'unavailable')),
    present           BOOLEAN NOT NULL DEFAULT TRUE,
    dismissed         BOOLEAN NOT NULL DEFAULT FALSE,
    details           JSONB NOT NULL DEFAULT '{}',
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
    dataset_type      TEXT NOT NULL DEFAULT 'ddt_rows',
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
    sync_status       TEXT NOT NULL DEFAULT 'active',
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
    trigger_type        TEXT NOT NULL,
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
-- 5. AIOps 告警工单、AgentOps Span 与防篡改审计表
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
-- 5B. 跨天级持久化长时任务引擎、飞书需求/用例双向映射与商业化计量账本
-- ============================================================================

CREATE TABLE durable_workflows (
    id                      TEXT PRIMARY KEY,
    tenant_id               TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    workflow_kind           TEXT NOT NULL,
    ref_target_id           TEXT NOT NULL,
    status                  TEXT NOT NULL,
    agent_run_id            TEXT,
    run_grant_hash          TEXT NOT NULL,
    total_episodes          INT NOT NULL DEFAULT 0,
    completed_episodes      INT NOT NULL DEFAULT 0,
    current_episode_cursor  JSONB NOT NULL DEFAULT '{}',
    lease_owner_pod         TEXT,
    lease_expires_at        TIMESTAMPTZ,
    failover_count          INT NOT NULL DEFAULT 0,
    failover_journal        JSONB NOT NULL DEFAULT '[]',
    feishu_digest_config    JSONB NOT NULL DEFAULT '{}',
    started_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at             TIMESTAMPTZ,
    FOREIGN KEY (tenant_id, agent_run_id) REFERENCES agent_runs(tenant_id, id)
);
CREATE INDEX idx_durable_wf_lease_scan ON durable_workflows(status, lease_expires_at);

CREATE TABLE feishu_bindings (
    id                      TEXT PRIMARY KEY,
    tenant_id               TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id              TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    local_entity_type       TEXT NOT NULL,
    local_entity_id         TEXT NOT NULL,
    feishu_carrier_type     TEXT NOT NULL,
    feishu_app_or_doc_token TEXT NOT NULL,
    feishu_table_id         TEXT,
    feishu_record_id        TEXT,
    feishu_url              TEXT NOT NULL,
    last_synced_revision    TEXT,
    auto_writeback          BOOLEAN NOT NULL DEFAULT TRUE,
    synced_at               TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (tenant_id, local_entity_type, local_entity_id, feishu_carrier_type)
);
CREATE INDEX idx_feishu_bindings_token ON feishu_bindings(tenant_id, feishu_app_or_doc_token, feishu_record_id);

CREATE TABLE usage_ledger (
    id                      TEXT NOT NULL,
    tenant_id               TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    project_id              TEXT,
    resource_kind           TEXT NOT NULL,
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

CREATE TABLE personal_feishu_connections (
    id                  TEXT PRIMARY KEY,
    workspace_tenant_id TEXT NOT NULL REFERENCES tenants(id) ON DELETE CASCADE,
    feishu_tenant_key   TEXT NOT NULL,
    app_id              TEXT NOT NULL,
    mode                TEXT NOT NULL CHECK (mode IN ('dedicated','tenant_shared')),
    credential_ref      TEXT NOT NULL,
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
    binding_version    BIGINT NOT NULL DEFAULT 1,
    config_version     BIGINT NOT NULL DEFAULT 1,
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
    normalized_event   JSONB NOT NULL,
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
    occurrence_key     TEXT NOT NULL,
    assignee_user_id   TEXT REFERENCES users(id) ON DELETE SET NULL,
    reason_code        TEXT NOT NULL,
    allowed_choices    JSONB NOT NULL DEFAULT '[]',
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
    run_id             TEXT,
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
    tenant_id       TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    id              TEXT NOT NULL,
    baseline_no     TEXT NOT NULL,
    source_revision TEXT NOT NULL,
    snapshot_ref    TEXT NOT NULL,
    status          TEXT NOT NULL CHECK (status IN ('approved','superseded','withdrawn')),
    approved_by     TEXT NOT NULL REFERENCES users(id),
    approved_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, id),
    UNIQUE (tenant_id, project_id, baseline_no),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id,id) ON DELETE CASCADE
);

CREATE TABLE release_candidates (
    tenant_id        TEXT NOT NULL,
    project_id       TEXT NOT NULL,
    id               TEXT NOT NULL,
    registration_key TEXT NOT NULL,
    baseline_id      TEXT NOT NULL,
    manifest_ref     TEXT NOT NULL,
    evaluation_seq   BIGINT NOT NULL DEFAULT 0,
    revoked_at       TIMESTAMPTZ,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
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
    tenant_id      TEXT NOT NULL,
    project_id     TEXT NOT NULL,
    candidate_id   TEXT NOT NULL,
    evaluation_seq BIGINT NOT NULL CHECK (evaluation_seq > 0),
    status         TEXT NOT NULL CHECK (status IN ('pending','blocked','passed','waived')),
    evidence_ref   TEXT NOT NULL,
    decided_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, candidate_id, evaluation_seq),
    FOREIGN KEY (tenant_id, project_id, candidate_id)
        REFERENCES release_candidates(tenant_id,project_id,id) ON DELETE CASCADE
);

CREATE TABLE release_deployment_checks (
    tenant_id          TEXT NOT NULL,
    project_id         TEXT NOT NULL,
    candidate_id       TEXT NOT NULL,
    deployment_exec_id TEXT NOT NULL,
    evaluation_seq     BIGINT NOT NULL,
    request_ref        TEXT NOT NULL,
    checked_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, deployment_exec_id),
    FOREIGN KEY (tenant_id, project_id, candidate_id, evaluation_seq)
        REFERENCES release_gate_evaluations(tenant_id,project_id,candidate_id,evaluation_seq)
);

ALTER TABLE durable_workflows ADD COLUMN lease_epoch BIGINT NOT NULL DEFAULT 0;

CREATE TABLE workflow_step_journals (
    tenant_id       TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    workflow_id     TEXT NOT NULL,
    call_uid        TEXT NOT NULL,
    execution_epoch BIGINT NOT NULL CHECK (execution_epoch > 0),
    state           TEXT NOT NULL CHECK (state IN ('planned','dispatching','confirmed','not_executed','unknown')),
    command_ref     TEXT NOT NULL,
    outcome_ref     TEXT,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (tenant_id, project_id, workflow_id, call_uid),
    FOREIGN KEY (tenant_id, project_id, workflow_id)
        REFERENCES durable_workflows(tenant_id,project_id,id) ON DELETE CASCADE
);

CREATE TABLE project_sync_operations (
    tenant_id       TEXT NOT NULL,
    project_id      TEXT NOT NULL,
    connector_id    TEXT NOT NULL,
    direction       TEXT NOT NULL CHECK (direction IN ('inbound','outbound')),
    operation_key   TEXT NOT NULL,
    state           TEXT NOT NULL CHECK (state IN ('pending','processing','succeeded','retryable','conflict','unknown','failed')),
    reference       JSONB NOT NULL,
    attempts        INT NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    lease_until     TIMESTAMPTZ,
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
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
