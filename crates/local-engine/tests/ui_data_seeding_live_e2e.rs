use std::path::PathBuf;
use std::sync::Arc;

use edge_runtime::EdgeRuntime;
use local_engine::test_data::{ExecuteTestDataPlanRequest, UpsertTestDataItemRequest};
use local_engine::LocalEngine;
use shared_protocol::{DeviceReadiness, WorkbenchStoragePaths};

fn resolve_real_key_fallback_dir() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME env");
    PathBuf::from(home).join("Library/Application Support/com.aiworkbench.desktop")
}

#[tokio::test]
#[ignore = "live UI automated data seeding verification on real Web 备授课 (xy-test.yangcong345.com) and OPPO PBEM00"]
async fn live_web_beishouke_and_mobile_ui_seeding_e2e() {
    local_engine::init_tls_crypto_provider();
    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    let plan_id = "tdp_01MB0PXKAKWZ7SVWQSWC9CRVEG";
    let detail = engine
        .test_data
        .get_plan_detail(plan_id)
        .await
        .expect("load real test data plan");
    println!(
        "\n[0/3 加载造数计划] {} ({}/{} 就绪)",
        detail.plan.name, detail.plan.ready_items, detail.plan.total_items
    );

    // 1. 将已有造数计划的项 #2（备授课）升级为 web_ui + https://xy-test.yangcong345.com，
    //    将项 #3/#4/#5（学生端）补齐 target_app_bundle = com.yangcong345.zhike，
    //    将项 #1（库表核验）补充已知库名 tenant_ai_class。
    let mut item2_id = String::new();
    let mut item3_id = String::new();
    for it in &detail.items {
        let mut req = UpsertTestDataItemRequest {
            id: Some(it.id.clone()),
            seq_order: it.seq_order,
            title: it.title.clone(),
            system_name: it.system_name.clone(),
            execution_mode: it.execution_mode.clone(),
            target_url: it.target_url.clone(),
            target_app_bundle: it.target_app_bundle.clone(),
            required_account_role: it.required_account_role.clone(),
            credential_id: it.credential_id.clone(),
            linked_case_ids: it.linked_case_ids.clone(),
            spec_md: it.spec_md.clone(),
            expected_artifact: it.expected_artifact.clone(),
            status: it.status.clone(),
            actual_result_md: it.actual_result_md.clone(),
        };
        if it.seq_order == 1 && !req.spec_md.contains("tenant_ai_class") {
            req.spec_md.push_str(
                "\n提示：测试环境智课核心库位于 Postgres 实例 10.8.8.121:5436，库名为 tenant_ai_class，请直接在该库查询老师与班级 86210/86211 学生账号，切勿浪费步数穷举其他无关库。",
            );
            let _ = engine.test_data.upsert_item(plan_id, req).await;
        } else if it.seq_order == 2 {
            item2_id = it.id.clone();
            req.execution_mode = "web_ui".to_string();
            req.target_url = "https://school-test.yangcongxueyuan.com/".to_string();
            req.spec_md = "使用 `seed_web_action`（Playwright 持久化浏览器）打开 https://school-test.yangcongxueyuan.com/，用测试老师1（{{CRED:cred_01MB0PMXB98VCSM9R7XB6N8157:username}} / {{CRED:cred_01MB0PMXB98VCSM9R7XB6N8157:password}}，注意先勾选用户协议复选框再点登录）真实 UI 登录备授课系统：进入备授课/课堂管理，新建数学课时（含 1 段教学视频 + ≥5 道配套题目）并创建练习任务，布置对象选择「测试班级1-86210」（不布置给 86211）。完成后记录真实课时名称/ID、练习名称/ID、布置班级与页面截图证据。".to_string();
            let _ = engine.test_data.upsert_item(plan_id, req).await;
        } else if matches!(it.seq_order, 3 | 4 | 5) {
            if it.seq_order == 3 {
                item3_id = it.id.clone();
            }
            req.execution_mode = "device_ui".to_string();
            req.target_app_bundle = "com.yangcong345.zhike".to_string();
            let _ = engine.test_data.upsert_item(plan_id, req).await;
        } else if it.seq_order == 6 {
            req.execution_mode = "hybrid".to_string();
            req.target_url = "https://school-test.yangcongxueyuan.com/".to_string();
            req.target_app_bundle = "com.yangcong345.zhike".to_string();
            let _ = engine.test_data.upsert_item(plan_id, req).await;
        }
    }
    assert!(!item2_id.is_empty(), "expected seq_order=2 beishouke item");

    // 2. 真实执行项 #2：Web UI 自动化（Playwright + Jev System 1）操作备授课系统 https://school-test.yangcongxueyuan.com/
    println!("\n[1/3 真实执行项 #2：Web 备授课 UI 自动化造数 (Playwright + Jev)]");
    let after_web = engine
        .test_data
        .execute_plan(ExecuteTestDataPlanRequest {
            plan_id: plan_id.to_string(),
            item_ids: vec![item2_id.clone()],
            web_target_url: Some("https://school-test.yangcongxueyuan.com/".to_string()),
            web_headless: Some(true),
            device_ref: None,
            target_app_bundle: None,
            agent_id: Some("agt_builtin_data_prep".to_string()),
            auto_sync_feishu: true,
            feishu_bot_id: None,
        })
        .await
        .expect("execute web_ui beishouke item");

    let web_item = after_web
        .items
        .iter()
        .find(|i| i.id == item2_id)
        .expect("item #2 exists");
    println!(
        "  -> 项 #2 结果: status={} | tool_calls={} | evidence={}",
        web_item.status,
        web_item.tool_calls.len(),
        web_item.evidence.len()
    );
    println!("  -> actual_result_md:\n{}\n", web_item.actual_result_md);
    for (idx, tc) in web_item.tool_calls.iter().enumerate() {
        println!(
            "     [{:2}] `{}` ok={} ({}ms): {}",
            idx + 1,
            tc.tool_name,
            tc.ok,
            tc.duration_ms,
            tc.summary.chars().take(160).collect::<String>()
        );
    }
    let web_actions = web_item
        .tool_calls
        .iter()
        .filter(|t| t.tool_name.starts_with("seed_web_action("))
        .count();
    assert!(web_actions >= 2, "expected real Playwright web UI interactions");

    // 3. 验证真机 UI 造数通道（Skydive + Jev System 1）在项 #3 上连通并执行
    if !item3_id.is_empty() {
        let devices = engine.edge.list_local_devices();
        if let Some(android_dev) = devices
            .iter()
            .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        {
            println!(
                "\n[2/3 真实验证项 #3：学生端真机 Skydive + Jev UI 造数通道 ({})]",
                android_dev.display_name
            );
            let after_mobile = engine
                .test_data
                .execute_plan(ExecuteTestDataPlanRequest {
                    plan_id: plan_id.to_string(),
                    item_ids: vec![item3_id.clone()],
                    web_target_url: None,
                    web_headless: Some(true),
                    device_ref: Some(android_dev.edge_ref.clone()),
                    target_app_bundle: Some("com.yangcong345.zhike".to_string()),
                    agent_id: Some("agt_builtin_data_prep".to_string()),
                    auto_sync_feishu: true,
                    feishu_bot_id: None,
                })
                .await
                .expect("execute mobile device_ui item");
            let mob_item = after_mobile
                .items
                .iter()
                .find(|i| i.id == item3_id)
                .expect("item #3 exists");
            println!(
                "  -> 项 #3 结果: status={} | tool_calls={} | feishu_doc={:?}",
                mob_item.status,
                mob_item.tool_calls.len(),
                after_mobile.plan.feishu_doc_url
            );
            println!("  -> actual_result_md:\n{}\n", mob_item.actual_result_md);
            for (idx, tc) in mob_item.tool_calls.iter().enumerate() {
                println!(
                    "     [{:2}] `{}` ok={} ({}ms): {}",
                    idx + 1,
                    tc.tool_name,
                    tc.ok,
                    tc.duration_ms,
                    tc.summary.chars().take(160).collect::<String>()
                );
            }
            let dev_actions = mob_item
                .tool_calls
                .iter()
                .filter(|t| t.tool_name.starts_with("seed_device_action("))
                .count();
            assert!(dev_actions >= 1, "expected real Skydive+Jev mobile UI interactions");
        }
    }
}

