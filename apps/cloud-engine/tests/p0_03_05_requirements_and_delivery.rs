use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
    CloudDraftAgent, ConnectorError, DocxRevisionSnapshot, DraftCaseProposal, DraftRequestGuard,
    PrdMindmapTree, StubBaseFaultMode, StubCloudDraftAgent, StubFeishuBaseClient,
    StubFeishuDocxClient,
};
use cloud_engine::modules::test_runs::executor::{
    PlaywrightWebExecutor, StepExecFault, StepExecInput, StepExecOutcome, WebStepExecutor,
};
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
            return Err(ConnectorError::Unavailable(
                "cloud mindmap model output was not valid json".to_owned(),
            ));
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
            case.module_path = Some(
                if i % 2 == 0 {
                    "模块 A / 场景"
                } else {
                    "模块 B / 场景"
                }
                .to_owned(),
            );
            cases.push(case);
        }
        Ok((
            PrdMindmapTree::from_flat_cases(&snapshot.title, &cases),
            cases,
        ))
    }
}

#[tokio::test]
async fn feishu_import_job_queue_progress_privacy_and_interruption() {
    let agent = Arc::new(PausedDraftAgent::default());
    let h = setup_harness_with_agent(Some(agent.clone())).await;
    let api = Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .unwrap();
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
        let response = api
            .post(&url)
            .bearer_auth(&owner)
            .header("x-project-id", project)
            .json(&json!({"doc_token":doc,"revision":"rev-1","agent_id":agent_id}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        response.json::<Value>().await.unwrap()["data"].clone()
    };
    let jobs = async |bearer: String| {
        let response = api
            .get(&url)
            .bearer_auth(bearer)
            .header("x-project-id", project)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()["data"]
            .as_array()
            .unwrap()
            .clone()
    };
    let queued = queue(key.clone()).await;
    let job_id = queued["id"].as_str().unwrap();
    assert_eq!(queued["state"], "queued");
    assert_eq!(
        queue(format!("https://test.feishu.cn/docx/{key}?from=copy")).await["id"],
        job_id
    );
    assert!(!jobs(another_member)
        .await
        .iter()
        .any(|row| row["id"] == job_id));

    let worker = h.state.requirements.clone();
    let processing = tokio::spawn(async move { worker.process_import_job().await.unwrap() });
    tokio::time::timeout(std::time::Duration::from_secs(5), agent.drafting.notified())
        .await
        .expect("worker reached the model without holding the HTTP request");
    let current = jobs(owner.clone())
        .await
        .into_iter()
        .find(|row| row["id"] == job_id)
        .unwrap();
    assert_eq!(current["state"], "running");
    assert_eq!(current["stage"], "drafting");
    agent.resume.notify_one();
    processing.await.unwrap();
    let done = jobs(owner.clone())
        .await
        .into_iter()
        .find(|row| row["id"] == job_id)
        .unwrap();
    assert_eq!(done["state"], "succeeded");
    assert_eq!(done["stage"], "done");
    assert!(done["prd_document_id"].is_string());
    assert!(agent.received_skill.load(Ordering::Relaxed));
    let saved: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM test_cases WHERE prd_id=$1")
        .bind(done["prd_document_id"].as_str().unwrap())
        .fetch_one(&h.admin_pool)
        .await
        .unwrap();
    assert_eq!(saved, 12);

    h.docx_stub.set_unavailable(true);
    let failing = queue(format!("{key}_failure")).await;
    h.state.requirements.process_import_job().await.unwrap();
    let failed = jobs(owner.clone())
        .await
        .into_iter()
        .find(|row| row["id"] == failing["id"])
        .unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["stage"], "reading");
    assert!(failed["error_message"].is_string());
    assert!(failed["prd_document_id"].is_null());

    h.docx_stub.set_unavailable(false);
    agent.malformed.store(true, Ordering::Relaxed);
    let malformed = queue(format!("{key}_malformed")).await;
    agent.resume.notify_one();
    h.state.requirements.process_import_job().await.unwrap();
    let failed = jobs(owner.clone())
        .await
        .into_iter()
        .find(|row| row["id"] == malformed["id"])
        .unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["stage"], "drafting");
    assert!(failed["error_message"]
        .as_str()
        .unwrap()
        .contains("格式无效"));
    assert!(failed["prd_document_id"].is_null());

    let interrupted = queue(format!("{key}_interrupted")).await;
    sqlx::query(
        "UPDATE requirement_import_jobs SET state='running', stage='publishing',
                 deadline_at=clock_timestamp()-interval '1 second' WHERE id=$1",
    )
    .bind(interrupted["id"].as_str().unwrap())
    .execute(&h.admin_pool)
    .await
    .unwrap();
    h.state.requirements.process_import_job().await.unwrap();
    let history = jobs(owner.clone()).await;
    let reconciled = history
        .iter()
        .find(|row| row["id"] == interrupted["id"])
        .unwrap();
    assert_eq!(reconciled["state"], "needs_reconciliation");
    assert_eq!(
        queue(format!("{key}_interrupted")).await["id"],
        interrupted["id"]
    );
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

