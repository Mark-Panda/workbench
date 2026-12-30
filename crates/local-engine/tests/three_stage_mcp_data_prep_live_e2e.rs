//! 真实全链路闭环实测：
//! 1. 升级打开本机真实 ~/ai-workbench/data/workbench.db，验证 `agt_builtin_data_prep` 自动继承用户已配置的 31 工具 `autotest` MCP；
//! 2. 读取真实飞书账号文档 `SPhwddWliomsNoxYWA5clZIMnwg` 的「测试环境」章节，批量 AES-256-GCM 加密导入 14 个测试账号（排除线上环境）；
//! 3. 针对真实需求 `req_01MB0CFWBT1XS7D0S7D2BPAEYG`（《智课学生端成长页需求文档》），由挂载了 `autotest` MCP + SKILL 的 `data_prep` Agent 生成跨系统造数计划；
//! 4. 实际调用 `autotest` MCP（如 CodeWiki/Archery 数据库查询）执行核验造数项并记录 MCP 工具调用审计；
//! 5. 将实造账本同步落档至飞书云文档 + `~/ai-workbench/exports/test_data_ledger_*.md`，校验零明文密码泄露，并输出阶段三测试注入上下文。

use std::path::PathBuf;
use std::sync::Arc;

use edge_runtime::EdgeRuntime;
use local_engine::test_data::{
    ExecuteTestDataPlanRequest, GenerateTestDataPlanRequest, ImportFeishuAccountsRequest,
    PublishDataPlanFeishuRequest,
};
use local_engine::LocalEngine;
use shared_protocol::WorkbenchStoragePaths;

fn resolve_real_key_fallback_dir() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME env");
    PathBuf::from(home).join("Library/Application Support/com.aiworkbench.desktop")
}

