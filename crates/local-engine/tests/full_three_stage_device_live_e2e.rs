//! 真正的端到端全流程串联实测（Stage 1 -> Stage 2 -> Stage 3，零断链）：
//! 1. 阶段一（需求拆解 + 动态挂载 MCP/SKILL）：使用 `agt_builtin_prd`（挂载 31 工具 `autotest` MCP）拆分需求生成 Android 自动化测试用例；
//! 2. 阶段二（跨系统造测试数据 + 飞书账号加密导入 + 飞书账本落档）：使用 `agt_builtin_data_prep` 对阶段一生成的需求做账号导入、MCP 规划、MCP 核验执行并同步飞书文档；
//! 3. 阶段三（真机自动化测试 + 阶段二 `data_plan_id` 上下文注入 + 动态挂载 `autotest` MCP）：在已连接的 OPPO PBEM00 真机（`com.yangcong345.zhike`）上以 Skydive 实时流模式执行阶段一生成的用例，同时在测试过程中真实调用挂载的 `autotest` MCP 工具并核验白盒步骤、真机截图与零明文密码泄露。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use edge_runtime::EdgeRuntime;
use local_engine::requirements::SplitRequirementRequest;
use local_engine::test_data::{
    ExecuteTestDataPlanRequest, GenerateTestDataPlanRequest, ImportFeishuAccountsRequest,
    PublishDataPlanFeishuRequest,
};
use local_engine::test_runs::ExecuteBatchTestRequest;
use local_engine::LocalEngine;
use shared_protocol::{DeviceReadiness, WorkbenchStoragePaths};

fn resolve_real_key_fallback_dir() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME env");
    PathBuf::from(home).join("Library/Application Support/com.aiworkbench.desktop")
}

#[tokio::test]
#[ignore = "full continuous Stage 1 -> Stage 2 -> Stage 3 live E2E against real OPPO PBEM00, autotest MCP, DeepSeek LLM, and Feishu Docx"]
async fn live_full_continuous_three_stage_e2e_on_real_oppo_device() {
    local_engine::init_tls_crypto_provider();

    let pwd = std::env::var("WORKBENCH_LIVE_TEST_PWD")
        .expect("set WORKBENCH_LIVE_TEST_PWD env before running");
    assert!(!pwd.trim().is_empty());

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    // 确认真机在线（优先 TCP ADB 10.8.207.173:5555）
    let devices = engine.edge.list_local_devices();
    let android_dev = devices
        .iter()
        .find(|d| {
            d.platform == "android"
                && d.readiness == DeviceReadiness::Ready
                && d.edge_ref.contains(":5555")
        })
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        })
        .expect("expected ready Android OPPO device connected");
    println!(
        "\n[0/3] 已锁定在线真机: {} ({}, transport={})",
        android_dev.display_name, android_dev.edge_ref, android_dev.transport_mode
    );

    // =========================================================================
    // STAGE 1: 需求拆解（动态挂载 agt_builtin_prd 的 SKILL + autotest 只读 MCP）
    // =========================================================================
    let prd_md = r#"# 智课学生端成长页核心验收（全链路联调样本）

## 1. 统计口径说明与范围筛选
- AC-01：学生进入智课学生端「成长」页后，页头展示「范围与学科」筛选入口与统计口径「ⓘ」图标；点击「ⓘ」打开统计口径抽屉，抽屉顶部展示标题「统计口径」与关闭按钮，内容支持滚动浏览。
- AC-02：点击页头「范围与学科」入口弹出筛选弹层，支持按学科/班级草稿切换，点击「取消」或蒙层不生效，点击「确定」后按新筛选刷新成长页数据。

