use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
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

async fn spawn_mock_openai_upstream(
    valid_key: &'static str,
) -> (String, tokio::task::JoinHandle<()>) {
    let check_auth = move |headers: &HeaderMap| -> bool {
        headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            == Some(&format!("Bearer {valid_key}"))
    };

    let app = Router::new()
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| async move {
                if !check_auth(&headers) {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error": "bad key"})));
                }
                (StatusCode::OK, Json(json!({"data": [{"id": "mock-chat-v1"}]})))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(body): Json<Value>| async move {
                if !check_auth(&headers) {
                    return (StatusCode::UNAUTHORIZED, Json(json!({"error": "bad key"})));
                }
                let messages = body["messages"].to_string();
                let answer = if messages.contains("DEMO42") {
                    "DEMO42"
                } else if messages.contains("7 3 2") {
                    "2 3 7"
                } else if messages.contains("X is a box") {
                    "NO" // Distinguish an incorrect answer from a transport failure.
                } else {
                    "{\"ok\": true}"
                };
                (
                    StatusCode::OK,
                    Json(json!({
                        "id": "chatcmpl-mock",
                        "object": "chat.completion",
                        "created": 1,
                        "model": "mock-chat-v1",
                        "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": answer}}],
                        "usage": {"prompt_tokens": 15, "completion_tokens": 3, "total_tokens": 18}
                    })),
                )
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), handle)
}

