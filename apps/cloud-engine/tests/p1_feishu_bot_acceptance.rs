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

/// 个人飞书机器人全链路验收（10 专册 §5）：
/// 1. 未经 Step-Up 再验证拒绝发起绑定；
/// 2. 拒绝群聊转发与错误签名/Token 回调，仅接受本人私聊 (p2p) 挑战证明；
/// 3. 用户 A、B 各自绑定同一企业统一机器人：A 私有运行隔离，B 猜测 A 任务号无信息泄露，自然语言任意命令被拒绝；
/// 4. 阻塞待办卡片：B 转发点击 A 的卡片被拒绝（403 CHATOPS_FORBIDDEN）；Web 与飞书并发处理仅生效一次（409 INTERVENTION_CHANGED）；
/// 5. 换绑/解绑后旧绑定版本与旧卡片立即失效；偏好更新不改变 binding_version。
#[tokio::test]
async fn p1_personal_feishu_bot_binding_isolation_and_card_callbacks() {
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
    let token_admin = login_bearer(&client, &base, LocalScenarioIds::EMAIL_MAINTAINER).await;
    let token_a = login_bearer(&client, &base, LocalScenarioIds::EMAIL_A).await;
    let token_b = login_bearer(&client, &base, LocalScenarioIds::EMAIL_B).await;

    // 1. 管理员登记企业统一机器人（仅写不回显密钥）
    let ft_key = format!("ft_test_{}", &uniq[..8]);
    let app_id = format!("cli_shared_{}", &uniq[..8]);
    let verify_tok = format!("vtok_{}", &uniq[..10]);

    let reg_res = client
        .post(format!(
            "{base}/api/v1/tenants/current/feishu-bot-connections"
        ))
        .bearer_auth(&token_admin)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({
            "app_name": "Pilot 统一机器人",
            "feishu_tenant_key": ft_key,
            "app_id": app_id,
            "app_secret": "sec_write_only_never_echoed",
            "verification_token": verify_tok
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_res.status(), StatusCode::CREATED);
    let reg_body: Value = reg_res.json().await.unwrap();
    assert!(!reg_body.to_string().contains("sec_write_only_never_echoed"));
    let conn_id = reg_body["data"]["id"].as_str().unwrap().to_string();

    // 2. A 未完成 Step-Up 时发起绑定 -> 403 STEP_UP_REQUIRED
    let no_step_up = client
        .post(format!("{base}/api/v1/account/feishu-bot/attempts"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({ "mode": "tenant_shared", "connection_id": conn_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_step_up.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        no_step_up.json::<Value>().await.unwrap()["code"],
        "STEP_UP_REQUIRED"
    );

    // 3. A、B 各自完成 Step-Up 并发起绑定尝试
    for tok in [&token_a, &token_b] {
        let sup = client
            .post(format!("{base}/api/v1/account/step-up"))
            .bearer_auth(tok)
            .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
            .json(&json!({
                "password": LocalScenarioIds::DEV_PASSWORD,
                "purpose": "personal_feishu_bind"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(sup.status(), StatusCode::OK);
    }

    let att_a: Value = client
        .post(format!("{base}/api/v1/account/feishu-bot/attempts"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({ "mode": "tenant_shared", "connection_id": conn_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let att_a_id = att_a["data"]["attempt_id"].as_str().unwrap().to_string();
    let chal_a = att_a["data"]["challenge"].as_str().unwrap().to_string();

    // 错误 verification_token 被拒绝
    let bad_sig = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_badsig_{uniq}"),
                "event_type": "im.message.receive_v1",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": "wrong_token"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sig.status(), StatusCode::FORBIDDEN);

    // 群聊转发（chat_type = "group"）不能完成绑定证明
    let group_msg = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_grp_{uniq}"),
                "event_type": "im.message.receive_v1",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": "ou_user_a_001" } },
                "message": {
                    "chat_type": "group",
                    "chat_id": "oc_group_1",
                    "content": serde_json::to_string(&json!({"text": chal_a})).unwrap()
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(group_msg.status(), StatusCode::FORBIDDEN);

    // 未收到 p2p 证明时点击确认绑定 -> 409
    let early_confirm = client
        .post(format!(
            "{base}/api/v1/account/feishu-bot/attempts/{att_a_id}/confirm"
        ))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(early_confirm.status(), StatusCode::CONFLICT);

    // 合法 p2p 私聊发送挑战 -> verified -> 确认绑定生效（A & B）
    let open_a = format!("ou_pilot_a_{}", &uniq[..6]);
    let open_b = format!("ou_pilot_b_{}", &uniq[..6]);
    let p2p_a = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_bind_a_{uniq}"),
                "event_type": "im.message.receive_v1",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": open_a } },
                "message": {
                    "chat_type": "p2p",
                    "chat_id": "oc_p2p_a",
                    "content": serde_json::to_string(&json!({"text": chal_a})).unwrap()
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(p2p_a.status(), StatusCode::OK);

    let confirm_a_res = client
        .post(format!(
            "{base}/api/v1/account/feishu-bot/attempts/{att_a_id}/confirm"
        ))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(confirm_a_res.status(), StatusCode::OK);
    let bind_a: Value = confirm_a_res.json().await.unwrap();
    let etag_a = bind_a["data"]["etag"].as_str().unwrap().to_string();
    let ver_a = bind_a["data"]["binding_version"].as_i64().unwrap();

    // B 同样完成绑定
    let att_b: Value = client
        .post(format!("{base}/api/v1/account/feishu-bot/attempts"))
        .bearer_auth(&token_b)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .json(&json!({ "mode": "tenant_shared", "connection_id": conn_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let att_b_id = att_b["data"]["attempt_id"].as_str().unwrap().to_string();
    let chal_b = att_b["data"]["challenge"].as_str().unwrap().to_string();
    let p2p_b = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_bind_b_{uniq}"),
                "event_type": "im.message.receive_v1",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": open_b } },
                "message": {
                    "chat_type": "p2p",
                    "chat_id": "oc_p2p_b",
                    "content": serde_json::to_string(&json!({"text": chal_b})).unwrap()
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(p2p_b.status(), StatusCode::OK);
    let confirm_b_res = client
        .post(format!(
            "{base}/api/v1/account/feishu-bot/attempts/{att_b_id}/confirm"
        ))
        .bearer_auth(&token_b)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .send()
        .await
        .unwrap();
    assert_eq!(confirm_b_res.status(), StatusCode::OK);

    // 4. 隔离与安全指令校验：B 猜 A 私有任务编号不能泄露标题；任意命令被拒
    let b_probe_a: Value = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_b_probe_{uniq}"),
                "event_type": "im.message.receive_v1",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": open_b } },
                "message": {
                    "chat_type": "p2p",
                    "chat_id": "oc_p2p_b",
                    "content": serde_json::to_string(&json!({"text": format!("进度 {}", LocalScenarioIds::RUN_A_PRIVATE)})).unwrap()
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b_probe_a["data"]["action"], "progress_not_found");
    assert!(!b_probe_a["data"]["reply_text"]
        .as_str()
        .unwrap()
        .contains("Fixture A Private"));

    let arb_cmd: Value = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_arb_{uniq}"),
                "event_type": "im.message.receive_v1",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": open_a } },
                "message": {
                    "chat_type": "p2p",
                    "chat_id": "oc_p2p_a",
                    "content": serde_json::to_string(&json!({"text": "直接执行 SQL 删除生产表"})).unwrap()
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(arb_cmd["data"]["action"], "rejected_arbitrary_command");

    // 5. 更新偏好不改变 binding_version
    let patch_pref: Value = client
        .patch(format!("{base}/api/v1/account/feishu-bot"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &etag_a)
        .json(&json!({"blocked": true, "failed": true, "completed": true, "milestones": false}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        patch_pref["data"]["binding_version"].as_i64().unwrap(),
        ver_a
    );
    let etag_a_v2 = patch_pref["data"]["etag"].as_str().unwrap().to_string();

    // 6. A 的私有运行产生阻塞待办与卡片动作：B 转发点击被拒，A 经飞书卡片处理后 Web 重复处理报 409
    let intv_res = client
        .post(format!(
            "{base}/api/v1/runs/{}/interventions",
            LocalScenarioIds::RUN_A_PRIVATE
        ))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "occurrence_key": format!("occ_{uniq}"),
            "reason_code": "DEVICE_OFFLINE",
            "prompt_summary": "测试设备离线，请选择继续等待或取消",
            "allowed_choices": [
                {"choice_id": "wait_device", "label": "等待设备恢复"},
                {"choice_id": "abort_run", "label": "终止本次运行"}
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(intv_res.status(), StatusCode::CREATED);
    let intv_body: Value = intv_res.json().await.unwrap();
    let intv_id = intv_body["data"]["id"].as_str().unwrap().to_string();
    let intv_etag = intv_body["data"]["etag"].as_str().unwrap().to_string();
    let action_id = intv_body["data"]["chatops_action_id"]
        .as_str()
        .unwrap()
        .to_string();

    // B 转发点击 A 的卡片 -> 403 CHATOPS_FORBIDDEN
    let b_hijack = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_hijack_{uniq}"),
                "event_type": "card.action.trigger",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "operator": { "open_id": open_b },
                "action": { "value": { "action_id": action_id, "choice_id": "wait_device" } }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(b_hijack.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        b_hijack.json::<Value>().await.unwrap()["code"],
        "CHATOPS_FORBIDDEN"
    );

    // A 点击卡片处理成功
    let a_card_ok = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_card_ok_{uniq}"),
                "event_type": "card.action.trigger",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "operator": { "open_id": open_a },
                "action": { "value": { "action_id": action_id, "choice_id": "wait_device" } }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(a_card_ok.status(), StatusCode::OK);

    // Web 端使用旧 ETag 再次处理同一待办 -> 409 INTERVENTION_CHANGED（两入口只生效一次）
    let web_dup = client
        .post(format!(
            "{base}/api/v1/runs/{}/interventions/{intv_id}/resolve",
            LocalScenarioIds::RUN_A_PRIVATE
        ))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .header("If-Match", &intv_etag)
        .json(&json!({ "choice_id": "abort_run" }))
        .send()
        .await
        .unwrap();
    assert_eq!(web_dup.status(), StatusCode::CONFLICT);
    assert_eq!(
        web_dup.json::<Value>().await.unwrap()["code"],
        "INTERVENTION_CHANGED"
    );

    // 7. 建第二条待办 -> A 解绑后点击旧卡片必须报 403 CHATOPS_FORBIDDEN
    let intv2_body: Value = client
        .post(format!(
            "{base}/api/v1/runs/{}/interventions",
            LocalScenarioIds::RUN_A_PRIVATE
        ))
        .bearer_auth(&token_a)
        .header("X-Project-Id", LocalScenarioIds::PROJECT_WEB_PILOT)
        .json(&json!({
            "occurrence_key": format!("occ2_{uniq}"),
            "reason_code": "DEVICE_OFFLINE",
            "prompt_summary": "第二条阻塞待办",
            "allowed_choices": [{"choice_id": "wait_device", "label": "继续等待"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let intv2_id = intv2_body["data"]["id"].as_str().unwrap().to_string();
    let act2_id = intv2_body["data"]["chatops_action_id"]
        .as_str()
        .unwrap()
        .to_string();

    let unbind_res = client
        .delete(format!("{base}/api/v1/account/feishu-bot"))
        .bearer_auth(&token_a)
        .header("X-Tenant-Id", LocalScenarioIds::TENANT_PILOT)
        .header("If-Match", &etag_a_v2)
        .send()
        .await
        .unwrap();
    assert_eq!(unbind_res.status(), StatusCode::OK);

    let after_unbind_card = client
        .post(format!("{base}/api/v1/webhooks/feishu/personal/{conn_id}"))
        .json(&json!({
            "header": {
                "event_id": format!("evt_after_unbind_{uniq}"),
                "event_type": "card.action.trigger",
                "tenant_key": ft_key,
                "app_id": app_id,
                "token": verify_tok
            },
            "event": {
                "operator": { "open_id": open_a },
                "action": { "value": { "action_id": act2_id, "choice_id": "wait_device" } }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(after_unbind_card.status(), StatusCode::FORBIDDEN);

    // 清理本测试临时数据
    let _ = sqlx::query("DELETE FROM run_interventions WHERE id IN ($1, $2)")
        .bind(&intv_id)
        .bind(&intv2_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query("DELETE FROM personal_feishu_connections WHERE id = $1")
        .bind(&conn_id)
        .execute(&admin_pool)
        .await;
    let _ = sqlx::query(
        "DELETE FROM account_step_up_verifications WHERE tenant_id = $1 AND user_id IN ($2, $3)",
    )
    .bind(LocalScenarioIds::TENANT_PILOT)
    .bind(LocalScenarioIds::USER_A)
    .bind(LocalScenarioIds::USER_B)
    .execute(&admin_pool)
    .await;

    server_handle.abort();
}
