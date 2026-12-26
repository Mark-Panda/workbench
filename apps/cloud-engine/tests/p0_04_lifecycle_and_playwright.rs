use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Html;
use axum::routing::get;
use axum::Router;
use chrono::{Duration, Utc};
use cloud_engine::config::AppConfig;
use cloud_engine::error::AppError;
use cloud_engine::infra::clock::ManualClock;
use cloud_engine::infra::db::{connect_pool, run_migrations, verify_non_privileged_app_role};
use cloud_engine::infra::events::{EventBus, RunStreamFrame};
use cloud_engine::infra::mail::InMemoryMailDelivery;
use cloud_engine::infra::seed::{run_idempotent_dev_seed, LocalScenarioIds};
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::modules::test_runs::executor::{
    PlaywrightWebExecutor, StepExecFault, StepExecInput, StepExecOutcome, WebStepExecutor,
};
use cloud_engine::modules::test_runs::service::StepDispatchResult;
use cloud_engine::{build_api_router, AppState};
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, ETAG, IF_MATCH};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use shared_protocol::{ProgressEventDto, RunCountsDto, RunStatus, RunSummaryDto, VisibilityScope};
use tokio::net::TcpListener;
use tokio::sync::Notify;

struct P04Harness {
    base_url: String,
    state: AppState,
    admin_pool: sqlx::PgPool,
    clock: Arc<ManualClock>,
    server_handle: tokio::task::JoinHandle<()>,
}

impl Drop for P04Harness {
    fn drop(&mut self) {
        self.server_handle.abort();
    }
}

