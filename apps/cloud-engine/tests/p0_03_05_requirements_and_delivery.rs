use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::http::{HeaderMap, HeaderValue};
use axum::response::Html;
use axum::routing::get;
use axum::Router;
use chrono::{Duration, Utc};
use cloud_engine::config::AppConfig;
use cloud_engine::infra::clock::ManualClock;
use cloud_engine::infra::db::{connect_pool, run_migrations, verify_non_privileged_app_role};
use cloud_engine::infra::events::EventBus;
use cloud_engine::infra::mail::InMemoryMailDelivery;
use cloud_engine::infra::seed::{run_idempotent_dev_seed, LocalScenarioIds};
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::modules::requirements::connectors::{
    CloudDraftAgent, ConnectorError, DocxRevisionSnapshot, DraftCaseProposal,
    DraftRequestGuard, PrdMindmapTree, StubBaseFaultMode, StubCloudDraftAgent,
    StubFeishuBaseClient, StubFeishuDocxClient,
};
use cloud_engine::modules::test_runs::executor::PlaywrightWebExecutor;
use cloud_engine::modules::test_runs::service::StepDispatchResult;
use cloud_engine::{build_api_router, AppState};
use reqwest::header::AUTHORIZATION;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use shared_protocol::RunStatus;
use tokio::net::TcpListener;

const ARTIFACT_A: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ARTIFACT_B: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct P0305Harness {
    base_url: String,
    state: AppState,
    admin_pool: sqlx::PgPool,
    docx_stub: Arc<StubFeishuDocxClient>,
    draft_stub: Arc<StubCloudDraftAgent>,
    base_stub: Arc<StubFeishuBaseClient>,
    server_handle: tokio::task::JoinHandle<()>,
}

impl Drop for P0305Harness {
    fn drop(&mut self) {
        self.server_handle.abort();
    }
}

async fn setup_harness() -> P0305Harness {
    setup_harness_with_agent(None).await
}

async fn setup_harness_with_agent(agent: Option<Arc<dyn CloudDraftAgent>>) -> P0305Harness {
    let config = AppConfig::from_env().expect("load config");
    let admin_pool = connect_pool(&config.database_admin_url, 4)
        .await
        .expect("admin pg");
    run_migrations(&admin_pool).await.expect("run migrations");

    let app_pool = connect_pool(&config.database_url, 12)
        .await
        .expect("app pg");
    verify_non_privileged_app_role(&app_pool)
        .await
        .expect("non-privileged app role");

    let storage = ObjectStorage::from_config(&config);
    run_idempotent_dev_seed(&admin_pool, &storage)
        .await
        .expect("seed");

    let events = EventBus::connect(&config.redis_url).await;
    let mail = Arc::new(InMemoryMailDelivery::new());
    let clock = Arc::new(ManualClock::new(Utc::now()));
    let docx_stub = Arc::new(StubFeishuDocxClient::default());
    let draft_stub = Arc::new(StubCloudDraftAgent::default());
    let base_stub = Arc::new(StubFeishuBaseClient::default());

    let state = AppState::new_with_connectors(
        config,
        app_pool,
        storage,
        events,
        mail,
        clock,
        docx_stub.clone(),
        agent.unwrap_or_else(|| draft_stub.clone()),
        base_stub.clone(),
    );
    let router = build_api_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    P0305Harness {
        base_url: format!("http://{addr}"),
        state,
        admin_pool,
        docx_stub,
        draft_stub,
        base_stub,
        server_handle,
    }
}

