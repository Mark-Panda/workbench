use std::sync::Arc;

use cloud_engine::{
    AppState, build_api_router,
    config::{AppConfig, ConnectorMode},
    infra::{
        db::{connect_pool, run_migrations, verify_non_privileged_app_role},
        events::EventBus,
        mail::InMemoryMailDelivery,
        seed::{LocalScenarioIds as Seed, run_idempotent_dev_seed},
        storage::ObjectStorage,
    },
    modules::agent_ops::{
        domain::compute_action_fingerprint, reconciliation::mark_expired_agent_runs,
    },
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[tokio::test]
async fn real_postgres_and_http_distinguish_acceptance_and_reconcile_without_replay() {
    let mut config = AppConfig::from_env().unwrap();
    config.llm_connector_mode = ConnectorMode::Stub;
    config.feishu_connector_mode = ConnectorMode::Stub;
    let admin = connect_pool(&config.database_admin_url, 4).await.unwrap();
    run_migrations(&admin).await.unwrap();
    let pool = connect_pool(&config.database_url, 4).await.unwrap();
    verify_non_privileged_app_role(&pool).await.unwrap();
    let storage = ObjectStorage::from_config(&config);
    storage.ensure_private_bucket().await.unwrap();
    run_idempotent_dev_seed(&admin, &storage).await.unwrap();
    let event_bus = EventBus::connect(&config.redis_url).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = AppState::new(
        config,
        pool.clone(),
        storage,
        event_bus,
        Arc::new(InMemoryMailDelivery::new()),
    );
    let http =
        tokio::spawn(async move { axum::serve(listener, build_api_router(app)).await.unwrap() });

    let suffix = ulid::Ulid::generate().to_string();
    let edge = format!("edge_integrity_{suffix}");
    let tenant = Seed::TENANT_PILOT;
    let project = Seed::PROJECT_WEB_PILOT;
    let owner = Seed::USER_A;
    sqlx::query("INSERT INTO edge_agents (id,tenant_id,project_id,owner_user_id,hostname,os_type,token_hash)
                 VALUES ($1,$2,$3,$4,'synthetic-integrity','macos',$1)")
        .bind(&edge).bind(tenant).bind(project).bind(owner).execute(&admin).await.unwrap();
    let mut runs = Vec::new();
    for (name, status, action, image, expected) in [
        ("text_only", "completed", None, false, "unverified"),
        (
            "no_evidence",
            "completed",
            Some("assert_done"),
            false,
            "unverified",
        ),
        ("self_report_with_image", "completed", Some("assert_done"), true, "unverified"),
        ("stub", "completed", Some("assert_done"), true, "unverified"),
        ("rejected", "failed", Some("assert_fail"), false, "unverified"),
        ("interrupted", "running", None, false, "unverified"),
    ] {
        let run = format!("dar_{name}_{suffix}");
        let artifact = format!("proof_{run}");
        sqlx::query("INSERT INTO device_agent_runs
                        (id,tenant_id,project_id,device_id,edge_agent_id,owner_user_id,mode,goal,status,verdict,model_name,execution_deadline_at)
                     VALUES ($1,$2,$3,'device_fixture',$4,$5,'turn_based','fixture',$6,'全部验证通过',$7,
                             CASE WHEN $6='running' THEN now()-INTERVAL '1 minute' ELSE NULL END)")
            .bind(&run).bind(tenant).bind(project).bind(&edge).bind(owner).bind(status)
            .bind(if name == "stub" { "stub-deterministic-vision-planner" } else { "synthetic-model-label" })
            .execute(&admin).await.unwrap();
        if image {
            sqlx::query("INSERT INTO device_agent_artifacts
                            (id,tenant_id,project_id,run_id,object_key,content_type,size_bytes,sha256)
                         VALUES ($1,$2,$3,$4,$1,'image/png',1,'fixture')")
                .bind(&artifact).bind(tenant).bind(project).bind(&run).execute(&admin).await.unwrap();
        }
        if let Some(action) = action {
            sqlx::query("INSERT INTO device_agent_steps
                            (id,tenant_id,project_id,run_id,step_index,mode,thought,action_type,receipt_ok,before_artifact_id)
                         VALUES ($1,$2,$3,$1,1,'turn_based','fixture',$4,$5,$6)")
                .bind(&run).bind(tenant).bind(project).bind(action).bind(action == "assert_done")
                .bind(image.then_some(&artifact)).execute(&admin).await.unwrap();
        }
        if name == "interrupted" {
            sqlx::query("INSERT INTO device_agent_action_journal
                            (tenant_id,project_id,run_id,step_index,action_type,state,call_uid,lease_id,lease_epoch)
                         VALUES ($1,$2,$3,1,'tap','dispatching',$3,'lease_fixture',1)")
                .bind(tenant).bind(project).bind(&run).execute(&admin).await.unwrap();
        }
        runs.push((run, expected));
    }

    let agent_run = format!("arun_integrity_{suffix}");
    sqlx::query("INSERT INTO agent_runs
                    (id,tenant_id,project_id,user_id,owner_user_id,session_id,module,status,execution_deadline_at)
                 VALUES ($1,$2,$3,$4,$4,$1,'test','running',now()-INTERVAL '1 minute')")
        .bind(&agent_run).bind(tenant).bind(project).bind(owner).execute(&admin).await.unwrap();
    sqlx::query("INSERT INTO agent_tool_approvals
                    (id,tenant_id,project_id,agent_run_id,call_uid,mcp_server_id,mcp_server_name,tool_name,
                     arguments_hash,policy,required_approvals,status,requested_by,execution_outcome)
                 VALUES ($1,$2,$3,$1,$1,'fixture','fixture','set_fixture','fixture','mutating_single',1,'approved',$4,'dispatching')")
        .bind(&agent_run).bind(tenant).bind(project).bind(owner).execute(&admin).await.unwrap();

    assert_eq!(
        mark_expired_agent_runs(&pool, tenant, Seed::PROJECT_SIBLING)
            .await
            .unwrap(),
        (0, 0)
    );
    assert_eq!(
        mark_expired_agent_runs(&pool, tenant, project)
            .await
            .unwrap(),
        (1, 1)
    );
    assert_eq!(
        mark_expired_agent_runs(&pool, tenant, project)
            .await
            .unwrap(),
        (0, 0)
    );
    let claim: (String, String) =
        sqlx::query_as("SELECT status,execution_outcome FROM agent_tool_approvals WHERE id=$1")
            .bind(&agent_run)
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(claim, ("approved".into(), "outcome_unknown".into()));
    let state: String =
        sqlx::query_scalar("SELECT state FROM device_agent_action_journal WHERE run_id=$1")
            .bind(&runs.last().unwrap().0)
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(state, "outcome_unknown");

    let client = reqwest::Client::new();
    let login = |email: &'static str| {
        client
            .post(format!("{url}/api/v1/auth/login"))
            .json(&json!({"email":email, "password":Seed::DEV_PASSWORD}))
    };
    let login_owner: Value = login(Seed::EMAIL_A)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let login_other: Value = login(Seed::EMAIL_B)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let list = |token: &str| {
        client
            .get(format!("{url}/api/v1/device-agent/runs"))
            .header("X-Project-Id", project)
            .bearer_auth(token)
    };
    let owner_token = login_owner["data"]["access_token"].as_str().unwrap();
    let other_token = login_other["data"]["access_token"].as_str().unwrap();
    let payload: Value = list(owner_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    for (run, expected) in &runs {
        let projected = payload["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == *run)
            .unwrap();
        assert_eq!(projected["acceptance_outcome"], *expected);
        let detail = |token: &str| {
            client
                .get(format!("{url}/api/v1/device-agent/runs/{run}"))
                .header("X-Project-Id", project)
                .bearer_auth(token)
        };
        let response: Value = detail(owner_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(response["data"]["acceptance_outcome"], *expected);
        assert_eq!(
            detail(other_token).send().await.unwrap().status(),
            reqwest::StatusCode::NOT_FOUND
        );
    }

    let device = format!("dev_queue_{suffix}");
    let case = format!("tc_queue_{suffix}");
    sqlx::query(
        "INSERT INTO devices (id,tenant_id,project_id,edge_agent_id,device_uid,name,platform,
                              owner_user_id,registry_state,status)
         VALUES ($1,$2,$3,$4,$1,$1,'harmony',$5,'registered','online')",
    ).bind(&device).bind(tenant).bind(project).bind(&edge).bind(owner).execute(&admin).await.unwrap();
    sqlx::query(
        "INSERT INTO test_cases (id,tenant_id,project_id,owner_user_id,title,platform,steps_spec)
         VALUES ($1,$2,$3,$4,'排队验证','harmony',$5)",
    ).bind(&case).bind(tenant).bind(project).bind(owner)
        .bind(json!([{"detail":"观察目标页面","assertion":"标题可见"}]))
        .execute(&admin).await.unwrap();
    let start = |body: Value| {
        client.post(format!("{url}/api/v1/device-agent/runs"))
            .header("X-Project-Id", project).bearer_auth(owner_token).json(&body)
    };
    assert_eq!(
        start(json!({"device_id":device,"test_case_id":case,"purpose":"acceptance"}))
            .send().await.unwrap().status(), reqwest::StatusCode::BAD_REQUEST,
    );
    assert_eq!(
        start(json!({"device_id":device,"test_case_id":case,"credential_ids":["anything"]}))
            .send().await.unwrap().status(), reqwest::StatusCode::BAD_REQUEST,
    );
    sqlx::query("UPDATE test_cases SET review_status='reviewed', revision=2 WHERE id=$1")
        .bind(&case).execute(&admin).await.unwrap();
    let response: Value = start(json!({
        "device_id":device,"test_case_id":case,"purpose":"acceptance","goal":"不能覆盖冻结用例",
    })).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let queued = &response["data"];
    assert_eq!(queued["status"], "queued");
    assert_eq!(queued["acceptance_outcome"], "pending");
    assert_eq!(queued["evidence_summary"]["case_snapshot"]["revision"], 2);
    assert_eq!(queued["evidence_summary"]["assertions"][0]["expected"], "标题可见");
    assert!(!queued["goal"].as_str().unwrap().contains("不能覆盖冻结用例"));
    let queued_id = queued["id"].as_str().unwrap();
    let cancel = |token: &str| client.post(format!("{url}/api/v1/device-agent/runs/{queued_id}/cancel"))
        .header("X-Project-Id", project).bearer_auth(token);
    assert_eq!(cancel(other_token).send().await.unwrap().status(), reqwest::StatusCode::NOT_FOUND);
    let cancelled: Value = cancel(owner_token).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(cancelled["data"]["status"], "cancelled");
    let lease: Option<String> = sqlx::query_scalar("SELECT control_lease_id FROM device_agent_runs WHERE id=$1")
        .bind(queued_id).fetch_one(&admin).await.unwrap();
    assert!(lease.is_none());
    sqlx::query("DELETE FROM test_cases WHERE id=$1").bind(&case).execute(&admin).await.unwrap();
    sqlx::query("DELETE FROM devices WHERE id=$1").bind(&device).execute(&admin).await.unwrap();

    // Load a real waiting approval through the HTTP handler after its target revision changes.
    let server = format!("mcp_integrity_{suffix}");
    let approval = format!("approval_{suffix}");
    let stale_run = format!("arun_stale_{suffix}");
    let span = format!("span_{suffix}");
    let tool = "write_fixture";
    let args = json!({"value":"synthetic"});
    let hash = compute_action_fingerprint(&server, tool, &args);
    sqlx::query("INSERT INTO mcp_servers
                    (id,tenant_id,project_id,owner_user_id,name,transport,config,tool_policies,updated_at)
                 VALUES ($1,$2,$3,$4,$1,'streamable_http',$5,$6,clock_timestamp())")
        .bind(&server).bind(tenant).bind(project).bind(owner)
        .bind(json!({"endpoint_url":format!("{url}/mcp-fixture")}))
        .bind(json!({"write_fixture":"mutating_single"}))
        .execute(&admin).await.unwrap();
    let checkpoint = json!({
        "system_instruction":"fixture", "adk_events":[], "action_fingerprints":[],
        "tool_map":{"fixture":{"mcp_server_id":server,"mcp_server_name":server,
                              "tool_name":tool,"policy":"mutating_single"}},
        "step_count":1,"max_steps":4,"tool_call_count":0,"prompt_tokens":0,"completion_tokens":0,
        "cached_tokens":0,"compressed_tokens_saved":0,"root_span_id":span,
        "root_started_at":chrono::Utc::now(),"execution_mode":"live","model_id":null,
        "model_label":"fixture","agent_name":"fixture","agent_category":"test","temperature":0.0,
        "pending_tool_call":{"approval_id":approval,"call_uid":approval,"tool_call_id":"fixture",
            "alias":"fixture","mcp_server_id":server,"mcp_server_name":server,"tool_name":tool,
            "arguments_json":args,"arguments_hash":hash,"policy":"mutating_single"}
    });
    sqlx::query("INSERT INTO agent_runs
                    (id,tenant_id,project_id,user_id,owner_user_id,session_id,module,status,checkpoint_state)
                 VALUES ($1,$2,$3,$4,$4,$1,'test','waiting_approval',$5)")
        .bind(&stale_run).bind(tenant).bind(project).bind(owner).bind(checkpoint)
        .execute(&admin).await.unwrap();
    sqlx::query(
        "INSERT INTO agent_trace_spans (id,tenant_id,agent_run_id,span_kind,name,status,started_at,ended_at,duration_ms)
                 VALUES ($1,$2,$3,'agent_run','fixture','running',clock_timestamp(),clock_timestamp(),0)",
    )
    .bind(&span)
    .bind(tenant)
    .bind(&stale_run)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query("INSERT INTO agent_tool_approvals
                    (id,tenant_id,project_id,agent_run_id,call_uid,mcp_server_id,mcp_server_name,tool_name,
                     arguments_json,arguments_hash,policy,required_approvals,requested_by,mcp_config_revision)
                 SELECT $1,$2,$3,$4,$1,$5,$5,$6,$7,$8,'mutating_single',1,$9,updated_at - INTERVAL '1 second'
                 FROM mcp_servers WHERE id=$5")
        .bind(&approval).bind(tenant).bind(project).bind(&stale_run).bind(&server).bind(tool)
        .bind(args).bind(hash).bind(owner).execute(&admin).await.unwrap();
    let approval_url =
        format!("{url}/api/v1/ops/traces/runs/{stale_run}/approvals/{approval}/decide");
    let response: Value = client
        .post(&approval_url)
        .header("X-Project-Id", project)
        .bearer_auth(owner_token)
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        response["data"]["approvals"][0]["execution_outcome"], "not_run",
        "{response}"
    );
    assert_eq!(response["data"]["run"]["status"], "failed");
    assert_eq!(
        client
            .post(approval_url)
            .header("X-Project-Id", project)
            .bearer_auth(owner_token)
            .json(&json!({"decision":"approve"}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CONFLICT
    );

    sqlx::query("DELETE FROM edge_agents WHERE id=$1")
        .bind(&edge)
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query("DELETE FROM agent_runs WHERE id=ANY($1)")
        .bind(vec![agent_run, stale_run])
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query("DELETE FROM mcp_servers WHERE id=$1")
        .bind(server)
        .execute(&admin)
        .await
        .unwrap();
    http.abort();
}
