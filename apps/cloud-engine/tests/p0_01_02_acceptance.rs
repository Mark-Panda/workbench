use std::sync::Arc;
use std::time::Duration;

use cloud_engine::config::AppConfig;
use cloud_engine::infra::db::{
    connect_pool, run_in_tenant_tx, run_migrations, verify_non_privileged_app_role, TenantScope,
};
use cloud_engine::infra::events::{EventBus, RunStreamFrame};
use cloud_engine::infra::mail::{InMemoryMailDelivery, MailKind};
use cloud_engine::infra::seed::{run_idempotent_dev_seed, LocalScenarioIds};
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::{build_api_router, AppState};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, ETAG, IF_MATCH, RANGE};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use shared_protocol::{ProgressEventDto, RunCountsDto, RunStatus, RunSummaryDto, VisibilityScope};
use tokio::net::TcpListener;

struct TestHarness {
    base_url: String,
    state: AppState,
    admin_pool: sqlx::PgPool,
    mail: Arc<InMemoryMailDelivery>,
    server_handle: tokio::task::JoinHandle<()>,
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.server_handle.abort();
    }
}

async fn setup_harness() -> TestHarness {
    let config = AppConfig::from_env().expect("load config");
    let admin_pool = connect_pool(&config.database_admin_url, 4)
        .await
        .expect("connect admin pg");
    run_migrations(&admin_pool).await.expect("run migrations");

    let app_pool = connect_pool(&config.database_url, 12)
        .await
        .expect("connect app pg");
    verify_non_privileged_app_role(&app_pool)
        .await
        .expect("verify non-privileged app role");

    let storage = ObjectStorage::from_config(&config);
    // 验证幂等开发种子可反复运行
    run_idempotent_dev_seed(&admin_pool, &storage)
        .await
        .expect("seed pass 1");
    run_idempotent_dev_seed(&admin_pool, &storage)
        .await
        .expect("seed pass 2");

    let events = EventBus::connect(&config.redis_url).await;
    let mail = Arc::new(InMemoryMailDelivery::new());
    let state = AppState::new(config, app_pool, storage, events, mail.clone());
    let router = build_api_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local addr");
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    TestHarness {
        base_url: format!("http://{addr}"),
        state,
        admin_pool,
        mail,
        server_handle,
    }
}

async fn login_user(client: &Client, base_url: &str, email: &str, password: &str) -> String {
    let resp = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&json!({ "email": email, "password": password }))
        .send()
        .await
        .expect("login request");
    assert_eq!(resp.status(), StatusCode::OK, "login failed for {email}");
    let body: Value = resp.json().await.expect("login json");
    body["data"]["access_token"]
        .as_str()
        .expect("access_token")
        .to_string()
}

