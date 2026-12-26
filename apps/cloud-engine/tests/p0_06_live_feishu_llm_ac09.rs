use std::net::SocketAddr;
use std::sync::Arc;

use axum::http::{HeaderValue, StatusCode};
use axum::routing::get;
use axum::Router;
use chrono::Duration;
use cloud_engine::config::{AppConfig, ConnectorMode};
use cloud_engine::infra::clock::SystemClock;
use cloud_engine::infra::db::{connect_pool, run_migrations, verify_non_privileged_app_role};
use cloud_engine::infra::events::EventBus;
use cloud_engine::infra::mail::InMemoryMailDelivery;
use cloud_engine::infra::seed::{run_idempotent_dev_seed, LocalScenarioIds};
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::modules::requirements::connectors::{BaseRecordFields, FeishuBaseClient};
use cloud_engine::modules::requirements::feishu_live::{FeishuAuthClient, LiveFeishuBaseClient};
use cloud_engine::modules::requirements::llm_live::LiveCloudDraftAgent;
use cloud_engine::modules::test_runs::executor::PlaywrightWebExecutor;
use cloud_engine::{build_api_router, AppState};
use reqwest::Client;
use serde_json::{json, Value};
use tokio::net::TcpListener;

const LIVE_DOCX_TOKEN: &str = "WSbvdo6zcobQ2Ex7I6jcK1WhnXf";

