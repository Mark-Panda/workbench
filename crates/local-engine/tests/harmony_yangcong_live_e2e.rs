//! 真实鸿蒙测试机（HUAWEI Mate 70 / HDC）+「洋葱学园」APP 全链路真机端到端验收测试。
//! 运行命令：
//!   cargo test -p local-engine --test harmony_yangcong_live_e2e -- --ignored --nocapture

use std::sync::Arc;
use std::time::Duration;

use edge_runtime::credentials::InMemoryCredentialStore;
use edge_runtime::EdgeRuntime;
use local_engine::models::DiscoverRemoteModelsRequest;
use local_engine::requirements::SplitRequirementRequest;
use local_engine::test_runs::ExecuteDeviceTestRequest;
use local_engine::LocalEngine;
use shared_protocol::{DeviceReadiness, ViewportControlAction, WorkbenchStoragePaths};

#[tokio::test]
#[ignore = "requires a connected and authorized HarmonyOS device with com.yangcong345.math installed and live .env LLM"]
async fn live_harmonyos_yangcong_app_full_client_verification() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let dotenv_path = workspace_root.join(".env");
    if dotenv_path.exists() {
        let _ = dotenvy::from_path_override(&dotenv_path);
    }

    let tmp_root = std::env::temp_dir().join(format!(
        "aiw_harmony_yangcong_e2e_{}",
        ulid::Ulid::generate()
    ));
    let storage = WorkbenchStoragePaths::from_root(tmp_root.clone()).expect("init test storage");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(InMemoryCredentialStore::default()),
    );
    let engine = LocalEngine::open_in_memory(storage.clone(), edge, "harmony-live-e2e-secret")
        .await
        .expect("open local engine");

    // -------------------------------------------------------------------------
    // 1. 宿主机自动化依赖体检与连接设备自动调试 + 远端模型自动拉取与分类
    // -------------------------------------------------------------------------
    let prov = engine
        .edge
        .auto_provision_and_debug(false, &["harmony".to_string()]);
    println!(
        "[1/8] 宿主机依赖体检与自动调试: ready={} summary={}",
        prov.all_connected_ready, prov.summary
    );
    for pkg in &prov.packages {
        println!(
            "      pkg={} ({}) status={} version={:?}",
            pkg.id, pkg.target_platform, pkg.status, pkg.version
        );
    }
    for dr in &prov.device_reports {
        println!(
            "      dev={} ({}) comm_ok={} checks={}",
            dr.display_name,
            dr.platform,
            dr.comm_ok,
            dr.checks.len()
        );
    }
    assert!(
        prov.device_reports
            .iter()
            .any(|d| d.platform == "harmony" && d.comm_ok),
        "expected HarmonyOS device auto-debug communication ok"
    );

    let default_model = engine
        .models
        .list_models()
        .await
        .expect("list models")
        .into_iter()
        .find(|m| m.is_default)
        .expect("expected default seeded .env model");
    if let Ok(disc) = engine
        .models
        .discover_remote_models(DiscoverRemoteModelsRequest {
            provider: default_model.provider.clone(),
            base_url: default_model.base_url.clone(),
            api_key: None,
            saved_model_id: Some(default_model.id.clone()),
        })
        .await
    {
        println!(
            "[1/8] 远端模型列表拉取成功: fetched={} latency={}ms (示例: {:?})",
            disc.fetched_count,
            disc.latency_ms,
            disc.items
                .iter()
                .take(3)
                .map(|i| format!("{}={:?}", i.upstream_model_id, i.capabilities))
                .collect::<Vec<_>>()
        );
        assert!(disc.fetched_count > 0);
    }

    let doctor_items = engine.edge.run_env_doctor();
    let hdc_item = doctor_items
        .iter()
        .find(|i| i.id == "hdc")
        .expect("hdc doctor item");
    println!(
        "[1/8] 环境诊断 HDC: status={} version={:?} detail={}",
        hdc_item.status, hdc_item.version, hdc_item.detail
    );
    assert_eq!(hdc_item.status, "ok", "hdc should be ok in env doctor");

    // -------------------------------------------------------------------------
    // 2. 真机发现：验证自动发现已授权的鸿蒙真机
    // -------------------------------------------------------------------------
    let devices = engine.edge.list_local_devices();
    println!("[2/7] 发现设备总数: {}", devices.len());
    for d in &devices {
        println!(
            "      - {} | platform={} | ref={} | readiness={:?} | transport={}",
            d.display_name, d.platform, d.edge_ref, d.readiness, d.transport_mode
        );
    }
    let harmony_dev = devices
        .iter()
        .find(|d| d.platform == "harmony" && d.readiness == DeviceReadiness::Ready)
        .expect("expected a Ready HarmonyOS device")
        .clone();
    println!(
        "[2/7] 锁定鸿蒙测试机: {} ({})",
        harmony_dev.display_name, harmony_dev.edge_ref
    );

    // -------------------------------------------------------------------------
    // 3. 枚举真机应用：验证发现「洋葱学园」com.yangcong345.math
    // -------------------------------------------------------------------------
    let apps = engine
        .edge
        .list_device_apps(&harmony_dev.edge_ref, Some("harmony"));
    println!(
        "[3/7] 枚举已安装应用总数={}，前 8 项={:?}",
        apps.len(),
        apps.iter().take(8).collect::<Vec<_>>()
    );
    assert!(
        apps.iter().any(|p| p == "com.yangcong345.math"),
        "expected com.yangcong345.math installed on HarmonyOS device"
    );

    // -------------------------------------------------------------------------
    // 4. 回到桌面 -> 客户端一键启动洋葱学园 -> 截屏 + 优化版鸿蒙控件树感知
    // -------------------------------------------------------------------------
    let home_res = engine.edge.execute_device_action(
        &harmony_dev.edge_ref,
        Some("harmony"),
        &ViewportControlAction::ManualKey {
            key: "home".to_string(),
        },
    );
    println!("[4/7] 返回主页: ok={} summary={}", home_res.ok, home_res.summary);
    assert!(home_res.ok);
    tokio::time::sleep(Duration::from_millis(800)).await;

    let launch_res = engine.edge.execute_device_action(
        &harmony_dev.edge_ref,
        Some("harmony"),
        &ViewportControlAction::LaunchApp {
            bundle_name: "com.yangcong345.math".to_string(),
            ability_name: None,
        },
    );
    println!(
        "[4/7] 启动洋葱学园: ok={} summary={}",
        launch_res.ok, launch_res.summary
    );
    assert!(launch_res.ok, "launch com.yangcong345.math failed: {}", launch_res.summary);
    tokio::time::sleep(Duration::from_secs(3)).await;

    let obs = engine.edge.capture_device_observation(
        &harmony_dev.edge_ref,
        Some("harmony"),
        true,
        960,
    );
    println!(
        "[4/7] 画面与控件树采集: ok={} {}x{} ui_nodes={} dhash={}",
        obs.ok,
        obs.width,
        obs.height,
        obs.ui_tree.len(),
        obs.dhash_hex
    );
    for n in obs.ui_tree.iter().take(20) {
        println!(
            "      [{}] {} text='{}' id='{}' center=({:.2},{:.2}) clickable={}",
            n.ref_id, n.role, n.text, n.resource_id, n.center_x, n.center_y, n.clickable
        );
    }
    assert!(obs.ok && !obs.image_b64.is_empty(), "capture failed: {:?}", obs.error);
    assert!(
        obs.ui_tree.len() >= 8,
        "expected rich pruned HarmonyOS UI tree on Yangcong app"
    );
    assert!(
        !obs.ui_tree
            .iter()
            .any(|n| n.text.contains("token=") || n.text.contains("session=")),
        "security invariant violated: URL query credentials leaked into UI tree"
    );
    let has_tab_id = obs
        .ui_tree
        .iter()
        .any(|n| n.resource_id.contains("Tab button index"));
    println!("[4/7] 底部栏语义 ID 透传检查 (Tab button index): {has_tab_id} | URL 脱敏校验: passed");

    // -------------------------------------------------------------------------
    // 5. 需求拆分（多选平台 + ADK-Rust 驱动）
    // -------------------------------------------------------------------------
    let split_req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "洋葱学园鸿蒙版-发现与视频频道".to_string(),
                content_md: "## 发现频道\n- 启动洋葱学园 APP 后正常进入发现页，顶部展示「发现洋葱」「洋葱商城」「洋葱视频」标签\n- 点击「洋葱视频」标签后切换到视频频道并展示系列视频列表\n- 在洋葱视频页向上滑动可流畅浏览更多视频卡片".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "harmony".to_string(),
                platforms: vec!["harmony".to_string(), "android".to_string()],
                default_target_url: String::new(),
                agent_id: Some("agt_builtin_prd".to_string()),
            },
            None,
            None,
        )
        .await
        .expect("split Yangcong multi-platform requirement");
    println!(
        "[5/8] 多平台 ADK-Rust 需求拆分完成: title='{}' cases={} platforms={:?}",
        split_req.title,
        split_req.cases.len(),
        split_req
            .cases
            .iter()
            .map(|c| c.platform.as_str())
            .collect::<Vec<_>>()
    );
    assert!(split_req.cases.len() >= 2);
    let harmony_case_id = split_req
        .cases
        .iter()
        .find(|c| c.platform == "harmony")
        .map(|c| c.id.clone())
        .unwrap_or_else(|| split_req.cases[0].id.clone());

    // -------------------------------------------------------------------------
    // 6. ADK-Rust + Skydive 混合实时流模式真机测试（洋葱学园 APP）
    // -------------------------------------------------------------------------
    let _ = engine.edge.execute_device_action(
        &harmony_dev.edge_ref,
        Some("harmony"),
        &ViewportControlAction::ManualKey {
            key: "home".to_string(),
        },
    );
    tokio::time::sleep(Duration::from_millis(800)).await;

    let skydive_run = engine
        .test_runs
        .execute_device_test(
            ExecuteDeviceTestRequest {
                name: Some("鸿蒙 Skydive 实时流实测：洋葱学园发现与视频频道".to_string()),
                device_ref: harmony_dev.edge_ref.clone(),
                test_case_id: Some(harmony_case_id.clone()),
                goal: "1. 使用 device_launch_app 启动洋葱学园 APP（包名 com.yangcong345.math）；2. 若顶部未看到「洋葱视频」，点击底部最左侧「发现」导航（Tab button index = 0）；3. 点击顶部「洋葱视频」标签切换到视频频道；4. 向上滑动一次浏览视频列表后调用 device_finish_test 判定通过。".to_string(),
                target_url: None,
                target_app_bundle: Some("com.yangcong345.math".to_string()),
                agent_id: Some("agt_builtin_test".to_string()),
                data_plan_id: None,
                mode: "realtime_stream".to_string(),
                max_steps: 8,
                stream_fps: 3,
                dhash_threshold: 4,
                hybrid_ui_tree: Some(true),
            },
            None,
        )
        .await
        .expect("execute live HarmonyOS Skydive device test");

    println!(
        "[6/8] ADK-Rust + Skydive 真机测试完成: status={} mode={} frames_observed={} skipped_static={} verdict={}",
        skydive_run.run.status,
        skydive_run.run.mode,
        skydive_run.run.stream_frames_observed,
        skydive_run.run.stream_frames_skipped_static,
        skydive_run.run.verdict
    );
    for st in &skydive_run.steps {
        println!(
            "      Step #{}: [{}] {} ({}ms, ui_nodes={}, dhash_bits={}) | {}",
            st.step_index,
            st.outcome,
            st.title,
            st.duration_ms,
            st.ui_nodes_count,
            st.changed_bits,
            st.detail
        );
    }
    assert_eq!(skydive_run.run.mode, "realtime_stream");
    assert_eq!(
        skydive_run.run.status, "passed",
        "expected HarmonyOS Skydive device test passed, verdict: {}",
        skydive_run.run.verdict
    );
    assert!(
        skydive_run.steps.iter().any(|s| s.screenshot_data_url.is_some()),
        "expected Skydive real screenshots saved as evidence"
    );
    let exp_md = engine
        .test_runs
        .export_run_report(&skydive_run.run.id, "markdown")
        .await
        .expect("export markdown report");
    println!("[6/8] 已导出白盒 Markdown 报告: {} ({} bytes)", exp_md.file_path, exp_md.bytes_written);

    // -------------------------------------------------------------------------
    // 7. ADK-Rust + 屏幕截图回合制（turn_based）真机测试（洋葱学园 APP）
    // -------------------------------------------------------------------------
    let turn_run = engine
        .test_runs
        .execute_device_test(
            ExecuteDeviceTestRequest {
                name: Some("鸿蒙屏幕截图模式实测：洋葱学园首页控件校验".to_string()),
                device_ref: harmony_dev.edge_ref.clone(),
                test_case_id: Some(harmony_case_id),
                goal: "确认当前处于洋葱学园 APP（若不在则调用 device_launch_app 启动 com.yangcong345.math），点击底部「发现」或确认顶部「发现洋葱」「洋葱视频」可见后立即调用 device_finish_test 判定通过。".to_string(),
                target_url: None,
                target_app_bundle: Some("com.yangcong345.math".to_string()),
                agent_id: Some("agt_builtin_test".to_string()),
                data_plan_id: None,
                mode: "turn_based".to_string(),
                max_steps: 5,
                stream_fps: 3,
                dhash_threshold: 4,
                hybrid_ui_tree: Some(true),
            },
            None,
        )
        .await
        .expect("execute live HarmonyOS turn_based device test");
    println!(
        "[7/8] ADK-Rust + 屏幕截图模式测试完成: status={} mode={} verdict={}",
        turn_run.run.status, turn_run.run.mode, turn_run.run.verdict
    );
    assert_eq!(turn_run.run.mode, "turn_based");
    assert_eq!(
        turn_run.run.status, "passed",
        "expected HarmonyOS turn_based device test passed, verdict: {}",
        turn_run.run.verdict
    );

    // -------------------------------------------------------------------------
    // 8. ADK-Rust 全局 Agent 对话：设备管理专家自然语言检查鸿蒙真机与洋葱学园应用
    // -------------------------------------------------------------------------
    let chat_res = engine
        .chat
        .send_message(
            "agt_builtin_device",
            "请扫描当前连接的鸿蒙测试机，并检查上面是否安装了洋葱学园应用（告诉我它的完整包名）。",
            "desktop",
            None,
            None,
        )
        .await
        .expect("device agent chat");
    println!(
        "[8/8] ADK-Rust 设备管理 Agent 对话回复:\n{}\n      调用工具: {:?}",
        chat_res.assistant_message.content,
        chat_res
            .assistant_message
            .tool_calls
            .iter()
            .map(|t| format!("{}({})", t.tool_name, t.ok))
            .collect::<Vec<_>>()
    );
    assert!(
        chat_res
            .assistant_message
            .content
            .contains("com.yangcong345.math"),
        "expected assistant reply to report com.yangcong345.math"
    );

    // 测试收尾：确保界面停留在洋葱学园首页干净状态，并清理临时测试目录
    let _ = std::fs::remove_dir_all(&tmp_root);
    println!("=== HARMONYOS YANGCONG REAL-DEVICE E2E VERIFICATION ALL PASSED ===");
}
