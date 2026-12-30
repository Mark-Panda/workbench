//! 真实 Android 测试机（OPPO PBEM00 / ADB）+「智课学生端成长页需求文档」真实测试用例自动化测试。
//! 直接连接 `~/ai-workbench/data/workbench.db`，验证：
//! 1. 宿主机依赖体检 + 连接设备全链路自动调试（含 Android INJECT_EVENTS / pm / screencap / uiautomator / Skydive）；
//! 2. 真实非阻塞异步批量队列 (`start_batch_tests`)：Skydive 实时流模式 (`realtime_stream`)；
//! 3. 真实非阻塞异步批量队列 (`start_batch_tests`)：屏幕截图回合制模式 (`turn_based`)；
//! 4. 导出真实白盒 Markdown 测试报告至 `~/ai-workbench/exports/`。
//!
//! 运行命令：
//!   cargo test -p local-engine --test android_oppo_zhike_live_e2e -- --ignored --nocapture

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use edge_runtime::credentials::OsKeychainStore;
use edge_runtime::EdgeRuntime;
use local_engine::test_credentials::CreateTestCredentialRequest;
use local_engine::test_runs::ExecuteBatchTestRequest;
use local_engine::LocalEngine;
use shared_protocol::{DeviceReadiness, WorkbenchStoragePaths};