async fn login_user(client: &Client, base_url: &str, email: &str) -> String {
    let resp = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&json!({ "email": email, "password": LocalScenarioIds::DEV_PASSWORD }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    body["data"]["access_token"].as_str().unwrap().to_string()
}

#[derive(Default)]
struct PausedDraftAgent {
    drafting: tokio::sync::Notify,
    resume: tokio::sync::Notify,
    malformed: AtomicBool,
    received_skill: AtomicBool,
}

#[async_trait::async_trait]
impl CloudDraftAgent for PausedDraftAgent {
    async fn draft_cases(
        &self,
        snapshot: &DocxRevisionSnapshot,
    ) -> Result<Vec<DraftCaseProposal>, ConnectorError> {
        self.drafting.notify_one();
        self.resume.notified().await;
        if self.malformed.load(Ordering::Relaxed) {
            return Err(ConnectorError::Unavailable("cloud mindmap model output was not valid json".to_owned()));
        }
        StubCloudDraftAgent::default().draft_cases(snapshot).await
    }

    async fn draft_complete_mindmap(
        &self,
        snapshot: &DocxRevisionSnapshot,
        _agent_system_prompt: Option<&str>,
        _agent_temperature: Option<f32>,
        reference_context: &str,
        guard: &DraftRequestGuard<'_>,
    ) -> Result<(PrdMindmapTree, Vec<DraftCaseProposal>), ConnectorError> {
        guard().await?;
        let context: Value = serde_json::from_str(reference_context).unwrap();
        self.received_skill.store(
            context["skills"][0]["content"] == "验证状态变更后刷新页面"
                && context["skills"][0]["version"] == 2,
            Ordering::Relaxed,
        );
        let mut cases = self.draft_cases(snapshot).await?;
        let template = cases[0].clone();
        for i in cases.len()..12 {
            let mut case = template.clone();
            case.acceptance_id = format!("AC-{}", 100 + i);
            case.title = format!("保存第 {i} 个用例");
            case.module_path = Some(if i % 2 == 0 { "模块 A / 场景" } else { "模块 B / 场景" }.to_owned());
            cases.push(case);
        }
        Ok((PrdMindmapTree::from_flat_cases(&snapshot.title, &cases), cases))
    }
}

#[tokio::test]
async fn feishu_import_job_queue_progress_privacy_and_interruption() {
    let agent = Arc::new(PausedDraftAgent::default());
    let h = setup_harness_with_agent(Some(agent.clone())).await;
    let api = Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build().unwrap();
    let owner = login_user(&api, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let another_member = login_user(&api, &h.base_url, LocalScenarioIds::EMAIL_A).await;
    let url = format!("{}/api/v1/prd/import-jobs", h.base_url);
    let project = LocalScenarioIds::PROJECT_WEB_PILOT;
    let key = format!("doc_async_{}", ulid::Ulid::generate());
    let skill_id = format!("{key}_skill");
    let agent_id = format!("{key}_agent");
    sqlx::query("INSERT INTO skills (id, tenant_id, project_id, visibility_scope, name, category, description, content_md, version)
                 VALUES ($1,$2,$3,'project',$1,'testing','合成技能','验证状态变更后刷新页面',2)")
        .bind(&skill_id).bind(LocalScenarioIds::TENANT_PILOT).bind(project)
        .execute(&h.admin_pool).await.unwrap();
    sqlx::query("INSERT INTO agents (id, tenant_id, project_id, visibility_scope, name, category, system_prompt, bound_skill_ids)
                 VALUES ($1,$2,$3,'project',$1,'prd','合成 Agent',$4)")
        .bind(&agent_id).bind(LocalScenarioIds::TENANT_PILOT).bind(project).bind(json!([skill_id]))
        .execute(&h.admin_pool).await.unwrap();
    let queue = async |doc: String| {
        let response = api.post(&url)
            .bearer_auth(&owner).header("x-project-id", project)
            .json(&json!({"doc_token":doc,"revision":"rev-1","agent_id":agent_id}))
            .send().await.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response.json::<Value>().await.unwrap()["data"].clone()
    };
    let jobs = async |bearer: String| {
        let response = api.get(&url).bearer_auth(bearer)
            .header("x-project-id", project).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()["data"].as_array().unwrap().clone()
    };
    let queued = queue(key.clone()).await;
    let job_id = queued["id"].as_str().unwrap();
    assert_eq!(queued["state"], "queued");
    assert_eq!(queue(format!("https://test.feishu.cn/docx/{key}?from=copy")).await["id"], job_id);
    assert!(!jobs(another_member).await.iter().any(|row| row["id"] == job_id));

    let worker = h.state.requirements.clone();
    let processing = tokio::spawn(async move { worker.process_import_job().await.unwrap() });
    tokio::time::timeout(std::time::Duration::from_secs(5), agent.drafting.notified())
        .await.expect("worker reached the model without holding the HTTP request");
    let current = jobs(owner.clone()).await.into_iter().find(|row| row["id"] == job_id).unwrap();
    assert_eq!(current["state"], "running");
    assert_eq!(current["stage"], "drafting");
    agent.resume.notify_one();
    processing.await.unwrap();
    let done = jobs(owner.clone()).await.into_iter().find(|row| row["id"] == job_id).unwrap();
    assert_eq!(done["state"], "succeeded");
    assert_eq!(done["stage"], "done");
    assert!(done["prd_document_id"].is_string());
    assert!(agent.received_skill.load(Ordering::Relaxed));
    let saved: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM test_cases WHERE prd_id=$1")
        .bind(done["prd_document_id"].as_str().unwrap()).fetch_one(&h.admin_pool).await.unwrap();
    assert_eq!(saved, 12);

    h.docx_stub.set_unavailable(true);
    let failing = queue(format!("{key}_failure")).await;
    h.state.requirements.process_import_job().await.unwrap();
    let failed = jobs(owner.clone()).await.into_iter().find(|row| row["id"] == failing["id"]).unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["stage"], "reading");
    assert!(failed["error_message"].is_string());
    assert!(failed["prd_document_id"].is_null());

    h.docx_stub.set_unavailable(false);
    agent.malformed.store(true, Ordering::Relaxed);
    let malformed = queue(format!("{key}_malformed")).await;
    agent.resume.notify_one();
    h.state.requirements.process_import_job().await.unwrap();
    let failed = jobs(owner.clone()).await.into_iter().find(|row| row["id"] == malformed["id"]).unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["stage"], "drafting");
    assert!(failed["error_message"].as_str().unwrap().contains("格式无效"));
    assert!(failed["prd_document_id"].is_null());

    let interrupted = queue(format!("{key}_interrupted")).await;
    sqlx::query("UPDATE requirement_import_jobs SET state='running', stage='publishing',
                 deadline_at=clock_timestamp()-interval '1 second' WHERE id=$1")
        .bind(interrupted["id"].as_str().unwrap()).execute(&h.admin_pool).await.unwrap();
    h.state.requirements.process_import_job().await.unwrap();
    let history = jobs(owner.clone()).await;
    let reconciled = history.iter().find(|row| row["id"] == interrupted["id"]).unwrap();
    assert_eq!(reconciled["state"], "needs_reconciliation");
    assert_eq!(queue(format!("{key}_interrupted")).await["id"], interrupted["id"]);
}

async fn spawn_web_target_with_fingerprint(
    env_version: &'static str,
    artifact_digest: &'static str,
) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().route(
        "/",
        get(move || async move {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-workbench-env-version",
                HeaderValue::from_static(env_version),
            );
            headers.insert(
                "x-workbench-artifact-digest",
                HeaderValue::from_static(artifact_digest),
            );
            (
                headers,
                Html(
                    "<!doctype html><html><head><title>Workbench Pilot</title></head>\
                     <body><main><div>healthy</div></main></body></html>",
                ),
            )
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind target");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/"), handle)
}

async fn execute_run_to_completion_with_playwright(
    state: &AppState,
    run_id: &str,
    target_url: &str,
) {
    let claimed = state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(run_id),
            "worker-ac08-pw",
            &format!("slot-ac08-{}", ulid::Ulid::generate()),
            Duration::seconds(120),
        )
        .await
        .unwrap()
        .expect("claim candidate run");

    let playwright = PlaywrightWebExecutor::from_workspace_root();
    loop {
        let res = state
            .test_runs
            .worker_execute_next_step(&claimed, &playwright, target_url)
            .await
            .unwrap();
        match res {
            StepDispatchResult::StepCompleted {
                run_status: RunStatus::Completed,
                ..
            }
            | StepDispatchResult::RunCompleted => break,
            StepDispatchResult::StepCompleted { .. } => continue,
            other => panic!("unexpected step result during candidate execution: {other:?}"),
        }
    }
}

async fn cleanup_p0305_artifacts(admin_pool: &sqlx::PgPool, run_ids: &[&str]) {
    for run_id in run_ids {
        let _ = sqlx::query("DELETE FROM durable_workflows WHERE test_run_id = $1")
            .bind(run_id)
            .execute(admin_pool)
            .await;
        let _ = sqlx::query("DELETE FROM test_runs WHERE id = $1")
            .bind(run_id)
            .execute(admin_pool)
            .await;
    }
}

#[tokio::test]
async fn p0_03_ac03_docx_drafts_base_sync_dedup_frozen_isolation_and_timeout_reconcile() {
    let h = setup_harness().await;
    let client = Client::new();
    let token_maint = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let unique = ulid::Ulid::generate().to_string().to_lowercase();
    let doc_token = format!("doc_pilot_{unique}");

    // 1. 模型不可用时，导入返回 503 且进入 retryable 待处理，不自动标已评审或已同步
    h.draft_stub.set_unavailable(true);
    let fail_import = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "doc_token": doc_token, "revision": "rev-1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(fail_import.status(), StatusCode::SERVICE_UNAVAILABLE);
    h.draft_stub.set_unavailable(false);

    // 验证同步表中记录为 retryable
    let ops_after_fail: Value = client
        .get(format!(
            "{}/api/v1/projects/{}/sync-operations",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let expected_inbound_key = format!("docx:{doc_token}:rev-1");
    let failed_op = ops_after_fail["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["operation_key"] == expected_inbound_key)
        .expect("retryable inbound op recorded");
    assert_eq!(failed_op["state"], "retryable");

    // 2. 正常导入 Docx rev-1 -> 云端草稿 Agent 产生 2 条 draft 用例（绝非 reviewed）
    let ok_import: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "doc_token": doc_token, "revision": "rev-1", "event_id": "evt_1" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_import["data"]["deduplicated"], false);
    let prd_id = ok_import["data"]["prd_document_id"]
        .as_str()
        .unwrap()
        .to_string();
    let draft_cases = ok_import["data"]["draft_cases"].as_array().unwrap();
    assert_eq!(draft_cases.len(), 2);
    assert!(draft_cases.iter().all(|c| c["review_status"] == "draft"));
    let case_ids: Vec<String> = draft_cases
        .iter()
        .map(|c| c["test_case_id"].as_str().unwrap().to_string())
        .collect();

    // 3. 同一文档从完整链接重放 -> 去重不新建用例
    let replay_import: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "doc_token": format!("https://test.feishu.cn/docx/{doc_token}?from=copy"),
            "revision": "rev-1",
            "event_id": "evt_1_replay"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay_import["data"]["deduplicated"], true);
    assert_eq!(replay_import["data"]["prd_document_id"], prd_id);
    let replay_ids: Vec<String> = replay_import["data"]["draft_cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["test_case_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(replay_ids, case_ids);

    // 4. 模拟 Base 连接超时且结果未知（远端实际已落盘但响应超时）-> 进入 unknown 待对账
    h.base_stub
        .set_fault_mode(StubBaseFaultMode::TimeoutAfterRemoteWrite);

    let approve_resp = client
        .post(format!(
            "{}/api/v1/projects/{}/requirement-baselines",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": format!("BL-{unique}"),
            "case_ids": case_ids,
            "base_app_token": "app_pilot_base",
            "base_table_id": "tbl_pilot_cases"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::CREATED);
    let approve_body: Value = approve_resp.json().await.unwrap();
    let sync_results = approve_body["data"]["sync_results"].as_array().unwrap();
    assert_eq!(sync_results.len(), 2);
    assert!(
        sync_results.iter().all(|s| s["state"] == "unknown"),
        "timeout with unknown outcome must mark sync op as 'unknown' (pending reconcile)"
    );
    assert_eq!(h.base_stub.record_count(), 2);

    // 5. 网络恢复后执行出站对账重试 -> 先按业务键回读，回填稳定 record_id，且绝不盲建重复记录！
    h.base_stub.set_fault_mode(StubBaseFaultMode::Normal);
    let mut synced_record_ids = Vec::new();
    for item in sync_results {
        let op_key = item["operation_key"].as_str().unwrap();
        let retry_resp: Value = client
            .post(format!(
                "{}/api/v1/projects/{}/sync-operations/{}/retry",
                h.base_url,
                LocalScenarioIds::PROJECT_WEB_PILOT,
                op_key
            ))
            .header(AUTHORIZATION, format!("Bearer {token_maint}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(retry_resp["data"]["state"], "succeeded");
        let rec_id = retry_resp["data"]["base_record_id"]
            .as_str()
            .expect("stable record_id recovered by lookup")
            .to_string();
        synced_record_ids.push(rec_id);
    }
    assert_eq!(
        h.base_stub.record_count(),
        2,
        "reconcile lookup must NOT create duplicate records in Base"
    );

    // 6. 冻结输入隔离：先按已评审用例发起运行，再模拟 Base 外部修改用例 -> 冻结项保持 revision=1 与原标题
    let create_run_resp: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("idem_ac03_freeze_{unique}"))
        .json(&json!({
            "name": "AC-03 Frozen Input Isolation Run",
            "case_ids": case_ids,
            "environment_version": "test-v1",
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let frozen_run_id = create_run_resp["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let report_before: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{frozen_run_id}/report",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let original_title = report_before["data"]["items"][0]["title"]
        .as_str()
        .unwrap()
        .to_string();

    // 外部修改 Base 第一条用例 -> 最新 test_cases 升级到 revision=2
    let ext_edit: Value = client
        .post(format!("{}/api/v1/feishu/cases/pull-latest", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "base_record_id": synced_record_ids[0],
            "new_title": "EXTERNALLY_EDITED_TITLE_V2",
            "new_steps_spec": [{ "step": 1, "action": "assert", "assertion": "title_equals:Changed" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ext_edit["data"]["revision"], 2);
    assert_eq!(ext_edit["data"]["title"], "EXTERNALLY_EDITED_TITLE_V2");

    // 校验已冻结运行的输入完全不受外部修改影响
    let report_after: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{frozen_run_id}/report",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report_after["data"]["items"][0]["case_revision"], 1);
    assert_eq!(report_after["data"]["items"][0]["title"], original_title);

    let _ = h.docx_stub;
    cleanup_p0305_artifacts(&h.admin_pool, &[&frozen_run_id]).await;
}

#[tokio::test]
async fn p0_05_ac08_gitlab_candidate_gate_discrimination_and_report_mode() {
    let h = setup_harness().await;
    let client = Client::new();
    let token_maint = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let unique = ulid::Ulid::generate().to_string().to_lowercase();

    // 0. 创建一份已确认需求基线（基于 2 条已审阅用例）
    let import_body: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "doc_token": format!("doc_ac08_{unique}"), "revision": "rev-1" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prd_id = import_body["data"]["prd_document_id"]
        .as_str()
        .unwrap()
        .to_string();
    let case_ids: Vec<String> = import_body["data"]["draft_cases"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["test_case_id"].as_str().unwrap().to_string())
        .collect();

    let baseline_body: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/requirement-baselines",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": format!("BL-AC08-{unique}"),
            "case_ids": case_ids,
            "base_app_token": "app_ac08",
            "base_table_id": "tbl_ac08"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let baseline_id = baseline_body["data"]["baseline_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. 普通用户不能冒充 CI 登记发布候选 -> 403
    let manual_reg = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "registration_key": format!("gl_manual_{unique}"),
            "baseline_id": baseline_id,
            "repo_id": "gitlab/pilot/web",
            "pipeline_id": "pipe_1",
            "commit_sha": "commit_fixture_same",
            "artifact_digest": ARTIFACT_A,
            "environment_version": "test-v1",
            "required_case_ids": case_ids
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(manual_reg.status(), StatusCode::FORBIDDEN);

    // 2. 可信 CI 登记候选 rc_a (commit_fixture_same, test-v1, artifact_a)
    let rc_a_resp = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "registration_key": format!("gl_pipe_a_{unique}"),
            "baseline_id": baseline_id,
            "repo_id": "gitlab/pilot/web",
            "pipeline_id": "pipe_a",
            "commit_sha": "commit_fixture_same",
            "artifact_digest": ARTIFACT_A,
            "environment_version": "test-v1",
            "required_case_ids": case_ids
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rc_a_resp.status(), StatusCode::CREATED);
    let rc_a: Value = rc_a_resp.json().await.unwrap();
    let rc_a_id = rc_a["data"]["candidate_id"].as_str().unwrap().to_string();
    assert_eq!(rc_a["data"]["gate_mode"], "report_only");
    assert_eq!(rc_a["data"]["deployment_status"], "not_deployed");

    // 3. 无证据时阻断（AC-08：无证据）
    let eval_no_ev: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_a_id}/evaluate",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(eval_no_ev["data"]["status"], "blocked");
    let reasons_no_ev = eval_no_ev["data"]["blocking_reasons"].to_string();
    assert!(reasons_no_ev.contains("MISSING_REQUIRED_EVIDENCE"));

    let check_no_ev = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_a_id}/deployment-checks",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "deployment_exec_id": format!("dep_no_ev_{unique}"),
            "environment_version": "test-v1",
            "artifact_digest": ARTIFACT_A
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(check_no_ev.status(), StatusCode::CONFLICT);
    let check_no_ev_body: Value = check_no_ev.json().await.unwrap();
    assert_eq!(check_no_ev_body["code"], "GATE_BLOCKED");

    // 4. 真实 Playwright 针对匹配环境指纹 (test-v1) 与制品摘要 (artifact_a) 运行并上传截图证据 -> 门禁通过，但报告模式绝不标已部署
    let (target_a_url, target_a_handle) =
        spawn_web_target_with_fingerprint("test-v1", ARTIFACT_A).await;

    let run_a_resp: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("idem_rc_a_run_{unique}"))
        .json(&json!({
            "name": "AC-08 Candidate A Verification Run",
            "release_candidate_id": rc_a_id,
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run_a_id = run_a_resp["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    execute_run_to_completion_with_playwright(&h.state, &run_a_id, &target_a_url).await;

    let eval_pass: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_a_id}/evaluate",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(eval_pass["data"]["status"], "passed");
    assert_eq!(eval_pass["data"]["required_passed_count"], 2);
    assert_eq!(eval_pass["data"]["gate_mode"], "report_only");
    assert_eq!(
        eval_pass["data"]["deployment_status"], "not_deployed",
        "report mode MUST NEVER claim gate passed as deployed"
    );

    // 匹配制品与环境的部署前复核 -> 200 allowed=true，仍保持 not_deployed
    let dep_exec_a = format!("dep_ok_a_{unique}");
    let check_ok = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_a_id}/deployment-checks",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "deployment_exec_id": dep_exec_a,
            "environment_version": "test-v1",
            "artifact_digest": ARTIFACT_A
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(check_ok.status(), StatusCode::OK);
    let check_ok_body: Value = check_ok.json().await.unwrap();
    assert_eq!(check_ok_body["data"]["allowed"], true);
    assert_eq!(check_ok_body["data"]["deployment_status"], "not_deployed");

    // 5. AC-08：同一提交重新构建得到 artifact_b -> 复用 rc_a 复核被阻断 (409 CANDIDATE_MISMATCH)，登记 rc_b 也不能借用 rc_a 证据
    let check_mismatch_b = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_a_id}/deployment-checks",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "deployment_exec_id": format!("dep_wrong_b_{unique}"),
            "environment_version": "test-v1",
            "artifact_digest": ARTIFACT_B
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(check_mismatch_b.status(), StatusCode::CONFLICT);
    let mismatch_body: Value = check_mismatch_b.json().await.unwrap();
    assert_eq!(mismatch_body["code"], "CANDIDATE_MISMATCH");

    let rc_b: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "registration_key": format!("gl_pipe_b_{unique}"),
            "baseline_id": baseline_id,
            "repo_id": "gitlab/pilot/web",
            "pipeline_id": "pipe_b",
            "commit_sha": "commit_fixture_same",
            "artifact_digest": ARTIFACT_B,
            "environment_version": "test-v1",
            "required_case_ids": case_ids
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rc_b_id = rc_b["data"]["candidate_id"].as_str().unwrap().to_string();

    // 在指向旧制品 artifact_a 的目标环境上为 rc_b 跑回归 -> 被明确识别为 ARTIFACT_DIGEST_MISMATCH 阻断！
    let run_b_wrong_art: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("idem_rc_b_run_{unique}"))
        .json(&json!({
            "name": "AC-08 Candidate B Against Stale Artifact A Target",
            "release_candidate_id": rc_b_id,
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run_b_id = run_b_wrong_art["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();
    execute_run_to_completion_with_playwright(&h.state, &run_b_id, &target_a_url).await;

    let eval_b: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_b_id}/evaluate",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(eval_b["data"]["status"], "blocked");
    assert!(
        eval_b["data"]["blocking_reasons"]
            .to_string()
            .contains("ARTIFACT_DIGEST_MISMATCH"),
        "rebuilt artifact_b tested against artifact_a must report ARTIFACT_DIGEST_MISMATCH"
    );

    // 6. AC-08：环境指纹不符 -> 阻断并明确报告 ENVIRONMENT_FINGERPRINT_MISMATCH
    let rc_env: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "registration_key": format!("gl_pipe_env_{unique}"),
            "baseline_id": baseline_id,
            "repo_id": "gitlab/pilot/web",
            "pipeline_id": "pipe_env",
            "commit_sha": "commit_fixture_same",
            "artifact_digest": ARTIFACT_A,
            "environment_version": "staging-v2",
            "required_case_ids": case_ids
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rc_env_id = rc_env["data"]["candidate_id"].as_str().unwrap().to_string();

    let run_env_resp: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("idem_rc_env_run_{unique}"))
        .json(&json!({
            "name": "AC-08 Environment Fingerprint Drift Run",
            "release_candidate_id": rc_env_id,
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run_env_id = run_env_resp["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();
    // target_a_url 汇报的是 test-v1，与 staging-v2 不符！
    execute_run_to_completion_with_playwright(&h.state, &run_env_id, &target_a_url).await;

    let eval_env: Value = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_env_id}/evaluate",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(eval_env["data"]["status"], "blocked");
    assert!(
        eval_env["data"]["blocking_reasons"]
            .to_string()
            .contains("ENVIRONMENT_FINGERPRINT_MISMATCH"),
        "environment drift must report ENVIRONMENT_FINGERPRINT_MISMATCH"
    );

    // 7. AC-08：撤回需求基线 -> 此前已通过的 rc_a 立即阻断（含幂等重试原 deployment_exec_id 也不放行！）
    let withdraw_resp = client
        .post(format!(
            "{}/api/v1/projects/{}/requirement-baselines/{baseline_id}/withdraw",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({ "reason": "critical requirement defect found before deploy" }))
        .send()
        .await
        .unwrap();
    assert_eq!(withdraw_resp.status(), StatusCode::OK);

    let recheck_after_withdraw = client
        .post(format!(
            "{}/api/v1/projects/{}/release-candidates/{rc_a_id}/deployment-checks",
            h.base_url,
            LocalScenarioIds::PROJECT_WEB_PILOT
        ))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .json(&json!({
            "deployment_exec_id": dep_exec_a,
            "environment_version": "test-v1",
            "artifact_digest": ARTIFACT_A
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(recheck_after_withdraw.status(), StatusCode::CONFLICT);
    let withdraw_body: Value = recheck_after_withdraw.json().await.unwrap();
    assert_eq!(withdraw_body["code"], "GATE_BLOCKED");
    assert!(withdraw_body["message"]
        .as_str()
        .unwrap()
        .contains("BASELINE_WITHDRAWN"));

    // 历史报告仍可读（撤回不抹除历史证据）
    let hist_report = client
        .get(format!("{}/api/v1/test/runs/{run_a_id}/report", h.base_url))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(hist_report.status(), StatusCode::OK);

    target_a_handle.abort();
    cleanup_p0305_artifacts(&h.admin_pool, &[&run_a_id, &run_b_id, &run_env_id]).await;
}