#[tokio::test]
async fn case_edit_revisions_sync_conflict_and_archive_acceptance() {
    let h = setup_harness().await;
    let client = Client::new();
    let project = LocalScenarioIds::PROJECT_WEB_PILOT;
    let token_maint = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let token_qa = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_A).await;
    let token_outside = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_OUTSIDE_QA).await;
    let unique = ulid::Ulid::generate().to_string().to_lowercase();

    // 1. 导入需求 -> 2 条草稿用例
    let import_body: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "doc_token": format!("doc_case_edit_{unique}"), "revision": "rev-1" }))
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
    assert_eq!(case_ids.len(), 2);
    let case0 = case_ids[0].clone();
    let case1 = case_ids[1].clone();

    // 2. 人工编辑草稿用例：生成新修订并保留历史
    let edit_resp = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-1\"")
        .json(&json!({
            "expected_revision": 1,
            "title": "Human Edited Case V2",
            "preconditions": "已登录测试账号",
            "steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:edited" }],
            "change_reason": "manual clarification"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(edit_resp.status(), StatusCode::OK);
    let edit_body: Value = edit_resp.json().await.unwrap();
    assert_eq!(edit_body["data"]["case"]["revision"], 2);
    assert_eq!(edit_body["data"]["case"]["title"], "Human Edited Case V2");
    assert!(edit_body["data"]["sync"].is_null());

    let revisions: Value = client
        .get(format!(
            "{}/api/v1/test-cases/{case0}/revisions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let revs = revisions["data"].as_array().unwrap();
    assert_eq!(revs.len(), 2);
    assert_eq!(revs[0]["revision"], 2);
    assert_eq!(revs[0]["source"], "human_edit");
    assert_eq!(revs[0]["change_reason"], "manual clarification");
    assert_eq!(revs[1]["revision"], 1);
    assert!(revs[1]["title"].as_str().unwrap().contains("Draft Case"));

    // 3. 并发编辑：过期 revision 被拒绝，不覆盖新修订
    let stale_resp = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-1\"")
        .json(&json!({ "expected_revision": 1, "title": "Stale Overwrite" }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_resp.status(), StatusCode::CONFLICT);

    // 4. 授权：QA 无 requirements.edit；跨租户用户不可发现
    let qa_forbidden = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_qa}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-2\"")
        .json(&json!({ "expected_revision": 2, "title": "QA Edit" }))
        .send()
        .await
        .unwrap();
    assert_eq!(qa_forbidden.status(), StatusCode::FORBIDDEN);

    let outside_denied = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_outside}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-2\"")
        .json(&json!({ "expected_revision": 2, "title": "Cross Tenant Edit" }))
        .send()
        .await
        .unwrap();
    assert_eq!(outside_denied.status(), StatusCode::NOT_FOUND);

    let outside_revisions = client
        .get(format!(
            "{}/api/v1/test-cases/{case0}/revisions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_outside}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap();
    assert_eq!(outside_revisions.status(), StatusCode::NOT_FOUND);

    // 5. 确认基线并同步 Base（使用修订 2 的内容）
    let approve_body: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/requirement-baselines",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": format!("BL-EDIT-{unique}"),
            "case_ids": case_ids,
            "base_app_token": "app_edit_base",
            "base_table_id": "tbl_edit_cases"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sync_results = approve_body["data"]["sync_results"].as_array().unwrap();
    assert!(sync_results.iter().all(|s| s["state"] == "succeeded"));
    let case0_record_id = sync_results
        .iter()
        .find(|s| s["test_case_id"] == case0.as_str())
        .unwrap()["base_record_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        h.base_stub.record_fields(&case0_record_id).unwrap().title,
        "Human Edited Case V2"
    );

    // 6. 已同步用例再次人工编辑 -> 新修订并写入飞书 Base
    let edit3: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-2\"")
        .json(&json!({
            "expected_revision": 2,
            "title": "Synced Edit V3",
            "steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:healthy" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edit3["data"]["case"]["revision"], 3);
    assert_eq!(edit3["data"]["sync"]["state"], "succeeded");
    let remote3 = h.base_stub.record_fields(&case0_record_id).unwrap();
    assert_eq!(remote3.title, "Synced Edit V3");
    assert_eq!(remote3.revision, 3);

    // 7. 冻结运行不受后续编辑影响
    let create_run: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("Idempotency-Key", format!("idem_case_edit_{unique}"))
        .json(&json!({
            "name": "Case Edit Frozen Isolation Run",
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
    let run_id = create_run["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 8. 飞书不可用时本地编辑仍保留，标记待重试；随后飞书外部修改触发冲突而非覆盖
    h.base_stub.set_fault_mode(StubBaseFaultMode::Unavailable);
    let edit4: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-3\"")
        .json(&json!({
            "expected_revision": 3,
            "title": "Local Unsynced V4",
            "steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:localv4" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edit4["data"]["case"]["revision"], 4);
    assert_eq!(edit4["data"]["sync"]["state"], "retryable");
    assert_eq!(edit4["data"]["case"]["has_unsynced_changes"], true);
    assert_eq!(edit4["data"]["case"]["sync_state"], "retryable");

    let pull_conflict = client
        .post(format!("{}/api/v1/feishu/cases/pull-latest", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({
            "base_record_id": case0_record_id,
            "new_title": "Remote Conflict V5",
            "new_steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:remote" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pull_conflict.status(), StatusCode::CONFLICT);

    let docs: Value = client
        .get(format!("{}/api/v1/prd", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prd = docs["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["prd_document_id"] == prd_id.as_str())
        .unwrap();
    let c0 = prd["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["test_case_id"] == case0.as_str())
        .unwrap();
    assert_eq!(c0["revision"], 4);
    assert_eq!(c0["title"], "Local Unsynced V4");
    assert_eq!(c0["sync_state"], "conflict");

    // 冲突期间禁止继续编辑，必须先处理冲突
    let blocked_edit = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-4\"")
        .json(&json!({ "expected_revision": 4, "title": "Blocked While Conflict" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_edit.status(), StatusCode::CONFLICT);

    // 9. 采用远端修改：生成本地新修订，不覆盖历史
    let conflict_op_key = format!("base_sync:{case0}:rev4");
    let resolve_remote: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/sync-operations/{conflict_op_key}/resolve",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({ "resolution": "use_remote" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolve_remote["data"]["case"]["revision"], 5);
    assert_eq!(
        resolve_remote["data"]["case"]["title"],
        "Remote Conflict V5"
    );
    assert_eq!(resolve_remote["data"]["sync"]["state"], "succeeded");

    // 10. 再次制造冲突并采用本地修改：强制回写飞书
    h.base_stub.set_fault_mode(StubBaseFaultMode::Unavailable);
    let edit6: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-5\"")
        .json(&json!({
            "expected_revision": 5,
            "title": "Local Unsynced V6",
            "steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:v6" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(edit6["data"]["case"]["revision"], 6);
    assert_eq!(edit6["data"]["sync"]["state"], "retryable");

    let pull_conflict2 = client
        .post(format!("{}/api/v1/feishu/cases/pull-latest", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({
            "base_record_id": case0_record_id,
            "new_title": "Remote Conflict V7",
            "new_steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:remote7" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pull_conflict2.status(), StatusCode::CONFLICT);

    h.base_stub.set_fault_mode(StubBaseFaultMode::Normal);
    let op_key6 = format!("base_sync:{case0}:rev6");
    let resolve_local: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/sync-operations/{op_key6}/resolve",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({ "resolution": "use_local" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resolve_local["data"]["case"]["revision"], 6);
    assert_eq!(resolve_local["data"]["sync"]["state"], "succeeded");
    let remote6 = h.base_stub.record_fields(&case0_record_id).unwrap();
    assert_eq!(remote6.title, "Local Unsynced V6");
    assert_eq!(remote6.revision, 6);

    // 11. 归档：不再出现在已评审可运行清单
    let archive: Value = client
        .post(format!("{}/api/v1/test-cases/{case1}/archive", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-1\"")
        .json(&json!({ "expected_revision": 1, "reason": "obsolete case" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(archive["data"]["case"]["archived"], true);

    let reviewed: Value = client
        .get(format!("{}/api/v1/test/cases", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!reviewed["data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["id"] == case1.as_str()));

    // 12. 已冻结运行仍保持创建时的修订与标题
    let report: Value = client
        .get(format!("{}/api/v1/test/runs/{run_id}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let frozen0 = report["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["case_id"] == case0.as_str())
        .unwrap();
    assert_eq!(frozen0["case_revision"], 3);
    assert_eq!(frozen0["title"], "Synced Edit V3");

    cleanup_p0305_artifacts(&h.admin_pool, &[&run_id]).await;
}

#[tokio::test]
async fn case_edit_agent_proposal_apply_stale_and_three_way_merge_acceptance() {
    let h = setup_harness().await;
    let client = Client::new();
    let project = LocalScenarioIds::PROJECT_WEB_PILOT;
    let token_maint = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let token_qa = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_A).await;
    let token_outside = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_OUTSIDE_QA).await;
    let unique = ulid::Ulid::generate().to_string().to_lowercase();

    // 1. 导入需求 -> 2 条草稿用例
    let import_body: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "doc_token": format!("doc_agent_edit_{unique}"), "revision": "rev-1" }))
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
    assert_eq!(case_ids.len(), 2);
    let case0 = case_ids[0].clone();
    let case1 = case_ids[1].clone();
    let original_title = import_body["data"]["draft_cases"][0]["title"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. 创建对话会话（作用范围限定为 case0）并发送修改指令 -> 只生成提案，不改库
    let session: Value = client
        .post(format!(
            "{}/api/v1/prd/{prd_id}/case-edit-sessions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case0] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = session["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(session["data"]["agent_name"], "测试用例修改 Agent");

    let after_message: Value = client
        .post(format!(
            "{}/api/v1/case-edit-sessions/{session_id}/messages",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "content": "新标题：Agent 提案标题；断言：visible_text:agent" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let proposal = &after_message["data"]["proposal"];
    let proposal_id = proposal["id"].as_str().unwrap().to_string();
    let items = proposal["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let item_id = items[0]["item_id"].as_str().unwrap().to_string();
    assert_eq!(items[0]["action"], "update");
    assert_eq!(items[0]["case_id"], case0.as_str());
    assert_eq!(items[0]["base_revision"], 1);
    assert_eq!(items[0]["before"]["title"], original_title);
    assert_eq!(items[0]["after"]["title"], "Agent 提案标题");
    assert_eq!(items[0]["stale"], false);

    // 提案尚未应用：用例仍为修订 1 与原标题
    let docs: Value = client
        .get(format!("{}/api/v1/prd", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let prd = docs["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["prd_document_id"] == prd_id.as_str())
        .unwrap();
    let c0 = prd["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["test_case_id"] == case0.as_str())
        .unwrap();
    assert_eq!(c0["revision"], 1);
    assert_eq!(c0["title"], original_title);

    // 3. 越权：QA 无 requirements.edit；同项目其他用户不可见他人会话；跨租户不可发现
    let qa_send = client
        .post(format!(
            "{}/api/v1/case-edit-sessions/{session_id}/messages",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_qa}"))
        .header("X-Project-Id", project)
        .json(&json!({ "content": "QA 越权修改" }))
        .send()
        .await
        .unwrap();
    assert_eq!(qa_send.status(), StatusCode::FORBIDDEN);

    let qa_get = client
        .get(format!(
            "{}/api/v1/case-edit-sessions/{session_id}",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_qa}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap();
    assert_eq!(qa_get.status(), StatusCode::NOT_FOUND);

    let outside_create = client
        .post(format!(
            "{}/api/v1/prd/{prd_id}/case-edit-sessions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_outside}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case0] }))
        .send()
        .await
        .unwrap();
    assert_eq!(outside_create.status(), StatusCode::NOT_FOUND);

    // 4. 应用提案：生成新修订并记录来源 agent_edit
    let apply: Value = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{proposal_id}/apply",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "item_ids": [item_id] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        apply["data"]["applied_item_ids"].as_array().unwrap().len(),
        1
    );
    assert_eq!(apply["data"]["proposal"]["status"], "applied");
    assert!(apply["data"]["conflicts"].as_array().unwrap().is_empty());

    let revisions: Value = client
        .get(format!(
            "{}/api/v1/test-cases/{case0}/revisions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let revs = revisions["data"].as_array().unwrap();
    assert_eq!(revs[0]["revision"], 2);
    assert_eq!(revs[0]["source"], "agent_edit");
    assert_eq!(revs[0]["title"], "Agent 提案标题");
    assert_eq!(revs[1]["revision"], 1);

    // 5. 陈旧的提案：人工先改为修订 3，再应用基于修订 2 的提案 -> 409 且不覆盖
    let session2: Value = client
        .post(format!(
            "{}/api/v1/prd/{prd_id}/case-edit-sessions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case0] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session2_id = session2["data"]["id"].as_str().unwrap().to_string();
    let msg2: Value = client
        .post(format!(
            "{}/api/v1/case-edit-sessions/{session2_id}/messages",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "content": "新标题：Stale 提案" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let stale_proposal_id = msg2["data"]["proposal"]["id"].as_str().unwrap().to_string();
    assert_eq!(msg2["data"]["proposal"]["items"][0]["base_revision"], 2);

    let human_edit: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-2\"")
        .json(&json!({ "expected_revision": 2, "title": "Human Wins" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(human_edit["data"]["case"]["revision"], 3);

    let stale_apply = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{stale_proposal_id}/apply",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_apply.status(), StatusCode::CONFLICT);

    let partial_apply: Value = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{stale_proposal_id}/apply",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "allow_partial": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(partial_apply["data"]["applied_item_ids"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        partial_apply["data"]["conflicts"][0]["reason"],
        "revision_mismatch"
    );

    let docs_after_human: Value = client
        .get(format!("{}/api/v1/prd", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let c0_after_human = docs_after_human["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["prd_document_id"] == prd_id.as_str())
        .unwrap()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["test_case_id"] == case0.as_str())
        .unwrap();
    assert_eq!(c0_after_human["revision"], 3);
    assert_eq!(c0_after_human["title"], "Human Wins");

    // 6. 拒绝提案后不可再应用
    let rejected: Value = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{stale_proposal_id}/reject",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rejected["data"]["proposal"]["status"], "rejected");
    let apply_rejected = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{stale_proposal_id}/apply",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(apply_rejected.status(), StatusCode::CONFLICT);

    // 7. 新增用例提案 -> 应用后生成私有草稿
    let session3: Value = client
        .post(format!(
            "{}/api/v1/prd/{prd_id}/case-edit-sessions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case0] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session3_id = session3["data"]["id"].as_str().unwrap().to_string();
    let create_msg: Value = client
        .post(format!(
            "{}/api/v1/case-edit-sessions/{session3_id}/messages",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "content": "新增用例：Agent 新增登录用例；断言：visible_text:login" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let create_proposal = &create_msg["data"]["proposal"];
    assert_eq!(create_proposal["items"][0]["action"], "create");
    assert_eq!(
        create_proposal["items"][0]["after"]["title"],
        "Agent 新增登录用例"
    );
    let create_apply: Value = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{}/apply",
            h.base_url,
            create_proposal["id"].as_str().unwrap()
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        create_apply["data"]["applied_item_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 8. 归档提案 -> case1 归档且不再进入已评审清单
    let session4: Value = client
        .post(format!(
            "{}/api/v1/prd/{prd_id}/case-edit-sessions",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case1] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session4_id = session4["data"]["id"].as_str().unwrap().to_string();
    let archive_msg: Value = client
        .post(format!(
            "{}/api/v1/case-edit-sessions/{session4_id}/messages",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "content": format!("归档：{case1}") }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let archive_proposal = &archive_msg["data"]["proposal"];
    assert_eq!(archive_proposal["items"][0]["action"], "archive");
    let archive_apply: Value = client
        .post(format!(
            "{}/api/v1/case-change-proposals/{}/apply",
            h.base_url,
            archive_proposal["id"].as_str().unwrap()
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        archive_apply["data"]["applied_item_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 9. 三方合并冲突：基线同步后本地修改未同步 + 飞书远端修改
    let approve: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/requirement-baselines",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": format!("BL-AGENT-{unique}"),
            "case_ids": [case0],
            "base_app_token": "app_agent_base",
            "base_table_id": "tbl_agent_cases"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let record_id = approve["data"]["sync_results"][0]["base_record_id"]
        .as_str()
        .unwrap()
        .to_string();

    h.base_stub.set_fault_mode(StubBaseFaultMode::Unavailable);
    let local_edit: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-3\"")
        .json(&json!({ "expected_revision": 3, "title": "Local V4" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(local_edit["data"]["case"]["revision"], 4);
    assert_eq!(local_edit["data"]["sync"]["state"], "retryable");

    let pull_conflict = client
        .post(format!("{}/api/v1/feishu/cases/pull-latest", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({
            "base_record_id": record_id,
            "new_title": "Remote V5",
            "new_steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:remote" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pull_conflict.status(), StatusCode::CONFLICT);

    let conflict_op_key = format!("base_sync:{case0}:rev4");
    let conflict_detail: Value = client
        .get(format!(
            "{}/api/v1/projects/{project}/sync-operations/{conflict_op_key}/conflict",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(conflict_detail["data"]["base"]["title"], "Human Wins");
    assert_eq!(conflict_detail["data"]["base"]["revision"], 3);
    assert_eq!(conflict_detail["data"]["local"]["title"], "Local V4");
    assert_eq!(conflict_detail["data"]["local"]["revision"], 4);
    assert_eq!(conflict_detail["data"]["remote"]["title"], "Remote V5");

    h.base_stub.set_fault_mode(StubBaseFaultMode::Normal);
    let merged: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/sync-operations/{conflict_op_key}/resolve",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "resolution": "use_merged",
            "merged_title": "Merged Title",
            "merged_steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:merged" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(merged["data"]["case"]["revision"], 5);
    assert_eq!(merged["data"]["case"]["title"], "Merged Title");
    assert_eq!(merged["data"]["sync"]["state"], "succeeded");
    let remote = h.base_stub.record_fields(&record_id).unwrap();
    assert_eq!(remote.title, "Merged Title");
    assert_eq!(remote.revision, 5);
}

struct RecordingExecutor {
    outcome: String,
    verdict_reason: String,
    seen: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl WebStepExecutor for RecordingExecutor {
    async fn execute_step(&self, input: StepExecInput) -> Result<StepExecOutcome, StepExecFault> {
        self.seen
            .lock()
            .map_err(|_| StepExecFault::NotExecuted("seen lock poisoned".to_string()))?
            .push(input.assertion.clone());
        Ok(StepExecOutcome {
            outcome: self.outcome.clone(),
            verdict_reason: self.verdict_reason.clone(),
            screenshot_png: None,
            environment_fingerprint: None,
        })
    }
}

#[tokio::test]
async fn preflight_cache_first_execution_and_script_failure_auto_proposal_acceptance() {
    let h = setup_harness().await;
    let client = Client::new();
    let project = LocalScenarioIds::PROJECT_WEB_PILOT;
    let token_maint = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let unique = ulid::Ulid::generate().to_string().to_lowercase();

    // 1. 导入需求 -> 2 条草稿用例（默认断言均受支持）
    let import_body: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "doc_token": format!("doc_preflight_{unique}"), "revision": "rev-1" }))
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
    let case0 = case_ids[0].clone();
    let case1 = case_ids[1].clone();

    let preflight_ok: Value = client
        .post(format!(
            "{}/api/v1/test-cases/{case0}/preflight",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preflight_ok["data"]["executable"], true);
    let normalized_assertion = preflight_ok["data"]["normalized_assertion"]
        .as_str()
        .unwrap();
    assert!(
        normalized_assertion.starts_with("title_equals:")
            || normalized_assertion.starts_with("visible_text:"),
        "unexpected normalized assertion: {normalized_assertion}"
    );

    // 2. 改成执行器不支持的断言 -> 校验不通过，且创建运行在排队前被 422 拦截
    let unsupported_edit: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-1\"")
        .json(&json!({
            "expected_revision": 1,
            "steps_spec": [{ "step": 1, "action": "assert", "assertion": "selector_exists:#login" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unsupported_edit["data"]["case"]["revision"], 2);

    let preflight_bad: Value = client
        .post(format!(
            "{}/api/v1/test-cases/{case0}/preflight",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(preflight_bad["data"]["executable"], false);
    assert_eq!(
        preflight_bad["data"]["errors"][0]["code"],
        "ASSERTION_UNSUPPORTED"
    );

    let approve: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/requirement-baselines",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": format!("BL-PREFLIGHT-{unique}"),
            "case_ids": case_ids,
            "base_app_token": "app_preflight_base",
            "base_table_id": "tbl_preflight_cases"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(approve["data"]["sync_results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["state"] == "succeeded"));

    let blocked_run = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header(
            "Idempotency-Key",
            format!("idem_preflight_blocked_{unique}"),
        )
        .json(&json!({
            "name": "Preflight Blocked Run",
            "case_ids": [case0],
            "environment_version": "test-v1",
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_run.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // 3. 修正为可执行断言并清空缓存，验证首次编译落缓存、二次命中缓存
    let fixed_edit: Value = client
        .patch(format!("{}/api/v1/test-cases/{case0}", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("If-Match", "\"rev-2\"")
        .json(&json!({
            "expected_revision": 2,
            "steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:healthy" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fixed_edit["data"]["case"]["revision"], 3);
    sqlx::query("DELETE FROM test_action_caches WHERE tenant_id = $1 AND test_case_id = $2")
        .bind(LocalScenarioIds::TENANT_PILOT)
        .bind(&case0)
        .execute(&h.admin_pool)
        .await
        .unwrap();

    let create_and_execute = |run_name: String, idem: String, outcome: String, reason: String| {
        let client = client.clone();
        let base_url = h.base_url.clone();
        let token = token_maint.clone();
        let case_id = case0.clone();
        let state = h.state.clone();
        async move {
            let created: Value = client
                .post(format!("{base_url}/api/v1/test/runs"))
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header("X-Project-Id", project)
                .header("Idempotency-Key", idem)
                .json(&json!({
                    "name": run_name,
                    "case_ids": [case_id],
                    "environment_version": "test-v1",
                    "max_duration_seconds": 1800
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let run_id = created["data"]["test_run_id"].as_str().unwrap().to_string();
            let claimed = state
                .test_runs
                .worker_claim_run(
                    LocalScenarioIds::TENANT_PILOT,
                    project,
                    Some(&run_id),
                    "worker-preflight",
                    &format!("slot-pf-{}", ulid::Ulid::generate()),
                    Duration::seconds(60),
                )
                .await
                .unwrap()
                .expect("claim run");
            let seen = Arc::new(Mutex::new(Vec::new()));
            let exec = RecordingExecutor {
                outcome,
                verdict_reason: reason,
                seen: seen.clone(),
            };
            let step = state
                .test_runs
                .worker_execute_next_step(&claimed, &exec, "http://127.0.0.1/")
                .await
                .unwrap();
            let seen_assertions = seen.lock().unwrap().clone();
            (run_id, step, seen_assertions)
        }
    };

    let (run1, step1, seen1) = create_and_execute(
        "Cache Compile Run".to_string(),
        format!("idem_cache_compile_{unique}"),
        "passed".to_string(),
        "visible text contained 'healthy'".to_string(),
    )
    .await;
    assert!(matches!(
        step1,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "passed"
    ));
    assert_eq!(seen1, vec!["visible_text:healthy".to_string()]);
    let cache_after_compile: (i32, i32, String, Value) = sqlx::query_as(
        "SELECT hit_count, heal_count, status, steps_cache
         FROM test_action_caches
         WHERE tenant_id = $1 AND test_case_id = $2 AND platform = 'web' AND cache_version = 3",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(&case0)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(cache_after_compile.0, 0);
    assert_eq!(cache_after_compile.1, 0);
    assert_eq!(cache_after_compile.2, "valid");
    assert_eq!(cache_after_compile.3["assertion"], "visible_text:healthy");

    let (run2, step2, _seen2) = create_and_execute(
        "Cache Hit Run".to_string(),
        format!("idem_cache_hit_{unique}"),
        "passed".to_string(),
        "visible text contained 'healthy'".to_string(),
    )
    .await;
    assert!(matches!(
        step2,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "passed"
    ));
    let hit_count: i32 = sqlx::query_scalar(
        "SELECT hit_count FROM test_action_caches
         WHERE tenant_id = $1 AND test_case_id = $2 AND platform = 'web' AND cache_version = 3",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(&case0)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(hit_count, 1);

    // 4. 缓存与冻结步骤不一致时回退重编译并累计 heal_count
    sqlx::query(
        "UPDATE test_action_caches
         SET steps_cache = $3, status = 'valid'
         WHERE tenant_id = $1 AND test_case_id = $2 AND platform = 'web' AND cache_version = 3",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(&case0)
    .bind(json!({
        "assertion": "visible_text:stale",
        "steps_spec": [{ "step": 1, "action": "assert", "assertion": "visible_text:stale" }]
    }))
    .execute(&h.admin_pool)
    .await
    .unwrap();
    let (run3, step3, seen3) = create_and_execute(
        "Cache Heal Run".to_string(),
        format!("idem_cache_heal_{unique}"),
        "passed".to_string(),
        "visible text contained 'healthy'".to_string(),
    )
    .await;
    assert!(matches!(
        step3,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "passed"
    ));
    assert_eq!(seen3, vec!["visible_text:healthy".to_string()]);
    let (heal_count, restored_assertion): (i32, String) = sqlx::query_as(
        "SELECT heal_count, steps_cache->>'assertion'
         FROM test_action_caches
         WHERE tenant_id = $1 AND test_case_id = $2 AND platform = 'web' AND cache_version = 3",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(&case0)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(heal_count, 1);
    assert_eq!(restored_assertion, "visible_text:healthy");

    // 5. 脚本类失败 -> 自动生成待确认修改提案，并在报告标注归因
    let (run4, step4, _seen4) = create_and_execute(
        "Script Issue Run".to_string(),
        format!("idem_script_issue_{unique}"),
        "failed".to_string(),
        "unsupported deterministic assertion 'selector_exists:#login'".to_string(),
    )
    .await;
    assert!(matches!(
        step4,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "failed"
    ));
    let auto_proposal: Option<(String, String, Value)> = sqlx::query_as(
        "SELECT id, status, items FROM case_change_proposals
         WHERE tenant_id = $1 AND project_id = $2 AND owner_user_id = $3
           AND summary LIKE '执行失败自动提案：%'
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(LocalScenarioIds::USER_MAINTAINER)
    .fetch_optional(&h.admin_pool)
    .await
    .unwrap();
    let (proposal_id, proposal_status, items) = auto_proposal.expect("auto fix proposal created");
    assert_eq!(proposal_status, "pending");
    assert_eq!(items[0]["action"], "update");
    assert_eq!(items[0]["case_id"], case0.as_str());
    assert_eq!(
        items[0]["after"]["steps_spec"][0]["assertion"],
        "visible_text:ok"
    );

    let report: Value = client
        .get(format!("{}/api/v1/test/runs/{run4}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        report["data"]["items"][0]["failure_category"],
        "script_issue"
    );
    assert_eq!(report["data"]["items"][0]["latest_outcome"], "failed");

    // 6. 产品缺陷类失败不自动修改用例（不产生新提案）
    let create_case1_run: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .header("Idempotency-Key", format!("idem_defect_run_{unique}"))
        .json(&json!({
            "name": "Product Defect Run",
            "case_ids": [case1],
            "environment_version": "test-v1",
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run5 = create_case1_run["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let claimed5 = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            project,
            Some(&run5),
            "worker-preflight",
            &format!("slot-pf-{}", ulid::Ulid::generate()),
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim defect run");
    let defect_exec = RecordingExecutor {
        outcome: "failed".to_string(),
        verdict_reason: "visible text did not contain 'healthy'".to_string(),
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let step5 = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed5, &defect_exec, "http://127.0.0.1/")
        .await
        .unwrap();
    assert!(matches!(
        step5,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "failed"
    ));
    let proposal_for_case1: Option<String> = sqlx::query_scalar(
        "SELECT id FROM case_change_proposals
         WHERE tenant_id = $1 AND project_id = $2 AND owner_user_id = $3
           AND items::text LIKE $4
         LIMIT 1",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(LocalScenarioIds::USER_MAINTAINER)
    .bind(format!("%{case1}%"))
    .fetch_optional(&h.admin_pool)
    .await
    .unwrap();
    assert!(
        proposal_for_case1.is_none(),
        "product defect must not auto-generate case edit proposal"
    );
    let report5: Value = client
        .get(format!("{}/api/v1/test/runs/{run5}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        report5["data"]["items"][0]["failure_category"],
        "product_defect"
    );
    let _ = proposal_id;

    cleanup_p0305_artifacts(&h.admin_pool, &[&run1, &run2, &run3, &run4, &run5]).await;
}

struct HealThenPassExecutor {
    calls: Mutex<usize>,
    seen: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl WebStepExecutor for HealThenPassExecutor {
    async fn execute_step(&self, input: StepExecInput) -> Result<StepExecOutcome, StepExecFault> {
        let mut calls = self
            .calls
            .lock()
            .map_err(|_| StepExecFault::NotExecuted("calls lock poisoned".to_string()))?;
        *calls += 1;
        self.seen
            .lock()
            .map_err(|_| StepExecFault::NotExecuted("seen lock poisoned".to_string()))?
            .push(input.assertion.clone());
        if *calls == 1 {
            Ok(StepExecOutcome {
                outcome: "failed".to_string(),
                verdict_reason: "unsupported deterministic assertion 'legacy'".to_string(),
                screenshot_png: None,
                environment_fingerprint: None,
            })
        } else {
            Ok(StepExecOutcome {
                outcome: "passed".to_string(),
                verdict_reason: format!("healed assertion passed: {}", input.assertion),
                screenshot_png: None,
                environment_fingerprint: None,
            })
        }
    }
}

struct AlwaysScriptFailExecutor;

#[async_trait::async_trait]
impl WebStepExecutor for AlwaysScriptFailExecutor {
    async fn execute_step(&self, _input: StepExecInput) -> Result<StepExecOutcome, StepExecFault> {
        Ok(StepExecOutcome {
            outcome: "failed".to_string(),
            verdict_reason: "unsupported deterministic assertion 'legacy'".to_string(),
            screenshot_png: None,
            environment_fingerprint: None,
        })
    }
}

#[tokio::test]
async fn llm_healing_metrics_eval_and_device_schedule_preview_acceptance() {
    let h = setup_harness().await;
    let client = Client::new();
    let project = LocalScenarioIds::PROJECT_WEB_PILOT;
    let token_maint = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let unique = ulid::Ulid::generate().to_string().to_lowercase();

    // 1. 用例修改 Agent 黄金集评估（确定性桩）
    let eval_resp: Value = client
        .post(format!("{}/api/v1/case-edit-agent/eval", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(eval_resp["data"]["total"], 3);
    assert_eq!(eval_resp["data"]["pass_rate"], 1.0);

    // 2. 导入需求并确认基线，使用例可被测试运行冻结
    let import_body: Value = client
        .post(format!("{}/api/v1/prd/import-feishu", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "doc_token": format!("doc_heal_{unique}"), "revision": "rev-1" }))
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
    let case0 = case_ids[0].clone();
    let approve: Value = client
        .post(format!(
            "{}/api/v1/projects/{project}/requirement-baselines",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .json(&json!({
            "prd_document_id": prd_id,
            "baseline_no": format!("BL-HEAL-{unique}"),
            "case_ids": case_ids,
            "base_app_token": "app_heal_base",
            "base_table_id": "tbl_heal_cases"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(approve["data"]["sync_results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["state"] == "succeeded"));

    let create_run = |idem: String| {
        let client = client.clone();
        let base_url = h.base_url.clone();
        let token = token_maint.clone();
        let case_id = case0.clone();
        async move {
            let body: Value = client
                .post(format!("{base_url}/api/v1/test/runs"))
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .header("X-Project-Id", project)
                .header("Idempotency-Key", idem)
                .json(&json!({
                    "name": "Healing Acceptance Run",
                    "case_ids": [case_id],
                    "environment_version": "test-v1",
                    "max_duration_seconds": 1800
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            body["data"]["test_run_id"].as_str().unwrap().to_string()
        }
    };

    // 3. 确定性执行脚本失败 -> LLM 自愈兜底一次 -> 通过，并写入执行路径/缓存/用量
    let run1 = create_run(format!("idem_heal_pass_{unique}")).await;
    let claimed1 = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            project,
            Some(&run1),
            "worker-heal",
            &format!("slot-heal-{}", ulid::Ulid::generate()),
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim run1");
    let heal_exec = HealThenPassExecutor {
        calls: Mutex::new(0),
        seen: Mutex::new(Vec::new()),
    };
    let step1 = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed1, &heal_exec, "http://127.0.0.1/")
        .await
        .unwrap();
    assert!(matches!(
        step1,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "passed"
    ));
    let seen = heal_exec.seen.lock().unwrap().clone();
    assert_eq!(
        seen.len(),
        2,
        "deterministic attempt then single healed retry"
    );
    assert_eq!(seen[1], "visible_text:healed");

    let report1: Value = client
        .get(format!("{}/api/v1/test/runs/{run1}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let item1 = &report1["data"]["items"][0];
    assert_eq!(item1["latest_outcome"], "passed");
    assert_eq!(item1["execution_path"], "llm_healed");
    assert!(item1["verdict_reason"]
        .as_str()
        .unwrap()
        .starts_with("healed by llm:"));

    let (cache_assertion, heal_count, cache_status): (String, i32, String) = sqlx::query_as(
        "SELECT steps_cache->>'assertion', heal_count, status
         FROM test_action_caches
         WHERE tenant_id = $1 AND test_case_id = $2 AND platform = 'web' AND cache_version = 1",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(&case0)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(cache_assertion, "visible_text:healed");
    assert_eq!(heal_count, 1);
    assert_eq!(cache_status, "valid");
    let usage_rows: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM usage_ledger
         WHERE tenant_id = $1 AND project_id = $2 AND resource_kind = 'llm.web_heal' AND ref_run_id = $3",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(&run1)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(usage_rows, 1);

    let metrics: Value = client
        .get(format!("{}/api/v1/test/execution-metrics", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let attempts_by_path = metrics["data"]["attempts_by_path"].as_array().unwrap();
    assert!(attempts_by_path.iter().any(|row| {
        row["execution_path"] == "llm_healed" && row["attempts"].as_i64().unwrap_or(0) >= 1
    }));
    let llm_usage = metrics["data"]["llm_usage"].as_array().unwrap();
    assert!(llm_usage.iter().any(|row| {
        row["resource_kind"] == "llm.web_heal" && row["calls"].as_f64().unwrap_or(0.0) >= 1.0
    }));

    // 4. 单次运行 LLM 自愈预算耗尽后保持确定性失败，不再调用模型
    let run2 = create_run(format!("idem_heal_budget_{unique}")).await;
    let claimed2 = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            project,
            Some(&run2),
            "worker-heal",
            &format!("slot-heal-{}", ulid::Ulid::generate()),
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim run2");
    let frozen_id: String = sqlx::query_scalar(
        "SELECT id FROM test_run_frozen_items WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3 LIMIT 1",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(&run2)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    for attempt_no in 101..106 {
        sqlx::query(
            "INSERT INTO test_run_item_attempts
                (id, tenant_id, project_id, test_run_id, frozen_item_id, attempt_no, call_uid,
                 outcome, verdict_reason, execution_path, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'passed', 'prior heal', 'llm_healed', NOW())",
        )
        .bind(format!("att_budget_{unique}_{attempt_no}"))
        .bind(LocalScenarioIds::TENANT_PILOT)
        .bind(project)
        .bind(&run2)
        .bind(&frozen_id)
        .bind(attempt_no)
        .bind(format!("call:budget:{attempt_no}"))
        .execute(&h.admin_pool)
        .await
        .unwrap();
    }
    let step2 = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed2, &AlwaysScriptFailExecutor, "http://127.0.0.1/")
        .await
        .unwrap();
    assert!(matches!(
        step2,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "failed"
    ));
    let report2: Value = client
        .get(format!("{}/api/v1/test/runs/{run2}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report2["data"]["items"][0]["latest_outcome"], "failed");
    let real_attempt_path: String = sqlx::query_scalar(
        "SELECT execution_path FROM test_run_item_attempts
         WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3
           AND verdict_reason LIKE 'unsupported deterministic%'
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(&run2)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(real_attempt_path, "deterministic");
    let usage_run2: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM usage_ledger WHERE ref_run_id = $1 AND resource_kind = 'llm.web_heal'",
    )
    .bind(&run2)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    assert_eq!(usage_run2, 0);

    // 4b. 冻结步骤预检失败（脚本类）也必须进入 LLM 自愈兜底，而不是绕过自愈
    let run_pf = create_run(format!("idem_heal_preflight_{unique}")).await;
    let claimed_pf = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            project,
            Some(&run_pf),
            "worker-heal",
            &format!("slot-heal-{}", ulid::Ulid::generate()),
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim run_pf");
    let frozen_pf: String = sqlx::query_scalar(
        "SELECT id FROM test_run_frozen_items WHERE tenant_id = $1 AND project_id = $2 AND test_run_id = $3 LIMIT 1",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(&run_pf)
    .fetch_one(&h.admin_pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE test_run_frozen_items SET frozen_steps = $4
         WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(&frozen_pf)
    .bind(json!([{"step": 1, "action": "assert", "assertion": "selector_exists:#login"}]))
    .execute(&h.admin_pool)
    .await
    .unwrap();
    let pf_seen = Arc::new(Mutex::new(Vec::new()));
    let pf_exec = RecordingExecutor {
        outcome: "passed".to_string(),
        verdict_reason: "visible text contained 'healthy'".to_string(),
        seen: pf_seen.clone(),
    };
    let step_pf = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed_pf, &pf_exec, "http://127.0.0.1/")
        .await
        .unwrap();
    assert!(matches!(
        step_pf,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "passed"
    ));
    assert_eq!(
        pf_seen.lock().unwrap().clone(),
        vec!["visible_text:healed".to_string()]
    );
    let report_pf: Value = client
        .get(format!("{}/api/v1/test/runs/{run_pf}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        report_pf["data"]["items"][0]["execution_path"],
        "llm_healed"
    );
    assert!(report_pf["data"]["items"][0]["verdict_reason"]
        .as_str()
        .unwrap()
        .starts_with("healed by llm:"));

    // 5. 设备池排程预览：健康在线设备获得分配；温度过高设备被跳过并给出原因
    let edge = format!("edge_sched_{unique}");
    let device = format!("dev_sched_{unique}");
    sqlx::query(
        "INSERT INTO edge_agents (id, tenant_id, project_id, owner_user_id, hostname, os_type, token_hash)
         VALUES ($1, $2, $3, $4, 'synthetic-sched', 'macos', $1)",
    )
    .bind(&edge)
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(LocalScenarioIds::USER_MAINTAINER)
    .execute(&h.admin_pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO devices (id, tenant_id, project_id, edge_agent_id, device_uid, name, platform,
                              owner_user_id, visibility_scope, registry_state, status,
                              temperature_celsius, battery_percent)
         VALUES ($1, $2, $3, $4, $1, $1, 'web', $5, 'project', 'registered', 'online', 30.0, 80)",
    )
    .bind(&device)
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(project)
    .bind(&edge)
    .bind(LocalScenarioIds::USER_MAINTAINER)
    .execute(&h.admin_pool)
    .await
    .unwrap();
    h.state
        .events
        .mark_edge_agent_online(
            LocalScenarioIds::TENANT_PILOT,
            &edge,
            "http://127.0.0.1:19999",
        )
        .await;

    let plan_ok: Value = client
        .post(format!("{}/api/v1/device-agent/schedule/plan", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case0], "priorities": { case0.clone(): 9 } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        plan_ok["data"]["assignments"][0]["device_id"],
        device.as_str()
    );
    assert_eq!(plan_ok["data"]["assignments"][0]["priority"], 9);

    sqlx::query("UPDATE devices SET temperature_celsius = 45.0 WHERE id = $1")
        .bind(&device)
        .execute(&h.admin_pool)
        .await
        .unwrap();
    let plan_hot: Value = client
        .post(format!("{}/api/v1/device-agent/schedule/plan", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_maint}"))
        .header("X-Project-Id", project)
        .json(&json!({ "case_ids": [case0] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(plan_hot["data"]["assignments"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        plan_hot["data"]["unassigned"][0]["reason"],
        "temperature_too_high"
    );

    let _ = h
        .state
        .events
        .clear_edge_agent_online(LocalScenarioIds::TENANT_PILOT, &edge)
        .await;
    let _ = sqlx::query("DELETE FROM devices WHERE id = $1")
        .bind(&device)
        .execute(&h.admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM edge_agents WHERE id = $1")
        .bind(&edge)
        .execute(&h.admin_pool)
        .await;
    cleanup_p0305_artifacts(&h.admin_pool, &[&run1, &run2]).await;
}