#[tokio::test]
async fn p0_01_rls_non_privileged_role_and_legacy_workflow_compatibility() {
    let h = setup_harness().await;

    // 1. 不设置 app.current_tenant_id 时，非特权 workbench_app 看不到任何受 FORCE RLS 保护的行
    let count_no_ctx: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM test_runs")
        .fetch_one(&h.state.pool)
        .await
        .expect("query without tenant ctx");
    assert_eq!(
        count_no_ctx.0, 0,
        "FORCE RLS must hide rows without tenant context"
    );

    let tenants_no_ctx: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tenants")
        .fetch_one(&h.state.pool)
        .await
        .expect("query tenants without ctx");
    assert_eq!(
        tenants_no_ctx.0, 0,
        "tenants FORCE RLS must hide rows without ctx"
    );

    // 2. 设置 ten_other 租户上下文时，绝对不可读取 ten_pilot 的项目、运行或证据
    let cross_tenant_runs = run_in_tenant_tx(
        &h.state.pool,
        &TenantScope::tenant_only(LocalScenarioIds::TENANT_OTHER),
        |tx| {
            Box::pin(async move {
                let rows: (i64,) =
                    sqlx::query_as("SELECT COUNT(*) FROM test_runs WHERE tenant_id = $1")
                        .bind(LocalScenarioIds::TENANT_PILOT)
                        .fetch_one(&mut **tx)
                        .await?;
                Ok(rows.0)
            })
        },
    )
    .await
    .expect("tenant_other tx");
    assert_eq!(
        cross_tenant_runs, 0,
        "ten_other must see zero ten_pilot runs"
    );

    // 3. 验证 personal_feishu_connections 已开启 FORCE RLS，且未设租户上下文时读到 0 行（0006/0007 迁移后租户级隔离）
    let (rls_on, force_rls_on): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity
         FROM pg_class
         WHERE relname = 'personal_feishu_connections'",
    )
    .fetch_one(&h.admin_pool)
    .await
    .expect("inspect personal_feishu_connections rls");
    assert!(
        rls_on && force_rls_on,
        "personal_feishu_connections must enforce FORCE RLS"
    );

    let feishu_conn_without_ctx: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM personal_feishu_connections")
            .fetch_one(&h.state.pool)
            .await
            .expect("query personal_feishu_connections with workbench_app");
    assert_eq!(
        feishu_conn_without_ctx.0, 0,
        "personal_feishu_connections must expose zero rows without tenant RLS context"
    );

    // 4. 存量兼容验证：插入 lifecycle_policy_version = NULL 的旧工作流行（模拟升级前存量），不破坏 P0 约束
    let legacy_wf_id = format!("dwf_legacy_{}", ulid::Ulid::generate());
    sqlx::query(
        "INSERT INTO durable_workflows
            (id, tenant_id, project_id, workflow_kind, ref_target_id, status, run_grant_hash)
         VALUES ($1, $2, $3, 'test_campaign', 'legacy_run_ref', 'running', 'legacy_hash')",
    )
    .bind(&legacy_wf_id)
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(LocalScenarioIds::PROJECT_WEB_PILOT)
    .execute(&h.admin_pool)
    .await
    .expect("legacy workflow with NULL policy must remain valid");

    sqlx::query("DELETE FROM durable_workflows WHERE id = $1")
        .bind(&legacy_wf_id)
        .execute(&h.admin_pool)
        .await
        .expect("cleanup legacy workflow");
}