#[tokio::test]
#[ignore = "requires connected & authorized Android OPPO device with com.yangcong345.zhike and live .env LLM"]
async fn live_android_oppo_zhike_growth_page_requirement_batches() {
    local_engine::init_tls_crypto_provider();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let dotenv_path = workspace_root.join(".env");
    if dotenv_path.exists() {
        let _ = dotenvy::from_path_override(&dotenv_path);
    }

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench storage");
    let home = std::env::var("HOME").expect("HOME env");
    let key_fallback_dir = PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("com.aiworkbench.desktop");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage.clone(), &key_fallback_dir, edge)
        .await
        .expect("open real ~/ai-workbench LocalEngine");

    // -------------------------------------------------------------------------
    // 1. 宿主机依赖自检 + 连接设备全链路自动调试
    // -------------------------------------------------------------------------
    let prov = engine
        .edge
        .auto_provision_and_debug(false, &["android".to_string()]);
    println!(
        "\n[1/4] 宿主机依赖与设备自动调试: all_ready={} summary={}",
        prov.all_connected_ready, prov.summary
    );
    for act in &prov.installed_actions {
        println!("      ACTION: {act}");
    }
    for pkg in &prov.packages {
        println!(
            "      PKG: {:<18} platform={:<13} req={:<5} status={:<19} ver={:?}",
            pkg.id, pkg.target_platform, pkg.required_for_connected, pkg.status, pkg.version
        );
    }
    for dr in &prov.device_reports {
        println!(
            "      DEV: {} ({}) comm_ok={} action='{}' hint={:?}",
            dr.display_name, dr.edge_ref, dr.comm_ok, dr.action_taken, dr.next_hint
        );
        for c in &dr.checks {
            println!("           - [{}] {}: {}", if c.ok { "OK" } else { "FAIL" }, c.check_name, c.detail);
        }
    }

    let devices = engine.edge.list_local_devices();
    // 同局域网已开启 ADB TCP（如 10.8.207.173:5555）时优先选用 TCP 通道以彻底规避 Apple Silicon USB 过载
    let android_dev = devices
        .iter()
        .find(|d| {
            d.platform == "android"
                && d.readiness == DeviceReadiness::Ready
                && d.transport_mode == "tcp_adb"
        })
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        })
        .expect("expected a Ready Android device (OPPO PBEM00)")
        .clone();
    println!(
        "[1/4] 锁定 Android 测试机: {} ({})",
        android_dev.display_name, android_dev.edge_ref
    );

    let android_report = prov
        .device_reports
        .iter()
        .find(|r| r.edge_ref == android_dev.edge_ref)
        .expect("expected Android device debug report");
    assert!(
        android_report.comm_ok,
        "expected Android device auto-debug comm_ok=true, hint={:?}",
        android_report.next_hint
    );

    let models = engine.models.list_models().await.expect("list models");
    let default_model = models
        .iter()
        .find(|m| m.is_default && m.enabled)
        .expect("expected enabled default LLM");
    println!(
        "[1/4] 当前默认模型: {} ({}) provider={} supports_vision={} caps={:?}",
        default_model.name,
        default_model.model_name,
        default_model.provider,
        default_model.supports_vision,
        default_model.capabilities
    );
    assert!(
        default_model.supports_vision,
        "deepseek-v4.1-flash must have supports_vision=true for WebView Android app testing"
    );

    let req_id = "req_01MB0CFWBT1XS7D0S7D2BPAEYG".to_string();
    let bundle = "com.yangcong345.zhike".to_string();

    // -------------------------------------------------------------------------
    // 2. 批量测试 #1：Skydive 实时流模式 (realtime_stream)
    //    - PRD-003-002: 成长页模块展示顺序与今日模式结构验证
    //    - PRD-006-007: 统计口径抽屉从右侧打开、固定标题滚动与关闭验证
    // -------------------------------------------------------------------------
    let skydive_cases = vec![
        "tc_01MB0GHA2Q9J6QRES4MP7JAQE6".to_string(),
        "tc_01MB0GHA30PJRTQMTRX4TVMMY5".to_string(),
    ];
    let batch1 = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("OPPO真机实测 · 智课成长页 (Skydive实时流)".to_string()),
            requirement_id: Some(req_id.clone()),
            test_case_ids: skydive_cases,
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            mode: "realtime_stream".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
            goal: "当前测试账号为「入校学生03」（当前学段为初中、班级「7年级1班-勿动」），请按实际真机当前登录账号与当前自然日期开展用例交互验证，不要退出或切换账号；如遇到页面与 PRD 文案/模块/功能有差异或缺少某前提（如竖屏锁定），请在结论中客观记录真实观察。".to_string(),
            target_url: None,
            target_app_bundle: Some(bundle.clone()),
            stop_on_failure: false,
            max_steps: 10,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("start Skydive batch");
    println!(
        "\n[2/4] 已启动 Skydive 异步批次: {} (total={})",
        batch1.id, batch1.total_items
    );

    let batch1_done = wait_batch_finish(&engine, &batch1.id, Duration::from_secs(360)).await;
    print_batch_summary("[2/4] Skydive 批次结果", &engine, &batch1_done).await;
    assert_ne!(batch1_done.status, "running");
    assert_eq!(batch1_done.completed_items, batch1_done.total_items);

    // -------------------------------------------------------------------------
    // 3. 批量测试 #2：屏幕截图回合制模式 (turn_based)
    //    - PRD-003-007: 范围与学科联合筛选弹层草稿与提交/取消行为
    //    - PRD-006-013: 点击未完成入口打开对应抽屉并校验标题、总数与倒序排列
    // -------------------------------------------------------------------------
    let turn_cases = vec![
        "tc_01MB0GHA2QWEDNVJDKJK4QFT10".to_string(),
        "tc_01MB0GHA301H2PFYBYJ8QPS2KA".to_string(),
    ];
    let batch2 = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("OPPO真机实测 · 智课成长页 (屏幕截图模式)".to_string()),
            requirement_id: Some(req_id.clone()),
            test_case_ids: turn_cases,
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            mode: "turn_based".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
            goal: "当前测试账号为「入校学生03」（当前学段为初中、班级「7年级1班-勿动」），请按实际真机当前登录账号与现有数据开展用例交互验证，不要退出或切换账号；如实记录实际观察到的弹层/抽屉内容、数据状态及与 PRD 断言的一致或差异点。".to_string(),
            target_url: None,
            target_app_bundle: Some(bundle.clone()),
            stop_on_failure: false,
            max_steps: 10,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("start turn_based batch");
    println!(
        "\n[3/4] 已启动 屏幕截图 异步批次: {} (total={})",
        batch2.id, batch2.total_items
    );

    let batch2_done = wait_batch_finish(&engine, &batch2.id, Duration::from_secs(360)).await;
    print_batch_summary("[3/4] 屏幕截图 批次结果", &engine, &batch2_done).await;
    assert_ne!(batch2_done.status, "running");
    assert_eq!(batch2_done.completed_items, batch2_done.total_items);

    println!("\n=== [4/4] OPPO PBEM00 REAL REQUIREMENT AUTOMATION COMPLETED ===");
}