## 2. 课堂与练习未完成入口及跨系统前置数据
- AC-03：需先由数学老师在备授课系统向测试班级1布置课时与练习，学生完成部分学习/作答并保留未完成项后，在成长页「课堂与练习」模块可查看未完成课堂/未提交练习入口并点击查看明细抽屉。
"#;

    let prd_agent = engine
        .agents
        .get_agent("agt_builtin_prd")
        .await
        .expect("agt_builtin_prd exists");
    let split_req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "[全链路实测] 智课学生端成长页核心验收".to_string(),
                content_md: prd_md.to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "android".to_string(),
                platforms: vec!["android".to_string()],
                default_target_url: String::new(),
                agent_id: Some(prd_agent.id.clone()),
            },
            prd_agent.model_id.as_deref(),
            Some(&prd_agent.system_prompt),
        )
        .await
        .expect("Stage 1 split requirement with mounted MCP & SKILL");

    println!(
        "\n[Stage 1 完成] 需求 id={} 拆出 {} 条用例 (agent={:?}, bound_mcps={:?})",
        split_req.id,
        split_req.cases.len(),
        split_req.split_agent_name,
        prd_agent.bound_mcp_ids
    );
    for c in &split_req.cases {
        println!(
            "  - [{} | {} | {}] {} | 前置: {}",
            c.acceptance_id,
            c.priority,
            c.platform,
            c.title,
            c.preconditions.chars().take(80).collect::<String>()
        );
    }
    assert!(!split_req.cases.is_empty(), "Stage 1 must produce test cases");

    // =========================================================================
    // STAGE 2: 飞书测试账号加密导入 -> AI + MCP 规划造数 -> MCP 执行 -> 飞书账本落档
    // =========================================================================
    let doc_url = "https://guanghe.feishu.cn/docx/SPhwddWliomsNoxYWA5clZIMnwg";
    let imported = engine
        .test_data
        .import_accounts_from_feishu_doc(ImportFeishuAccountsRequest {
            doc_url_or_token: doc_url.to_string(),
            environment: "test".to_string(),
            default_password: pwd.clone(),
            target_scope_prefix: "全链路实测".to_string(),
            feishu_bot_id: None,
        })
        .await
        .expect("Stage 2 import Feishu test accounts");
    println!(
        "\n[Stage 2a] 飞书测试账号导入: parsed={} created={} reused={}",
        imported.parsed_count, imported.created_count, imported.reused_count
    );

    let plan_detail = engine
        .test_data
        .generate_plan_for_requirement(GenerateTestDataPlanRequest {
            requirement_id: split_req.id.clone(),
            name: Some("[全链路实测] 智课成长页跨系统造数账本".to_string()),
            environment: "test".to_string(),
            account_source_doc_url: Some(doc_url.to_string()),
            default_password: None,
            test_case_ids: split_req.cases.iter().map(|c| c.id.clone()).collect(),
            agent_id: Some("agt_builtin_data_prep".to_string()),
            extra_instructions: Some(
                "聚焦上述 3 条核心验收用例，规划简洁的 3~5 步造数与核验清单（先用 autotest MCP 核验 test 环境可用性，再列备授课建课/学生学习前置项）。".to_string(),
            ),
        })
        .await
        .expect("Stage 2 generate data prep plan");
    println!(
        "[Stage 2b] 造数计划 id={} (mounted_skills={}, mounted_mcp_tools={}, bindings={}, items={})",
        plan_detail.plan.id,
        plan_detail.mounted_skills_count,
        plan_detail.mounted_mcp_tools_count,
        plan_detail.plan.account_bindings.len(),
        plan_detail.items.len()
    );
    assert!(plan_detail.mounted_mcp_tools_count >= 10);

    let first_item_id = plan_detail
        .items
        .iter()
        .find(|i| i.execution_mode == "mcp_tool" || i.execution_mode == "hybrid")
        .unwrap_or(&plan_detail.items[0])
        .id
        .clone();
    let exec_plan = engine
        .test_data
        .execute_plan(ExecuteTestDataPlanRequest {
            plan_id: plan_detail.plan.id.clone(),
            item_ids: vec![first_item_id.clone()],
            web_target_url: None,
            web_headless: Some(true),
            device_ref: None,
            target_app_bundle: None,
            agent_id: Some("agt_builtin_data_prep".to_string()),
            auto_sync_feishu: false,
            feishu_bot_id: None,
        })
        .await
        .expect("Stage 2 execute MCP item");
    let exec_item = exec_plan
        .items
        .iter()
        .find(|i| i.id == first_item_id)
        .unwrap();
    println!(
        "[Stage 2c] 造数项 #{} 执行完成: status={} tool_calls={}",
        exec_item.seq_order,
        exec_item.status,
        exec_item.tool_calls.len()
    );
    assert!(!exec_item.tool_calls.is_empty());

    let pub_res = engine
        .test_data
        .publish_plan_to_feishu(PublishDataPlanFeishuRequest {
            plan_id: plan_detail.plan.id.clone(),
            feishu_bot_id: None,
            existing_doc_token: None,
            title: None,
        })
        .await
        .expect("Stage 2 publish ledger to Feishu Docx");
    println!(
        "[Stage 2d] 飞书账本落档: synced={} url={:?} local={}",
        pub_res.synced_to_feishu, pub_res.feishu_doc_url, pub_res.local_export_path
    );
    assert!(pub_res.synced_to_feishu);

    // =========================================================================
    // STAGE 3: 携 Stage 2 `data_plan_id` + 动态挂载 `autotest` MCP 在真机 OPPO 实跑 Stage 1 用例
    // =========================================================================
    let target_case = split_req
        .cases
        .iter()
        .find(|c| c.title.contains("统计口径") || c.title.contains("范围") || c.acceptance_id.contains("01"))
        .unwrap_or(&split_req.cases[0]);

    let batch = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("[全链路实测] OPPO真机 · 携阶段二账本+MCP实跑".to_string()),
            requirement_id: Some(split_req.id.clone()),
            test_case_ids: vec![target_case.id.clone()],
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            mode: "realtime_stream".to_string(),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: Some(plan_detail.plan.id.clone()),
            goal: "全链路实测任务要求：\n\
                   1. 先调用一次已挂载的只读 MCP 工具（例如 `mcp__autotest__archery_archery_available_envs`）确认测试环境后端状态；\n\
                   2. 观察当前 OPPO 真机上 `com.yangcong345.zhike` 的真实画面（注意：严禁点击任何环境切换调试入口，也严禁拉起无关应用）；\n\
                   3. 若当前已在成长页或登录态主页，按用例步骤点击核验对应交互（如统计口径「ⓘ」抽屉或「范围与学科」筛选弹层）；若当前在登录页且尚未登录，请直接如实记录当前登录页状态并结合已注入的阶段二测试账号账本给出客观测试结论；\n\
                   4. 完成后调用 `device_finish_test` 提交真实观察与结论。".to_string(),
            target_url: None,
            target_app_bundle: Some("com.yangcong345.zhike".to_string()),
            stop_on_failure: false,
            max_steps: 8,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
        })
        .await
        .expect("Stage 3 start real OPPO batch test with data_plan_id");

    println!(
        "\n[Stage 3 启动] batch_id={} case='[{}] {}' data_plan_id={}",
        batch.id, target_case.acceptance_id, target_case.title, plan_detail.plan.id
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(240);
    let final_batch = loop {
        let cur = engine.test_runs.get_batch(&batch.id).await.unwrap();
        if cur.status != "running" || tokio::time::Instant::now() >= deadline {
            break cur;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };

    assert_ne!(final_batch.status, "running", "Stage 3 batch timed out");
    assert_eq!(final_batch.run_ids.len(), 1);

    let run_detail = engine
        .test_runs
        .get_run_detail(&final_batch.run_ids[0])
        .await
        .unwrap();
    let exported = engine
        .test_runs
        .export_run_report(&run_detail.run.id, "markdown")
        .await
        .unwrap();
    let report_md = std::fs::read_to_string(&exported.file_path).unwrap();
    assert!(
        !report_md.contains(pwd.trim()),
        "SECURITY VIOLATION: plaintext password leaked into Stage 3 report!"
    );

    let mcp_steps: Vec<_> = run_detail
        .steps
        .iter()
        .filter(|s| s.title.contains("MCP") || s.action_summary.contains("mcp__"))
        .collect();
    let screenshot_steps: Vec<_> = run_detail
        .steps
        .iter()
        .filter(|s| s.screenshot_data_url.is_some())
        .collect();

    println!(
        "\n[Stage 3 完成] run_id={} status={} mode={} frames_obs={} static_skip={} steps={} mcp_steps={} screenshot_steps={}",
        run_detail.run.id,
        run_detail.run.status,
        run_detail.run.mode,
        run_detail.run.stream_frames_observed,
        run_detail.run.stream_frames_skipped_static,
        run_detail.steps.len(),
        mcp_steps.len(),
        screenshot_steps.len()
    );
    println!("  verdict: {}", run_detail.run.verdict);
    println!("  exported_report: {}", exported.file_path);
    for st in &run_detail.steps {
        println!(
            "  Step #{}: [{}] {} ({}ms) | {} | {}",
            st.step_index,
            st.outcome,
            st.title,
            st.duration_ms,
            st.action_summary,
            st.detail.chars().take(160).collect::<String>()
        );
    }

    assert!(
        !screenshot_steps.is_empty(),
        "Stage 3 must capture real OPPO device screenshots"
    );
    assert!(
        !mcp_steps.is_empty(),
        "Stage 3 Test Agent must invoke at least one mounted MCP tool and record it as a white-box step!"
    );
}

/// 专项真机回归实测：验证 Android 10 + ColorOS 搜狗中文输入法下的
/// 1) 脏文本彻底清空 (`clear_first=true`)；
/// 2) 软键盘自动安全收起 + 账号框 -> 密码框精准切换焦点；
/// 3) 剪贴板直贴绕过搜狗拼音联想（大小写混合密码零乱码、粘贴后立刻清空剪贴板）；
/// 4) 端到端由 ADK-Rust `agt_builtin_test` 驱动点击登录并核验真实结果与零明文密码泄露。
#[tokio::test]
#[ignore = "real OPPO PBEM00 Android 10 + SogouIME reliable input, focus switch, and login verification"]
async fn live_oppo_reliable_input_clear_and_login_verification() {
    use local_engine::test_runs::ExecuteDeviceTestRequest;
    use shared_protocol::ViewportControlAction;

    local_engine::init_tls_crypto_provider();
    let pwd_check = std::env::var("WORKBENCH_LIVE_TEST_PWD").unwrap_or_default();

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    let devices = engine.edge.list_local_devices();
    let android_dev = devices
        .iter()
        .find(|d| {
            d.platform == "android"
                && d.readiness == DeviceReadiness::Ready
                && d.edge_ref.contains(":5555")
        })
        .or_else(|| {
            devices
                .iter()
                .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        })
        .expect("expected ready OPPO Android device");

    // 1. 底层硬件驱动直测：故意向账号框写入一段包含中英文的脏数据，再通过 clear_first + 精确输入验证零残留、零乱码、精准焦点切换
    let eref = android_dev.edge_ref.clone();
    let rt = engine.edge.clone();
    let (r_launch, r_dirty, r_user, r_pwd) = tokio::task::spawn_blocking(move || {
        let r0 = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::LaunchApp {
                bundle_name: "com.yangcong345.zhike".to_string(),
                ability_name: None,
            },
        );
        std::thread::sleep(Duration::from_millis(900));
        // 先故意污染账号框（含中英文+数字）
        let _ = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualKey {
                key: "hide_keyboard".to_string(),
            },
        );
        let _ = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualPointer {
                kind: "tap".to_string(),
                from_x: 0.5,
                from_y: 0.458, // etAccount center (1170/2340, 495/1080)
                to_x: None,
                to_y: None,
                duration_ms: None,
            },
        );
        std::thread::sleep(Duration::from_millis(350));
        let r1 = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualInputText {
                text: "dirty旧内容Aa999".to_string(),
                submit: false,
                clear_first: true,
            },
        );
        // 现在通过 clear_first=true 彻底清空并写入真实测试账号
        let _ = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualPointer {
                kind: "tap".to_string(),
                from_x: 0.5,
                from_y: 0.458,
                to_x: None,
                to_y: None,
                duration_ms: None,
            },
        );
        std::thread::sleep(Duration::from_millis(350));
        let r2 = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualInputText {
                text: "18720261102".to_string(),
                submit: false,
                clear_first: true,
            },
        );
        // 账号输入完成后键盘应已自动收起，直接点密码框 (1170/2340=0.5, 640/1080=0.593) 并输入大小写混合测试串
        let _ = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualPointer {
                kind: "tap".to_string(),
                from_x: 0.5,
                from_y: 0.593,
                to_x: None,
                to_y: None,
                duration_ms: None,
            },
        );
        std::thread::sleep(Duration::from_millis(350));
        let r3 = rt.execute_device_action(
            &eref,
            Some("android"),
            &ViewportControlAction::ManualInputText {
                text: "TempPass123".to_string(),
                submit: false,
                clear_first: true,
            },
        );
        (r0, r1, r2, r3)
    })
    .await
    .unwrap();

    println!(
        "\n[1/2 硬件驱动直测]\n  launch: {}\n  dirty:  {}\n  user:   {}\n  pwd:    {}",
        r_launch.summary, r_dirty.summary, r_user.summary, r_pwd.summary
    );
    assert!(r_user.ok && r_pwd.ok);
    assert!(
        r_user.summary.contains("绕过输入法"),
        "expected scrcpy clipboard paste path, got: {}",
        r_user.summary
    );

    // 校验控件树：etAccount 必须精确等于 "18720261102"（彻底清除脏数据且未被密码污染），etPsd 已被遮罩为 [REDACTED_PASSWORD]
    let eref2 = android_dev.edge_ref.clone();
    let rt2 = engine.edge.clone();
    let obs = tokio::task::spawn_blocking(move || {
        rt2.capture_device_observation(&eref2, Some("android"), true, 960)
    })
    .await
    .unwrap();
    let acc_node = obs
        .ui_tree
        .iter()
        .find(|n| n.resource_id == "etAccount")
        .expect("expected etAccount node on login page");
    let psd_node = obs
        .ui_tree
        .iter()
        .find(|n| n.resource_id == "etPsd")
        .expect("expected etPsd node on login page");
    println!(
        "  UI校验: etAccount='{}' | etPsd='{}'",
        acc_node.text, psd_node.text
    );
    assert_eq!(
        acc_node.text, "18720261102",
        "etAccount MUST be exact '18720261102' with zero dirty chars and zero password bleed!"
    );
    assert_eq!(psd_node.text, "[REDACTED_PASSWORD]");

    // 2. 端到端 ADK-Rust Agent 驱动真机登录实测：
    //    让 agt_builtin_test 用加密占位符重新覆盖输入 测试学生6 (18720261202) 账号与密码并点击「登录」
    let cred_stu6 = engine
        .test_credentials
        .list_credentials()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.username == "18720261202")
        .expect("expected encrypted credential for 测试学生6 (18720261202)");

    let run = engine
        .test_runs
        .execute_device_test(
            ExecuteDeviceTestRequest {
                name: Some("[专项回归] OPPO真机搜狗输入法绕过+焦点切换+加密凭据登录实测".to_string()),
                device_ref: android_dev.edge_ref.clone(),
                test_case_id: None,
                goal: format!(
                    "当前处于智课学生端登录页（账号框已有旧内容），请完成以下真实登录验证：\n\
                     1. 调用 device_input_text(ref_id=账号框对应ref_id, text=\"{{{{CRED:{cid}:username}}}}\", clear_first=true) 覆盖填入测试学生6手机号；\n\
                     2. 调用 device_input_text(ref_id=密码框对应ref_id, text=\"{{{{CRED:{cid}:password}}}}\", clear_first=true) 覆盖填入测试学生6真实加密密码；\n\
                     3. 核验账号框精确显示为 18720261202（无残留旧字符、无串框污染），然后点击「登录」按钮；\n\
                     4. 观察点击登录后的真实页面反馈（如成功进入主页/成长页，或弹出特定业务错误提示），严禁点击 btn_debug，如实调用 device_finish_test 提交结论。",
                    cid = cred_stu6.id
                ),
                target_url: None,
                target_app_bundle: Some("com.yangcong345.zhike".to_string()),
                agent_id: Some("agt_builtin_test".to_string()),
                data_plan_id: None,
                mode: "turn_based".to_string(),
                max_steps: 7,
                stream_fps: 3,
                dhash_threshold: 4,
                hybrid_ui_tree: Some(true),
            },
            None,
        )
        .await
        .expect("execute ADK-Rust login verification run");

    let exp = engine
        .test_runs
        .export_run_report(&run.run.id, "markdown")
        .await
        .unwrap();
    let report = std::fs::read_to_string(&exp.file_path).unwrap();
    if !pwd_check.trim().is_empty() {
        assert!(
            !report.contains(pwd_check.trim()),
            "SECURITY VIOLATION: plaintext password leaked in login verification report!"
        );
    }

    println!(
        "\n[2/2 ADK-Rust 真机登录闭环实测] run_id={} status={} steps={}\n  verdict: {}\n  report: {}",
        run.run.id,
        run.run.status,
        run.steps.len(),
        run.run.verdict,
        exp.file_path
    );
    for st in &run.steps {
        println!(
            "  Step #{}: [{}] {} ({}ms) | {} | {}",
            st.step_index, st.outcome, st.title, st.duration_ms, st.action_summary, st.detail
        );
    }
    assert!(
        run.steps
            .iter()
            .filter(|s| s.detail.contains("绕过输入法"))
            .count()
            >= 2,
        "expected both username & password inputs to use scrcpy IME-bypass paste"
    );
}

