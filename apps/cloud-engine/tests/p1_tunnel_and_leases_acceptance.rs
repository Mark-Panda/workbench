use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use cloud_engine::config::{AppConfig, ConnectorMode};
use cloud_engine::infra::clock::SystemClock;
use cloud_engine::infra::db::{connect_pool, run_migrations, verify_non_privileged_app_role};
use cloud_engine::infra::events::EventBus;
use cloud_engine::infra::mail::InMemoryMailDelivery;
use cloud_engine::infra::seed::{run_idempotent_dev_seed, LocalScenarioIds};
use cloud_engine::infra::storage::ObjectStorage;
use cloud_engine::modules::tunnel::{build_tunnel_router, TunnelGatewayState};
use cloud_engine::{build_api_router, AppState};
use edge_runtime::tunnel_client::{
    run_edge_tunnel_session, DeterministicEdgeExecutor, EdgeTunnelConfig,
};
use futures_util::{SinkExt, StreamExt};
use reqwest::Client;
use serde_json::{json, Value};
use shared_protocol::{ViewportClientCommand, ViewportServerEvent};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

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

async fn recv_viewport_until<F>(
    stream: &mut futures_util::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
    mut predicate: F,
) -> Option<ViewportServerEvent>
where
    F: FnMut(&ViewportServerEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(Ok(Message::Text(txt)))) => {
                if let Ok(ev) = serde_json::from_str::<ViewportServerEvent>(&txt) {
                    if predicate(&ev) {
                        return Some(ev);
                    }
                }
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return None,
            Ok(Some(Ok(_))) => continue,
            _ => return None,
        }
    }
    None
}