#[tokio::test]
#[ignore = "requires OPPO ADB device + WORKBENCH_LIVE_TEST_PWD env + live .env LLM"]
async fn live_android_oppo_zhike_multi_account_credential_suite() {
    local_engine::init_tls_crypto_provider();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let dotenv_path = workspace_root.join(".env");
    if dotenv_path.exists() {
        let _ = dotenvy::from_path_override(&dotenv_path);
    }

    let test_pwd = std::env::var("WORKBENCH_LIVE_TEST_PWD")
        .expect("WORKBENCH_LIVE_TEST_PWD env must be provided at runtime (never hardcoded)");

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench storage");
    let home = std::env::var("HOME").expect("HOME env");
    let key_fallback_dir = PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("com.aiworkbench.desktop");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage.clone(), &key_fallback_dir, edge)
        .await
        .expect("open real ~/ai-workbench LocalEngine");

    // 1. 将飞书文档《班级阶段学情测试账号》中的测试环境账号加密写入本地 test_credentials 表（AES-256-GCM，仅以占位符注入模型）
    let ensure_cred = |label: &'static str, phone: &'static str, scope: &'static str| {
        let eng = engine.clone();
        let pwd = test_pwd.clone();
        async move {
            let existing = eng
                .test_credentials
                .list_credentials()
                .await
                .expect("list credentials");
            if let Some(found) = existing.into_iter().find(|c| c.label == label) {
                return found;
            }
            eng.test_credentials
                .create_credential(CreateTestCredentialRequest {
                    label: label.to_string(),
                    target_scope: scope.to_string(),
                    username: phone.to_string(),
                    password: pwd,
                    notes: "来源：飞书文档《班级阶段学情测试账号》xy-test.yangcong345.com 测试环境".to_string(),
                })
                .await
                .expect("create encrypted test credential")
        }
    };

    let cred_stu2 = ensure_cred("智课测试环境-测试学生2", "18720261102", "xy-test/测试班级1").await;
    let cred_stu6 = ensure_cred("智课测试环境-测试学生6", "18720261202", "xy-test/测试班级1").await;
    let cred_c2_stu1 = ensure_cred("智课测试环境-测试二班学生1", "18720262011", "xy-test/测试班级2").await;
    let stu2_user_ph = format!("{{{{CRED:{}:username}}}}", cred_stu2.id);
    let stu2_pwd_ph = format!("{{{{CRED:{}:password}}}}", cred_stu2.id);
    let c2_user_ph = format!("{{{{CRED:{}:username}}}}", cred_c2_stu1.id);
    let c2_pwd_ph = format!("{{{{CRED:{}:password}}}}", cred_c2_stu1.id);
    println!(
        "\n[1/4] 已加密保存 3 个测试环境学生凭据（明文密码已加密隔离，不落日志/模型上下文）:\n      - {} -> {} ({})\n      - {} -> {} ({})\n      - {} -> {} ({})",
        cred_stu2.label, cred_stu2.id, stu2_user_ph,
        cred_stu6.label, cred_stu6.id, format!("{{{{CRED:{}:username}}}}", cred_stu6.id),
        cred_c2_stu1.label, cred_c2_stu1.id, c2_user_ph,
    );

    let devices = engine.edge.list_local_devices();
    let android_dev = devices
        .iter()
        .find(|d| {
            d.platform == "android"
                && d.readiness == DeviceReadiness::Ready
                && d.transport_mode == "tcp_adb"
        })
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        })
        .expect("expected Ready Android device")
        .clone();
    println!(
        "[1/4] 目标真机: {} ({})",
        android_dev.display_name, android_dev.edge_ref
    );

    let req_id = "req_01MB0CFWBT1XS7D0S7D2BPAEYG".to_string();
    let bundle = "com.yangcong345.zhike".to_string();

    // -------------------------------------------------------------------------
    // 2. 用例 A：PRD-004-003 换账号清除前一账号结果与选择并重新取学段（入校学生03 -> 测试学生2）
    // -------------------------------------------------------------------------
    let b_switch1 = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("OPPO多账号实测 · 切换至测试学生2 (PRD-004-003)".to_string()),
            requirement_id: Some(req_id.clone()),
            test_case_ids: vec!["tc_01MB0GHA2SBYYKAE61NRP3Z9KT".to_string()],
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            mode: "turn_based".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
            goal: format!(
                "请使用加密凭据占位符完成换账号实测（验证换账号后是否清除前一账号“入校学生03”的筛选“初中&数学&7年级1班-勿动”与数据并按新账号重新取学段）：\n\
                 1. 若当前仍在旧账号（如入校学生03），点击右上角账号菜单 → 点击「退出登录」（若有二次确认弹框则点确认）；\n\
                 2. 在登录页切换至手机号+密码登录（若默认验证码登录则先切换密码登录），点击手机号输入框调用 device_input_text 传入 text=\"{user}\"（clear_first=true），再点击密码输入框调用 device_input_text 传入 text=\"{pwd}\"（clear_first=true），勾选用户协议（如有）并点击登录；\n\
                 3. 登录成功后点击顶部「成长」进入成长页，观察并如实记录：当前登录用户名、页头“范围与学科”回显、时间入口默认值，以及是否已清除前一账号的“数学/7年级1班-勿动”筛选与结果。",
                user = stu2_user_ph,
                pwd = stu2_pwd_ph,
            ),
            target_url: None,
            target_app_bundle: Some(bundle.clone()),
            stop_on_failure: false,
            max_steps: 14,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("start multi-account switch batch 1");
    let b_switch1_done = wait_batch_finish(&engine, &b_switch1.id, Duration::from_secs(360)).await;
    print_batch_summary("[2/4] 换账号测试 (入校学生03 -> 测试学生2)", &engine, &b_switch1_done).await;

    // -------------------------------------------------------------------------
    // 3. 用例 B：PRD-003-002 周/日模式完整模块顺序复测（测试学生2 · Skydive实时流 · 14步）
    // -------------------------------------------------------------------------
    let b_order = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("OPPO多账号实测 · 测试学生2 周/日模块顺序闭环 (Skydive)".to_string()),
            requirement_id: Some(req_id.clone()),
            test_case_ids: vec!["tc_01MB0GHA2Q9J6QRES4MP7JAQE6".to_string()],
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            mode: "realtime_stream".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
            goal: "当前已登录测试环境学生账号「测试学生2」，请先确认处于成长页顶部：\n\
                   1. 若当前时间不在「周」模式，先点击右上时间入口 → 切到「周」→ 若横屏底部“确定”按钮被裁切，向下滑动弹层露出“确定”并点击，然后自上而下滚动页面记录全部模块标题顺序（核验：学习概览 → 各科学习对比 → 学习趋势 → 课堂与练习 → 自主学习）；\n\
                   2. 滚回顶部后再次打开时间入口切换到「今日」并确认，自上而下滚动页面核验是否隐藏「学习趋势」且其余模块顺序不变、无「今日日报」标题；\n\
                   3. 如实记录完整模块顺序与界面观察证据并提交结论。".to_string(),
            target_url: None,
            target_app_bundle: Some(bundle.clone()),
            stop_on_failure: false,
            max_steps: 14,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("start week/today order batch");
    let b_order_done = wait_batch_finish(&engine, &b_order.id, Duration::from_secs(360)).await;
    print_batch_summary("[3/4] 周/日模式完整模块顺序复测 (测试学生2 · Skydive)", &engine, &b_order_done).await;

    // -------------------------------------------------------------------------
    // 4. 用例 C：PRD-003-001 切换至测试二班学生1 验证入口默认值与不同班级数据隔离
    // -------------------------------------------------------------------------
    let b_switch2 = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("OPPO多账号实测 · 切换至测试二班学生1 (PRD-003-001)".to_string()),
            requirement_id: Some(req_id.clone()),
            test_case_ids: vec!["tc_01MB0GHA2NK3KK1AE3GKVTDH01".to_string()],
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            mode: "turn_based".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
            goal: format!(
                "请退出当前账号，改用测试班级2账号「测试二班学生1」登录验证成长页入口默认值与跨账号/跨班级隔离：\n\
                 1. 点击右上角账号菜单 → 退出登录；\n\
                 2. 使用手机号+密码登录：手机号输入框调用 device_input_text 传入 text=\"{user}\"（clear_first=true），密码输入框传入 text=\"{pwd}\"（clear_first=true），勾选协议并点击登录；\n\
                 3. 点击顶部「成长」进入成长页，核验并记录：新账号用户名、页头“范围与学科”默认回显（确认班级已切换为测试班级2且不残留前一账号选择）、页头默认时间入口（确认首次进入默认周或今日的真实表现）及页面是否存在未上线入口。",
                user = c2_user_ph,
                pwd = c2_pwd_ph,
            ),
            target_url: None,
            target_app_bundle: Some(bundle.clone()),
            stop_on_failure: false,
            max_steps: 14,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("start multi-account switch batch 2");
    let b_switch2_done = wait_batch_finish(&engine, &b_switch2.id, Duration::from_secs(360)).await;
    print_batch_summary("[4/4] 换账号至测试二班学生1 + 成长页入口默认值 (PRD-003-001)", &engine, &b_switch2_done).await;

    println!("\n=== MULTI-ACCOUNT ENCRYPTED CREDENTIAL REAL-DEVICE SUITE COMPLETED ===");
}

