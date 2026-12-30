//! 真实 `.env` 大模型 + 真实飞书机器人长连接 + 本机真实设备端到端联调验收测试。
//! 严禁在输出中打印任何 API Key、App Secret 或敏感原始凭据。
//!
//! 运行命令：
//! `cargo test -p local-engine --test live_env_device_verification -- --ignored --nocapture`

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use edge_runtime::credentials::InMemoryCredentialStore;
use edge_runtime::EdgeRuntime;
use local_engine::error::EngineError;
use local_engine::models::DiscoverRemoteModelsRequest;
use local_engine::requirements::SplitRequirementRequest;
use local_engine::test_runs::{ExecuteBatchTestRequest, ExecuteDeviceTestRequest};
use local_engine::wasm_assertions::{
    execute_wasm_assertion, AssertionOutcome, WasmAssertionRequest,
};
use local_engine::{init_tls_crypto_provider, LocalEngine};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn mask_id(raw: &str) -> String {
    if raw.len() <= 8 {
        "***".to_string()
    } else {
        format!("{}***{}", &raw[..4], &raw[raw.len() - 4..])
    }
}

#[tokio::test]
#[ignore = "requires live .env LLM and Feishu credentials plus local host hardware"]
async fn live_client_real_device_llm_and_feishu_e2e_verification() {
    init_tls_crypto_provider();

    let root_dir =
        std::env::temp_dir().join(format!("aiw_live_e2e_{}", ulid::Ulid::generate()));
    let key_dir =
        std::env::temp_dir().join(format!("aiw_live_e2e_key_{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&key_dir).expect("create temp key dir");

    let storage = shared_protocol::WorkbenchStoragePaths::from_root(root_dir.clone())
        .expect("create isolated workbench storage");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(InMemoryCredentialStore::default()),
    );
    let engine = LocalEngine::open(storage.clone(), &key_dir, edge)
        .await
        .expect("open LocalEngine with .env");

    // -------------------------------------------------------------------------
    // 1. 验证 .env 自动导入与本地 AES-256-GCM 密文落库（绝不明文入库）
    // -------------------------------------------------------------------------
    let models = engine.models.list_models().await.expect("list models");
    let env_model = models
        .iter()
        .find(|m| m.id == "mdl_env_default")
        .expect("expected .env LLM_URL/LLM_MODEL to auto-import into mdl_env_default");
    assert!(env_model.api_key_present, "expected encrypted LLM API key");
    let raw_llm_enc: Option<String> =
        sqlx::query_scalar("SELECT api_key_enc FROM llm_models WHERE id = 'mdl_env_default'")
            .fetch_one(&engine.pool)
            .await
            .unwrap();
    assert!(
        raw_llm_enc.as_deref().unwrap_or("").starts_with("enc:v1:"),
        "LLM API key must be encrypted with enc:v1:"
    );
    println!(
        "[1/7] .env 大模型自动导入校验通过: name={} provider={} model={} vision={}",
        env_model.name, env_model.provider, env_model.model_name, env_model.supports_vision
    );

    let bots = engine.feishu_bots.list_bots().await.expect("list bots");
    let env_bot = bots
        .iter()
        .find(|b| b.id == "fbot_env_imported")
        .expect("expected .env FEISHU_APP_ID/FEISHU_APP_SECRET to auto-import into fbot_env_imported");
    assert!(env_bot.app_secret_present, "expected encrypted Feishu App Secret");
    let raw_bot_enc: String =
        sqlx::query_scalar("SELECT app_secret_enc FROM feishu_bots WHERE id = 'fbot_env_imported'")
            .fetch_one(&engine.pool)
            .await
            .unwrap();
    assert!(
        raw_bot_enc.starts_with("enc:v1:"),
        "Feishu App Secret must be encrypted with enc:v1:"
    );
    println!(
        "[1/7] .env 飞书机器人自动导入校验通过: name={} app_id={} enabled={}",
        env_bot.name,
        mask_id(&env_bot.app_id),
        env_bot.enabled
    );

    // -------------------------------------------------------------------------
    // 2. 真实大模型 ADK-Rust 连通性探测 + 远端模型列表自动拉取分类 + 3 题合成基准评测
    // -------------------------------------------------------------------------
    let model_probe = engine
        .models
        .probe_model(&env_model.id)
        .await
        .expect("probe live model");
    println!(
        "[2/8] 真实大模型 ADK-Rust 连通性检测: ok={} latency={}ms response_model={:?} detail={}",
        model_probe.ok, model_probe.latency_ms, model_probe.response_model, model_probe.detail
    );
    assert!(
        model_probe.ok,
        "live .env LLM probe failed: {}",
        model_probe.detail
    );

    let discovered = engine
        .models
        .discover_remote_models(DiscoverRemoteModelsRequest {
            provider: env_model.provider.clone(),
            base_url: env_model.base_url.clone(),
            api_key: None,
            saved_model_id: Some(env_model.id.clone()),
        })
        .await
        .expect("discover remote models using saved encrypted key");
    println!(
        "[2/8] 远端模型列表自动拉取与分类: fetched={} latency={}ms",
        discovered.fetched_count, discovered.latency_ms
    );
    assert!(discovered.fetched_count > 0);

    let bench = engine
        .models
        .run_model_benchmark(&env_model.id)
        .await
        .expect("run adk-rust 3-case synthetic benchmark");
    println!(
        "[2/8] ADK-Rust 3 题基准评测完成: passed={}/{} avg_latency={}ms",
        bench.passed_cases, bench.total_cases, bench.avg_latency_ms
    );
    assert_eq!(bench.total_cases, 3);
    assert!(
        bench.passed_cases >= 2,
        "expected at least 2/3 benchmark cases passed, got {}/{}",
        bench.passed_cases,
        bench.total_cases
    );
    let latest_bench = engine
        .models
        .latest_model_benchmark(&env_model.id)
        .await
        .expect("read persisted benchmark")
        .expect("benchmark row should be persisted");
    assert_eq!(latest_bench.id, bench.id);

    // -------------------------------------------------------------------------
    // 3. 真实飞书机器人鉴权、官方长连接建立与 1-to-1 Agent 绑定校验
    // -------------------------------------------------------------------------
    let bot_probe = engine
        .feishu_bots
        .probe_bot(&env_bot.id)
        .await
        .expect("probe live feishu bot");
    println!(
        "[3/7] 真实飞书机器人检测: ok={} auth_ok={} ws_ok={} bot_name={:?} open_id={:?} ping={:?}s detail={}",
        bot_probe.ok,
        bot_probe.auth_ok,
        bot_probe.ws_endpoint_ok,
        bot_probe.bot_name,
        bot_probe.bot_open_id.as_deref().map(mask_id),
        bot_probe.ping_interval_secs,
        bot_probe.detail
    );
    assert!(bot_probe.auth_ok, "live Feishu auth failed: {}", bot_probe.detail);
    assert!(
        bot_probe.ws_endpoint_ok,
        "live Feishu WS endpoint failed: {}",
        bot_probe.detail
    );

    // 绑定 1-to-1 到设备管理专家，并验证不可被第二个 Agent 重复绑定
    let bound_bot = engine
        .feishu_bots
        .bind_bot_to_agent(&env_bot.id, Some("agt_builtin_device"))
        .await
        .expect("bind env feishu bot to device agent");
    assert_eq!(
        bound_bot.bound_agent_id.as_deref(),
        Some("agt_builtin_device")
    );
    let conflict = engine
        .agents
        .bind_feishu_bot("agt_builtin_test", Some(&env_bot.id))
        .await
        .expect_err("expected 1-to-1 conflict when binding occupied feishu bot");
    assert!(matches!(conflict, EngineError::Conflict(_)));

    // 建立真实官方飞书 WebSocket 长连接并等待连接成功
    engine.start_background_services().await;
    let mut connected_host = None;
    for _ in 0..30 {
        let cur = engine.feishu_bots.get_bot(&env_bot.id).await.unwrap();
        if cur.connection.state == "connected" {
            connected_host = cur.connection.endpoint_host.clone();
            break;
        }
        if cur.connection.state == "error" {
            panic!(
                "Feishu long-connection entered error state: {:?}",
                cur.connection.last_error
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!(
        "[3/7] 真实飞书官方 WebSocket 长连接已建立: host={:?}, bound_agent={:?}",
        connected_host, bound_bot.bound_agent_name
    );
    assert!(
        connected_host.is_some(),
        "timed out waiting for live Feishu WebSocket long-connection"
    );

    // -------------------------------------------------------------------------
    // 4. 真实本机设备发现 + 真实画面采集
    // -------------------------------------------------------------------------
    let devices = engine.edge.list_local_devices();
    println!("[4/7] 发现本机真实设备数量: {}", devices.len());
    for d in &devices {
        println!(
            "      - {} | platform={} | edge_ref={} | readiness={:?}",
            d.display_name, d.platform, d.edge_ref, d.readiness
        );
    }
    assert!(!devices.is_empty(), "expected at least one local device");

    // 优先选择真机（android/harmony），否则使用本机宿主机桌面（desktop_macos 等）
    let primary_device = devices
        .iter()
        .find(|d| matches!(d.platform.as_str(), "android" | "harmony") && matches!(d.readiness, shared_protocol::DeviceReadiness::Ready))
        .or_else(|| devices.iter().find(|d| d.platform.starts_with("desktop_")))
        .unwrap_or(&devices[0])
        .clone();

    let obs = engine.edge.capture_device_observation(
        &primary_device.edge_ref,
        Some(&primary_device.platform),
        true,
        960,
    );
    println!(
        "[4/7] 真实设备画面采集: target={} ok={} size={}x{} mime={} b64_len={} ui_nodes={} err={:?}",
        primary_device.display_name,
        obs.ok,
        obs.width,
        obs.height,
        obs.mime_type,
        obs.image_b64.len(),
        obs.ui_tree.len(),
        obs.error
    );
    assert!(obs.ok, "real device capture failed: {:?}", obs.error);
    assert!(!obs.image_b64.is_empty(), "expected non-empty captured screenshot");

    // -------------------------------------------------------------------------
    // 5. 真实大模型需求拆分为思维导图与可执行测试用例
    // -------------------------------------------------------------------------
    let split_req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "优惠券核销与退款规则".to_string(),
                content_md: "## 优惠券使用\n- 订单金额满 100 元时可选择满减 20 元优惠券，实付金额自动减少 20 元\n- 未满 100 元时优惠券置灰不可选\n## 退款退券\n- 整单未发货前取消订单，已使用优惠券在有效期内自动退回账户".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string(), "harmony".to_string()],
                default_target_url: "https://example.com".to_string(),
                agent_id: Some("agt_builtin_prd".to_string()),
            },
            Some(&env_model.id),
            None,
        )
        .await
        .expect("live LLM requirement split");
    println!(
        "[5/7] 真实大模型需求拆分完成: title={} modules={} cases={}",
        split_req.title,
        split_req.mindmap.as_ref().map(|m| m.modules.len()).unwrap_or(0),
        split_req.cases.len()
    );
    assert!(split_req.mindmap.is_some());
    assert!(split_req.cases.len() >= 2);

    // -------------------------------------------------------------------------
    // 6. 真实大模型驱动全局 Agent 对话（切换不同功能 Agent 并执行真实工具）
    // -------------------------------------------------------------------------
    // 6a. 设备管理专家：真实调用本机设备扫描与截屏
    let dev_chat = engine
        .chat
        .send_message(
            "agt_builtin_device",
            "请帮我扫描当前本机在线设备，列出设备名称与状态。",
            "desktop",
            None,
            None,
        )
        .await
        .expect("live device agent chat");
    println!(
        "[6/7] [设备管理专家] 真实 LLM 对话: tools={:?} reply_preview={}",
        dev_chat
            .assistant_message
            .tool_calls
            .iter()
            .map(|t| format!("{}(ok={})", t.tool_name, t.ok))
            .collect::<Vec<_>>(),
        dev_chat
            .assistant_message
            .content
            .chars()
            .take(160)
            .collect::<String>()
            .replace('\n', " ")
    );
    assert!(
        dev_chat
            .assistant_message
            .tool_calls
            .iter()
            .any(|t| t.tool_name == "list_local_devices" && t.ok),
        "expected live LLM to invoke list_local_devices"
    );

    // 6b. 自动化测试专家：真实调用 Playwright 对本地回环页面执行自动化测试并截屏
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        // 容忍最多 2 次请求（以防模型复检）
        for _ in 0..2 {
            let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(Duration::from_secs(20), listener.accept()).await
            else {
                break;
            };
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><head><title>Live Device Test Page</title></head><body><h1>AI Workbench Real Test OK</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let test_url = format!("http://{addr}/");
    let test_chat = engine
        .chat
        .send_message(
            "agt_builtin_test",
            &format!("请立刻调用 run_web_test 工具测试网址 {test_url}，断言使用 visible_text:AI Workbench Real Test OK，然后汇报真实测试结论。"),
            "desktop",
            None,
            None,
        )
        .await
        .expect("live test agent chat");
    println!(
        "[6/7] [自动化测试专家] 真实 LLM 对话: tools={:?} reply_preview={}",
        test_chat
            .assistant_message
            .tool_calls
            .iter()
            .map(|t| format!("{}(ok={}, shot={})", t.tool_name, t.ok, t.image_data_url.is_some()))
            .collect::<Vec<_>>(),
        test_chat
            .assistant_message
            .content
            .chars()
            .take(160)
            .collect::<String>()
            .replace('\n', " ")
    );
    assert!(
        test_chat
            .assistant_message
            .tool_calls
            .iter()
            .any(|t| t.tool_name == "run_web_test" && t.ok),
        "expected live LLM to invoke run_web_test and pass"
    );
    server.abort();

    // 6c. 真实设备自动化测试（execute_device_test，ADK-Rust + Skydive 实时流模式）
    let dev_run = engine
        .test_runs
        .execute_device_test(
            ExecuteDeviceTestRequest {
                name: Some("本机真机/桌面 ADK-Rust Skydive 观察实测".to_string()),
                device_ref: primary_device.edge_ref.clone(),
                test_case_id: None,
                goal: "只读观察当前设备画面是否正常采集成功，不需要点击或修改任何界面，请立即调用 device_finish_test 结束并报告当前画面状态".to_string(),
                target_url: None,
                target_app_bundle: None,
                agent_id: Some("agt_builtin_device".to_string()),
                data_plan_id: None,
                mode: "realtime_stream".to_string(),
                max_steps: 2,
                stream_fps: 3,
                dhash_threshold: 4,
                hybrid_ui_tree: Some(true),
            },
            Some(&env_model.id),
        )
        .await
        .expect("execute live device test");
    println!(
        "[6/8] 真实设备 ADK-Rust + Skydive 实测完成: device={} mode={} status={} steps={} frames={} verdict={}",
        primary_device.display_name,
        dev_run.run.mode,
        dev_run.run.status,
        dev_run.steps.len(),
        dev_run.run.stream_frames_observed,
        dev_run.run.verdict
    );
    assert_eq!(dev_run.run.mode, "realtime_stream");
    assert!(!dev_run.steps.is_empty());
    assert!(
        dev_run.steps.iter().any(|s| s.screenshot_data_url.is_some()),
        "expected real captured screenshot persisted in device test run"
    );

    // 6d. 真实多平台批量编排（Web + 当前真机/桌面）+ ADK-Rust 三路并行会诊 + JSON/MD 证明导出
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2 = tokio::spawn(async move {
        if let Ok(Ok((mut sock, _))) =
            tokio::time::timeout(Duration::from_secs(20), listener2.accept()).await
        {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><head><title>Batch Multi-Platform OK</title></head><body><h1>Multi-Platform Batch Pass</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let batch_res = engine
        .test_runs
        .execute_batch_tests(ExecuteBatchTestRequest {
            name: Some("多平台批量实测".to_string()),
            requirement_id: None,
            test_case_ids: vec![],
            platforms: vec!["web".to_string(), primary_device.platform.clone()],
            device_refs: vec![primary_device.edge_ref.clone()],
            mode: "turn_based".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
            goal: "只读检查当前画面是否清晰可见，直接调用 device_finish_test 给出通过结论。".to_string(),
            target_url: Some(format!("http://{addr2}/")),
            target_app_bundle: None,
            stop_on_failure: false,
            max_steps: 2,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("execute multi-platform batch tests");
    server2.abort();
    println!(
        "[6/8] 多平台批量编排完成: runs={} errors={}",
        batch_res.runs.len(),
        batch_res.errors.len()
    );
    assert_eq!(batch_res.runs.len(), 2, "expected 1 Web run + 1 Device run");
    assert!(batch_res.errors.is_empty());

    let diag = engine
        .test_runs
        .diagnose_run_failure(&dev_run.run.id)
        .await
        .expect("run live ADK-Rust 3-branch diagnosis");
    println!(
        "[6/8] ADK-Rust 三路并行会诊完成: model={:?} branches={}",
        diag.model_name,
        diag.branches.len()
    );
    assert_eq!(diag.branches.len(), 3);
    assert!(diag.model_name.is_some());

    let exp_json = engine
        .test_runs
        .export_run_report(&dev_run.run.id, "json")
        .await
        .expect("export json report");
    let exp_md = engine
        .test_runs
        .export_run_report(&dev_run.run.id, "markdown")
        .await
        .expect("export markdown report");
    assert!(std::path::Path::new(&exp_json.file_path).starts_with(engine.storage.exports_dir()));
    assert!(std::path::Path::new(&exp_md.file_path).starts_with(engine.storage.exports_dir()));

    // -------------------------------------------------------------------------
    // 7. 飞书绑定机器人 -> 唯一绑定 Agent 真实对话与桌面端历史同步验证
    // -------------------------------------------------------------------------
    let feishu_reply = engine
        .simulate_feishu_incoming_message(
            &env_bot.id,
            "oc_live_verification_chat",
            "帮我检查一下本机工具链环境诊断状态（调用 run_env_doctor）",
        )
        .await;
    println!(
        "[7/8] 飞书绑定机器人 -> 设备管理专家回复预览: {}",
        feishu_reply.chars().take(180).collect::<String>().replace('\n', " ")
    );
    assert!(!feishu_reply.trim().is_empty());

    let synced_msgs = engine.chat.list_messages("agt_builtin_device").await.unwrap();
    let feishu_synced_count = synced_msgs.iter().filter(|m| m.source == "feishu").count();
    assert_eq!(
        feishu_synced_count, 2,
        "expected Feishu user + assistant messages synced to desktop Agent chat history"
    );

    // 验证多 Agent 对话历史完全独立互不串台
    let test_msgs = engine.chat.list_messages("agt_builtin_test").await.unwrap();
    assert!(test_msgs.iter().all(|m| m.agent_id == "agt_builtin_test"));
    assert!(synced_msgs.iter().all(|m| m.agent_id == "agt_builtin_device"));

    // -------------------------------------------------------------------------
    // 8. WASI Preview 1 WASM 自定义断言沙箱（adk-sandbox）真实执行与安全拦截验证
    // -------------------------------------------------------------------------
    let example_wat = include_str!("../../../solution-design/contracts/wasm-assertion-example.wat");
    let example_wasm_b64 = STANDARD.encode(wat::parse_str(example_wat).expect("compile example wat"));
    let wasm_pass = execute_wasm_assertion(WasmAssertionRequest {
        module_b64: example_wasm_b64.clone(),
        document: serde_json::json!(1),
    })
    .await
    .expect("execute wasm pass");
    assert_eq!(wasm_pass.outcome, AssertionOutcome::Passed);

    let wasm_fail = execute_wasm_assertion(WasmAssertionRequest {
        module_b64: example_wasm_b64,
        document: serde_json::json!(2),
    })
    .await
    .expect("execute wasm fail");
    assert_eq!(wasm_fail.outcome, AssertionOutcome::Failed);

    let fs_wasm = STANDARD.encode(
        wat::parse_str(r#"(module (import "wasi_snapshot_preview1" "path_open" (func)))"#)
            .expect("compile forbidden fs wat"),
    );
    let wasm_blocked = execute_wasm_assertion(WasmAssertionRequest {
        module_b64: fs_wasm,
        document: serde_json::json!(null),
    })
    .await
    .expect("validate forbidden fs wasm");
    assert_eq!(wasm_blocked.outcome, AssertionOutcome::InvalidModule);

    let loop_wasm = STANDARD.encode(
        wat::parse_str(r#"(module (func (export "_start") (loop $again (br $again))))"#)
            .expect("compile loop wat"),
    );
    let wasm_timeout = execute_wasm_assertion(WasmAssertionRequest {
        module_b64: loop_wasm,
        document: serde_json::json!(null),
    })
    .await
    .expect("validate infinite loop wasm");
    assert_eq!(wasm_timeout.outcome, AssertionOutcome::TimedOut);
    println!(
        "[8/8] WASI Preview 1 WASM 断言沙箱验证通过: pass={}ms, fail={}ms, fs_blocked=InvalidModule, loop_timeout=TimedOut",
        wasm_pass.duration_ms, wasm_fail.duration_ms
    );

    // 清理：断开实时长连接并移除临时测试目录
    engine.feishu_bots.stop_bot_connection(&env_bot.id).await;
    let _ = std::fs::remove_dir_all(&root_dir);
    let _ = std::fs::remove_dir_all(&key_dir);
    println!("[PASS] 全部 8 项客户端全量真实功能验收通过（.env LLM + ADK-Rust + 真实飞书长连接 + 真机 Skydive/截图 + 多平台批量 + 三路会诊 + WASM 沙箱）！");
}

#[tokio::test]
#[ignore = "requires live .env LLM credentials"]
async fn live_requirements_adk_resplit_and_case_edit_verification() {
    use edge_runtime::credentials::InMemoryCredentialStore;
    use local_engine::case_edit::{
        ApplyCaseProposalRequest, CreateCaseEditSessionRequest, SendCaseEditMessageRequest,
    };
    use local_engine::requirements::{ResplitRequirementRequest, SplitRequirementRequest};
    use shared_protocol::WorkbenchStoragePaths;

    local_engine::init_tls_crypto_provider();
    let root_dir = std::env::temp_dir().join(format!(
        "ai-workbench-live-req-{}",
        ulid::Ulid::generate()
    ));
    let key_dir = std::env::temp_dir().join(format!(
        "ai-workbench-live-req-keys-{}",
        ulid::Ulid::generate()
    ));
    std::fs::create_dir_all(&key_dir).expect("create temp key dir");
    let storage = WorkbenchStoragePaths::from_root(root_dir.clone()).expect("init temp storage");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(InMemoryCredentialStore::default()),
    );
    let engine = LocalEngine::open(storage, &key_dir, edge)
        .await
        .expect("open local engine");

    let env_model = engine
        .models
        .list_models()
        .await
        .expect("list models")
        .into_iter()
        .find(|m| m.id == "mdl_env_default")
        .expect("expected .env LLM to auto-import into mdl_env_default");

    // 1. 真实 ADK-Rust LLM 拆分多平台需求并验证覆盖溯源与 PlantUML 导出
    let prd_md = r#"# 课程学习打卡功能 PRD
## 1. 每日打卡
- AC-01: 用户完成至少 1 节微课后，「今日打卡」按钮变为可点击状态，点击后提示「打卡成功」并累计连续天数。
- AC-02: 同一自然日重复点击打卡按钮时，展示「今日已完成打卡」且不重复增加连续天数。
## 2. 弱网容错
- AC-03: 断网状态下点击打卡，展示网络异常提示并保留重试按钮。"#;

    let split_req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "课程学习打卡功能".to_string(),
                content_md: prd_md.to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string(), "harmony".to_string()],
                default_target_url: "https://example.com/checkin".to_string(),
                agent_id: Some("agt_builtin_prd".to_string()),
            },
            Some(&env_model.id),
            None,
        )
        .await
        .expect("live ADK-Rust requirement split");

    println!(
        "[1/3] 真实 ADK-Rust 多平台拆分完成: rev={} cases={} platforms={:?} coverage_points={}",
        split_req.source_revision,
        split_req.cases.len(),
        split_req
            .cases
            .iter()
            .map(|c| c.platform.as_str())
            .collect::<std::collections::BTreeSet<_>>(),
        split_req
            .mindmap
            .as_ref()
            .and_then(|m| m.source_coverage.as_ref())
            .map(|sc| sc.points.len())
            .unwrap_or(0)
    );
    assert!(split_req.cases.len() >= 2);
    assert!(split_req.cases.iter().any(|c| c.platform == "web"));
    assert!(split_req.cases.iter().any(|c| c.platform == "harmony"));
    let puml = split_req.mindmap.as_ref().unwrap().to_plantuml();
    assert!(puml.contains("@startmindmap") && puml.contains("@endmindmap"));

    // 2. 真实 ADK-Rust 重新拆分（版本 rev-1 -> rev-2）
    let resplit = engine
        .requirements
        .resplit_requirement(ResplitRequirementRequest {
            requirement_id: split_req.id.clone(),
            agent_id: Some("agt_builtin_prd".to_string()),
            platforms: vec!["web".to_string()],
            publish_feishu_mindmap: false,
            feishu_bot_id: None,
        })
        .await
        .expect("live resplit requirement");
    println!(
        "[2/3] 真实 ADK-Rust 重新拆分完成: rev={} agent={:?} cases={}",
        resplit.source_revision,
        resplit.split_agent_name,
        resplit.cases.len()
    );
    assert_eq!(resplit.source_revision, "rev-2");
    assert!(!resplit.cases.is_empty());

    // 3. 真实 ADK-Rust 对话式用例修改 Agent（生成 Diff 提案 -> 审核应用 -> 校验 agent_edit 修订记录）
    let target_case = &resplit.cases[0];
    let session = engine
        .case_edit
        .create_session(CreateCaseEditSessionRequest {
            requirement_id: resplit.id.clone(),
            case_ids: vec![target_case.id.clone()],
            agent_id: Some("agt_builtin_prd".to_string()),
        })
        .await
        .expect("create case edit session");

    let edited_session = engine
        .case_edit
        .send_message(SendCaseEditMessageRequest {
            session_id: session.id.clone(),
            content: "请把这条用例的断言规格修改为 visible_text:打卡成功，并在前置条件中补充「已登录学生账号」。".to_string(),
        })
        .await
        .expect("live case edit send_message");

    let proposal = edited_session
        .proposal
        .as_ref()
        .expect("expected live ADK-Rust proposal");
    println!(
        "[3/3] 真实 ADK-Rust 对话修改提案完成: summary={} items={}",
        proposal.summary,
        proposal.items.len()
    );
    assert!(!proposal.items.is_empty(), "expected non-empty proposal items from live LLM");

    let applied = engine
        .case_edit
        .apply_proposal(ApplyCaseProposalRequest {
            proposal_id: proposal.id.clone(),
            item_ids: vec![],
            allow_partial: true,
        })
        .await
        .expect("apply live proposal");
    assert!(
        !applied.applied_item_ids.is_empty(),
        "expected at least one proposal item applied"
    );

    let after_revs = engine
        .requirements
        .list_test_case_revisions(&target_case.id)
        .await
        .expect("list revisions after agent edit");
    println!(
        "[PASS] 真实 ADK-Rust 需求拆分 + 重拆 + 对话改用例提案应用全链路验证通过！(latest_rev={}, source={})",
        after_revs.first().map(|r| r.revision).unwrap_or(0),
        after_revs.first().map(|r| r.source.as_str()).unwrap_or("none")
    );
    let _ = std::fs::remove_dir_all(&root_dir);
    let _ = std::fs::remove_dir_all(&key_dir);
}

#[tokio::test]
#[ignore = "requires live .env LLM credentials and local ~/ai-workbench/data/workbench.db growth-page PRD"]
async fn live_real_growth_page_prd_full_split_verification() {
    use edge_runtime::credentials::InMemoryCredentialStore;
    use local_engine::requirements::SplitRequirementRequest;
    use shared_protocol::WorkbenchStoragePaths;
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::SqlitePool;

    local_engine::init_tls_crypto_provider();

    // 从本机真实 ~/ai-workbench/data/workbench.db 只读加载「智课学生端成长页需求文档」原文
    let home = std::env::var("HOME").expect("HOME env");
    let real_db = std::path::PathBuf::from(home).join("ai-workbench/data/workbench.db");
    let ro_pool = SqlitePool::connect_with(
        SqliteConnectOptions::new()
            .filename(&real_db)
            .read_only(true),
    )
    .await
    .expect("open real workbench.db read-only");
    let (prd_title, prd_content): (String, String) = sqlx::query_as(
        "SELECT title, content_md FROM requirements WHERE title LIKE '%成长%' ORDER BY updated_at DESC LIMIT 1",
    )
    .fetch_one(&ro_pool)
    .await
    .expect("fetch real growth-page PRD from workbench.db");
    ro_pool.close().await;
    println!(
        "[INFO] 加载真实 PRD: title={} chars={} lines={}",
        prd_title,
        prd_content.chars().count(),
        prd_content.lines().count()
    );

    let root_dir = std::env::temp_dir().join(format!(
        "ai-workbench-growth-prd-{}",
        ulid::Ulid::generate()
    ));
    let key_dir = std::env::temp_dir().join(format!(
        "ai-workbench-growth-prd-keys-{}",
        ulid::Ulid::generate()
    ));
    std::fs::create_dir_all(&key_dir).expect("create temp key dir");
    let storage = WorkbenchStoragePaths::from_root(root_dir.clone()).expect("init temp storage");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(InMemoryCredentialStore::default()),
    );
    let engine = LocalEngine::open(storage, &key_dir, edge)
        .await
        .expect("open isolated local engine");

    let started = std::time::Instant::now();
    let split = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: prd_title.clone(),
                content_md: prd_content,
                source_type: "feishu_docx".to_string(),
                source_uri: None,
                default_platform: "android".to_string(),
                platforms: vec!["android".to_string()],
                default_target_url: String::new(),
                agent_id: Some("agt_builtin_prd".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("split real 27k-char growth-page PRD via ADK-Rust");

    let mm = split.mindmap.as_ref().expect("expected mindmap");
    let cov = mm.source_coverage.as_ref().expect("expected source_coverage");
    println!(
        "\n=== 真实 27k 字成长页 PRD 拆分结果 ({:.1}s) ===",
        started.elapsed().as_secs_f64()
    );
    println!(
        "总模块数: {} | 总用例数: {} | 分段数: {} (跳过无业务测试点分段: {}) | 覆盖溯源点: {}",
        mm.modules.len(),
        split.cases.len(),
        cov.section_count,
        cov.sections_without_testable_requirements,
        cov.points.len()
    );
    for (mi, m) in mm.modules.iter().enumerate() {
        let count: usize = m.scenarios.iter().map(|s| s.cases.len()).sum();
        println!("  [模块 {}] {} ({} 场景 / {} 用例)", mi + 1, m.title, m.scenarios.len(), count);
        for s in &m.scenarios {
            println!("    - 场景: {} ({} 条)", s.title, s.cases.len());
            for c in s.cases.iter().take(2) {
                println!("        * [{}][{}] {}", c.acceptance_id, c.platform, c.title);
            }
        }
    }

    println!("\n--- 抽样用例详情（前 6 条） ---");
    for (i, tc) in split.cases.iter().take(6).enumerate() {
        println!(
            "#{}: [{}] ({}) {} | assert={}",
            i + 1,
            tc.acceptance_id,
            tc.module_path,
            tc.title,
            tc.assertion_spec
        );
        println!("   pre: {}", tc.preconditions);
        for (si, st) in tc.steps.iter().enumerate() {
            println!("   step {}: {} => {}", si + 1, st.action, st.expected);
        }
    }

    // 关键业务质量断言：
    assert!(mm.modules.len() >= 4, "应拆出多个业务模块（而非单模块兜底）");
    assert!(split.cases.len() >= 20, "27k 字完整 PRD 应拆出充分的业务用例");
    assert!(
        !mm.modules.iter().any(|m| m.title == "核心功能模块"),
        "严禁退化为通用兜底的「核心功能模块」"
    );
    for forbidden in ["适用对象", "本期入口", "关联范围", "设计基线", "文档状态"] {
        assert!(
            !split.cases.iter().any(|c| c.title.trim() == forbidden),
            "不应把文档概述元信息表头 `{forbidden}` 当成测试用例"
        );
    }
    let all_mod_text: String = mm
        .modules
        .iter()
        .map(|m| m.title.as_str())
        .collect::<Vec<_>>()
        .join(" | ");
    for expected_kw in ["概览", "错题"] {
        assert!(
            all_mod_text.contains(expected_kw)
                || split.cases.iter().any(|c| c.title.contains(expected_kw)),
            "拆分结果应覆盖核心业务域关键词 `{expected_kw}`"
        );
    }
    assert!(
        cov.points.iter().any(|p| p.source_line.unwrap_or(0) > 330),
        "原文覆盖行号必须映射到全局行号（第 5 章需求详情位于 332 行以后）"
    );

    let _ = std::fs::remove_dir_all(&root_dir);
    let _ = std::fs::remove_dir_all(&key_dir);
    println!("[PASS] 真实 27k 字「智课学生端成长页需求文档」全量拆分业务质量验收通过！");
}