async fn spawn_test_target_web_app(
    env_version: &'static str,
    artifact_digest: &'static str,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().route(
        "/",
        get(move || async move {
            let mut resp = axum::response::Response::new(axum::body::Body::from(
                "<!doctype html><html><head><title>Workbench Pilot</title></head><body><h1>Pilot</h1><p>healthy</p></body></html>",
            ));
            resp.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            resp.headers_mut().insert(
                "x-workbench-env-version",
                HeaderValue::from_static(env_version),
            );
            resp.headers_mut().insert(
                "x-workbench-artifact-digest",
                HeaderValue::from_static(artifact_digest),
            );
            resp
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/"), handle)
}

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

/// AC-09 真实飞书 Docx/Base + 真实云端模型（deepseek-v4.1-flash）+ 真实 Playwright 端到端联调验收。
/// 需在本地 `.env` 或环境变量配置真实 `FEISHU_APP_ID/SECRET`、`FEISHU_PILOT_BASE_*`、`LLM_*`。
/// 默认 `#[ignore]` 以保证离线 `p0-smoke.sh` 不依赖外网凭据。
#[tokio::test]
#[ignore = "requires live Feishu and Cloud LLM credentials"]
async fn p0_06_live_feishu_docx_base_llm_and_gate_ac09() {
    let mut config = AppConfig::from_env().expect("load env config");
    config.feishu_connector_mode = ConnectorMode::Live;
    config.llm_connector_mode = ConnectorMode::Live;

    let feishu_live_cfg = config
        .resolve_feishu_live()
        .expect("resolve live feishu config")
        .expect("FEISHU_APP_ID and FEISHU_APP_SECRET must be set");
    let llm_live_cfg = config
        .resolve_llm_live()
        .expect("resolve live llm config")
        .expect("LLM_URL, LLM_API_KEY, LLM_MODEL must be set");
    let base_app_token = config
        .feishu_pilot_base_app_token
        .clone()
        .expect("FEISHU_PILOT_BASE_APP_TOKEN must be set");
    let base_table_id = config
        .feishu_pilot_base_table_id
        .clone()
        .expect("FEISHU_PILOT_BASE_TABLE_ID must be set");

    // 1. 探测真实飞书连接与真实云端模型连接（合成探针，无密钥泄露）
    let feishu_auth = FeishuAuthClient::new(&feishu_live_cfg).expect("feishu auth client");
    let feishu_probe = feishu_auth.probe_connection().await;
    assert!(
        feishu_probe.ok,
        "real feishu probe failed: {}",
        feishu_probe.detail
    );

    let llm_agent = LiveCloudDraftAgent::new(&llm_live_cfg).expect("live llm client");
    let llm_probe = llm_agent.probe_connection().await;
    assert!(llm_probe.ok, "real llm probe failed: {}", llm_probe.detail);
    println!(
        "[AC-09 Live Probe] feishu_bot={:?} llm_configured={} llm_response={:?}",
        feishu_probe.bot_name, llm_probe.configured_model, llm_probe.response_model
    );

    // 2. 初始化真实 PG16 + Redis + MinIO 与 live AppState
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
        config.clone(),
        app_pool,
        storage,
        events,
        mail,
        Arc::new(SystemClock),
    );
    assert_eq!(state.feishu_connector_mode, "live");
    assert_eq!(state.llm_connector_mode, "live");

    let router = build_api_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = format!("http://{addr}");
    let client = Client::builder().build().unwrap();

    let maint_token = login_bearer(&client, &base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let unique_tag = ulid::Ulid::generate().to_string();

    // 3. 验证 live 模式绝不静默降级回 stub：无效 Docx Token 必须返回 503 并记 retryable
    let bad_doc = format!("doc_nonexistent_{unique_tag}");
    let bad_res = client
        .post(format!("{base_url}/api/v1/prd/import-feishu"))
        .bearer_auth(&maint_token)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "doc_token": bad_doc,
            "revision": "rev-1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad_res.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "live mode MUST return 503 on invalid real Feishu doc instead of falling back to stub"
    );

    // 4. 真实飞书 Docx 读取 + 真实云端模型（deepseek-v4.1-flash）生成草稿用例
    let rev_label = format!("rev-live-{}", &unique_tag[..8]);
    let import_res = client
        .post(format!("{base_url}/api/v1/prd/import-feishu"))
        .bearer_auth(&maint_token)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "doc_token": LIVE_DOCX_TOKEN,
            "revision": rev_label
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(import_res.status(), StatusCode::OK);
    let import_body: Value = import_res.json().await.unwrap();
    let prd_id = import_body["data"]["prd_document_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(import_body["data"]["deduplicated"], false);
    let drafts = import_body["data"]["draft_cases"].as_array().unwrap();
    assert!(
        drafts.len() >= 2,
        "expected real cloud LLM to draft >= 2 cases, got {}",
        drafts.len()
    );
    for d in drafts {
        assert_eq!(
            d["review_status"], "draft",
            "cloud LLM output must stay in draft state until human review"
        );
        assert!(d["base_record_id"].is_null());
    }
    let draft_case_ids: Vec<String> = drafts
        .iter()
        .map(|d| d["test_case_id"].as_str().unwrap().to_string())
        .collect();
    println!(
        "[AC-09 Live Import] prd_id={} real_llm_draft_count={} sample_title={:?}",
        prd_id,
        draft_case_ids.len(),
        drafts[0]["title"].as_str()
    );

    // 重放同文档同修订：入站去重不重复建用例、不重调 LLM
    let replay_res = client
        .post(format!("{base_url}/api/v1/prd/import-feishu"))
        .bearer_auth(&maint_token)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "doc_token": LIVE_DOCX_TOKEN,
            "revision": rev_label
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_res.status(), StatusCode::OK);
    let replay_body: Value = replay_res.json().await.unwrap();
    assert_eq!(replay_body["data"]["deduplicated"], true);
    assert_eq!(replay_body["data"]["prd_document_id"], prd_id);

    // 5. 人工审阅确认基线并写入真实飞书 Base，验证稳定 record_id 与按 operation_key 先查后写防重
    let selected_for_base = draft_case_ids.iter().take(2).cloned().collect::<Vec<_>>();
    let baseline_no = format!("BL-LIVE-{}", &unique_tag[..8]);
    let approve_res = client
        .post(format!(
            "{base_url}/api/v1/projects/{}/requirement-baselines",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .bearer_auth(&maint_token)
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": baseline_no,
            "case_ids": selected_for_base,
            "base_app_token": base_app_token,
            "base_table_id": base_table_id
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_res.status(), StatusCode::CREATED);
    let approve_body: Value = approve_res.json().await.unwrap();
    let baseline_id = approve_body["data"]["baseline_id"]
        .as_str()
        .unwrap()
        .to_string();
    let sync_results = approve_body["data"]["sync_results"].as_array().unwrap();
    assert_eq!(sync_results.len(), 2);

    let live_base = LiveFeishuBaseClient::new(feishu_auth);
    for item in sync_results {
        assert_eq!(item["state"], "succeeded");
        let rec_id = item["base_record_id"]
            .as_str()
            .expect("real Feishu Base record_id");
        assert!(
            rec_id.starts_with("rec"),
            "expected real Feishu record_id starting with 'rec', got {rec_id}"
        );
        let op_key = item["operation_key"].as_str().unwrap();

        // 验证按 operation_key 回查真实飞书 Base 能命中同一 record_id
        let looked_up = live_base
            .lookup_by_operation_key(&base_app_token, &base_table_id, op_key)
            .await
            .expect("real feishu base lookup");
        assert_eq!(
            looked_up.as_ref().map(|r| r.record_id.as_str()),
            Some(rec_id),
            "lookup_by_operation_key must locate the exact real Feishu record_id"
        );

        // 验证丢失回执后重放（existing_record_id = None）：先查后写命中同一 record_id，不建重复行
        let idempotent_receipt = live_base
            .upsert_record(
                &base_app_token,
                &base_table_id,
                op_key,
                None,
                &BaseRecordFields {
                    case_id: item["test_case_id"].as_str().unwrap().to_string(),
                    acceptance_id: "AC-LIVE-RECONCILE".to_string(),
                    title: format!("Idempotent Reconcile Check {}", &unique_tag[..6]),
                    revision: 1,
                    steps_spec: json!([{"step": 1, "action": "assert", "assertion": "status_ok"}]),
                },
            )
            .await
            .expect("idempotent upsert on real Feishu Base");
        assert_eq!(
            idempotent_receipt.record_id, rec_id,
            "re-upsert without existing_record_id must reconcile to the SAME real Feishu record_id"
        );
    }
    println!(
        "[AC-09 Live Base] baseline_id={} synced_records={:?}",
        baseline_id,
        sync_results
            .iter()
            .map(|r| r["base_record_id"].as_str().unwrap_or(""))
            .collect::<Vec<_>>()
    );

    // 6. 绑定该真实飞书基线执行一次真实 Chromium Playwright 回归与报告模式门禁验证
    let artifact_a = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    let artifact_b = "sha256:2222222222222222222222222222222222222222222222222222222222222222";
    let (target_url, target_handle) = spawn_test_target_web_app("test-v1", artifact_a).await;

    let reg_a = client
        .post(format!(
            "{base_url}/api/v1/projects/{}/release-candidates",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "registration_key": format!("ac09_live_a_{unique_tag}"),
            "baseline_id": baseline_id,
            "repo_id": "gitlab/pilot-web",
            "pipeline_id": format!("pipe-live-a-{}", &unique_tag[..8]),
            "commit_sha": "ac09112233445566778899aabbccddeeff001122",
            "artifact_digest": artifact_a,
            "environment_version": "test-v1",
            "required_case_ids": [LocalScenarioIds::CASE_TITLE, LocalScenarioIds::CASE_HEALTH],
            "policy_version": "v1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_a.status(), StatusCode::CREATED);
    let cand_a_id = reg_a.json::<Value>().await.unwrap()["data"]["candidate_id"]
        .as_str()
        .unwrap()
        .to_string();

    let create_run = client
        .post(format!("{base_url}/api/v1/test/runs"))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("ac09_run_{unique_tag}"))
        .json(&json!({
            "name": format!("AC-09 Real Pilot Web Regression {}", &unique_tag[..6]),
            "release_candidate_id": cand_a_id,
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_run.status(), StatusCode::ACCEPTED);
    let run_id = create_run.json::<Value>().await.unwrap()["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let executor = PlaywrightWebExecutor::from_workspace_root();
    let claimed = state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&run_id),
            "worker_ac09_live",
            "web-slot-ac09",
            Duration::seconds(120),
        )
        .await
        .unwrap()
        .expect("claim ac09 run");
    state
        .test_runs
        .worker_execute_next_step(&claimed, &executor, &target_url)
        .await
        .unwrap();
    state
        .test_runs
        .worker_execute_next_step(&claimed, &executor, &target_url)
        .await
        .unwrap();

    let eval_a = client
        .post(format!(
            "{base_url}/api/v1/projects/{}/release-candidates/{cand_a_id}/evaluate",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .bearer_auth(&maint_token)
        .send()
        .await
        .unwrap();
    assert_eq!(eval_a.status(), StatusCode::OK);
    let eval_a_body: Value = eval_a.json().await.unwrap();
    assert_eq!(eval_a_body["data"]["status"], "passed");
    assert_eq!(eval_a_body["data"]["gate_mode"], "report_only");
    assert_eq!(eval_a_body["data"]["deployment_status"], "not_deployed");

    // 同一提交重建得到 artifact_b：不得借用 artifact_a 证据，必须阻断
    let reg_b = client
        .post(format!(
            "{base_url}/api/v1/projects/{}/release-candidates",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "registration_key": format!("ac09_live_b_{unique_tag}"),
            "baseline_id": baseline_id,
            "repo_id": "gitlab/pilot-web",
            "pipeline_id": format!("pipe-live-b-{}", &unique_tag[..8]),
            "commit_sha": "ac09112233445566778899aabbccddeeff001122",
            "artifact_digest": artifact_b,
            "environment_version": "test-v1",
            "required_case_ids": [LocalScenarioIds::CASE_TITLE, LocalScenarioIds::CASE_HEALTH],
            "policy_version": "v1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_b.status(), StatusCode::CREATED);
    let cand_b_id = reg_b.json::<Value>().await.unwrap()["data"]["candidate_id"]
        .as_str()
        .unwrap()
        .to_string();

    let eval_b = client
        .post(format!(
            "{base_url}/api/v1/projects/{}/release-candidates/{cand_b_id}/evaluate",
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .bearer_auth(&maint_token)
        .send()
        .await
        .unwrap();
    assert_eq!(eval_b.status(), StatusCode::OK);
    let eval_b_body: Value = eval_b.json().await.unwrap();
    assert_eq!(eval_b_body["data"]["status"], "blocked");
    assert_eq!(eval_b_body["data"]["deployment_status"], "not_deployed");
    println!(
        "[AC-09 Live Gate] candidate_a=passed(report_only,not_deployed) candidate_b=blocked(reasons={})",
        eval_b_body["data"]["blocking_reasons"].as_array().map(|a| a.len()).unwrap_or(0)
    );

    // 7. 清理本测试在本地 PG 中创建的临时行（不触碰基础 fixture）
    let _ = sqlx::query("DELETE FROM release_candidates WHERE id IN ($1, $2)")
        .bind(&cand_a_id)
        .bind(&cand_b_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM durable_workflows WHERE test_run_id = $1")
        .bind(&run_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM test_runs WHERE id = $1")
        .bind(&run_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM test_cases WHERE prd_id = $1")
        .bind(&prd_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM requirement_baselines WHERE id = $1")
        .bind(&baseline_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM prd_documents WHERE id = $1")
        .bind(&prd_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query(
        "DELETE FROM project_sync_operations WHERE operation_key LIKE $1 OR operation_key LIKE $2 OR operation_key LIKE $3",
    )
    .bind(format!("docx:{bad_doc}:%"))
    .bind(format!("docx:{LIVE_DOCX_TOKEN}:{rev_label}"))
    .bind("base_sync:tc_%")
    .execute(&admin_pool)
    .await;

    target_handle.abort();
    server_handle.abort();
}