#[tokio::test]
#[ignore = "real live verification against ~/ai-workbench DB, autotest MCP, DeepSeek LLM, and Feishu Docx"]
async fn live_three_stage_mcp_data_prep_and_feishu_ledger_verification() {
    local_engine::init_tls_crypto_provider();

    let pwd = std::env::var("WORKBENCH_LIVE_TEST_PWD")
        .expect("set WORKBENCH_LIVE_TEST_PWD env before running this live test");
    assert!(!pwd.trim().is_empty());

    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    // -------------------------------------------------------------------------
    // 1. 验证老库自动升级：内置 data_prep Agent 自动创建并继承 autotest MCP (31 工具)
    // -------------------------------------------------------------------------
    let agents = engine.agents.list_agents().await.unwrap();
    let data_agent = agents
        .iter()
        .find(|a| a.id == "agt_builtin_data_prep")
        .expect("expected agt_builtin_data_prep seeded on existing DB");
    println!(
        "\n[1/5] 已就绪造数 Agent: {} (category={}, enabled={}, bound_skills={:?}, bound_mcps={:?})",
        data_agent.name,
        data_agent.category,
        data_agent.enabled,
        data_agent.bound_skill_ids,
        data_agent.bound_mcp_ids
    );
    assert_eq!(data_agent.category, "data_prep");
    assert!(data_agent.enabled);
    assert!(
        !data_agent.bound_mcp_ids.is_empty(),
        "expected agt_builtin_data_prep to inherit user's existing MCP binding"
    );

    // -------------------------------------------------------------------------
    // 2. 飞书账号文档批量解析 & AES-256-GCM 加密导入（仅导入测试环境，严格排除线上环境）
    // -------------------------------------------------------------------------
    let doc_url = "https://guanghe.feishu.cn/docx/SPhwddWliomsNoxYWA5clZIMnwg";
    let imported = engine
        .test_data
        .import_accounts_from_feishu_doc(ImportFeishuAccountsRequest {
            doc_url_or_token: doc_url.to_string(),
            environment: "test".to_string(),
            default_password: pwd.clone(),
            target_scope_prefix: "智课成长页".to_string(),
            feishu_bot_id: None,
        })
        .await
        .expect("import test-env accounts from Feishu doc");
    println!(
        "\n[2/5] 飞书测试账号文档导入完成: title='{}' env={} parsed={} created={} reused={}",
        imported.doc_title,
        imported.environment,
        imported.parsed_count,
        imported.created_count,
        imported.reused_count
    );
    for acc in &imported.accounts {
        println!(
            "      - {} | {} | scope={} | {} | new={}",
            acc.label, acc.username, acc.target_scope, acc.username_placeholder, acc.created_new
        );
    }
    assert!(
        imported.parsed_count >= 12,
        "expected >=12 test-env accounts parsed from Feishu doc, got {}",
        imported.parsed_count
    );
    assert!(
        !imported.accounts.iter().any(|a| a.username == "18720030001"),
        "prod-env account MUST NOT be imported when environment=test"
    );

    // -------------------------------------------------------------------------
    // 3. 针对真实需求《智课学生端成长页需求文档》AI 规划跨系统造数方案（挂载 autotest MCP + SKILL）
    // -------------------------------------------------------------------------
    let req_id = "req_01MB0CFWBT1XS7D0S7D2BPAEYG";
    let detail = engine
        .test_data
        .generate_plan_for_requirement(GenerateTestDataPlanRequest {
            requirement_id: req_id.to_string(),
            name: Some("智课学生端成长页 · 跨系统前置造数与多账号账本".to_string()),
            environment: "test".to_string(),
            account_source_doc_url: Some(doc_url.to_string()),
            default_password: None, // 已在第 2 步加密入库，无需重复传
            test_case_ids: vec![],
            agent_id: Some("agt_builtin_data_prep".to_string()),
            extra_instructions: Some(
                "请重点覆盖：1) 通过已挂载 MCP 核查测试环境测试班级1-86210 / 测试班级2-86211 的老师与学生状态及现有课时/练习数据；2) 备授课系统（测试老师1）创建符合任务项要求的数学课时与练习并布置给测试班级1；3) 班级内多名学生按不同学习梯度完成（学生A全完成高正确率、学生B保留未完成课堂+未提交练习+错题改错+学习Tab自主学习）；4) 测试二班学生1用于验证切换账号数据隔离。若当前挂载的 MCP 仅有只读查询工具（如 archery/codewiki）无写接口，请明确标注哪些步骤可由 MCP 自动核验、哪些步骤需后续挂载业务写 MCP 或通过真机 UI 完成。".to_string(),
            ),
        })
        .await
        .expect("generate cross-system test data plan");

    println!(
        "\n[3/5] 跨系统造数计划生成完成: plan_id={} agent={:?} mounted_skills={} mounted_mcp_tools={} bindings={} items={}",
        detail.plan.id,
        detail.active_agent_name,
        detail.mounted_skills_count,
        detail.mounted_mcp_tools_count,
        detail.plan.account_bindings.len(),
        detail.items.len()
    );
    println!("      摘要: {}", detail.plan.summary);
    for b in &detail.plan.account_bindings {
        println!(
            "      [账号槽位] {} ({}) | scope={} | cred={:?} | user={} | status={}",
            b.role_label, b.role_key, b.class_or_scope, b.credential_id, b.username_display, b.status
        );
    }
    for it in &detail.items {
        println!(
            "      [造数项 #{}] [{}] ({}) {} | role={} | cases={} | status={}",
            it.seq_order,
            it.system_name,
            it.execution_mode,
            it.title,
            it.required_account_role,
            it.linked_case_ids.len(),
            it.status
        );
    }
    assert!(
        detail.mounted_mcp_tools_count >= 10,
        "expected autotest MCP tools dynamically mounted, got {}",
        detail.mounted_mcp_tools_count
    );
    assert!(!detail.items.is_empty());

    // -------------------------------------------------------------------------
    // 4. 真实执行第 1 条 MCP 造数/核验项（真实调用挂载的 autotest MCP 工具）
    // -------------------------------------------------------------------------
    let first_mcp_item_id = detail
        .items
        .iter()
        .find(|it| it.execution_mode == "mcp_tool" || it.execution_mode == "hybrid")
        .map(|it| it.id.clone())
        .unwrap_or_else(|| detail.items[0].id.clone());

    let after_exec = engine
        .test_data
        .execute_plan(ExecuteTestDataPlanRequest {
            plan_id: detail.plan.id.clone(),
            item_ids: vec![first_mcp_item_id.clone()],
            web_target_url: None,
            web_headless: Some(true),
            device_ref: None,
            target_app_bundle: None,
            agent_id: Some("agt_builtin_data_prep".to_string()),
            auto_sync_feishu: false,
            feishu_bot_id: None,
        })
        .await
        .expect("execute first MCP data-prep item");

    let executed_item = after_exec
        .items
        .iter()
        .find(|it| it.id == first_mcp_item_id)
        .expect("executed item");
    println!(
        "\n[4/5] 真实 MCP 造数/核验执行完成: #{} status={} tool_calls={} evidence={}",
        executed_item.seq_order,
        executed_item.status,
        executed_item.tool_calls.len(),
        executed_item.evidence.len()
    );
    for tc in &executed_item.tool_calls {
        println!(
            "      -> MCP/Tool `{}` (server={:?}, ok={}, {}ms): {}",
            tc.tool_name, tc.server_name, tc.ok, tc.duration_ms, tc.summary
        );
    }
    println!("      实造/核验结果:\n{}", executed_item.actual_result_md);
    assert!(
        !executed_item.tool_calls.is_empty(),
        "expected data_prep Agent to actually invoke mounted MCP/credential tools!"
    );

    // -------------------------------------------------------------------------
    // 5. 将造数账本落档飞书云文档 + ~/ai-workbench/exports/ 并验证零明文密码泄露 + 阶段三上下文注入
    // -------------------------------------------------------------------------
    let pub_res = engine
        .test_data
        .publish_plan_to_feishu(PublishDataPlanFeishuRequest {
            plan_id: detail.plan.id.clone(),
            feishu_bot_id: None,
            existing_doc_token: None,
            title: None,
        })
        .await
        .expect("publish test data ledger to Feishu Docx");
    println!(
        "\n[5/5] 造数账本落档完成: synced_to_feishu={} doc_token={:?} url={:?} local_export={}",
        pub_res.synced_to_feishu,
        pub_res.feishu_doc_token,
        pub_res.feishu_doc_url,
        pub_res.local_export_path
    );
    println!("      消息: {}", pub_res.message);

    let local_md = std::fs::read_to_string(&pub_res.local_export_path)
        .expect("read exported local markdown ledger");
    assert!(
        !local_md.contains(pwd.trim()),
        "SECURITY VIOLATION: plaintext password leaked into exported ledger!"
    );
    assert!(
        pub_res.synced_to_feishu && pub_res.feishu_doc_url.is_some(),
        "expected Feishu Docx sync succeeded, got: {}",
        pub_res.message
    );

    let stage3_ctx = engine
        .test_data
        .build_execution_context_for_cases(Some(&detail.plan.id), Some(req_id), None)
        .await
        .expect("build stage 3 execution context");
    assert!(!stage3_ctx.contains(pwd.trim()));
    println!(
        "\n[Stage 2 -> Stage 3 注入预览 (前 600 字符)]:\n{}",
        stage3_ctx.chars().take(600).collect::<String>()
    );
}