/// 真实环境验证剩余 3 个工程缺口收口效果：
/// 1. 阶段一需求拆解（resplit）真实调用 `autotest` MCP，并将 `split_mcp_audits` 持久化到 SQLite 供前端详情页展示；
/// 2. 阶段三 Web Playwright 通道关联 `data_plan_id` + 挂载 `autotest` MCP，验证真实截图 + 账本注入 + 真实 MCP 辅助核验白盒步骤；
/// 3. 验证全链路零明文密码泄露。
#[tokio::test]
#[ignore = "live verification of Stage-1 MCP audit persistence and Stage-3 Web Playwright + MCP crosscheck"]
async fn live_stage1_mcp_audit_and_web_playwright_mcp_crosscheck() {
    use local_engine::requirements::ResplitRequirementRequest;
    use local_engine::test_runs::ExecuteWebTestRequest;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    local_engine::init_tls_crypto_provider();
    let pwd_check = std::env::var("WORKBENCH_LIVE_TEST_PWD").unwrap_or_default();

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    // 1. 阶段一：对 `[全链路实测]` 需求触发重新拆分，核验 split_mcp_audits 真实记录了 mounted_skills 与 autotest MCP 工具调用
    let req_id = "req_01MB0QGATQ78AT8WMPGP775P72";
    let resplit = engine
        .requirements
        .resplit_requirement(ResplitRequirementRequest {
            requirement_id: req_id.to_string(),
            agent_id: Some("agt_builtin_prd".to_string()),
            platforms: vec!["android".to_string()],
            publish_feishu_mindmap: false,
            feishu_bot_id: None,
        })
        .await
        .expect("Stage 1 resplit with mounted autotest MCP & SKILL");
    println!(
        "\n[1/2 阶段一 MCP 审计持久化实测] req={} rev={} cases={} audits={}",
        resplit.id,
        resplit.source_revision,
        resplit.cases.len(),
        resplit.split_mcp_audits.len()
    );
    for a in &resplit.split_mcp_audits {
        println!(
            "  - `{}` (server={:?}, ok={}, {}ms): {}",
            a.tool_name,
            a.server_name,
            a.ok,
            a.duration_ms,
            a.summary.chars().take(120).collect::<String>()
        );
    }
    assert!(
        resplit
            .split_mcp_audits
            .iter()
            .any(|a| a.tool_name == "mounted_skills"),
        "expected mounted_skills audit entry"
    );
    assert!(
        resplit
            .split_mcp_audits
            .iter()
            .any(|a| a.server_name.as_deref() == Some("autotest")),
        "expected at least one real autotest MCP tool call recorded in split_mcp_audits"
    );

    // 2. 阶段三 Web Playwright 通道关联 data_plan_id + 挂载 autotest MCP 后置核验实测
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><head><title>备授课与成长页联调</title></head><body><h1>智课成长页 Web 联调通过</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let plan_id = "tdp_01MB0QJGJTJWC4CJEVBQ27XG09";
    let web_run = engine
        .test_runs
        .execute_web_test(ExecuteWebTestRequest {
            name: Some("[全链路实测] Web Playwright + 造数账本 + autotest MCP 核验".to_string()),
            requirement_id: Some(req_id.to_string()),
            test_case_ids: vec![],
            target_url: Some(format!("http://{addr}/")),
            assertion: Some("visible_text:智课成长页 Web 联调通过".to_string()),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: Some(plan_id.to_string()),
        })
        .await
        .expect("execute live Web Playwright with data_plan_id and autotest MCP");
    srv.abort();

    println!(
        "\n[2/2 Web Playwright + MCP + 账本实测] run_id={} status={} steps={}",
        web_run.run.id,
        web_run.run.status,
        web_run.steps.len()
    );
    for st in &web_run.steps {
        if !pwd_check.trim().is_empty() {
            assert!(
                !st.detail.contains(pwd_check.trim()),
                "SECURITY VIOLATION: plaintext password leaked in Web step!"
            );
        }
        println!(
            "  Step #{}: [{}] {} ({}ms) | {}",
            st.step_index,
            st.outcome,
            st.title,
            st.duration_ms,
            st.detail.chars().take(140).collect::<String>()
        );
    }
    assert_eq!(web_run.run.status, "passed");
    assert!(web_run.steps.iter().any(|s| s.title.contains("造数账本上下文")));
    assert!(
        web_run
            .steps
            .iter()
            .any(|s| s.title.contains("MCP 辅助核验 [autotest]")),
        "expected Web Playwright post-run MCP crosscheck to invoke autotest MCP!"
    );
}