async fn setup_p04_harness() -> P04Harness {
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
    let state = AppState::new_with_clock(config, app_pool, storage, events, mail, clock.clone());
    let router = build_api_router(state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    P04Harness {
        base_url: format!("http://{addr}"),
        state,
        admin_pool,
        clock,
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

/// 启动可控的本地 Web Pilot 测试目标应用（满足 `p0-local-scenario.json` 两条确定性断言）。
async fn spawn_local_pilot_web_target() -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new().route(
        "/",
        get(|| async {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-workbench-env-version",
                HeaderValue::from_static("test-v1"),
            );
            headers.insert(
                "x-workbench-artifact-digest",
                HeaderValue::from_static(
                    "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                ),
            );
            (
                headers,
                Html(
                    "<!doctype html><html><head><title>Workbench Pilot</title></head>\
                     <body><main><h1>AI Workbench Pilot Target</h1><p id=\"status\">healthy</p></main></body></html>",
                ),
            )
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind pilot app");
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/"), handle)
}

/// 可编程测试执行器，用于 AC-04 重试计数与 AC-07 故障/丢回执/旧执行代注入。
struct ScriptedExecutor {
    calls: AtomicUsize,
    outcomes: Vec<Result<StepExecOutcome, StepExecFault>>,
}

impl ScriptedExecutor {
    fn new(outcomes: Vec<Result<StepExecOutcome, StepExecFault>>) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            outcomes,
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl WebStepExecutor for ScriptedExecutor {
    async fn execute_step(&self, _input: StepExecInput) -> Result<StepExecOutcome, StepExecFault> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        self.outcomes.get(idx).cloned().unwrap_or_else(|| {
            Ok(StepExecOutcome {
                outcome: "passed".to_string(),
                verdict_reason: "default scripted pass".to_string(),
                screenshot_png: None,
                environment_fingerprint: None,
            })
        })
    }
}

/// 挂起型测试执行器，用于 AC-07 精确模拟 Worker-1 在步骤执行中卡死并被 Worker-2 接管。
struct BarrierExecutor {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl WebStepExecutor for BarrierExecutor {
    async fn execute_step(&self, _input: StepExecInput) -> Result<StepExecOutcome, StepExecFault> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(StepExecOutcome {
            outcome: "passed".to_string(),
            verdict_reason: "stale worker finished late".to_string(),
            screenshot_png: None,
            environment_fingerprint: None,
        })
    }
}

async fn cleanup_test_runs(admin_pool: &sqlx::PgPool, run_ids: &[&str]) {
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
async fn p0_04_ac04_realtime_progress_redis_rebuild_dedup_and_retry_denominator() {
    let h = setup_p04_harness().await;
    let client = Client::new();
    let token_a = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_A).await;

    // 1. CI 发起共享运行，冻结 2 项已审阅用例
    let idem_key = format!("idem_ac04_{}", ulid::Ulid::generate());
    let create_resp = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header("X-API-Key", LocalScenarioIds::DEV_CI_API_KEY)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &idem_key)
        .json(&json!({
            "name": "AC-04 Shared 2-Case Run",
            "case_ids": [LocalScenarioIds::CASE_TITLE, LocalScenarioIds::CASE_HEALTH],
            "environment_version": "test-v1",
            "max_duration_seconds": 3600
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::ACCEPTED);
    let created: Value = create_resp.json().await.unwrap();
    let run_id = created["data"]["test_run_id"].as_str().unwrap().to_string();

    // 2. 获取初始快照与游标
    let snap1: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap1["data"]["run"]["counts"]["total"], 2);
    let cursor_before_flush = snap1["data"]["stream_cursor"].as_str().unwrap().to_string();

    // 3. 执行第 1 项并模拟首跑失败（first_outcome = failed）
    let claimed = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&run_id),
            "worker-ac04",
            &format!("slot-ac04-{}", ulid::Ulid::generate()),
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim run");

    let exec_fail_then_pass = ScriptedExecutor::new(vec![
        Ok(StepExecOutcome {
            outcome: "failed".to_string(),
            verdict_reason: "first attempt transient failure".to_string(),
            screenshot_png: None,
            environment_fingerprint: None,
        }),
        Ok(StepExecOutcome {
            outcome: "passed".to_string(),
            verdict_reason: "retry attempt passed".to_string(),
            screenshot_png: None,
            environment_fingerprint: None,
        }),
        Ok(StepExecOutcome {
            outcome: "passed".to_string(),
            verdict_reason: "second case passed".to_string(),
            screenshot_png: None,
            environment_fingerprint: None,
        }),
    ]);

    let step1 = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed, &exec_fail_then_pass, "http://127.0.0.1/")
        .await
        .unwrap();
    let failed_item_id = match step1 {
        StepDispatchResult::StepCompleted {
            frozen_item_id,
            outcome,
            ..
        } => {
            assert_eq!(outcome, "failed");
            frozen_item_id
        }
        other => panic!("expected StepCompleted(failed), got {other:?}"),
    };

    // 4. 删除 Redis Stream 状态模拟 Redis 清空/重建 -> 旧游标触发 resync_required
    h.state
        .events
        .delete_run_stream(LocalScenarioIds::TENANT_PILOT, &run_id)
        .await;

    let resync_sse = client
        .get(format!(
            "{}/api/v1/test/runs/{run_id}/progress-stream",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Last-Event-ID", &cursor_before_flush)
        .send()
        .await
        .unwrap();
    assert_eq!(resync_sse.status(), StatusCode::OK);
    let resync_body = resync_sse.text().await.unwrap();
    assert!(
        resync_body.contains("event: resync_required"),
        "Redis delete + old cursor must emit resync_required, got: {resync_body}"
    );

    // 5. 重新拉取快照重建 Redis 锚点并拿到新游标，然后重跑第 1 项并推送重复帧验证去重
    let snap2: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap2["data"]["run"]["counts"]["total"], 2);
    assert_eq!(snap2["data"]["run"]["counts"]["failed"], 1);
    let new_cursor = snap2["data"]["stream_cursor"].as_str().unwrap().to_string();
    let current_pv = snap2["data"]["run"]["projection_version"].as_i64().unwrap();

    // 使用新游标打开 SSE 连接
    let sse_resp = client
        .get(format!(
            "{}/api/v1/test/runs/{run_id}/progress-stream?cursor={new_cursor}",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // 注入重复旧版本帧（projection_version == current_pv）-> 必须被忽略不重复累计
    h.state
        .events
        .publish_run_progress(RunStreamFrame {
            tenant_id: LocalScenarioIds::TENANT_PILOT.to_string(),
            project_id: LocalScenarioIds::PROJECT_WEB_PILOT.to_string(),
            run_id: run_id.clone(),
            cursor: new_cursor.clone(),
            payload: ProgressEventDto {
                run: RunSummaryDto {
                    test_run_id: run_id.clone(),
                    name: "DUPLICATE_FRAME".to_string(),
                    status: RunStatus::Running,
                    visibility_scope: VisibilityScope::Project,
                    deadline_at: None,
                    projection_version: current_pv,
                    observed_at: Utc::now(),
                    reason_code: None,
                    cleanup_pending: false,
                    counts: RunCountsDto {
                        total: 2,
                        passed: 0,
                        failed: 1,
                        completed: 1,
                        unknown: 0,
                    },
                    allowed_actions: vec![],
                },
                active_steps: vec![],
            },
        })
        .await;

    // 6. 安排第 1 项失败重跑，随后执行重跑与第 2 项
    h.state
        .test_runs
        .schedule_retry_for_failed_item(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            &run_id,
            &failed_item_id,
        )
        .await
        .unwrap();

    let retry_step = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed, &exec_fail_then_pass, "http://127.0.0.1/")
        .await
        .unwrap();
    assert!(matches!(
        retry_step,
        StepDispatchResult::StepCompleted { ref outcome, .. } if outcome == "passed"
    ));

    let item2_step = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed, &exec_fail_then_pass, "http://127.0.0.1/")
        .await
        .unwrap();
    assert!(matches!(
        item2_step,
        StepDispatchResult::StepCompleted {
            run_status: RunStatus::Completed,
            ..
        }
    ));

    // 从续订流收集至少一帧更新，确认不含旧版本重复帧且分母恒为 2
    let chunk = tokio::time::timeout(StdDuration::from_secs(3), sse_stream.next())
        .await
        .expect("sse timeout")
        .expect("sse chunk")
        .expect("sse bytes");
    let sse_text = String::from_utf8_lossy(&chunk);
    assert!(sse_text.contains("event: progress"));
    assert!(
        !sse_text.contains("DUPLICATE_FRAME"),
        "duplicate frame with stale/same projection_version must be suppressed"
    );

    // 7. 报告校验：失败后重跑保留第一次结果，分母仍是 2
    let report: Value = client
        .get(format!("{}/api/v1/test/runs/{run_id}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(report["data"]["run"]["status"], "completed");
    assert_eq!(report["data"]["run"]["counts"]["total"], 2);
    assert_eq!(report["data"]["run"]["counts"]["passed"], 2);
    assert_eq!(report["data"]["run"]["counts"]["completed"], 2);

    let items = report["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    let retried_item = items
        .iter()
        .find(|i| i["execution_id"] == failed_item_id)
        .expect("retried item in report");
    assert_eq!(
        retried_item["first_outcome"], "failed",
        "retry MUST preserve first_outcome"
    );
    assert_eq!(retried_item["latest_outcome"], "passed");
    assert_eq!(retried_item["attempt_count"], 2);

    cleanup_test_runs(&h.admin_pool, &[&run_id]).await;
}

#[tokio::test]
async fn p0_04_ac05_real_playwright_chromium_assertions_and_minio_authorized_evidence() {
    let h = setup_p04_harness().await;
    let (target_url, target_handle) = spawn_local_pilot_web_target().await;
    let client = Client::new();
    let token_a = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_A).await;
    let token_b = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_B).await;

    // 1. 用户 A 发起私人 Web 测试运行（选择 2 条已审阅用例）
    let idem_key = format!("idem_ac05_{}", ulid::Ulid::generate());
    let create_resp = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &idem_key)
        .json(&json!({
            "name": "AC-05 Real Playwright Chromium Smoke",
            "suite_id": LocalScenarioIds::SUITE_WEB_PILOT,
            "environment_version": "test-v1",
            "max_duration_seconds": 1800
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::ACCEPTED);
    let created: Value = create_resp.json().await.unwrap();
    let run_id = created["data"]["test_run_id"].as_str().unwrap().to_string();

    // 2. 使用真实 Chromium + Playwright 执行两条确定性断言并上传截图至私有 MinIO
    let claimed = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&run_id),
            "worker-playwright-real",
            &format!("slot-pw-{}", ulid::Ulid::generate()),
            Duration::seconds(120),
        )
        .await
        .unwrap()
        .expect("claim playwright run");

    let playwright = PlaywrightWebExecutor::from_workspace_root();
    let res1 = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed, &playwright, &target_url)
        .await
        .unwrap();
    match res1 {
        StepDispatchResult::StepCompleted {
            outcome,
            artifact_id,
            ..
        } => {
            assert_eq!(outcome, "passed", "Playwright case 1 must pass");
            assert!(
                artifact_id.is_some(),
                "Playwright case 1 must upload screenshot"
            );
        }
        other => panic!("unexpected step 1 result: {other:?}"),
    }

    let res2 = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed, &playwright, &target_url)
        .await
        .unwrap();
    match res2 {
        StepDispatchResult::StepCompleted {
            outcome,
            artifact_id,
            run_status,
            ..
        } => {
            assert_eq!(outcome, "passed", "Playwright case 2 must pass");
            assert!(
                artifact_id.is_some(),
                "Playwright case 2 must upload screenshot"
            );
            assert_eq!(run_status, RunStatus::Completed);
        }
        other => panic!("unexpected step 2 result: {other:?}"),
    }

    // 3. 校验报告中列出 2 份截图证据；A 授权下载得到真实 PNG 字节，B 访问返回 404
    let report: Value = client
        .get(format!("{}/api/v1/test/runs/{run_id}/report", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["data"]["run"]["status"], "completed");
    assert_eq!(report["data"]["run"]["counts"]["total"], 2);
    assert_eq!(report["data"]["run"]["counts"]["passed"], 2);
    let evidence = report["data"]["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 2);

    for item in evidence {
        let art_id = item["artifact_id"].as_str().unwrap();
        assert_eq!(item["content_type"], "image/png");

        let dl_a = client
            .get(format!("{}/api/v1/artifacts/{art_id}/content", h.base_url))
            .header(AUTHORIZATION, format!("Bearer {token_a}"))
            .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
            .send()
            .await
            .unwrap();
        assert_eq!(dl_a.status(), StatusCode::OK);
        let bytes = dl_a.bytes().await.unwrap();
        assert!(
            bytes.len() > 500,
            "real Chromium screenshot should be non-trivial PNG"
        );
        assert_eq!(
            &bytes[..8],
            b"\x89PNG\r\n\x1a\n",
            "downloaded evidence must be a genuine PNG screenshot"
        );

        let dl_b = client
            .get(format!("{}/api/v1/artifacts/{art_id}/content", h.base_url))
            .header(AUTHORIZATION, format!("Bearer {token_b}"))
            .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
            .send()
            .await
            .unwrap();
        assert_eq!(
            dl_b.status(),
            StatusCode::NOT_FOUND,
            "unauthorized user B must not download A's Playwright screenshot"
        );
    }

    target_handle.abort();
    cleanup_test_runs(&h.admin_pool, &[&run_id]).await;
}

#[tokio::test]
async fn p0_04_ac06_clocks_timeouts_pause_cancel_quarantine_and_idempotency() {
    let h = setup_p04_harness().await;
    let client = Client::new();
    let token_a = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_A).await;

    // 1. 幂等创建：同键同负载不新建工作流，同键不同负载返回 409 IDEMPOTENCY_CONFLICT
    let idem_create = format!("idem_ac06_create_{}", ulid::Ulid::generate());
    let payload_1 = json!({
        "name": "AC-06 Queue Timeout Run",
        "case_ids": [LocalScenarioIds::CASE_TITLE],
        "environment_version": "test-v1",
        "max_duration_seconds": 7200
    });
    let r1 = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &idem_create)
        .json(&payload_1)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::ACCEPTED);
    let b1: Value = r1.json().await.unwrap();
    let queue_run_id = b1["data"]["test_run_id"].as_str().unwrap().to_string();

    let r2 = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &idem_create)
        .json(&payload_1)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::ACCEPTED);
    let b2: Value = r2.json().await.unwrap();
    assert_eq!(b2["data"]["test_run_id"], queue_run_id);

    let r_conflict = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &idem_create)
        .json(&json!({
            "name": "Different Name Same Key",
            "case_ids": [LocalScenarioIds::CASE_TITLE],
            "environment_version": "test-v1",
            "max_duration_seconds": 7200
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_conflict.status(), StatusCode::CONFLICT);
    let c_body: Value = r_conflict.json().await.unwrap();
    assert_eq!(c_body["code"], "IDEMPOTENCY_CONFLICT");

    // 2. 首次排队超时（30 分钟）：注入时钟推进 31 分钟，不需实际等待
    h.clock.advance(Duration::minutes(31));
    let timed = h
        .state
        .test_runs
        .process_timeouts(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
        )
        .await
        .unwrap();
    assert!(timed
        .iter()
        .any(|(id, st)| id == &queue_run_id && *st == RunStatus::TimedOut));

    let q_snap: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{queue_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(q_snap["data"]["run"]["status"], "timed_out");
    assert_eq!(q_snap["data"]["run"]["reason_code"], "queue_timeout");

    // 3. 暂停不延长总截止 + If-Match 语义 + 幂等重试不因旧 If-Match 误拒绝 + 到期后禁止续跑
    let pause_run_resp = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_ac06_pause_{}", ulid::Ulid::generate()),
        )
        .json(&json!({
            "name": "AC-06 Pause Deadline Run",
            "case_ids": [LocalScenarioIds::CASE_TITLE],
            "environment_version": "test-v1",
            "max_duration_seconds": 3600
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_run_resp.status(), StatusCode::ACCEPTED);
    let initial_etag = pause_run_resp
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let pause_run_id = pause_run_resp.json::<Value>().await.unwrap()["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let snap_before_pause: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{pause_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let original_deadline = snap_before_pause["data"]["run"]["deadline_at"]
        .as_str()
        .unwrap()
        .to_string();

    // 缺少 If-Match -> 428 PRECONDITION_REQUIRED
    let no_if_match = client
        .post(format!(
            "{}/api/v1/test/runs/{pause_run_id}/pause",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_no_etag_{}", ulid::Ulid::generate()),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(no_if_match.status(), StatusCode::PRECONDITION_REQUIRED);

    // 正确 If-Match 暂停 -> 202 paused_manual
    let pause_idem = format!("idem_pause_ok_{}", ulid::Ulid::generate());
    let pause_ok = client
        .post(format!(
            "{}/api/v1/test/runs/{pause_run_id}/pause",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &pause_idem)
        .header(IF_MATCH, &initial_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(pause_ok.status(), StatusCode::ACCEPTED);
    let paused_etag = pause_ok
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_ne!(paused_etag, initial_etag);

    // 同 Idempotency-Key 重试暂停（仍带旧 If-Match）-> 按 OpenAPI 必须返回原 202，不误报 412
    let pause_retry = client
        .post(format!(
            "{}/api/v1/test/runs/{pause_run_id}/pause",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", &pause_idem)
        .header(IF_MATCH, &initial_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(pause_retry.status(), StatusCode::ACCEPTED);

    // 新控制请求带旧 If-Match -> 412 RUN_CONTROL_STALE
    let stale_resume = client
        .post(format!(
            "{}/api/v1/test/runs/{pause_run_id}/resume",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_stale_resume_{}", ulid::Ulid::generate()),
        )
        .header(IF_MATCH, &initial_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(stale_resume.status(), StatusCode::PRECONDITION_FAILED);

    // 校验暂停未延长 deadline_at；推进 65 分钟超过总截止 -> 禁止续跑并收敛为 timed_out(deadline_exceeded)
    let snap_paused: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{pause_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_paused["data"]["run"]["deadline_at"], original_deadline);

    h.clock.advance(Duration::minutes(65));
    let expired_resume = client
        .post(format!(
            "{}/api/v1/test/runs/{pause_run_id}/resume",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_exp_resume_{}", ulid::Ulid::generate()),
        )
        .header(IF_MATCH, &paused_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(expired_resume.status(), StatusCode::CONFLICT);

    let _ = h
        .state
        .test_runs
        .process_timeouts(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
        )
        .await
        .unwrap();
    let snap_expired: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{pause_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_expired["data"]["run"]["status"], "timed_out");
    assert_eq!(
        snap_expired["data"]["run"]["reason_code"],
        "deadline_exceeded"
    );

    // 4. 取消后收尾超时 -> 标记 cleanup_pending=true 并隔离资源，直至核实释放前严禁重新借用
    let shared_slot = format!("web-slot-quarantine-{}", ulid::Ulid::generate());
    let run_cancel_1: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("idem_c1_{}", ulid::Ulid::generate()))
        .json(&json!({
            "name": "AC-06 Cancel Quarantine Run 1",
            "case_ids": [LocalScenarioIds::CASE_TITLE],
            "environment_version": "test-v1",
            "max_duration_seconds": 3600
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cancel_run_id = run_cancel_1["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let claimed_c1 = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&cancel_run_id),
            "worker-c1",
            &shared_slot,
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim c1");

    let c1_matrix = client
        .get(format!(
            "{}/api/v1/test/runs/{cancel_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    let c1_etag = c1_matrix
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let cancel_resp = client
        .post(format!(
            "{}/api/v1/test/runs/{cancel_run_id}/cancel",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_cancel_c1_{}", ulid::Ulid::generate()),
        )
        .header(IF_MATCH, &c1_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_resp.status(), StatusCode::ACCEPTED);
    let cancel_body: Value = cancel_resp.json().await.unwrap();
    assert_eq!(cancel_body["data"]["status"], "stopping");

    // 推进 6 分钟超过 5 分钟收尾窗口 -> 进入 cancelled + cleanup_pending=true + 资源 quarantined
    h.clock.advance(Duration::minutes(6));
    let _ = h
        .state
        .test_runs
        .process_timeouts(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
        )
        .await
        .unwrap();

    let c1_after: Value = client
        .get(format!(
            "{}/api/v1/test/runs/{cancel_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(c1_after["data"]["run"]["status"], "cancelled");
    assert_eq!(c1_after["data"]["run"]["cleanup_pending"], true);

    // 第二个运行在资源尚未解除隔离前绝对不能认领同一资源槽
    let run_cancel_2: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("Idempotency-Key", format!("idem_c2_{}", ulid::Ulid::generate()))
        .json(&json!({
            "name": "AC-06 Blocked By Quarantine Run 2",
            "case_ids": [LocalScenarioIds::CASE_TITLE],
            "environment_version": "test-v1",
            "max_duration_seconds": 3600
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run2_id = run_cancel_2["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let blocked_claim = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&run2_id),
            "worker-c2",
            &shared_slot,
            Duration::seconds(60),
        )
        .await
        .unwrap();
    assert!(
        blocked_claim.is_none(),
        "quarantined resource must NOT be leased to another workflow"
    );

    // 后台核实资源清理完成后解除隔离 -> cleanup_pending=false，且 run2 可重新借用该资源槽
    let released = h
        .state
        .test_runs
        .confirm_quarantined_resource_released(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            &shared_slot,
            &claimed_c1.workflow_id,
        )
        .await
        .unwrap();
    assert!(released);

    let unblocked_claim = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&run2_id),
            "worker-c2",
            &shared_slot,
            Duration::seconds(60),
        )
        .await
        .unwrap();
    assert!(
        unblocked_claim.is_some(),
        "released resource must become leaseable again"
    );
    cleanup_test_runs(
        &h.admin_pool,
        &[&queue_run_id, &pause_run_id, &cancel_run_id, &run2_id],
    )
    .await;
}

#[tokio::test]
async fn p0_04_ac07_worker_failover_fencing_and_unknown_receipt_reconciliation() {
    let h = setup_p04_harness().await;
    let client = Client::new();
    let token_a = login_user(&client, &h.base_url, LocalScenarioIds::EMAIL_A).await;

    // === Part A: 执行中中断 Worker -> 新 Worker 递增 lease_epoch 接管，旧执行代提交被拒绝 ===
    let create_fencing: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_ac07_fence_{}", ulid::Ulid::generate()),
        )
        .json(&json!({
            "name": "AC-07 Worker Failover Fencing",
            "case_ids": [LocalScenarioIds::CASE_TITLE],
            "environment_version": "test-v1",
            "max_duration_seconds": 3600
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fence_run_id = create_fencing["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let slot_fence = format!("slot-fence-{}", ulid::Ulid::generate());
    let claimed_w1 = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&fence_run_id),
            "worker-old",
            &slot_fence,
            Duration::seconds(30),
        )
        .await
        .unwrap()
        .expect("worker 1 claim");
    assert_eq!(claimed_w1.execution_epoch, 1);

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let barrier_exec = Arc::new(BarrierExecutor {
        started: started.clone(),
        release: release.clone(),
    });

    let svc_for_w1 = h.state.test_runs.clone();
    let w1_claim_clone = claimed_w1.clone();
    let w1_task = tokio::spawn(async move {
        svc_for_w1
            .worker_execute_next_step(&w1_claim_clone, barrier_exec.as_ref(), "http://127.0.0.1/")
            .await
    });

    // 等 Worker-1 写入 dispatching 意图并卡在外部执行阶段
    started.notified().await;

    // 推进时钟 45s 使 Worker-1 租约过期，Worker-2 接管（lease_epoch 变为 2）
    h.clock.advance(Duration::seconds(45));
    let claimed_w2 = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&fence_run_id),
            "worker-new",
            &slot_fence,
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("worker 2 failover claim");
    assert_eq!(claimed_w2.execution_epoch, 2);

    // 释放挂起的 Worker-1，验证其旧执行代提交被围栏严格拒绝！
    release.notify_one();
    let w1_res = w1_task.await.unwrap();
    assert!(
        matches!(w1_res, Err(AppError::StaleExecutionEpoch)),
        "stale worker epoch MUST be rejected, got: {w1_res:?}"
    );

    // Worker-2 检查发现残留的 dispatching 动作（外部是否执行未知）-> 严禁重放，转入 waiting_reconcile！
    let pass_exec = ScriptedExecutor::new(vec![]);
    let w2_step = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed_w2, &pass_exec, "http://127.0.0.1/")
        .await
        .unwrap();
    assert_eq!(
        pass_exec.call_count(),
        0,
        "takeover worker must NOT replay in-flight unknown step"
    );
    assert!(matches!(
        w2_step,
        StepDispatchResult::WaitingReconcile { .. }
    ));

    // === Part B: 模拟执行后回执丢失 -> waiting_reconcile -> 禁止强制续跑 -> 确认回执后继续 ===
    let create_reconcile: Value = client
        .post(format!("{}/api/v1/test/runs", h.base_url))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_ac07_rec_{}", ulid::Ulid::generate()),
        )
        .json(&json!({
            "name": "AC-07 Lost Receipt Reconcile Run",
            "case_ids": [LocalScenarioIds::CASE_TITLE, LocalScenarioIds::CASE_HEALTH],
            "environment_version": "test-v1",
            "max_duration_seconds": 3600
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rec_run_id = create_reconcile["data"]["test_run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let slot_rec = format!("slot-rec-{}", ulid::Ulid::generate());
    let claimed_rec = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&rec_run_id),
            "worker-rec-1",
            &slot_rec,
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim rec run");

    let lost_receipt_exec = ScriptedExecutor::new(vec![Err(StepExecFault::ReceiptUnknown(
        "edge disconnected right after click; receipt lost".to_string(),
    ))]);
    let rec_step = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed_rec, &lost_receipt_exec, "http://127.0.0.1/")
        .await
        .unwrap();
    let unknown_call_uid = match rec_step {
        StepDispatchResult::WaitingReconcile { call_uid, .. } => call_uid,
        other => panic!("expected WaitingReconcile, got {other:?}"),
    };

    // 在 waiting_reconcile 状态下强制调用 resume 必须被拒绝 (409)
    let rec_matrix = client
        .get(format!(
            "{}/api/v1/test/runs/{rec_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    let rec_etag = rec_matrix
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let rec_snap: Value = rec_matrix.json().await.unwrap();
    assert_eq!(rec_snap["data"]["run"]["status"], "waiting_reconcile");
    assert_eq!(rec_snap["data"]["run"]["counts"]["unknown"], 1);

    let force_resume = client
        .post(format!(
            "{}/api/v1/test/runs/{rec_run_id}/resume",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_force_res_{}", ulid::Ulid::generate()),
        )
        .header(IF_MATCH, &rec_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(force_resume.status(), StatusCode::CONFLICT);

    // 确认回执（第 1 步实际已执行成功）-> 按原回执收敛，绝不重跑第 1 步，且工作流回到 queued 继续第 2 步
    let confirm_resp = client
        .post(format!(
            "{}/api/v1/test/runs/{rec_run_id}/reconcile",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "call_uid": unknown_call_uid,
            "resolution": "confirmed",
            "outcome": "passed",
            "verdict_reason": "verified receipt from edge local sqlite"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(confirm_resp.status(), StatusCode::OK);
    let confirm_body: Value = confirm_resp.json().await.unwrap();
    assert_eq!(confirm_body["data"]["status"], "queued");

    // 认领并仅执行第 2 步 -> 直接完成（总共仅执行 1 次新步骤，第 1 步未被重放）
    let claimed_after_rec = h
        .state
        .test_runs
        .worker_claim_run(
            LocalScenarioIds::TENANT_PILOT,
            LocalScenarioIds::PROJECT_WEB_PILOT,
            Some(&rec_run_id),
            "worker-rec-2",
            &slot_rec,
            Duration::seconds(60),
        )
        .await
        .unwrap()
        .expect("claim after reconcile");

    let step2_exec = ScriptedExecutor::new(vec![Ok(StepExecOutcome {
        outcome: "passed".to_string(),
        verdict_reason: "step 2 passed after reconcile".to_string(),
        screenshot_png: None,
        environment_fingerprint: None,
    })]);
    let final_res = h
        .state
        .test_runs
        .worker_execute_next_step(&claimed_after_rec, &step2_exec, "http://127.0.0.1/")
        .await
        .unwrap();
    assert_eq!(
        step2_exec.call_count(),
        1,
        "reconciled step 1 must NOT be replayed; only step 2 runs"
    );
    assert!(matches!(
        final_res,
        StepDispatchResult::StepCompleted {
            run_status: RunStatus::Completed,
            ..
        }
    ));

    // 已完成任务不可被取消 -> 409 RUN_STATE_CONFLICT
    let done_matrix = client
        .get(format!(
            "{}/api/v1/test/runs/{rec_run_id}/live-matrix",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .send()
        .await
        .unwrap();
    let done_etag = done_matrix
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cancel_done = client
        .post(format!(
            "{}/api/v1/test/runs/{rec_run_id}/cancel",
            h.base_url
        ))
        .header(AUTHORIZATION, format!("Bearer {token_a}"))
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header(
            "Idempotency-Key",
            format!("idem_cancel_done_{}", ulid::Ulid::generate()),
        )
        .header(IF_MATCH, &done_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_done.status(), StatusCode::CONFLICT);
    cleanup_test_runs(&h.admin_pool, &[&fence_run_id, &rec_run_id]).await;
}