async fn wait_batch_finish(
    engine: &LocalEngine,
    batch_id: &str,
    timeout: Duration,
) -> local_engine::test_runs::TestBatchDto {
    let start = tokio::time::Instant::now();
    loop {
        let b = engine
            .test_runs
            .get_batch(batch_id)
            .await
            .expect("get batch");
        println!(
            "      [progress] batch={} status={} {}/{} (pass={} fail={} skip={}) current='{}'",
            b.id,
            b.status,
            b.completed_items,
            b.total_items,
            b.passed_items,
            b.failed_items,
            b.skipped_items,
            b.current_item_label
        );
        if b.status != "running" {
            return b;
        }
        assert!(
            start.elapsed() < timeout,
            "batch {batch_id} timed out after {:?}",
            timeout
        );
        tokio::time::sleep(Duration::from_secs(4)).await;
    }
}

async fn print_batch_summary(
    tag: &str,
    engine: &LocalEngine,
    batch: &local_engine::test_runs::TestBatchDto,
) {
    println!(
        "\n{tag}: id={} status={} pass={}/{} fail={} skip={}",
        batch.id, batch.status, batch.passed_items, batch.total_items, batch.failed_items, batch.skipped_items
    );
    for err in &batch.errors {
        println!("      ERR: target={} case={:?} reason={}", err.target, err.test_case_id, err.reason);
    }
    for run_id in &batch.run_ids {
        let detail = engine
            .test_runs
            .get_run_detail(run_id)
            .await
            .expect("get run detail");
        let exp = engine
            .test_runs
            .export_run_report(run_id, "markdown")
            .await
            .expect("export run report");
        println!(
            "\n  --- RUN {} | mode={} | status={} | frames_obs={} | skipped_static={} ---",
            detail.run.name,
            detail.run.mode,
            detail.run.status,
            detail.run.stream_frames_observed,
            detail.run.stream_frames_skipped_static,
        );
        println!("      Verdict: {}", detail.run.verdict);
        println!("      Report : {} ({} bytes)", exp.file_path, exp.bytes_written);
        for st in &detail.steps {
            println!(
                "      Step #{}: [{}] {} ({}ms, ui_nodes={}, bits={}, shot={}) | {}",
                st.step_index,
                st.outcome,
                st.title,
                st.duration_ms,
                st.ui_nodes_count,
                st.changed_bits,
                st.screenshot_data_url.is_some(),
                st.detail
            );
        }
        assert!(
            detail.steps.len() >= 2,
            "expected at least 2 recorded steps for run {}",
            detail.run.id
        );
        assert!(
            detail.steps.iter().any(|s| s.screenshot_data_url.is_some()),
            "expected real screenshots persisted for run {}",
            detail.run.id
        );
        if detail.run.mode == "realtime_stream" {
            assert!(
                detail.run.stream_frames_observed > 0,
                "expected Skydive stream frames observed > 0 for run {}",
                detail.run.id
            );
        }
    }
}