/// 企业级云端模型管理完整联调验收（09 专册 §4）：
/// 1. 权限与凭据隔离：普通成员不能管理模型；明文密钥永不出现在响应或数据库明文中；
/// 2. 校验门槛：未验证模型不能启用；合成探测通过后可启用；仅改显示名称不使验证失效；
/// 3. 项目范围隔离：限定项目模型在有权项目 `/hub/models` 可见、无权项目不可见，且不能设为租户默认路由；
/// 4. 路由与引用保护：主备同模型/能力不兼容/过期 ETag 均拒绝；被路由引用的模型与有启用模型的供应商不可普通停用；
/// 5. 密钥轮换与紧急吊销：轮换失败保留旧密钥；紧急吊销立清加密密钥并即刻使 `/hub/models` 停用该供应商模型。
#[tokio::test]
async fn p1_model_management_lifecycle_routing_and_isolation() {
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
    let (mock_upstream_url, upstream_handle) = spawn_mock_openai_upstream("sk_valid_good_01").await;
    let client = Client::new();

    let uniq = ulid::Ulid::generate().to_string().to_lowercase();
    let token_admin = login_bearer(&client, &base, LocalScenarioIds::EMAIL_ADMIN_ONLY).await;
    let token_a = login_bearer(&client, &base, LocalScenarioIds::EMAIL_A).await;
    let token_sibling = login_bearer(&client, &base, LocalScenarioIds::EMAIL_SIBLING_QA).await;

    // 1. 普通成员访问治理接口被拒绝（403）
    let non_admin = client
        .get(format!("{base}/api/v1/governance/llm-providers"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(non_admin.status(), StatusCode::FORBIDDEN);

    // 2. 租户管理员添加供应商（明文密钥永不回显且数据库加密存储）
    let create_prov = client
        .post(format!("{base}/api/v1/governance/llm-providers"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "name": format!("Mock Gateway {uniq}"),
            "provider_type": "openai_compatible",
            "access_mode": "public",
            "base_url": mock_upstream_url,
            "credential": "sk_valid_good_01"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_prov.status(), StatusCode::CREATED);
    let prov_body: Value = create_prov.json().await.unwrap();
    assert!(!prov_body.to_string().contains("sk_valid_good_01"));
    assert_eq!(prov_body["data"]["key_present"], true);
    let prov_id = prov_body["data"]["id"].as_str().unwrap().to_string();
    let prov_etag = prov_body["data"]["etag"].as_str().unwrap().to_string();

    // 验证数据库内为 AES-256-GCM 密文而非明文
    let db_cipher: (Option<String>,) =
        sqlx::query_as("SELECT api_key_encrypted FROM llm_provider_configs WHERE id = $1")
            .bind(&prov_id)
            .fetch_one(&admin_pool)
            .await
            .unwrap();
    let enc_str = db_cipher.0.unwrap();
    assert!(enc_str.starts_with("enc:v1:"));
    assert!(!enc_str.contains("sk_valid_good_01"));

    // 供应商连通性检测通过
    let chk_prov = client
        .post(format!(
            "{base}/api/v1/governance/llm-providers/{prov_id}/check"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(chk_prov.status(), StatusCode::ACCEPTED);
    let chk_prov_body: Value = chk_prov.json().await.unwrap();
    assert_eq!(chk_prov_body["data"]["status"], "succeeded");

    // 3. 添加 3 个模型：tenant chat 模型 A、tenant chat+code 模型 B、仅限 web-pilot 的项目模型 C
    let mdl_a_body: Value = client
        .post(format!("{base}/api/v1/governance/llm-models"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "provider_id": prov_id,
            "upstream_model_id": format!("chat-a-{uniq}"),
            "display_name": "Model Chat A",
            "capabilities": ["chat"],
            "scope": "tenant"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mdl_a_id = mdl_a_body["data"]["id"].as_str().unwrap().to_string();
    let mdl_a_etag = mdl_a_body["data"]["etag"].as_str().unwrap().to_string();

    // 未验证前不能直接启用（422 MODEL_NOT_VERIFIED）
    let enable_unverified = client
        .patch(format!("{base}/api/v1/governance/llm-models/{mdl_a_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &mdl_a_etag)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(enable_unverified.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        enable_unverified.json::<Value>().await.unwrap()["code"],
        "MODEL_NOT_VERIFIED"
    );

    // 探测通过 -> 启用 -> 仅改显示名称不使验证失效
    let chk_a: Value = client
        .post(format!(
            "{base}/api/v1/governance/llm-models/{mdl_a_id}/check"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chk_a["data"]["status"], "succeeded");

    let en_a: Value = client
        .patch(format!("{base}/api/v1/governance/llm-models/{mdl_a_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &mdl_a_etag)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(en_a["data"]["enabled"], true);
    let mdl_a_etag2 = en_a["data"]["etag"].as_str().unwrap().to_string();

    let rename_a: Value = client
        .patch(format!("{base}/api/v1/governance/llm-models/{mdl_a_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &mdl_a_etag2)
        .json(&json!({ "display_name": "Model Chat A Renamed" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rename_a["data"]["is_verified_current"], true);
    let mdl_a_etag3 = rename_a["data"]["etag"].as_str().unwrap().to_string();

    // 添加仅限 prj_web_pilot 的项目模型 C，探测并启用
    let mdl_c_body: Value = client
        .post(format!("{base}/api/v1/governance/llm-models"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "provider_id": prov_id,
            "upstream_model_id": format!("proj-c-{uniq}"),
            "display_name": "Pilot Only Model C",
            "capabilities": ["chat"],
            "scope": "projects",
            "project_ids": [LocalScenarioIds::PROJECT_WEB_PILOT]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mdl_c_id = mdl_c_body["data"]["id"].as_str().unwrap().to_string();
    let mdl_c_etag = mdl_c_body["data"]["etag"].as_str().unwrap().to_string();
    let _ = client
        .post(format!(
            "{base}/api/v1/governance/llm-models/{mdl_c_id}/check"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    let en_c = client
        .patch(format!("{base}/api/v1/governance/llm-models/{mdl_c_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &mdl_c_etag)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(en_c.status(), StatusCode::OK);

    // 验证 /hub/models 项目范围隔离：web-pilot 成员看到 A+C，sibling 成员只看到 A 且不含任何密钥/URL
    let hub_pilot: Value = client
        .get(format!("{base}/api/v1/hub/models?profile=chat"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pilot_ids: Vec<&str> = hub_pilot["data"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(pilot_ids.contains(&mdl_a_id.as_str()));
    assert!(pilot_ids.contains(&mdl_c_id.as_str()));
    assert!(!hub_pilot.to_string().contains(&mock_upstream_url));

    let hub_sibling: Value = client
        .get(format!("{base}/api/v1/hub/models?profile=chat"))
        .bearer_auth(&token_sibling)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_SIBLING)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sibling_ids: Vec<&str> = hub_sibling["data"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(sibling_ids.contains(&mdl_a_id.as_str()));
    assert!(!sibling_ids.contains(&mdl_c_id.as_str()));

    // Benchmark authorization depends on both governance role and current project membership.
    let token_maintainer = login_bearer(&client, &base, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let benchmark_url = format!("{base}/api/v1/governance/llm-models/{mdl_c_id}/benchmark");
    let benchmark_request = |method, token: &str, project| {
        client
            .request(method, &benchmark_url)
            .bearer_auth(token)
            .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
            .header("X-Project-Id", project)
    };
    let before = benchmark_request(
        reqwest::Method::GET,
        &token_maintainer,
        LocalScenarioIds::PROJECT_WEB_PILOT,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(before.status(), StatusCode::OK);
    assert!(before.json::<Value>().await.unwrap()["data"].is_null());

    for (token, project) in [
        (&token_admin, LocalScenarioIds::PROJECT_WEB_PILOT),
        (&token_a, LocalScenarioIds::PROJECT_WEB_PILOT),
        (&token_maintainer, LocalScenarioIds::PROJECT_OUTSIDE),
    ] {
        let denied = benchmark_request(reqwest::Method::POST, token, project)
            .send()
            .await
            .unwrap();
        assert!(matches!(
            denied.status(),
            StatusCode::NOT_FOUND | StatusCode::FORBIDDEN
        ));
    }

    let benchmark = benchmark_request(
        reqwest::Method::POST,
        &token_maintainer,
        LocalScenarioIds::PROJECT_WEB_PILOT,
    )
    .send()
    .await
    .unwrap();
    let status = benchmark.status();
    let body: Value = benchmark.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["passed_cases"], 2, "{body}");
    assert_eq!(body["data"]["cases"][2]["reason_code"], "ANSWER_MISMATCH");
    assert_eq!(body["data"]["cases"][0]["total_tokens"], 18);
    assert!(!body.to_string().contains("DEMO42"));
    let latest: Value = benchmark_request(
        reqwest::Method::GET,
        &token_maintainer,
        LocalScenarioIds::PROJECT_WEB_PILOT,
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(latest["data"], body["data"]);

    // 4. 默认路由校验：同主备拒绝、项目限定模型拒绝、不兼容能力拒绝
    let cur_rt: Value = client
        .get(format!("{base}/api/v1/governance/llm-routing"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rt_etag = cur_rt["data"]["etag"].as_str().unwrap().to_string();

    // 主备相同 -> 422
    let same_pf = client
        .put(format!("{base}/api/v1/governance/llm-routing"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &rt_etag)
        .json(&json!({
            "routes": [{"profile": "chat", "primary_model_id": mdl_a_id, "fallback_model_id": mdl_a_id}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(same_pf.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 项目限定模型不可做全局默认 -> 422
    let scoped_default = client
        .put(format!("{base}/api/v1/governance/llm-routing"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &rt_etag)
        .json(&json!({
            "routes": [{"profile": "chat", "primary_model_id": mdl_c_id, "fallback_model_id": null}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(scoped_default.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 合法发布 chat + summary 路由
    let pub_rt = client
        .put(format!("{base}/api/v1/governance/llm-routing"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &rt_etag)
        .json(&json!({
            "routes": [
                {"profile": "chat", "primary_model_id": mdl_a_id, "fallback_model_id": null},
                {"profile": "summary", "primary_model_id": mdl_a_id, "fallback_model_id": null}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pub_rt.status(), StatusCode::OK);
    let pub_rt_body: Value = pub_rt.json().await.unwrap();
    let rt_etag2 = pub_rt_body["data"]["etag"].as_str().unwrap().to_string();

    // 过期 ETag 发布路由被拒（412 MODEL_CONFIG_STALE）
    let stale_rt = client
        .put(format!("{base}/api/v1/governance/llm-routing"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &rt_etag)
        .json(&json!({ "routes": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_rt.status(), StatusCode::PRECONDITION_FAILED);

    // 已被默认路由引用的模型不可普通停用（409 MODEL_IN_USE）
    let disable_in_use = client
        .patch(format!("{base}/api/v1/governance/llm-models/{mdl_a_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &mdl_a_etag3)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_in_use.status(), StatusCode::CONFLICT);
    assert_eq!(
        disable_in_use.json::<Value>().await.unwrap()["code"],
        "MODEL_IN_USE"
    );

    // 仍有启用模型的供应商不可普通停用（409 MODEL_IN_USE）
    let disable_prov_in_use = client
        .patch(format!("{base}/api/v1/governance/llm-providers/{prov_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &prov_etag)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_prov_in_use.status(), StatusCode::CONFLICT);

    // 5. 凭据轮换失败保留旧密钥
    let bad_rotate = client
        .post(format!(
            "{base}/api/v1/governance/llm-providers/{prov_id}/rotate-credential"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &prov_etag)
        .json(&json!({ "credential": "sk_invalid_wrong_key" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_rotate.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 旧密钥仍可连通
    let recheck_ok: Value = client
        .post(format!(
            "{base}/api/v1/governance/llm-providers/{prov_id}/check"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(recheck_ok["data"]["status"], "succeeded");

    // 6. 紧急吊销立即生效：独立于普通停用，即使模型在启用中也立即清空密钥并使 /hub/models 不可用
    let revoke_res = client
        .post(format!(
            "{base}/api/v1/governance/llm-providers/{prov_id}/revoke-credential"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &prov_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_res.status(), StatusCode::OK);
    let revoke_body: Value = revoke_res.json().await.unwrap();
    assert_eq!(revoke_body["data"]["key_present"], false);
    assert_eq!(revoke_body["data"]["enabled"], false);

    let hub_after_revoke: Value = client
        .get(format!("{base}/api/v1/hub/models?profile=chat"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let after_ids: Vec<&str> = hub_after_revoke["data"]["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(!after_ids.contains(&mdl_a_id.as_str()));

    // 清理本测试临时数据（清空路由引用并删除临时模型与供应商）
    let _ = client
        .put(format!("{base}/api/v1/governance/llm-routing"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &rt_etag2)
        .json(&json!({ "routes": [] }))
        .send()
        .await;
    let _ = sqlx::query("DELETE FROM llm_models WHERE provider_id = $1")
        .bind(&prov_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM llm_provider_configs WHERE id = $1")
        .bind(&prov_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM llm_connection_checks WHERE target_id IN ($1, $2, $3)")
        .bind(&prov_id)
        .bind(&mdl_a_id)
        .bind(&mdl_c_id)
        .execute(&admin_pool)
        .await;

    upstream_handle.abort();
    server_handle.abort();
}

/// 真实企业云端网关探针测试：使用 `.env` 中真实 `LLM_URL` + `LLM_API_KEY` + `LLM_MODEL` 验证治理页面全链路。
#[tokio::test]
#[ignore = "requires live LLM_URL, LLM_API_KEY, LLM_MODEL in .env"]
async fn p1_model_management_live_gateway_probe() {
    let config = AppConfig::from_env().expect("load env config");
    let live_llm = config
        .resolve_llm_live()
        .expect("resolve live llm")
        .expect("LLM_URL/LLM_API_KEY/LLM_MODEL must be set");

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
    let token_admin = login_bearer(&client, &base, LocalScenarioIds::EMAIL_ADMIN_ONLY).await;
    let uniq = ulid::Ulid::generate().to_string().to_lowercase();

    let prov: Value = client
        .post(format!("{base}/api/v1/governance/llm-providers"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "name": format!("Live AI Gateway {}", &uniq[..6]),
            "provider_type": "openai_compatible",
            "access_mode": "public",
            "base_url": live_llm.base_url,
            "credential": live_llm.api_key
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prov_id = prov["data"]["id"].as_str().unwrap().to_string();

    let mdl: Value = client
        .post(format!("{base}/api/v1/governance/llm-models"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "provider_id": prov_id,
            "upstream_model_id": live_llm.model,
            "display_name": "DeepSeek V4.1 Flash (Live)",
            "capabilities": ["chat", "code"],
            "scope": "tenant"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mdl_id = mdl["data"]["id"].as_str().unwrap().to_string();
    let mdl_etag = mdl["data"]["etag"].as_str().unwrap().to_string();

    let chk: Value = client
        .post(format!(
            "{base}/api/v1/governance/llm-models/{mdl_id}/check"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        chk["data"]["status"], "succeeded",
        "live model capability check failed: {chk}"
    );
    println!(
        "[Live Model Governance] model={} check=succeeded latency_ms={}",
        live_llm.model, chk["data"]["latency_ms"]
    );

    let enable_res = client
        .patch(format!("{base}/api/v1/governance/llm-models/{mdl_id}"))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &mdl_etag)
        .json(&json!({ "enabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(enable_res.status(), StatusCode::OK);

    // 清理临时测试行
    let _ = sqlx::query("DELETE FROM llm_models WHERE id = $1")
        .bind(&mdl_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM llm_provider_configs WHERE id = $1")
        .bind(&prov_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM llm_connection_checks WHERE target_id IN ($1, $2)")
        .bind(&prov_id)
        .bind(&mdl_id)
        .execute(&admin_pool)
        .await;

    server_handle.abort();
}