#[tokio::test]
async fn p0_02_ac01_identity_invitation_and_admin_isolation() {
    let h = setup_harness().await;
    let client = Client::builder().cookie_store(true).build().unwrap();

    // 1. 新用户注册 -> 未验证邮箱禁止登录
    let unique = ulid::Ulid::generate().to_string().to_lowercase();
    let new_email = format!("qa_{unique}@pilot.local");
    let reg = client
        .post(format!("{}/api/v1/auth/register", h.base_url))
        .json(&json!({
            "email": new_email,
            "display_name": "Fresh QA User",
            "password": "StrongPassword123!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::ACCEPTED);

    let login_before_verify = client
        .post(format!("{}/api/v1/auth/login", h.base_url))
        .json(&json!({
            "email": new_email,
            "password": "StrongPassword123!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_before_verify.status(), StatusCode::FORBIDDEN);
    let err_body: Value = login_before_verify.json().await.unwrap();
    assert_eq!(err_body["code"], "EMAIL_NOT_VERIFIED");

    // 2. 从本地测试投递器取验证挑战，校验错误码被拒绝、正确码单次生效
    let verify_msg = h
        .mail
        .messages()
        .into_iter()
        .rev()
        .find(|m| m.to == new_email && m.kind == MailKind::VerifyEmail)
        .expect("verification email captured");

    let bad_verify = client
        .post(format!("{}/api/v1/auth/verify-email", h.base_url))
        .json(&json!({
            "challenge_id": verify_msg.challenge_id,
            "proof": "wrong-proof"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_verify.status(), StatusCode::BAD_REQUEST);

    let ok_verify = client
        .post(format!("{}/api/v1/auth/verify-email", h.base_url))
        .json(&json!({
            "challenge_id": verify_msg.challenge_id,
            "proof": verify_msg.proof
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_verify.status(), StatusCode::OK);

    // 单次消费：重放验证挑战必须失败
    let replay_verify = client
        .post(format!("{}/api/v1/auth/verify-email", h.base_url))
        .json(&json!({
            "challenge_id": verify_msg.challenge_id,
            "proof": verify_msg.proof
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_verify.status(), StatusCode::BAD_REQUEST);

    // 3. AC-01: 已验证但未接受邀请的用户看不到任何租户或项目
    let new_token = login_user(&client, &h.base_url, &new_email, "StrongPassword123!").await;

    let me_resp: Value = client
        .get(format!("{}/api/v1/account/me", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me_resp["data"]["tenants"].as_array().unwrap().len(), 0);

    let proj_list_before_invite = client
        .get(format!("{}/api/v1/tenants/current/projects", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(proj_list_before_invite.status(), StatusCode::NOT_FOUND);

    let runs_before_invite = client
        .get(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(runs_before_invite.status(), StatusCode::NOT_FOUND);

    // 4. 发起显式邀请；邮箱不匹配的 email_only 用户不能冒领，匹配用户接受后才获得显式项目分配
    let maint_client = Client::new();
    let maint_token = login_user(
        &maint_client,
        &h.base_url,
        LocalScenarioIds::EMAIL_MAINTAINER,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;

    let create_inv = maint_client
        .post(format!("{}/api/v1/tenants/current/invitations", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {maint_token}"))
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "email": new_email,
            "tenant_role": "member",
            "project_assignments": [
                { "project_id": LocalScenarioIds::PROJECT_WEB_PILOT, "project_role": "qa" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_inv.status(), StatusCode::CREATED);

    let inv_msg = h
        .mail
        .messages()
        .into_iter()
        .rev()
        .find(|m| m.to == new_email && m.kind == MailKind::TenantInvitation)
        .expect("invitation email captured");

    // 邮箱不匹配的 email_only 尝试接受邀请 -> 拒绝
    let email_only_client = Client::new();
    let email_only_token = login_user(
        &email_only_client,
        &h.base_url,
        LocalScenarioIds::EMAIL_EMAIL_ONLY,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;
    let wrong_accept = email_only_client
        .post(format!("{}/api/v1/account/invitations/accept", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {email_only_token}"))
        .json(&json!({ "invitation_code": inv_msg.proof }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_accept.status(), StatusCode::BAD_REQUEST);

    // 本人接受邀请 -> 成功并仅获得显式分配的 web-pilot 项目
    let ok_accept = client
        .post(format!("{}/api/v1/account/invitations/accept", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .json(&json!({ "invitation_code": inv_msg.proof }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_accept.status(), StatusCode::OK);

    // 单次消费：再次接受同一邀请码失败
    let replay_accept = client
        .post(format!("{}/api/v1/account/invitations/accept", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .json(&json!({ "invitation_code": inv_msg.proof }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_accept.status(), StatusCode::BAD_REQUEST);

    let projects_after: Value = client
        .get(format!("{}/api/v1/tenants/current/projects", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_ids: Vec<&str> = projects_after["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(project_ids, vec![LocalScenarioIds::PROJECT_WEB_PILOT]);

    // 新加入的 QA 只能看到 ci_shared，不能看到 A 或 B 的私有运行
    let visible_runs: Value = client
        .get(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {new_token}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run_ids: Vec<&str> = visible_runs["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["test_run_id"].as_str().unwrap())
        .collect();
    assert_eq!(run_ids, vec![LocalScenarioIds::RUN_CI_SHARED]);

    // 5. AC-01: 仅租户管理员 admin_only 不能自动取得项目列表或读取任何运行/报告/证据
    let admin_client = Client::new();
    let admin_token = login_user(
        &admin_client,
        &h.base_url,
        LocalScenarioIds::EMAIL_ADMIN_ONLY,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;

    let admin_projects: Value = admin_client
        .get(format!("{}/api/v1/tenants/current/projects", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {admin_token}"))
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        admin_projects["data"].as_array().unwrap().len(),
        0,
        "tenant admin without project_members must see zero projects"
    );

    for path in [
        "/api/v1/test/runs".to_string(),
        format!(
            "/api/v1/test/runs/{}/live-matrix",
            LocalScenarioIds::RUN_A_PRIVATE
        ),
        format!(
            "/api/v1/test/runs/{}/report",
            LocalScenarioIds::RUN_A_PRIVATE
        ),
        format!(
            "/api/v1/test/runs/{}/progress-stream",
            LocalScenarioIds::RUN_A_PRIVATE
        ),
        format!(
            "/api/v1/artifacts/{}/content",
            LocalScenarioIds::ARTIFACT_A_PRIVATE
        ),
    ] {
        let res = admin_client
            .get(format!("{}{}", h.base_url, path))
            .header(AUTHORIZATION, format!("Bearer {admin_token}"))
            .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "admin_only must get 404 on {path}"
        );
    }

    // 但 admin_only 可以查看组织审计日志并校验防篡改哈希链
    let audit_resp: Value = admin_client
        .get(format!(
            "{}/api/v1/governance/audit-logs?verify_hash_chain=true",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {admin_token}"))
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(audit_resp["data"]["hash_chain_valid"], true);

    // 6. 刷新令牌轮换与重用检测：重放已替换的刷新 Cookie 立即吊销整个会话族
    let raw_login = Client::new()
        .post(format!("{}/api/v1/auth/login", h.base_url))
        .json(&json!({
            "email": new_email,
            "password": "StrongPassword123!"
        }))
        .send()
        .await
        .unwrap();
    let old_cookie_header = raw_login
        .headers()
        .get("set-cookie")
        .expect("refresh cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let refresh_1 = Client::new()
        .post(format!("{}/api/v1/auth/refresh", h.base_url))
        .header("cookie", &old_cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(refresh_1.status(), StatusCode::OK);
    let refreshed_body: Value = refresh_1.json().await.unwrap();
    let rotated_access_token = refreshed_body["data"]["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    // 重放旧的刷新凭证 -> 401 且吊销整族，连刚刚换出的新 access_token 也立即失效
    let replay_refresh = Client::new()
        .post(format!("{}/api/v1/auth/refresh", h.base_url))
        .header("cookie", &old_cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(replay_refresh.status(), StatusCode::UNAUTHORIZED);

    let after_reuse_me = Client::new()
        .get(format!("{}/api/v1/account/me", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {rotated_access_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(after_reuse_me.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn p0_02_ac02_visibility_exits_overrides_and_revocation_cutoff() {
    let h = setup_harness().await;
    let client = Client::new();

    let token_a = login_user(
        &client,
        &h.base_url,
        LocalScenarioIds::EMAIL_A,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;
    let token_b = login_user(
        &client,
        &h.base_url,
        LocalScenarioIds::EMAIL_B,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;
    let token_sibling = login_user(
        &client,
        &h.base_url,
        LocalScenarioIds::EMAIL_SIBLING_QA,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;
    let token_outside = login_user(
        &client,
        &h.base_url,
        LocalScenarioIds::EMAIL_OUTSIDE_QA,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;
    let token_maint = login_user(
        &client,
        &h.base_url,
        LocalScenarioIds::EMAIL_MAINTAINER,
        LocalScenarioIds::DEV_PASSWORD,
    )
    .await;

    // 1. A 与 B 分别只看到自己的两个可见对象（自身私有 + CI 共享），CI 只看到项目共享运行
    let list_a: Value = client
        .get(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids_a: Vec<&str> = list_a["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["test_run_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids_a,
        vec![
            LocalScenarioIds::RUN_CI_SHARED,
            LocalScenarioIds::RUN_A_PRIVATE
        ]
    );

    let list_b: Value = client
        .get(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_b}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids_b: Vec<&str> = list_b["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["test_run_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids_b,
        vec![
            LocalScenarioIds::RUN_CI_SHARED,
            LocalScenarioIds::RUN_B_PRIVATE
        ]
    );

    // CI API Key 严禁访问用户私有运行
    let list_ci: Value = client
        .get(format!("{}/api/v1/test/runs", h.base_url))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids_ci: Vec<&str> = list_ci["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["test_run_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids_ci, vec![LocalScenarioIds::RUN_CI_SHARED]);

    // 2. A 拿着 B 的运行 ID 与证据 ID 访问全部出口 -> 全部 404 RESOURCE_NOT_FOUND
    for path in [
        format!(
            "/api/v1/test/runs/{}/live-matrix",
            LocalScenarioIds::RUN_B_PRIVATE
        ),
        format!(
            "/api/v1/test/runs/{}/report",
            LocalScenarioIds::RUN_B_PRIVATE
        ),
        format!(
            "/api/v1/test/runs/{}/progress-stream",
            LocalScenarioIds::RUN_B_PRIVATE
        ),
        format!(
            "/api/v1/artifacts/{}/content",
            LocalScenarioIds::ARTIFACT_B_PRIVATE
        ),
    ] {
        let resp = client
            .get(format!("{}{}", h.base_url, path))
            .header(AUTHORIZATION, format!("Bearer {token_a}"))
            .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "user A must not discover B's private resource at {path}"
        );
    }

    // 3. 跨项目 (sibling_qa) 与跨租户 (outside_qa) 均不可发现 web-pilot 任何资源 -> 404
    for (label, tok) in [
        ("sibling_qa", &token_sibling),
        ("outside_qa", &token_outside),
    ] {
        for path in [
            "/api/v1/test/runs".to_string(),
            format!(
                "/api/v1/test/runs/{}/live-matrix",
                LocalScenarioIds::RUN_CI_SHARED
            ),
            format!(
                "/api/v1/test/runs/{}/report",
                LocalScenarioIds::RUN_CI_SHARED
            ),
            format!(
                "/api/v1/artifacts/{}/content",
                LocalScenarioIds::ARTIFACT_CI_SHARED
            ),
        ] {
            let resp = client
                .get(format!("{}{}", h.base_url, path))
                .header(AUTHORIZATION, format!("Bearer {tok}"))
                .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::NOT_FOUND,
                "{label} must get 404 on {path}"
            );
        }
    }

    // 4. 授权证据读取与 Range 断点续传（真实 MinIO 私有桶）
    let full_dl = client
        .get(format!(
            "{}/api/v1/artifacts/{}/content",
            h.base_url,
            LocalScenarioIds::ARTIFACT_A_PRIVATE
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(full_dl.status(), StatusCode::OK);
    assert_eq!(
        full_dl.text().await.unwrap(),
        "PRIVATE_EVIDENCE_PAYLOAD_OWNER_A_0123456789"
    );

    let range_dl = client
        .get(format!(
            "{}/api/v1/artifacts/{}/content",
            h.base_url,
            LocalScenarioIds::ARTIFACT_A_PRIVATE
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(RANGE, "bytes=0-6")
        .send()
        .await
        .unwrap();
    assert_eq!(range_dl.status(), StatusCode::PARTIAL_CONTENT);
    assert!(range_dl.headers().contains_key("content-range"));
    assert_eq!(range_dl.text().await.unwrap(), "PRIVATE");

    let bad_range_dl = client
        .get(format!(
            "{}/api/v1/artifacts/{}/content",
            h.base_url,
            LocalScenarioIds::ARTIFACT_A_PRIVATE
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(RANGE, "bytes=9999-10000")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_range_dl.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // 5. 逐用户显式拒绝覆写（可见但缺少下载权返回 403；缺少证据读取权时报告不泄露证据条目）
    let members_resp = client
        .get(format!(
            "{}/api/v1/projects/{}/members",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .send()
        .await
        .unwrap();
    assert_eq!(members_resp.status(), StatusCode::OK);
    let etag_1 = members_resp
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let deny_dl = client
        .put(format!(
            "{}/api/v1/projects/{}/members/{}/permissions",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            LocalScenarioIds::USER_A
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header(IF_MATCH, &etag_1)
        .json(&json!({
            "overrides": [
                { "permission_key": "test.evidence.download", "effect": "deny", "expires_at": null }
            ],
            "reason": "AC-02 verify explicit deny download"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(deny_dl.status(), StatusCode::OK);
    let etag_2 = deny_dl
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // A 可见报告中的 artifact_id，但下载返回 403 RBAC_PERMISSION_DENIED
    let report_a: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{}/report",
            h.base_url,
            LocalScenarioIds::RUN_A_PRIVATE
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report_a["data"]["evidence"].as_array().unwrap().len(), 1);

    let forbidden_dl = client
        .get(format!(
            "{}/api/v1/artifacts/{}/content",
            h.base_url,
            LocalScenarioIds::ARTIFACT_A_PRIVATE
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_dl.status(), StatusCode::FORBIDDEN);

    // 再拒绝 test.evidence.read -> 报告返回 evidence: []，不泄露数量或 URI
    let deny_read = client
        .put(format!(
            "{}/api/v1/projects/{}/members/{}/permissions",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            LocalScenarioIds::USER_A
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header(IF_MATCH, &etag_2)
        .json(&json!({
            "overrides": [
                { "permission_key": "test.evidence.read", "effect": "deny", "expires_at": null }
            ],
            "reason": "AC-02 verify report hides evidence without test.evidence.read"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(deny_read.status(), StatusCode::OK);
    let etag_3 = deny_read
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let report_a_hidden: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{}/report",
            h.base_url,
            LocalScenarioIds::RUN_A_PRIVATE
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        report_a_hidden["data"]["evidence"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // 清理 A 的覆写
    let clear_a = client
        .put(format!(
            "{}/api/v1/projects/{}/members/{}/permissions",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            LocalScenarioIds::USER_A
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header(IF_MATCH, &etag_3)
        .json(&json!({
            "overrides": [],
            "reason": "restore QA A defaults"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_a.status(), StatusCode::OK);
    let etag_4 = clear_a
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // 6. AC-02 核心：撤销 B 的项目成员资格后，既有 SSE 连接立刻停止交付、旧游标与证据（含 B 原私人证据）全部失效
    // 6a. B 获取绑定当前 authz_revision 的分页游标与快照游标
    let b_page1: Value = client
        .get(format!("{}/api/v1/test/runs?limit=1", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_b}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b_old_page_cursor = b_page1["data"]["next_cursor"]
        .as_str()
        .expect("b page cursor")
        .to_string();

    let b_matrix: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{}/live-matrix",
            h.base_url,
            LocalScenarioIds::RUN_CI_SHARED
        ))
        .header(AUTHORIZATION, format!("Bearer {token_b}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b_old_stream_cursor = b_matrix["data"]["stream_cursor"]
        .as_str()
        .expect("stream cursor")
        .to_string();

    // 6b. B 打开实时 SSE 流（针对共享运行），先收到首帧 progress
    let sse_resp = client
        .get(format!(
            "{}/api/v1/test/runs/{}/progress-stream",
            h.base_url,
            LocalScenarioIds::RUN_CI_SHARED
        ))
        .header(AUTHORIZATION, format!("Bearer {token_b}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    let first_chunk = tokio::time::timeout(Duration::from_secs(3), sse_stream.next())
        .await
        .expect("initial sse timeout")
        .expect("initial sse chunk")
        .expect("initial sse bytes");
    let first_text = String::from_utf8_lossy(&first_chunk);
    assert!(
        first_text.contains("event: progress"),
        "expected initial progress frame, got: {first_text}"
    );

    // 6c. Maintainer 撤销 B 的项目成员资格
    let revoke_b = client
        .delete(format!(
            "{}/api/v1/projects/{}/members/{}",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            LocalScenarioIds::USER_B
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header(IF_MATCH, &etag_4)
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_b.status(), StatusCode::OK);
    let etag_5 = revoke_b
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // 6d. 向该运行推送一条新的进度事件；B 的既有 SSE 流必须已经断开且绝不能收到该事件
    h.state
        .events
        .publish_run_progress(RunStreamFrame {
            tenant_id: LocalScenarioIds::TENANT_PILOT.to_string(),
            project_id: LocalScenarioIds::PROJECT_WEB_PILOT.to_string(),
            run_id: LocalScenarioIds::RUN_CI_SHARED.to_string(),
            cursor: "pv:99:ar:99".to_string(),
            payload: ProgressEventDto {
                run: RunSummaryDto {
                    test_run_id: LocalScenarioIds::RUN_CI_SHARED.to_string(),
                    name: "POST_REVOCATION_SECRET_UPDATE".to_string(),
                    status: RunStatus::Running,
                    visibility_scope: VisibilityScope::Project,
                    deadline_at: None,
                    projection_version: 99,
                    observed_at: chrono::Utc::now(),
                    reason_code: None,
                    cleanup_pending: false,
                    counts: RunCountsDto {
                        total: 2,
                        passed: 2,
                        failed: 0,
                        completed: 2,
                        unknown: 0,
                    },
                    allowed_actions: vec![],
                },
                active_steps: vec![],
            },
        })
        .await;

    let mut received_after_revoke = String::new();
    while let Ok(Some(item)) = tokio::time::timeout(Duration::from_secs(2), sse_stream.next()).await
    {
        if let Ok(bytes) = item {
            received_after_revoke.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(
        !received_after_revoke.contains("POST_REVOCATION_SECRET_UPDATE"),
        "revoked member B must NEVER receive post-revocation stream events; got: {received_after_revoke}"
    );

    // 6e. B 用旧分页游标、旧流游标、以及直接下载共享/原私人证据均必须被拒绝 (404)
    let b_stale_list = client
        .get(format!(
            "{}/api/v1/test/runs?cursor={}",
            h.base_url, b_old_page_cursor
        ))
        .header(AUTHORIZATION, format!("Bearer {token_b}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(b_stale_list.status(), StatusCode::NOT_FOUND);

    let b_reconnect_sse = client
        .get(format!(
            "{}/api/v1/test/runs/{}/progress-stream",
            h.base_url,
            LocalScenarioIds::RUN_CI_SHARED
        ))
        .header(AUTHORIZATION, format!("Bearer {token_b}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Last-Event-ID", &b_old_stream_cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(b_reconnect_sse.status(), StatusCode::NOT_FOUND);

    for art_id in [
        LocalScenarioIds::ARTIFACT_CI_SHARED,
        LocalScenarioIds::ARTIFACT_B_PRIVATE,
    ] {
        let dl = client
            .get(format!(
                "{}/api/v1/artifacts/{}/content",
                h.base_url, art_id
            ))
            .header(AUTHORIZATION, format!("Bearer {token_b}"))
            .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
            .send()
            .await
            .unwrap();
        assert_eq!(
            dl.status(),
            StatusCode::NOT_FOUND,
            "revoked member B must not download artifact {art_id}"
        );
    }

    // 7. 恢复 B 的成员资格，保持本地开发环境种子整洁可重复运行
    let restore_b = client
        .put(format!(
            "{}/api/v1/projects/{}/members/{}",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            LocalScenarioIds::USER_B
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header(IF_MATCH, &etag_5)
        .json(&json!({ "project_role": "qa" }))
        .send()
        .await
        .unwrap();
    assert_eq!(restore_b.status(), StatusCode::OK);

    // 恢复后，A 仍持有旧游标（authz_revision 已变）-> 必须返回 409 CURSOR_STALE 提示清空重拉
    let a_page1: Value = client
        .get(format!("{}/api/v1/test/runs?limit=1", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let a_cursor = a_page1["data"]["next_cursor"].as_str().unwrap().to_string();

    // 触发一次权限修订递增（给 B 添加再清除一条无害覆写或读取 ETag）
    let etag_6 = restore_b
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let bump = client
        .put(format!(
            "{}/api/v1/projects/{}/members/{}/permissions",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            LocalScenarioIds::USER_B
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header(IF_MATCH, &etag_6)
        .json(&json!({ "overrides": [], "reason": "verify cursor authz_revision binding" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bump.status(), StatusCode::OK);

    let a_stale_cursor_resp = client
        .get(format!(
            "{}/api/v1/test/runs?cursor={}",
            h.base_url, a_cursor
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(a_stale_cursor_resp.status(), StatusCode::CONFLICT);
    let stale_body: Value = a_stale_cursor_resp.json().await.unwrap();
    assert_eq!(stale_body["code"], "CURSOR_STALE");
}
