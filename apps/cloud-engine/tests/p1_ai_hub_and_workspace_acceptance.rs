use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::StatusCode;
use cloud_engine::config::{AppConfig, ConnectorMode};
use cloud_engine::infra::clock::SystemClock;
use cloud_engine::infra::db::{connect_pool, run_migrations, verify_non_privileged_app_role};
use cloud_engine::infra::events::EventBus;
use cloud_engine::infra::mail::InMemoryMailDelivery;
use cloud_engine::infra::seed::{run_idempotent_dev_seed, LocalScenarioIds};
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::{build_api_router, AppState};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;

async fn login_bearer(client: &Client, base: &str, email: &str) -> String {
    let res = client
        .post(format!("{base}/api/v1/auth/login"))
        .json(&json!({
            "email": email,
            "password": LocalScenarioIds::DEV_PASSWORD,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value = res.json().await.unwrap();
    body["data"]["access_token"].as_str().unwrap().to_string()
}

/// AI 能力中心（Agent + SKILL + MCP 加密凭据与工具权限矩阵 + Dry-Run 试跑）及工作台概览/待办隐私裁剪验收。
#[tokio::test]
async fn p1_ai_hub_crud_dry_run_and_authorized_overview_inbox() {
    let mut config = AppConfig::from_env().expect("load config");
    config.feishu_connector_mode = ConnectorMode::Stub;
    config.llm_connector_mode = ConnectorMode::Stub;

    let admin_pool = connect_pool(&config.database_admin_url, 4).await.unwrap();
    run_migrations(&admin_pool).await.unwrap();
    let app_pool = connect_pool(&config.database_url, 8).await.unwrap();
    verify_non_privileged_app_role(&app_pool).await.unwrap();
    let storage = ObjectStorage::from_config(&config);
    storage.ensure_private_bucket().await.unwrap();
    run_idempotent_dev_seed(&admin_pool, &storage)
        .await
        .unwrap();

    let events = EventBus::connect(&config.redis_url).await;
    let mail = Arc::new(InMemoryMailDelivery::new());
    let state = AppState::new_with_clock(
        config,
        app_pool,
        storage,
        events,
        mail,
        Arc::new(SystemClock),
    );
    let router = build_api_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base = format!("http://{addr}");
    let client = Client::new();

    let uniq = ulid::Ulid::generate().to_string().to_lowercase();
    let token_a = login_bearer(&client, &base, LocalScenarioIds::EMAIL_A).await;
    let token_b = login_bearer(&client, &base, LocalScenarioIds::EMAIL_B).await;

    // 1. 用户 A 创建私有 SKILL 与 MCP（凭据只写不读）及自定义 Agent
    let sk: Value = client
        .post(format!("{base}/api/v1/hub/skills"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "name": format!("skill_pay_sop_{uniq}"),
            "category": "ops",
            "description": "支付 502 排障规范",
            "content_md": "# 支付排障\n1. 只读查日志\n2. 不得直接变更生产",
            "visibility_scope": "private",
            "required_mcps": []
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sk_id = sk["data"]["id"].as_str().unwrap().to_string();

    let mcp: Value = client
        .post(format!("{base}/api/v1/hub/mcp-servers"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "name": format!("mcp_k8s_{uniq}"),
            "transport": "streamable_http",
            "endpoint_url": "https://mcp.internal.local/k8s",
            "visibility_scope": "private",
            "credential": "mcp_secret_never_returned",
            "tool_policies": {
                "get_pods": "read_only",
                "rollout_restart": "critical_four_eyes"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!mcp.to_string().contains("mcp_secret_never_returned"));
    assert_eq!(mcp["data"]["credential_present"], true);
    let mcp_id = mcp["data"]["id"].as_str().unwrap().to_string();

    let agt: Value = client
        .post(format!("{base}/api/v1/hub/agents"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "name": format!("A 私有排障 Agent {uniq}"),
            "category": "ops",
            "description": "排障预演",
            "system_prompt": "你是资深只读 SRE 助手。",
            "visibility_scope": "private",
            "model_mode": "default",
            "bound_skill_ids": [sk_id],
            "bound_mcp_ids": [mcp_id]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agt_id = agt["data"]["id"].as_str().unwrap().to_string();

    // 2. 用户 B 不可见用户 A 的私有 Agent / SKILL / MCP
    let b_agents: Value = client
        .get(format!("{base}/api/v1/hub/agents"))
        .bearer_auth(&token_b)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!b_agents.to_string().contains(&agt_id));

    // 3. 用户 A 触发 Agent Studio 在线试跑：确认 Dry-Run 拦截 critical_four_eyes 工具且匹配到 SKILL
    let dbg: Value = client
        .post(format!("{base}/api/v1/hub/agents/{agt_id}/debug-run"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "message": "检查支付服务 502 错误" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dbg["data"]["dry_run_only"], true);
    assert_eq!(dbg["data"]["matched_skills"].as_array().unwrap().len(), 1);
    let policies = dbg["data"]["tool_policy_preview"].as_array().unwrap();
    assert!(policies
        .iter()
        .any(|p| p["tool_name"] == "rollout_restart" && p["policy"] == "critical_four_eyes"));

    // 4. 概览与我的待办隐私隔离：为 A 私有运行建待办，B 的概览与待办中均不可见
    let intv: Value = client
        .post(format!(
            "{base}/api/v1/runs/{}/interventions",
            LocalScenarioIds::RUN_A_PRIVATE
        ))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "occurrence_key": format!("inbox_occ_{uniq}"),
            "reason_code": "WAIT_HUMAN_CONFIRM",
            "prompt_summary": "A 私有运行阻塞确认",
            "allowed_choices": [{"choice_id": "resume", "label": "继续"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let intv_id = intv["data"]["id"].as_str().unwrap().to_string();

    let inbox_a: Value = client
        .get(format!("{base}/api/v1/inbox"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(inbox_a["data"]["interventions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["id"] == intv_id));

    let inbox_b: Value = client
        .get(format!("{base}/api/v1/inbox"))
        .bearer_auth(&token_b)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!inbox_b.to_string().contains(&intv_id));

    let ov_a: Value = client
        .get(format!(
            "{base}/api/v1/projects/{}/overview",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .bearer_auth(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ov_a["data"]["enabled_agents"].as_i64().unwrap() >= 1);
    assert!(ov_a["data"]["open_interventions"].as_i64().unwrap() >= 1);

    let ov_b: Value = client
        .get(format!(
            "{base}/api/v1/projects/{}/overview",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .bearer_auth(&token_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ov_b["data"]["open_interventions"].as_i64().unwrap(), 0);

    // 清理临时数据
    let _ = sqlx::query("DELETE FROM run_interventions WHERE id = $1")
        .bind(&intv_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(&agt_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM skills WHERE id = $1")
        .bind(&sk_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM mcp_servers WHERE id = $1")
        .bind(&mcp_id)
        .execute(&admin_pool)
        .await;

    server_handle.abort();
}

/// 真实云端模型（deepseek-v4.1-flash）Agent Studio 在线试跑验收。
#[tokio::test]
#[ignore = "requires live LLM_URL, LLM_API_KEY, LLM_MODEL in .env"]
async fn p1_ai_hub_agent_live_llm_debug_run() {
    let config = AppConfig::from_env().expect("load env config");
    assert!(config.resolve_llm_live().unwrap().is_some());

    let admin_pool = connect_pool(&config.database_admin_url, 4).await.unwrap();
    run_migrations(&admin_pool).await.unwrap();
    let app_pool = connect_pool(&config.database_url, 8).await.unwrap();
    let storage = ObjectStorage::from_config(&config);
    storage.ensure_private_bucket().await.unwrap();
    run_idempotent_dev_seed(&admin_pool, &storage)
        .await
        .unwrap();

    let events = EventBus::connect(&config.redis_url).await;
    let mail = Arc::new(InMemoryMailDelivery::new());
    let state = AppState::new_with_clock(
        config,
        app_pool,
        storage,
        events,
        mail,
        Arc::new(SystemClock),
    );
    let router = build_api_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base = format!("http://{addr}");
    let client = Client::new();

    let token_m = login_bearer(&client, &base, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let uniq = ulid::Ulid::generate().to_string().to_lowercase();

    let agt: Value = client
        .post(format!("{base}/api/v1/hub/agents"))
        .bearer_auth(&token_m)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "name": format!("Live Studio Agent {}", &uniq[..6]),
            "category": "ops",
            "description": "真实云端模型试跑验证",
            "system_prompt": "你是 AI Workbench 排障专家，请用一句简短中文总结排查 502 的第一步。",
            "visibility_scope": "private",
            "model_mode": "default"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agt_id = agt["data"]["id"].as_str().unwrap().to_string();

    let dbg: Value = client
        .post(format!("{base}/api/v1/hub/agents/{agt_id}/debug-run"))
        .bearer_auth(&token_m)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "message": "收银台接口返回 502，第一步查什么？" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dbg["data"]["live_model_invoked"], true);
    assert_eq!(dbg["data"]["dry_run_only"], true);
    assert!(!dbg["data"]["response_text"].as_str().unwrap().is_empty());
    println!(
        "[Live Agent Studio Debug] model={} latency_ms={} preview={:?}",
        dbg["data"]["model_used"],
        dbg["data"]["latency_ms"],
        dbg["data"]["response_text"]
            .as_str()
            .unwrap()
            .chars()
            .take(80)
            .collect::<String>()
    );

    let _ = sqlx::query("DELETE FROM agents WHERE id = $1")
        .bind(&agt_id)
        .execute(&admin_pool)
        .await;
    server_handle.abort();
}