#[tokio::test]
async fn p1_tunnel_gateway_control_leases_hygiene_revocation_and_presign() {
    let mut config = AppConfig::from_env().expect("load config");
    config.feishu_connector_mode = ConnectorMode::Stub;
    config.llm_connector_mode = ConnectorMode::Stub;

    let admin_pool = connect_pool(&config.database_admin_url, 4).await.unwrap();
    run_migrations(&admin_pool).await.unwrap();
    let app_pool = connect_pool(&config.database_url, 12).await.unwrap();
    verify_non_privileged_app_role(&app_pool).await.unwrap();
    let storage = ObjectStorage::from_config(&config);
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

    let api_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr: SocketAddr = api_listener.local_addr().unwrap();
    let base_url = format!("http://{api_addr}");
    let api_router = build_api_router(state.clone());
    let api_handle = tokio::spawn(async move {
        let _ = axum::serve(api_listener, api_router).await;
    });

    // 额外启动独立的 tunnel-gateway TCP 服务（与 api-orchestrator 分离端口，模拟真实三角色部署）
    let tunnel_state = TunnelGatewayState::new(state.clone());
    let tunnel_router = build_tunnel_router(tunnel_state);
    let tunnel_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind tunnel-gateway");
    let tunnel_addr = tunnel_listener.local_addr().unwrap();
    let tunnel_ws_base = format!("ws://{tunnel_addr}");
    let tunnel_handle = tokio::spawn(async move {
        let _ = axum::serve(tunnel_listener, tunnel_router).await;
    });

    let client = Client::new();
    let maint_token = login_bearer(&client, &base_url, "maintainer@pilot.local").await;
    let a_token = login_bearer(&client, &base_url, "a@pilot.local").await;
    let suffix = ulid::Ulid::generate().to_string();

    // 1. 签发边缘节点令牌并手动注册一台项目共享测试设备
    let edge_res: Value = client
        .post(format!("{base_url}/api/v1/edge/tokens"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("X-Tenant-Id", "ten_pilot")
        .json(&json!({
            "hostname": format!("tunnel-rack-{suffix}"),
            "os_type": "macos",
            "agent_mode": "rack_daemon",
            "visibility_scope": "project",
            "project_id": "prj_web_pilot"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_id = edge_res["data"]["agent_id"].as_str().unwrap().to_string();
    let edge_token = edge_res["data"]["token"].as_str().unwrap().to_string();

    let reg_res: Value = client
        .post(format!("{base_url}/api/v1/edge/devices"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("X-Project-Id", "prj_web_pilot")
        .json(&json!({
            "edge_agent_id": agent_id,
            "platform": "android",
            "connection_ref": format!("adb-tunnel-ref-{suffix}"),
            "name": format!("Pixel Tunnel Test {suffix}"),
            "tags": ["tunnel", "smoke"],
            "visibility_scope": "project"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device_id = reg_res["data"]["id"].as_str().unwrap().to_string();

    // 2. 启动真实的 crates/edge-runtime 出站 WSS 隧道客户端连接 tunnel-gateway
    let (edge_shutdown_tx, edge_shutdown_rx) = watch::channel(false);
    let executor = Arc::new(DeterministicEdgeExecutor::default());
    let edge_cfg = EdgeTunnelConfig {
        gateway_ws_url: tunnel_ws_base.clone(),
        edge_token: edge_token.clone(),
        hostname: format!("tunnel-rack-{suffix}"),
        app_version: "0.1.0-test".to_string(),
        resume_from_cloud_seq: None,
        api_base_url: None,
    };
    let edge_task = tokio::spawn(run_edge_tunnel_session(
        edge_cfg,
        executor,
        edge_shutdown_rx,
    ));

    // 等待边缘节点在 Redis 路由表上线
    let mut online_seen = false;
    for _ in 0..30 {
        let pool: Value = client
            .get(format!("{base_url}/api/v1/test/devices"))
            .header("Authorization", format!("Bearer {maint_token}"))
            .header("X-Project-Id", "prj_web_pilot")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(dev) = pool["data"]
            .as_array()
            .and_then(|arr| arr.iter().find(|d| d["id"] == device_id))
        {
            if dev["tunnel_online"] == json!(true) {
                online_seen = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        online_seen,
        "edge agent should report tunnel_online=true after WSS connect"
    );

    // 3. 安全边界：媒体观摩 ≠ 控制权 —— 无租约成员申请 control 票据被拒，但可申请 view_only
    let bad_ctrl_status = client
        .post(format!(
            "{base_url}/api/v1/test/devices/{device_id}/viewport-ticket"
        ))
        .header("Authorization", format!("Bearer {a_token}"))
        .header("X-Project-Id", "prj_web_pilot")
        .json(&json!({ "requested_mode": "control" }))
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        bad_ctrl_status == 403 || bad_ctrl_status == 409,
        "viewer without lease/permission must not obtain control ticket, got {bad_ctrl_status}"
    );

    let view_ticket_res: Value = client
        .post(format!(
            "{base_url}/api/v1/test/devices/{device_id}/viewport-ticket"
        ))
        .header("Authorization", format!("Bearer {a_token}"))
        .header("X-Project-Id", "prj_web_pilot")
        .json(&json!({ "requested_mode": "view_only" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(view_ticket_res["data"]["can_control"], json!(false));
    let view_ticket = view_ticket_res["data"]["ticket"]
        .as_str()
        .unwrap()
        .to_string();

    // 打开只读投屏 WebSocket，验证能收到实时帧与 WebRTC 信令应答，但发送触控会被明确拒绝
    let (view_ws, _) = tokio_tungstenite::connect_async(format!(
        "{tunnel_ws_base}/ws/devices/{device_id}/viewport?ticket={view_ticket}"
    ))
    .await
    .expect("connect view_only viewport");
    let (mut view_sink, mut view_stream) = view_ws.split();

    let first_frame = recv_viewport_until(&mut view_stream, |ev| {
        matches!(ev, ViewportServerEvent::FrameUpdate { .. })
    })
    .await;
    assert!(
        first_frame.is_some(),
        "view_only viewer should receive live frame from edge-runtime"
    );

    // 验证 WebRTC 信令穿透桥（Offer -> Edge -> Answer）
    let offer_cmd = serde_json::to_string(&ViewportClientCommand::WebRtcSignal {
        signal: json!({ "type": "offer", "sdp": "v=0" }),
    })
    .unwrap();
    view_sink
        .send(Message::Text(offer_cmd.into()))
        .await
        .unwrap();
    let rtc_answer = recv_viewport_until(&mut view_stream, |ev| {
        matches!(ev, ViewportServerEvent::WebRtcSignal { .. })
    })
    .await;
    assert!(
        rtc_answer.is_some(),
        "WebRTC signaling answer should route back from edge agent"
    );

    // 在 view_only 会话尝试下发点击 -> 必须收到 ControlRejected
    let illicit_tap = serde_json::to_string(&ViewportClientCommand::ManualPointer {
        kind: "tap".to_string(),
        from: shared_protocol::NormalizedPoint { x: 0.5, y: 0.5 },
        to: None,
        duration_ms: None,
    })
    .unwrap();
    view_sink
        .send(Message::Text(illicit_tap.into()))
        .await
        .unwrap();
    let rejected = recv_viewport_until(&mut view_stream, |ev| {
        matches!(ev, ViewportServerEvent::ControlRejected { .. })
    })
    .await;
    assert!(
        rejected.is_some(),
        "view_only session sending manual pointer must be rejected by tunnel-gateway"
    );

    // 4. Maintainer 申请独占控制租约 -> 校验并发互斥 + 注销阻塞 + 真实操控闭环 + 隐私模糊围栏
    let lease_resp = client
        .post(format!("{base_url}/api/v1/test/devices/{device_id}/lease"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("X-Project-Id", "prj_web_pilot")
        .json(&json!({ "duration_minutes": 30 }))
        .send()
        .await
        .unwrap();
    assert_eq!(lease_resp.status(), 201);
    let lease_json: Value = lease_resp.json().await.unwrap();
    let lease_id = lease_json["data"]["lease"]["lease_id"]
        .as_str()
        .unwrap()
        .to_string();
    let ctrl_ticket = lease_json["data"]["viewport"]["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(lease_json["data"]["viewport"]["can_control"], json!(true));

    // 活动租约下注销设备必须返回 409 DEVICE_LOCK_CONFLICT
    let dereg_blocked = client
        .delete(format!("{base_url}/api/v1/edge/devices/{device_id}"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("X-Project-Id", "prj_web_pilot")
        .send()
        .await
        .unwrap();
    assert_eq!(dereg_blocked.status(), 409);
    let dereg_body: Value = dereg_blocked.json().await.unwrap();
    assert_eq!(dereg_body["code"], json!("DEVICE_LOCK_CONFLICT"));

    // 打开控制端 WebSocket，下发点击与隐私模糊测试
    let (ctrl_ws, _) = tokio_tungstenite::connect_async(format!(
        "{tunnel_ws_base}/ws/devices/{device_id}/viewport?ticket={ctrl_ticket}"
    ))
    .await
    .expect("connect control viewport");
    let (mut ctrl_sink, mut ctrl_stream) = ctrl_ws.split();

    let tap_cmd = serde_json::to_string(&ViewportClientCommand::ManualPointer {
        kind: "tap".to_string(),
        from: shared_protocol::NormalizedPoint { x: 0.42, y: 0.68 },
        to: None,
        duration_ms: None,
    })
    .unwrap();
    ctrl_sink.send(Message::Text(tap_cmd.into())).await.unwrap();
    let tap_ack = recv_viewport_until(&mut ctrl_stream, |ev| {
        matches!(ev, ViewportServerEvent::CommandAck { ok: true, .. })
    })
    .await;
    assert!(
        tap_ack.is_some(),
        "controller tap should execute on edge and return CommandAck"
    );

    // 触发隐私围栏模糊 -> 输入阻断 -> 恢复白名单
    let escape_cmd = serde_json::to_string(&ViewportClientCommand::ManualKey {
        key: "simulate_privacy_escape".to_string(),
    })
    .unwrap();
    ctrl_sink
        .send(Message::Text(escape_cmd.into()))
        .await
        .unwrap();
    let blurred_ack = recv_viewport_until(&mut ctrl_stream, |ev| {
        matches!(
            ev,
            ViewportServerEvent::CommandAck {
                privacy_blurred: true,
                ..
            }
        )
    })
    .await;
    assert!(
        blurred_ack.is_some(),
        "privacy escape must activate privacy_blurred=true"
    );

    let blocked_during_blur = serde_json::to_string(&ViewportClientCommand::ManualInputText {
        text: "secret".to_string(),
        submit: false,
        clear_first: false,
    })
    .unwrap();
    ctrl_sink
        .send(Message::Text(blocked_during_blur.into()))
        .await
        .unwrap();
    let blocked_ack = recv_viewport_until(&mut ctrl_stream, |ev| {
        matches!(ev, ViewportServerEvent::CommandAck { ok: false, .. })
    })
    .await;
    assert!(
        blocked_ack.is_some(),
        "edge must block inputs while privacy_blurred is active"
    );

    let return_cmd = serde_json::to_string(&ViewportClientCommand::ManualKey {
        key: "return_to_allowed_app".to_string(),
    })
    .unwrap();
    ctrl_sink
        .send(Message::Text(return_cmd.into()))
        .await
        .unwrap();
    let restored_ack = recv_viewport_until(&mut ctrl_stream, |ev| {
        matches!(
            ev,
            ViewportServerEvent::CommandAck {
                ok: true,
                privacy_blurred: false,
                ..
            }
        )
    })
    .await;
    assert!(
        restored_ack.is_some(),
        "returning to allowed app should clear privacy blur"
    );

    // 5. 归还租约 -> tunnel-gateway 自动向边缘下发 ReleaseAndHygiene -> 边缘回执确认 -> PG 转 released & 控制端断开
    let release_resp = client
        .delete(format!("{base_url}/api/v1/test/devices/{device_id}/lease"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("X-Project-Id", "prj_web_pilot")
        .send()
        .await
        .unwrap();
    assert_eq!(release_resp.status(), 200);
    let release_json: Value = release_resp.json().await.unwrap();
    assert_eq!(release_json["data"]["state"], json!("releasing"));

    // 控制端会话必须立即收到 SessionClosed
    let ctrl_closed = recv_viewport_until(&mut ctrl_stream, |ev| {
        matches!(ev, ViewportServerEvent::SessionClosed { .. })
    })
    .await;
    assert!(
        ctrl_closed.is_some(),
        "controller viewport must close immediately on lease release"
    );

    // 等待边缘 HygieneReceipt 自动回写数据库，设备重新变为空闲
    let mut hygiene_released = false;
    for _ in 0..30 {
        let pool: Value = client
            .get(format!("{base_url}/api/v1/test/devices"))
            .header("Authorization", format!("Bearer {maint_token}"))
            .header("X-Project-Id", "prj_web_pilot")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if let Some(dev) = pool["data"]
            .as_array()
            .and_then(|arr| arr.iter().find(|d| d["id"] == device_id))
        {
            if dev["active_lease"].is_null() {
                hygiene_released = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        hygiene_released,
        "edge HygieneReceipt should transition lease {lease_id} from releasing to released"
    );

    // 6. 权限撤权实时切断仍打开的只读投屏会话（12 专册）
    let members_resp = client
        .get(format!("{base_url}/api/v1/projects/prj_web_pilot/members"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .send()
        .await
        .unwrap();
    let rev_etag = members_resp
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let members_json: Value = members_resp.json().await.unwrap();
    let a_uid = members_json["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["email"] == "a@pilot.local")
        .unwrap()["user_id"]
        .as_str()
        .unwrap()
        .to_string();

    let override_res = client
        .put(format!(
            "{base_url}/api/v1/projects/prj_web_pilot/members/{a_uid}/permissions"
        ))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("If-Match", &rev_etag)
        .json(&json!({
            "overrides": [],
            "reason": "test instant viewport revocation cutoff"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(override_res.status(), 200);

    let view_revoked = recv_viewport_until(&mut view_stream, |ev| {
        matches!(
            ev,
            ViewportServerEvent::SessionClosed { ref reason } if reason == "authorization_revoked"
        )
    })
    .await;
    assert!(
        view_revoked.is_some(),
        "authz_revision bump must immediately close active viewport stream"
    );

    // 7. POST /api/v1/edge/presign-refresh：拒绝跨租户路径，允许本租户路径并直传 MinIO 成功
    let cross_tenant_presign = client
        .post(format!("{base_url}/api/v1/edge/presign-refresh"))
        .header("X-Edge-Token", &edge_token)
        .json(&json!({
            "expired_items": [{
                "execution_id": "exec_1",
                "artifact_uri": "tenants/ten_other/artifacts/evil.webp",
                "content_type": "image/webp"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_tenant_presign.status(), 403);

    let valid_uri = format!("tenants/ten_pilot/artifacts/edge_spool/{suffix}.txt");
    let presign_ok_resp = client
        .post(format!("{base_url}/api/v1/edge/presign-refresh"))
        .header("X-Edge-Token", &edge_token)
        .json(&json!({
            "expired_items": [{
                "execution_id": "exec_1",
                "artifact_uri": valid_uri,
                "content_type": "text/plain"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(presign_ok_resp.status(), 200);
    let presign_json: Value = presign_ok_resp.json().await.unwrap();
    let put_url = presign_json["data"]["refreshed_targets"][0]["put_url"]
        .as_str()
        .unwrap();

    // 真实向本机 MinIO 直传字节
    let s3_put = client
        .put(put_url)
        .header("Content-Type", "text/plain")
        .body("edge-spool-direct-upload-ok")
        .send()
        .await
        .unwrap();
    assert!(
        s3_put.status().is_success(),
        "presigned MinIO PUT failed with {}",
        s3_put.status()
    );

    // 8. 吊销边缘节点令牌 -> tunnel-gateway 立刻向在线边缘节点下发 SessionRevoked 并断开
    let revoke_agent_resp = client
        .delete(format!("{base_url}/api/v1/edge/agents/{agent_id}"))
        .header("Authorization", format!("Bearer {maint_token}"))
        .header("X-Tenant-Id", "ten_pilot")
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_agent_resp.status(), 200);

    let edge_summary = tokio::time::timeout(Duration::from_secs(5), edge_task)
        .await
        .expect("edge task should terminate on revocation")
        .expect("edge join")
        .expect("edge run ok");
    assert!(
        edge_summary.revoked_reason.is_some(),
        "edge client should record SessionRevoked reason"
    );
    assert!(
        edge_summary.hygiene_leases_acked.contains(&lease_id),
        "edge client should have acked hygiene for released lease"
    );

    let _ = edge_shutdown_tx.send(true);
    tunnel_handle.abort();
    api_handle.abort();
}