#[tokio::test]
#[ignore = "live Web UI automated data seeding on real 备授课 portal https://school-test.yangcongxueyuan.com/"]
async fn live_beishouke_web_ui_seeding_only() {
    local_engine::init_tls_crypto_provider();
    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    let plan_id = "tdp_01MB0PXKAKWZ7SVWQSWC9CRVEG";
    let detail = engine
        .test_data
        .get_plan_detail(plan_id)
        .await
        .expect("load real test data plan");

    let mut item2_id = String::new();
    for it in &detail.items {
        if it.seq_order == 2 {
            item2_id = it.id.clone();
            let _ = engine
                .test_data
                .upsert_item(
                    plan_id,
                    UpsertTestDataItemRequest {
                        id: Some(it.id.clone()),
                        seq_order: it.seq_order,
                        title: it.title.clone(),
                        system_name: "备授课系统 (Web)".to_string(),
                        execution_mode: "web_ui".to_string(),
                        target_url: "https://school-test.yangcongxueyuan.com/".to_string(),
                        target_app_bundle: String::new(),
                        required_account_role: it.required_account_role.clone(),
                        credential_id: it.credential_id.clone(),
                        linked_case_ids: it.linked_case_ids.clone(),
                        spec_md: "使用 `seed_web_action`（Playwright 持久化浏览器）打开 https://school-test.yangcongxueyuan.com/，用测试老师1（{{CRED:cred_01MB0PMXB98VCSM9R7XB6N8157:username}} / {{CRED:cred_01MB0PMXB98VCSM9R7XB6N8157:password}}，登录页默认已勾选协议复选框，切勿误取消）登录备授课教师端：进入「课程」新建或打开草稿数学课时，在「② 课堂设计」中确保添加至少 1 段教学视频与配套题目，进入「③ 设置并发布」选择学段学科为初中·数学、上课班级为「测试班级1」、学习时机勾选「发布后，学生即可学习」后点击右下角「发布」完成正式发布；再进入左侧「作业」模块新建一份数学练习作业并布置给「测试班级1」（不布置给 86211）。完成后立即调用 `record_seeded_data_result` 记录真实发布的课时名称/ID、作业名称/ID与布置班级。".to_string(),
                        expected_artifact: it.expected_artifact.clone(),
                        status: "pending".to_string(),
                        actual_result_md: String::new(),
                    },
                )
                .await
                .expect("update item #2 with school-test url");
        } else if it.seq_order == 6 {
            let _ = engine
                .test_data
                .upsert_item(
                    plan_id,
                    UpsertTestDataItemRequest {
                        id: Some(it.id.clone()),
                        seq_order: it.seq_order,
                        title: it.title.clone(),
                        system_name: it.system_name.clone(),
                        execution_mode: "hybrid".to_string(),
                        target_url: "https://school-test.yangcongxueyuan.com/".to_string(),
                        target_app_bundle: "com.yangcong345.zhike".to_string(),
                        required_account_role: it.required_account_role.clone(),
                        credential_id: it.credential_id.clone(),
                        linked_case_ids: it.linked_case_ids.clone(),
                        spec_md: it.spec_md.clone(),
                        expected_artifact: it.expected_artifact.clone(),
                        status: it.status.clone(),
                        actual_result_md: it.actual_result_md.clone(),
                    },
                )
                .await;
        }
    }
    assert!(!item2_id.is_empty());

    println!("\n=== 开始真实执行备授课 Web UI 自动化造数 (https://school-test.yangcongxueyuan.com/) ===");
    let after = engine
        .test_data
        .execute_plan(ExecuteTestDataPlanRequest {
            plan_id: plan_id.to_string(),
            item_ids: vec![item2_id.clone()],
            web_target_url: Some("https://school-test.yangcongxueyuan.com/".to_string()),
            web_headless: Some(true),
            device_ref: None,
            target_app_bundle: None,
            agent_id: Some("agt_builtin_data_prep".to_string()),
            auto_sync_feishu: true,
            feishu_bot_id: None,
        })
        .await
        .expect("execute beishouke web_ui item");

    let item = after.items.iter().find(|i| i.id == item2_id).unwrap();
    println!(
        "\n=== 备授课 UI 造数执行结果 ===\nstatus={} | tool_calls={} | evidence={} | feishu_doc={:?}\nactual_result_md:\n{}\n",
        item.status,
        item.tool_calls.len(),
        item.evidence.len(),
        after.plan.feishu_doc_url,
        item.actual_result_md
    );
    for (idx, tc) in item.tool_calls.iter().enumerate() {
        println!(
            "  [{:2}] `{}` ok={} ({}ms): {}",
            idx + 1,
            tc.tool_name,
            tc.ok,
            tc.duration_ms,
            tc.summary.chars().take(180).collect::<String>()
        );
    }
    let web_calls = item
        .tool_calls
        .iter()
        .filter(|t| t.tool_name.starts_with("seed_web_action("))
        .count();
    assert!(web_calls >= 3, "expected multi-step real Web UI interactions on school-test");
}
