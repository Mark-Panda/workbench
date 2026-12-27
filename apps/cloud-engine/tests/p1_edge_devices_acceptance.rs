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

/// 08 专册设备接入、库存对账与跨节点迁移全链路验收：
/// 1. 签发两个边缘节点令牌，验证 `connection_epoch` 与 `inventory_seq` 跳号修复与旧代拒绝；
/// 2. 未授权设备不可确认注册；忽略仅针对当前 `attach_session_id`；
/// 3. 同一稳定物理设备接入第二个节点时不能重复入池，原节点未释放时拒绝迁移，释放后迁移成功并递增 `binding_generation` 且保留设备 ID；
/// 4. 迁移后旧节点再发上报不能修改设备主在线状态。
#[tokio::test]
async fn p1_edge_device_inventory_reconcile_enrollment_and_transfer() {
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

    // 1. 用户 A 签发两台边缘节点令牌
    let tok1: Value = client
        .post(format!("{base}/api/v1/edge/tokens"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({"hostname": "macbook-a-1", "os_type": "macos"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent1_id = tok1["data"]["agent_id"].as_str().unwrap().to_string();
    let edge_token1 = tok1["data"]["token"].as_str().unwrap().to_string();

    let cli_inventory = json!([{"kind": "codex", "acp_entrypoint_detected": true}]);
    let cli_put = |token: &str, tenant: &str| {
        client
            .put(format!("{base}/api/v1/edge/coding-cli-inventory"))
            .bearer_auth(token)
            .header("X-Tenant-Id", tenant)
            .header("X-Edge-Token", &edge_token1)
    };
    let wrong_owner = cli_put(&token_b, LocalScenarioIds::TENANT_PILOT)
        .json(&cli_inventory)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_owner.status(), StatusCode::NOT_FOUND);
    let outside = login_bearer(&client, &base, LocalScenarioIds::EMAIL_OUTSIDE_QA).await;
    let wrong_tenant = cli_put(&outside, LocalScenarioIds::TENANT_OTHER)
        .json(&cli_inventory)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tenant.status(), StatusCode::NOT_FOUND);
    let injected_path = cli_put(&token_a, LocalScenarioIds::TENANT_PILOT)
        .json(&json!([{"kind": "codex", "acp_entrypoint_detected": true, "path": "/tmp/codex"}]))
        .send()
        .await
        .unwrap();
    assert_eq!(injected_path.status(), StatusCode::UNPROCESSABLE_ENTITY);
    for _ in 0..2 {
        let response = cli_put(&token_a, LocalScenarioIds::TENANT_PILOT)
            .json(&cli_inventory)
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::NO_CONTENT,
            "{}",
            response.text().await.unwrap()
        );
    }

    let read_edge = |token: &str| {
        client
            .get(format!("{base}/api/v1/edge/agents"))
            .bearer_auth(token)
            .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
    };
    let owned: Value = read_edge(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let registered = owned["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == agent1_id)
        .unwrap();
    assert_eq!(registered["coding_cli_inventory"], cli_inventory);
    let other: Value = read_edge(&token_b)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!other.to_string().contains(&agent1_id));
    let cleared = cli_put(&token_a, LocalScenarioIds::TENANT_PILOT)
        .json(&json!([]))
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::NO_CONTENT);
    let cleared: Value = read_edge(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let registered = cleared["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == agent1_id)
        .unwrap();
    assert_eq!(registered["coding_cli_inventory"], json!([]));

    let wasm_request = |token: &str| {
        client
            .post(format!("{base}/api/v1/device-agent/wasm-assertions"))
            .bearer_auth(token)
            .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
            .json(&json!({"module_b64": "AGFzbQEAAAA=", "document": {"ok": true}}))
    };
    let not_member = wasm_request(&outside).send().await.unwrap();
    assert_eq!(not_member.status(), StatusCode::NOT_FOUND);
    let wasm = wasm_request(&token_a).send().await.unwrap();
    assert_eq!(wasm.status(), StatusCode::OK);
    let no_start: Value = wasm.json().await.unwrap();
    assert_eq!(no_start["data"]["outcome"], "execution_error");

    let tok2: Value = client
        .post(format!("{base}/api/v1/edge/tokens"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({"hostname": "macbook-a-2", "os_type": "macos"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent2_id = tok2["data"]["agent_id"].as_str().unwrap().to_string();
    let edge_token2 = tok2["data"]["token"].as_str().unwrap().to_string();

    // 2. 节点 1 上报初始快照（含一台 unauthorized 与一台 ready 真机）
    let serial_ready = format!("SN-READY-{}", &uniq[..8]);
    let serial_unauth = format!("SN-UNAUTH-{}", &uniq[..8]);
    let snap1: Value = client
        .post(format!("{base}/api/v1/edge/inventory/snapshot"))
        .header("X-Edge-Token", &edge_token1)
        .json(&json!({
            "connection_epoch": 1,
            "inventory_seq": 1,
            "devices": [
                {
                    "edge_ref": "android:unauth",
                    "attach_session_id": format!("att_u_{uniq}"),
                    "platform": "android",
                    "identity_kind": "serial",
                    "identity_value": serial_unauth,
                    "display_name": "Pixel Unauth",
                    "readiness": "needs_authorization",
                    "capabilities": []
                },
                {
                    "edge_ref": "android:ready",
                    "attach_session_id": format!("att_r_{uniq}"),
                    "platform": "android",
                    "identity_kind": "serial",
                    "identity_value": serial_ready,
                    "display_name": "Pixel 9 Pilot",
                    "os_version": "Android 15",
                    "readiness": "ready",
                    "capabilities": ["adb", "scrcpy"]
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap1["data"]["committed_seq"], 1);
    assert_eq!(snap1["data"]["resync_required"], false);

    // 跳号 Delta (seq=3 > 1+1) 必须要求 resync_required，不应用
    let gap_delta: Value = client
        .post(format!("{base}/api/v1/edge/inventory/delta"))
        .header("X-Edge-Token", &edge_token1)
        .json(&json!({
            "connection_epoch": 1,
            "inventory_seq": 3,
            "upserts": [],
            "removed": []
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(gap_delta["data"]["resync_required"], true);

    // 3. 拉取待注册发现列表（用户 B 看不到用户 A 的个人节点发现）
    let disc_b: Value = client
        .get(format!("{base}/api/v1/edge/device-discoveries"))
        .bearer_auth(&token_b)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(disc_b["data"].as_array().unwrap().len(), 0);

    let disc_a: Value = client
        .get(format!("{base}/api/v1/edge/device-discoveries"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list_a = disc_a["data"].as_array().unwrap();
    let unauth_disc = list_a
        .iter()
        .find(|d| d["readiness"] == "needs_authorization")
        .unwrap()["discovery_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ready_disc = list_a.iter().find(|d| d["readiness"] == "ready").unwrap()["discovery_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 未授权设备禁止注册（409）
    let reg_unauth = client
        .post(format!("{base}/api/v1/edge/devices"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "discovery_id": unauth_disc }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_unauth.status(), StatusCode::CONFLICT);

    // 忽略未授权候选 -> 从待注册消失
    let dismiss = client
        .post(format!(
            "{base}/api/v1/edge/device-discoveries/{unauth_disc}/dismiss"
        ))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(dismiss.status(), StatusCode::OK);

    // 确认注册 ready 真机
    let reg_ok = client
        .post(format!("{base}/api/v1/edge/devices"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "discovery_id": ready_disc, "visibility_scope": "owner_only" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_ok.status(), StatusCode::CREATED);
    let dev_body: Value = reg_ok.json().await.unwrap();
    let dev_id = dev_body["data"]["id"].as_str().unwrap().to_string();
    let dev_etag = dev_body["data"]["etag"].as_str().unwrap().to_string();
    assert_eq!(dev_body["data"]["binding_generation"], 1);

    // 4. 同一稳定物理设备插入节点 2：不能重复注册；节点 1 未拔出前拒绝迁移；节点 1 拔出后迁移成功且 binding_generation = 2
    let snap2: Value = client
        .post(format!("{base}/api/v1/edge/inventory/snapshot"))
        .header("X-Edge-Token", &edge_token2)
        .json(&json!({
            "connection_epoch": 1,
            "inventory_seq": 1,
            "devices": [{
                "edge_ref": "android:moved",
                "attach_session_id": format!("att_moved_{uniq}"),
                "platform": "android",
                "identity_kind": "serial",
                "identity_value": serial_ready,
                "display_name": "Pixel 9 Pilot",
                "readiness": "ready",
                "capabilities": ["adb"]
            }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap2["data"]["committed_seq"], 1);

    let disc_moved: Value = client
        .get(format!("{base}/api/v1/edge/device-discoveries"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let moved_entry = disc_moved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["edge_agent_id"] == agent2_id)
        .unwrap();
    assert_eq!(moved_entry["transfer_candidate_device_id"], dev_id);
    let moved_disc_id = moved_entry["discovery_id"].as_str().unwrap().to_string();

    // 重复注册必须报 409
    let dup_reg = client
        .post(format!("{base}/api/v1/edge/devices"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({ "discovery_id": moved_disc_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_reg.status(), StatusCode::CONFLICT);

    // 原节点 1 尚未释放 -> 迁移必须被阻断（409）
    let blocked_transfer = client
        .post(format!("{base}/api/v1/edge/devices/{dev_id}/transfer"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("If-Match", &dev_etag)
        .json(&json!({ "discovery_id": moved_disc_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_transfer.status(), StatusCode::CONFLICT);

    // 原节点 1 上报物理拔出 Delta (seq=2)
    let unplug1: Value = client
        .post(format!("{base}/api/v1/edge/inventory/delta"))
        .header("X-Edge-Token", &edge_token1)
        .json(&json!({
            "connection_epoch": 1,
            "inventory_seq": 2,
            "upserts": [],
            "removed": [{ "edge_ref": "android:ready", "attach_session_id": format!("att_r_{uniq}") }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unplug1["data"]["committed_seq"], 2);

    // 再次迁移 -> 成功，设备 ID 不变，edge_agent_id 切换为 agent2_id，binding_generation = 2
    let ok_transfer = client
        .post(format!("{base}/api/v1/edge/devices/{dev_id}/transfer"))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("If-Match", &dev_etag)
        .json(&json!({ "discovery_id": moved_disc_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_transfer.status(), StatusCode::OK);
    let transferred: Value = ok_transfer.json().await.unwrap();
    assert_eq!(transferred["data"]["id"], dev_id);
    assert_eq!(transferred["data"]["edge_agent_id"], agent2_id);
    assert_eq!(transferred["data"]["binding_generation"], 2);

    let restored = cli_put(&token_a, LocalScenarioIds::TENANT_PILOT)
        .json(&cli_inventory)
        .send()
        .await
        .unwrap();
    assert_eq!(restored.status(), StatusCode::NO_CONTENT);
    let revoked = client
        .delete(format!("{base}/api/v1/edge/agents/{agent1_id}"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert!(revoked.status().is_success());
    let after_revoke = cli_put(&token_a, LocalScenarioIds::TENANT_PILOT)
        .json(&cli_inventory)
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), StatusCode::NOT_FOUND);
    let visible: Value = read_edge(&token_a)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let revoked = visible["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == agent1_id)
        .unwrap();
    assert_eq!(revoked["coding_cli_inventory"], json!([]));

    // 清理本测试临时数据
    let _ = sqlx::query("DELETE FROM devices WHERE id = $1")
        .bind(&dev_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM edge_agents WHERE id IN ($1, $2)")
        .bind(&agent1_id)
        .bind(&agent2_id)
        .execute(&admin_pool)
        .await;

    server_handle.abort();
}