#[tokio::test]
#[ignore = "live rerun of previously failed PRD-003-001 batch on real OPPO PBEM00"]
async fn live_rerun_failed_prd_003_001_on_real_oppo_device() {
    local_engine::init_tls_crypto_provider();

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    let devices = engine.edge.list_local_devices();
    let android_dev = devices
        .iter()
        .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        .expect("expected ready Android OPPO device connected");
    println!(
        "\n[重跑] 锁定真机: {} ({}, transport={})",
        android_dev.display_name, android_dev.edge_ref, android_dev.transport_mode
    );

    let batch = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("复测失败用例：PRD-003-001（优化后 Skydive 真机）".to_string()),
            requirement_id: Some("req_01MB0CFWBT1XS7D0S7D2BPAEYG".to_string()),
            test_case_ids: vec!["tc_01MB2G1WV5ZABFYYECGVZG756Z".to_string()],
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            goal: String::new(),
            target_url: None,
            target_app_bundle: Some("com.yangcong345.zhike".to_string()),
            data_plan_id: Some("tdp_01MB0PXKAKWZ7SVWQSWC9CRVEG".to_string()),
            agent_id: Some("agt_builtin_test".to_string()),
            mode: "realtime_stream".to_string(),
            max_steps: 16,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
            stop_on_failure: false,
        })
        .await
        .expect("start rerun batch");
    println!("[重跑] batch_id={}", batch.id);

    let final_batch = loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let b = engine.test_runs.get_batch(&batch.id).await.unwrap();
        println!(
            "  [batch] status={} {}/{} | {}",
            b.status, b.completed_items, b.total_items, b.current_item_label
        );
        if b.status != "running" {
            break b;
        }
    };

    for rid in &final_batch.run_ids {
        let detail = engine.test_runs.get_run_detail(rid).await.unwrap();
        println!(
            "\n=== RUN {} ===\nstatus={} mode={} frames={}/{} steps={}\nverdict:\n{}\n",
            detail.run.id,
            detail.run.status,
            detail.run.mode,
            detail.run.stream_frames_observed,
            detail.run.stream_frames_skipped_static,
            detail.steps.len(),
            detail.run.verdict
        );
        for st in &detail.steps {
            println!(
                "  Step #{}: [{}] {} ({}ms, ui_nodes={}, changed_bits={}, dhash={:?}) | {} => {}",
                st.step_index,
                st.outcome,
                st.title,
                st.duration_ms,
                st.ui_nodes_count,
                st.changed_bits,
                st.dhash_hex,
                st.action_summary.chars().take(80).collect::<String>(),
                st.detail.chars().take(160).collect::<String>()
            );
        }
    }
}
