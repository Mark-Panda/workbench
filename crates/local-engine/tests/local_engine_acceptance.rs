use std::sync::Arc;

use edge_runtime::credentials::InMemoryCredentialStore;
use edge_runtime::EdgeRuntime;
use local_engine::agents::UpsertAgentRequest;
use local_engine::error::EngineError;
use local_engine::feishu_bots::UpsertFeishuBotRequest;
use local_engine::mcp::UpsertMcpServerRequest;
use local_engine::models::UpsertLlmModelRequest;
use local_engine::requirements::{SplitRequirementRequest, UpsertTestCaseRequest};
use local_engine::skills::UpsertSkillRequest;
use local_engine::LocalEngine;

use shared_protocol::WorkbenchStoragePaths;

async fn setup_test_engine() -> LocalEngine {
    let dir = std::env::temp_dir().join(format!("aiw_local_test_{}", ulid::Ulid::generate()));
    let storage = WorkbenchStoragePaths::from_root(dir).expect("init test storage");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(InMemoryCredentialStore::default()),
    );
    LocalEngine::open_in_memory(storage, edge, "unit-test-master-secret")
        .await
        .expect("open in-memory local engine")
}

#[tokio::test]
async fn enforces_strict_one_to_one_feishu_bot_agent_binding() {
    let engine = setup_test_engine().await;

    let bot1 = engine
        .feishu_bots
        .create_bot(UpsertFeishuBotRequest {
            name: "需求拆分机器人".to_string(),
            description: "负责接收需求并拆分用例".to_string(),
            app_id: "cli_test_bot_001".to_string(),
            app_secret: Some("sec_001".to_string()),
            api_base: "https://open.feishu.cn".to_string(),
            notify_receive_id: None,
            notify_receive_id_type: None,
            enabled: false,
        })
        .await
        .unwrap();

    let bot2 = engine
        .feishu_bots
        .create_bot(UpsertFeishuBotRequest {
            name: "自动化测试机器人".to_string(),
            description: "负责执行测试".to_string(),
            app_id: "cli_test_bot_002".to_string(),
            app_secret: Some("sec_002".to_string()),
            api_base: "https://open.feishu.cn".to_string(),
            notify_receive_id: None,
            notify_receive_id_type: None,
            enabled: false,
        })
        .await
        .unwrap();

    // 1. 绑定 bot1 -> agt_builtin_prd 成功
    let prd_agent = engine
        .agents
        .bind_feishu_bot("agt_builtin_prd", Some(&bot1.id))
        .await
        .unwrap();
    assert_eq!(prd_agent.feishu_bot_id.as_deref(), Some(bot1.id.as_str()));

    // 2. 另一个 Agent 尝试绑定已被占用的 bot1 -> 必须冲突拒绝
    let err = engine
        .agents
        .bind_feishu_bot("agt_builtin_test", Some(&bot1.id))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::Conflict(_)));

    // 3. 在机器人侧尝试把 bot2 绑到已绑定 bot1 的 agt_builtin_prd -> 必须冲突拒绝
    let err2 = engine
        .feishu_bots
        .bind_bot_to_agent(&bot2.id, Some("agt_builtin_prd"))
        .await
        .unwrap_err();
    assert!(matches!(err2, EngineError::Conflict(_)));

    // 4. 内置 Agent 不允许复制/克隆或删除（每种类型仅保留唯一实例）
    let clone_err = engine.agents.clone_agent("agt_builtin_prd").await.unwrap_err();
    assert!(matches!(clone_err, EngineError::BadRequest(_)));
    let del_err = engine.agents.delete_agent("agt_builtin_prd").await.unwrap_err();
    assert!(matches!(del_err, EngineError::BadRequest(_)));

    // 5. 解绑 bot1 后，bot1 可以重新绑定给 agt_builtin_test
    let unbound = engine
        .feishu_bots
        .bind_bot_to_agent(&bot1.id, None)
        .await
        .unwrap();
    assert_eq!(unbound.bound_agent_id, None);

    let rebound = engine
        .feishu_bots
        .bind_bot_to_agent(&bot1.id, Some("agt_builtin_test"))
        .await
        .unwrap();
    assert_eq!(rebound.bound_agent_id.as_deref(), Some("agt_builtin_test"));
}

#[tokio::test]
async fn global_agent_chat_isolates_history_and_feishu_bot_executes_bound_agent() {
    let engine = setup_test_engine().await;

    // 1. 桌面端与需求拆分 Agent 对话 -> 真正拆分需求并落库
    let prd_reply = engine
        .chat
        .send_message(
            "agt_builtin_prd",
            "## 购物车模块\n- 用户可以将商品加入购物车并显示数量角标\n- 用户修改商品数量后总价自动重新计算",
            "desktop",
            None,
            None,
        )
        .await
        .unwrap();
    assert!(!prd_reply.assistant_message.tool_calls.is_empty());
    assert_eq!(
        prd_reply.assistant_message.tool_calls[0].tool_name,
        "split_requirement_to_cases"
    );

    let reqs = engine.requirements.list_requirements().await.unwrap();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].cases.len() >= 2);

    // 2. 切换到设备管理 Agent 对话 -> 聊天记录与需求 Agent 完全隔离，且执行设备扫描
    let dev_msgs_before = engine.chat.list_messages("agt_builtin_device").await.unwrap();
    assert!(dev_msgs_before.is_empty());

    let dev_reply = engine
        .chat
        .send_message("agt_builtin_device", "帮我扫描当前本机设备", "desktop", None, None)
        .await
        .unwrap();
    assert_eq!(
        dev_reply.assistant_message.tool_calls[0].tool_name,
        "list_local_devices"
    );

    // 验证两者的历史记录各自独立（均只有 2 条：1 user + 1 assistant）
    assert_eq!(engine.chat.list_messages("agt_builtin_prd").await.unwrap().len(), 2);
    assert_eq!(engine.chat.list_messages("agt_builtin_device").await.unwrap().len(), 2);

    // 3. 创建飞书机器人：未绑定 Agent 时收到飞书消息返回友好提示
    let bot = engine
        .feishu_bots
        .create_bot(UpsertFeishuBotRequest {
            name: "飞书需求助手".to_string(),
            description: String::new(),
            app_id: "cli_feishu_chat_01".to_string(),
            app_secret: Some("secret_abc".to_string()),
            api_base: "https://open.feishu.cn".to_string(),
            notify_receive_id: None,
            notify_receive_id_type: None,
            enabled: false,
        })
        .await
        .unwrap();

    let unbound_resp = engine
        .simulate_feishu_incoming_message(&bot.id, "oc_chat_1", "你好")
        .await;
    assert!(unbound_resp.contains("尚未绑定"));

    // 4. 将机器人绑定到需求拆分 Agent -> 飞书发消息直接驱动同一功能 Agent，并同步到桌面聊天记录！
    engine
        .feishu_bots
        .bind_bot_to_agent(&bot.id, Some("agt_builtin_prd"))
        .await
        .unwrap();

    let feishu_resp = engine
        .simulate_feishu_incoming_message(
            &bot.id,
            "oc_chat_1",
            "## 订单支付模块\n- 支持使用微信与支付宝发起订单支付\n- 支付超时 15 分钟自动取消订单",
        )
        .await;
    assert!(feishu_resp.contains("split_requirement_to_cases") || feishu_resp.contains("拆解"));

    // 需求库应新增至 2 份需求
    assert_eq!(engine.requirements.list_requirements().await.unwrap().len(), 2);
    // 桌面端 agt_builtin_prd 聊天记录应同步包含来自 feishu 的两条新消息（共 4 条）
    let prd_msgs = engine.chat.list_messages("agt_builtin_prd").await.unwrap();
    assert_eq!(prd_msgs.len(), 4);
    assert_eq!(prd_msgs[2].source, "feishu");
    assert_eq!(prd_msgs[3].source, "feishu");
}

#[tokio::test]
async fn manages_models_skills_mcps_agents_and_test_cases_crud() {
    let engine = setup_test_engine().await;

    let model = engine
        .models
        .create_model(UpsertLlmModelRequest {
            name: "本地 Ollama".to_string(),
            provider: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434".to_string(),
            model_name: "qwen2.5:14b".to_string(),
            api_key: None,
            supports_vision: false,
            capabilities: vec!["chat".to_string(), "code".to_string()],
            embedding_dimensions: None,
            embedding_space_key: None,
            is_default: true,
            enabled: true,
        })
        .await
        .unwrap();
    assert!(model.is_default);
    assert!(model.capabilities.contains(&"chat".to_string()));

    let skill = engine
        .skills
        .create_skill(UpsertSkillRequest {
            name: "移动端弱网测试 SOP".to_string(),
            category: "test".to_string(),
            description: "弱网与断网重连验证".to_string(),
            content_md: "# 弱网测试\n- 断网后操作应给出可重试提示".to_string(),
            required_mcps: vec![],
            enabled: true,
        })
        .await
        .unwrap();

    let mcp = engine
        .mcps
        .create_server(UpsertMcpServerRequest {
            name: "本地测试工具 MCP".to_string(),
            transport: "streamable_http".to_string(),
            endpoint_url: "http://127.0.0.1:8765/mcp".to_string(),
            credential: Some("tok_secret".to_string()),
            tool_policies: Default::default(),
            enabled: true,
        })
        .await
        .unwrap();
    assert!(mcp.credential_present);

    let updated_agent = engine
        .agents
        .update_agent(
            "agt_builtin_test",
            UpsertAgentRequest {
                name: "专项回归 Agent".to_string(),
                category: "test".to_string(),
                description: "自定义测试 Agent".to_string(),
                system_prompt: "专注移动端弱网测试".to_string(),
                model_id: Some(model.id.clone()),
                temperature: 0.1,
                max_steps: 10,
                bound_skill_ids: vec![skill.id.clone()],
                bound_mcp_ids: vec![mcp.id.clone()],
                feishu_bot_id: None,
                enabled: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(updated_agent.bound_skill_ids, vec![skill.id]);
    assert_eq!(updated_agent.bound_mcp_ids, vec![mcp.id]);
    assert!(updated_agent.enabled);

    // 已启用但不可达的模型不应静默降级为伪用例，必须明确报错
    let unreachable_err = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "登录页改版".to_string(),
                content_md: "## 页面展示\n- 展示品牌标题\n- 校验空表单提示".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec![],
                default_target_url: "https://example.com".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await;
    assert!(
        unreachable_err.is_err(),
        "expected explicit error instead of silent fallback when an enabled LLM is unreachable"
    );

    // 移除不可达的虚拟模型后，在纯无模型离线模式下可走确定性规则拆分
    engine.models.delete_model(&model.id).await.unwrap();

    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "登录页改版".to_string(),
                content_md: "## 页面展示\n- 展示品牌标题\n- 校验空表单提示".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec![],
                default_target_url: "https://example.com".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(req.cases.len(), 2);

    let manual_tc = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: Some(req.id.clone()),
            acceptance_id: "AC-99".to_string(),
            module_path: "补充/异常".to_string(),
            title: "手动补充边界用例".to_string(),
            platform: "web".to_string(),
            priority: "P0".to_string(),
            preconditions: String::new(),
            target_url: "https://example.com".to_string(),
            steps: vec![],
            assertion_spec: "status_ok".to_string(),
            review_status: "approved".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();
    assert_eq!(manual_tc.acceptance_id, "AC-99");
}

#[tokio::test]
async fn executes_real_playwright_web_test_and_captures_local_screenshot() {
    use local_engine::test_runs::ExecuteWebTestRequest;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><head><title>Local Workbench Test</title></head><body><h1>Hello Local Desktop</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let engine = setup_test_engine().await;
    let target_url = format!("http://{addr}/");
    let detail = engine
        .test_runs
        .execute_web_test(ExecuteWebTestRequest {
            name: Some("本地 Playwright 实测".to_string()),
            requirement_id: None,
            test_case_ids: vec![],
            target_url: Some(target_url),
            assertion: Some("visible_text:Hello Local Desktop".to_string()),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: None,
        })
        .await
        .unwrap();

    server.abort();
    assert_eq!(detail.run.status, "passed", "verdict: {}", detail.run.verdict);
    assert_eq!(detail.run.passed_cases, 1);
    assert_eq!(detail.steps.len(), 1);
    assert_eq!(detail.steps[0].outcome, "passed");
    assert!(
        detail.steps[0]
            .screenshot_data_url
            .as_deref()
            .unwrap_or("")
            .starts_with("data:image/png;base64,"),
        "expected real captured PNG screenshot data URL"
    );
    // 验证内置脚本自动释放于 <storage_root>/scripts/builtin/run-case.mjs，且严禁越界写文件
    assert!(engine
        .storage
        .scripts_builtin_dir()
        .join("run-case.mjs")
        .is_file());
    assert!(engine
        .save_custom_script("../builtin/evil.mjs", "x")
        .is_err());
    assert!(engine
        .write_workspace_file("../data/workbench.db", "x")
        .is_err());
    let exported = engine
        .export_file("test-mindmap.mm", "<map/>")
        .expect("export inside exports/");
    assert!(std::path::Path::new(&exported).starts_with(engine.storage.exports_dir()));
}

#[tokio::test]
async fn enforces_single_enabled_agent_per_category() {
    let engine = setup_test_engine().await;

    // 1. 初始内置 4 个不同类型 Agent 各自生效
    let initial = engine.agents.list_agents().await.unwrap();
    for cat in ["prd", "data_prep", "test", "device", "dev", "ops", "general"] {
        let same_cat: Vec<_> = initial.iter().filter(|a| a.category == cat).collect();
        assert_eq!(same_cat.len(), 1, "expected exactly 1 builtin agent for {cat}");
        assert!(same_cat[0].enabled, "expected builtin agent for {cat} enabled");
    }

    // 2. 不允许新增、复制或删除 Agent（每种类型固定内置唯一实例）
    let create_err = engine
        .agents
        .create_agent(UpsertAgentRequest {
            name: "备用需求拆分 Agent".to_string(),
            category: "prd".to_string(),
            description: "草稿态".to_string(),
            system_prompt: "需求拆解助手草稿".to_string(),
            model_id: None,
            temperature: 0.2,
            max_steps: 10,
            bound_skill_ids: vec![],
            bound_mcp_ids: vec![],
            feishu_bot_id: None,
            enabled: false,
        })
        .await
        .unwrap_err();
    assert!(matches!(create_err, EngineError::BadRequest(_)));

    let clone_err = engine.agents.clone_agent("agt_builtin_prd").await.unwrap_err();
    assert!(matches!(clone_err, EngineError::BadRequest(_)));

    let delete_err = engine.agents.delete_agent("agt_builtin_prd").await.unwrap_err();
    assert!(matches!(delete_err, EngineError::BadRequest(_)));

    // 3. 允许编辑内置 Agent 自身配置（名称/提示词/参数），但禁止跨分类篡改 category
    let edited = engine
        .agents
        .update_agent(
            "agt_builtin_prd",
            UpsertAgentRequest {
                name: "定制需求拆分专家".to_string(),
                category: "prd".to_string(),
                description: "已自定义".to_string(),
                system_prompt: "定制需求拆解提示词".to_string(),
                model_id: None,
                temperature: 0.15,
                max_steps: 18,
                bound_skill_ids: vec![],
                bound_mcp_ids: vec![],
                feishu_bot_id: None,
                enabled: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.name, "定制需求拆分专家");
    assert_eq!(edited.category, "prd");

    let cross_cat_err = engine
        .agents
        .update_agent(
            "agt_builtin_general",
            UpsertAgentRequest {
                name: "跨类迁移测试专家".to_string(),
                category: "test".to_string(),
                description: "从 general 切到 test".to_string(),
                system_prompt: "执行自动化测试".to_string(),
                model_id: None,
                temperature: 0.2,
                max_steps: 16,
                bound_skill_ids: vec![],
                bound_mcp_ids: vec![],
                feishu_bot_id: None,
                enabled: true,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(cross_cat_err, EngineError::BadRequest(_)));

    // 4. 停用后允许该分类暂停服务，且不可对已停用 Agent 发消息
    let disabled = engine
        .agents
        .set_agent_enabled("agt_builtin_general", false)
        .await
        .unwrap();
    assert!(!disabled.enabled);
    let chat_err = engine
        .chat
        .send_message("agt_builtin_general", "你好", "desktop", None, None)
        .await
        .unwrap_err();
    assert!(matches!(chat_err, EngineError::BadRequest(_)));
}

#[tokio::test]
async fn imports_skill_archives_safely_and_cleans_up_bundles() {
    use std::io::{Cursor, Write};
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    let engine = setup_test_engine().await;

    // 1. 构造标准单 SKILL .zip（含 YAML frontmatter、references/ 与 scripts/ 附带文件，以及 __MACOSX 垃圾文件）
    let mut zip_buf = Vec::new();
    {
        let mut zw = ZipWriter::new(Cursor::new(&mut zip_buf));
        let opts = SimpleFileOptions::default();
        zw.start_file("__MACOSX/._SKILL.md", opts).unwrap();
        zw.write_all(b"junk").unwrap();
        zw.start_file("api-contract-check/SKILL.md", opts).unwrap();
        zw.write_all(
            r#"---
name: API 契约校验技能
description: 校验接口字段、状态码与错误码规范
category: test
required_mcps: [playwright, openapi]
---

# API 契约校验 SOP

1. 核对响应字段与状态码。
2. 参考 references/checklist.md 完成回归。
"#
            .as_bytes(),
        )
        .unwrap();
        zw.start_file("api-contract-check/references/checklist.md", opts)
            .unwrap();
        zw.write_all(b"# Checklist\n- HTTP 200\n").unwrap();
        zw.start_file("api-contract-check/scripts/check.sh", opts)
            .unwrap();
        zw.write_all(b"#!/bin/sh\necho ok\n").unwrap();
        zw.finish().unwrap();
    }

    let zip_res = engine
        .skills
        .import_archive_bytes("api-contract-check.skill", &zip_buf, None, true)
        .await
        .unwrap();
    assert_eq!(zip_res.imported.len(), 1);
    assert!(zip_res.updated.is_empty());
    assert!(zip_res.skipped.is_empty());

    let imported_sk = &zip_res.imported[0];
    assert_eq!(imported_sk.name, "API 契约校验技能");
    assert_eq!(imported_sk.category, "test");
    assert_eq!(imported_sk.required_mcps, vec!["playwright", "openapi"]);
    assert_eq!(imported_sk.bundled_files.len(), 3);
    let bundle_dir = std::path::PathBuf::from(imported_sk.bundle_dir.as_deref().unwrap());
    assert!(bundle_dir.starts_with(engine.storage.skills_dir()));
    assert!(bundle_dir.join("references/checklist.md").is_file());
    assert!(bundle_dir.join("scripts/check.sh").is_file());

    // 2. 同名再次导入：overwrite_existing = false 时跳过；= true 时原位覆盖并保留相同 ID
    let skip_res = engine
        .skills
        .import_archive_bytes("api-contract-check.zip", &zip_buf, None, false)
        .await
        .unwrap();
    assert!(skip_res.imported.is_empty());
    assert_eq!(skip_res.skipped, vec!["API 契约校验技能"]);

    let overwrite_res = engine
        .skills
        .import_archive_bytes("api-contract-check.zip", &zip_buf, None, true)
        .await
        .unwrap();
    assert!(overwrite_res.imported.is_empty());
    assert_eq!(overwrite_res.updated.len(), 1);
    assert_eq!(overwrite_res.updated[0].id, imported_sk.id);

    // 3. 构造 .tar.gz 批量导入多个 SKILL
    let mut tgz_buf = Vec::new();
    {
        let enc = GzEncoder::new(&mut tgz_buf, Compression::default());
        let mut tar_builder = tar::Builder::new(enc);
        let add_tar_file = |b: &mut tar::Builder<GzEncoder<&mut Vec<u8>>>,
                            path: &str,
                            content: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            b.append_data(&mut header, path, content).unwrap();
        };
        add_tar_file(
            &mut tar_builder,
            "pack/prd-review/SKILL.md",
            b"---\nname: PRD Review Skill\ncategory: prd\n---\n# PRD Review\nCheck AC.",
        );
        add_tar_file(
            &mut tar_builder,
            "pack/device-triage/SKILL.md",
            b"---\nname: Device Triage Skill\ncategory: device\n---\n# Device Triage\nCheck ADB.",
        );
        tar_builder.finish().unwrap();
    }

    let tgz_res = engine
        .skills
        .import_archive_bytes("skills-pack.tar.gz", &tgz_buf, None, true)
        .await
        .unwrap();
    assert_eq!(tgz_res.imported.len(), 2);

    // 4. Zip Slip 路径穿越攻击必须被严格拒绝且不写入任何外部文件
    let mut evil_zip = Vec::new();
    {
        let mut zw = ZipWriter::new(Cursor::new(&mut evil_zip));
        zw.start_file("../../evil.txt", SimpleFileOptions::default())
            .unwrap();
        zw.write_all(b"pwned").unwrap();
        zw.finish().unwrap();
    }
    let evil_err = engine
        .skills
        .import_archive_bytes("evil.zip", &evil_zip, None, true)
        .await
        .unwrap_err();
    assert!(matches!(evil_err, EngineError::BadRequest(_)));

    // 5. 删除已导入的 SKILL 时一并清理受控 ~/ai-workbench/skills/<id> 资源目录
    engine.skills.delete_skill(&imported_sk.id).await.unwrap();
    assert!(!bundle_dir.exists());
}

#[tokio::test]
async fn discovers_remote_models_and_classifies_capabilities_automatically() {
    use local_engine::models::DiscoverRemoteModelsRequest;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{
              "object": "list",
              "data": [
                { "id": "gpt-4o", "owned_by": "openai" },
                { "id": "gpt-4o-realtime-preview", "owned_by": "openai" },
                { "id": "deepseek-coder-v2", "owned_by": "deepseek" },
                { "id": "text-embedding-3-large", "owned_by": "openai" }
              ]
            }"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let engine = setup_test_engine().await;
    let res = engine
        .models
        .discover_remote_models(DiscoverRemoteModelsRequest {
            provider: "openai_compatible".to_string(),
            base_url: format!("http://{addr}"),
            api_key: Some("sk-mock-key".to_string()),
            saved_model_id: None,
        })
        .await
        .unwrap();
    server.abort();

    assert_eq!(res.fetched_count, 4);
    let gpt4o = res
        .items
        .iter()
        .find(|i| i.upstream_model_id == "gpt-4o")
        .unwrap();
    assert!(gpt4o.capabilities.contains(&"chat".to_string()));
    assert!(gpt4o.capabilities.contains(&"vision".to_string()));

    let rt = res
        .items
        .iter()
        .find(|i| i.upstream_model_id == "gpt-4o-realtime-preview")
        .unwrap();
    assert!(rt.capabilities.contains(&"realtime".to_string()));

    let coder = res
        .items
        .iter()
        .find(|i| i.upstream_model_id == "deepseek-coder-v2")
        .unwrap();
    assert!(coder.capabilities.contains(&"code".to_string()));

    let emb = res
        .items
        .iter()
        .find(|i| i.upstream_model_id == "text-embedding-3-large")
        .unwrap();
    assert_eq!(emb.capabilities, vec!["embedding".to_string()]);
    assert_eq!(emb.embedding_dimensions, Some(3072));
    assert!(emb.embedding_space_key.is_some());
}

#[tokio::test]
async fn splits_multi_platform_requirements_and_supports_report_export_and_diagnosis() {
    use local_engine::test_runs::ExecuteDeviceTestRequest;

    let engine = setup_test_engine().await;

    // 1. 多平台需求拆分（离线确定性模式下也必须为每个选定平台生成独立可执行用例）
    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "跨端课程播放页".to_string(),
                content_md: "## 播放控制\n- 点击播放按钮正常起播视频并展示进度条".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec![
                    "web".to_string(),
                    "harmony".to_string(),
                    "android".to_string(),
                ],
                default_target_url: "https://example.com".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(req.cases.len(), 3);
    assert!(req.cases.iter().any(|c| c.platform == "web"));
    assert!(req.cases.iter().any(|c| c.platform == "harmony"));
    assert!(req.cases.iter().any(|c| c.platform == "android"));

    // 2. 宿主机自动化依赖体检与设备列表查询
    let readiness = engine.edge.inspect_host_readiness();
    assert!(!readiness.packages.is_empty());

    // 3. 在宿主机本机设备上执行无模型模式验证（测试 Skydive 模式字段、失败会诊及 JSON/MD 报告导出）
    let devices = engine.edge.list_local_devices();
    let host_dev = devices
        .iter()
        .find(|d| d.platform.starts_with("desktop_"))
        .expect("expected host desktop device");

    let run = engine
        .test_runs
        .execute_device_test(
            ExecuteDeviceTestRequest {
                name: Some("桌面 Skydive 烟雾校验".to_string()),
                device_ref: host_dev.edge_ref.clone(),
                test_case_id: None,
                goal: "采集宿主机当前桌面画面验证 Skydive 链路".to_string(),
                target_url: None,
                target_app_bundle: None,
                agent_id: None,
                data_plan_id: None,
                mode: "realtime_stream".to_string(),
                max_steps: 2,
                stream_fps: 2,
                dhash_threshold: 4,
                hybrid_ui_tree: Some(false),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(run.run.mode, "realtime_stream");

    let diag = engine
        .test_runs
        .diagnose_run_failure(&run.run.id)
        .await
        .unwrap();
    assert_eq!(diag.branches.len(), 3);

    let json_export = engine
        .test_runs
        .export_run_report(&run.run.id, "json")
        .await
        .unwrap();
    assert!(std::path::Path::new(&json_export.file_path).starts_with(engine.storage.exports_dir()));
    assert!(json_export.bytes_written > 40);

    let md_export = engine
        .test_runs
        .export_run_report(&run.run.id, "markdown")
        .await
        .unwrap();
    assert!(std::path::Path::new(&md_export.file_path).starts_with(engine.storage.exports_dir()));
    assert!(md_export.bytes_written > 40);
}

#[tokio::test]
async fn wasm_assertion_sandbox_validates_payload_and_rejects_invalid_bytes() {
    use local_engine::wasm_assertions::{
        execute_wasm_assertion, AssertionOutcome, WasmAssertionRequest,
    };

    let res = execute_wasm_assertion(WasmAssertionRequest {
        module_b64: "bm90LXdhc20=".to_string(),
        document: serde_json::json!({ "ok": true }),
    })
    .await
    .unwrap();
    assert_eq!(res.outcome, AssertionOutcome::InvalidModule);
}

#[tokio::test]
async fn manages_case_revisions_optimistic_locking_archive_and_preflight() {
    use local_engine::error::EngineError;
    use local_engine::requirements::{
        SplitRequirementRequest, TestStepSpec, UpsertTestCaseRequest,
    };
    use local_engine::test_runs::ExecuteDeviceTestRequest;

    let engine = setup_test_engine().await;

    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "登录与安全校验".to_string(),
                content_md: "## 登录流程\n- AC-01: 正确账号密码可成功登录\n- AC-02: 连续输错密码展示锁定提示".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string()],
                default_target_url: "https://example.com/login".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(req.source_revision, "rev-1");
    assert_eq!(req.cases.len(), 2);
    let mindmap = req.mindmap.as_ref().expect("expected mindmap");
    let puml = mindmap.to_plantuml();
    assert!(puml.starts_with("@startmindmap"));
    assert!(puml.ends_with("@endmindmap"));
    assert!(
        mindmap
            .source_coverage
            .as_ref()
            .map(|c| !c.points.is_empty())
            .unwrap_or(false),
        "expected source_coverage points populated"
    );

    let tc = &req.cases[0];
    assert_eq!(tc.revision, 1);
    assert!(!tc.archived);

    // 预检通过
    let pf_ok = engine.requirements.preflight_test_case(&tc.id).await.unwrap();
    assert!(pf_ok.executable);

    // 人工编辑递增修订号 rev 1 -> rev 2
    let updated = engine
        .requirements
        .update_test_case(
            &tc.id,
            UpsertTestCaseRequest {
                requirement_id: tc.requirement_id.clone(),
                acceptance_id: tc.acceptance_id.clone(),
                module_path: tc.module_path.clone(),
                title: "正确账号密码登录并跳转首页".to_string(),
                platform: "web".to_string(),
                priority: "P0".to_string(),
                preconditions: "已注册测试账号".to_string(),
                target_url: "https://example.com/login".to_string(),
                steps: vec![TestStepSpec {
                    action: "输入账号密码并点击登录".to_string(),
                    expected: "页面显示欢迎页".to_string(),
                }],
                assertion_spec: "visible_text:欢迎".to_string(),
                review_status: "approved".to_string(),
                expected_revision: Some(1),
                change_reason: Some("补充可见文本断言".to_string()),
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.revision, 2);

    // 使用过期 expected_revision=1 必须触发乐观锁冲突
    let conflict_err = engine
        .requirements
        .update_test_case(
            &tc.id,
            UpsertTestCaseRequest {
                requirement_id: tc.requirement_id.clone(),
                acceptance_id: tc.acceptance_id.clone(),
                module_path: tc.module_path.clone(),
                title: "过期覆盖尝试".to_string(),
                platform: "web".to_string(),
                priority: "P1".to_string(),
                preconditions: String::new(),
                target_url: "https://example.com/login".to_string(),
                steps: vec![],
                assertion_spec: "status_ok".to_string(),
                review_status: "approved".to_string(),
                expected_revision: Some(1),
                change_reason: None,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(conflict_err, EngineError::Conflict(_)));

    // 非法 Web 断言应被预检拦截
    let bad_case = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: None,
            acceptance_id: "TC-BAD".to_string(),
            module_path: "独立用例".to_string(),
            title: "断言语法无效的独立用例".to_string(),
            platform: "web".to_string(),
            priority: "P1".to_string(),
            preconditions: String::new(),
            target_url: "not-a-valid-url".to_string(),
            steps: vec![],
            assertion_spec: "unsupported_prefix:foo".to_string(),
            review_status: "draft".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();
    let pf_bad = engine
        .requirements
        .preflight_test_case(&bad_case.id)
        .await
        .unwrap();
    assert!(!pf_bad.executable);
    assert!(pf_bad.errors.iter().any(|e| e.code == "ASSERTION_UNSUPPORTED"));
    assert!(pf_bad.errors.iter().any(|e| e.code == "TARGET_URL_INVALID"));

    // 归档用例：rev 2 -> rev 3，预检不通过且自动化执行拒绝
    let archived = engine
        .requirements
        .archive_test_case(&tc.id, true, Some(2), Some("功能已下线"), "human_edit")
        .await
        .unwrap();
    assert!(archived.archived);
    assert_eq!(archived.revision, 3);

    let pf_arch = engine.requirements.preflight_test_case(&tc.id).await.unwrap();
    assert!(!pf_arch.executable);
    assert!(pf_arch.errors.iter().any(|e| e.code == "CASE_ARCHIVED"));

    let devices = engine.edge.list_local_devices();
    let host_dev = devices
        .iter()
        .find(|d| d.platform.starts_with("desktop_"))
        .expect("expected host desktop device");
    let run_arch_err = engine
        .test_runs
        .execute_device_test(
            ExecuteDeviceTestRequest {
                name: None,
                device_ref: host_dev.edge_ref.clone(),
                test_case_id: Some(tc.id.clone()),
                goal: String::new(),
                target_url: None,
                target_app_bundle: None,
                agent_id: None,
                data_plan_id: None,
                mode: "turn_based".to_string(),
                max_steps: 1,
                stream_fps: 2,
                dhash_threshold: 4,
                hybrid_ui_tree: None,
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(run_arch_err.to_string().contains("已归档"));

    // 修订历史按倒序记录 rev 3 -> rev 2 -> rev 1
    let revs = engine
        .requirements
        .list_test_case_revisions(&tc.id)
        .await
        .unwrap();
    assert_eq!(revs.len(), 3);
    assert_eq!(revs[0].revision, 3);
    assert_eq!(revs[1].revision, 2);
    assert_eq!(revs[1].source, "human_edit");
    assert_eq!(revs[2].revision, 1);
}

#[tokio::test]
async fn resplits_requirement_with_agent_and_bumps_source_revision() {
    use local_engine::requirements::{ResplitRequirementRequest, SplitRequirementRequest};

    let engine = setup_test_engine().await;
    let initial = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "题库错题本改版".to_string(),
                content_md: "## 错题收录\n- 答错自动加入错题本\n- 支持按知识点筛选".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string()],
                default_target_url: "https://example.com/mistakes".to_string(),
                agent_id: Some("agt_builtin_prd".to_string()),
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(initial.source_revision, "rev-1");
    assert_eq!(initial.cases.len(), 2);

    let resplit = engine
        .requirements
        .resplit_requirement(ResplitRequirementRequest {
            requirement_id: initial.id.clone(),
            agent_id: Some("agt_builtin_prd".to_string()),
            platforms: vec!["web".to_string(), "harmony".to_string()],
            publish_feishu_mindmap: false,
            feishu_bot_id: None,
        })
        .await
        .unwrap();
    assert_eq!(resplit.source_revision, "rev-2");
    assert!(resplit.split_agent_name.is_some());
    assert_eq!(resplit.cases.len(), 4);
    assert!(resplit.cases.iter().any(|c| c.platform == "harmony"));
    assert!(resplit.cases.iter().any(|c| c.platform == "web"));
}

#[tokio::test]
async fn conversational_case_edit_generates_diff_detects_stale_and_applies_partially() {
    use local_engine::case_edit::{
        ApplyCaseProposalRequest, CreateCaseEditSessionRequest, SendCaseEditMessageRequest,
    };
    use local_engine::requirements::{SplitRequirementRequest, UpsertTestCaseRequest};

    let engine = setup_test_engine().await;
    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "优惠券核销模块".to_string(),
                content_md: "## 核销规则\n- 满 100 减 20 优惠券下单抵扣\n- 过期优惠券置灰不可选".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string()],
                default_target_url: "https://example.com/coupon".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(req.cases.len(), 2);
    let c0 = &req.cases[0];
    let c1 = &req.cases[1];

    // 创建对话式编辑会话（限定两条用例）
    let session = engine
        .case_edit
        .create_session(CreateCaseEditSessionRequest {
            requirement_id: req.id.clone(),
            case_ids: vec![c0.id.clone(), c1.id.clone()],
            agent_id: None,
        })
        .await
        .unwrap();

    // 发送离线确定性指令：修改所有范围内用例的断言 + 新增一条边界用例
    let updated_session = engine
        .case_edit
        .send_message(SendCaseEditMessageRequest {
            session_id: session.id.clone(),
            content: "断言：visible_text:优惠券已生效\n新增：优惠券叠加互斥校验".to_string(),
        })
        .await
        .unwrap();
    let proposal = updated_session
        .proposal
        .as_ref()
        .expect("expected generated proposal");
    assert_eq!(proposal.status, "pending");
    assert_eq!(proposal.items.len(), 3); // 2 updates + 1 create

    // 生成提案阶段不得直接修改数据库中的用例
    let untouched = engine.requirements.get_test_case(&c0.id).await.unwrap();
    assert_eq!(untouched.revision, 1);

    // 模拟并发人工修改 c0（使其 revision 变为 2）
    engine
        .requirements
        .update_test_case(
            &c0.id,
            UpsertTestCaseRequest {
                requirement_id: c0.requirement_id.clone(),
                acceptance_id: c0.acceptance_id.clone(),
                module_path: c0.module_path.clone(),
                title: format!("{}（并发人工已改）", c0.title),
                platform: c0.platform.clone(),
                priority: c0.priority.clone(),
                preconditions: c0.preconditions.clone(),
                target_url: c0.target_url.clone(),
                steps: c0.steps.clone(),
                assertion_spec: c0.assertion_spec.clone(),
                review_status: c0.review_status.clone(),
                expected_revision: Some(1),
                change_reason: Some("并发人工调整".to_string()),
            },
        )
        .await
        .unwrap();

    // 重新拉取会话应实时标出 c0 对应的提案项为 stale
    let reloaded = engine.case_edit.get_session(&session.id).await.unwrap();
    let reloaded_prop = reloaded.proposal.as_ref().unwrap();
    let stale_item = reloaded_prop
        .items
        .iter()
        .find(|i| i.case_id.as_deref() == Some(&c0.id))
        .unwrap();
    assert!(stale_item.stale);
    assert_eq!(stale_item.current_revision, Some(2));

    // 部分应用全部提案项：c0 冲突跳过，c1 与新增项成功应用
    let apply_res = engine
        .case_edit
        .apply_proposal(ApplyCaseProposalRequest {
            proposal_id: proposal.id.clone(),
            item_ids: vec![],
            allow_partial: true,
        })
        .await
        .unwrap();
    assert_eq!(apply_res.applied_item_ids.len(), 2);
    assert_eq!(apply_res.conflicts.len(), 1);
    assert_eq!(apply_res.proposal.status, "partially_applied");

    let c1_after = engine.requirements.get_test_case(&c1.id).await.unwrap();
    assert_eq!(c1_after.assertion_spec, "visible_text:优惠券已生效");
    assert_eq!(c1_after.revision, 2);
    let c1_revs = engine
        .requirements
        .list_test_case_revisions(&c1.id)
        .await
        .unwrap();
    assert_eq!(c1_revs[0].source, "agent_edit");

    // 拒绝提案测试
    let s2 = engine
        .case_edit
        .send_message(SendCaseEditMessageRequest {
            session_id: session.id.clone(),
            content: "新标题：不应生效的标题".to_string(),
        })
        .await
        .unwrap();
    let p2 = s2.proposal.unwrap();
    let rejected = engine.case_edit.reject_proposal(&p2.id).await.unwrap();
    assert_eq!(rejected.status, "rejected");
}

#[tokio::test]
async fn encrypts_test_credentials_at_rest_and_resolves_placeholders_in_memory() {
    use local_engine::test_credentials::CreateTestCredentialRequest;

    let engine = setup_test_engine().await;
    let secret_pw = "SuperSecret_Yangcong_2026!";

    let created = engine
        .test_credentials
        .create_credential(CreateTestCredentialRequest {
            label: "学生测试账号".to_string(),
            target_scope: "com.yangcong345.math".to_string(),
            username: "student_001".to_string(),
            password: secret_pw.to_string(),
            notes: "回归用".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(created.masked_password, "••••••••");

    // 数据库中保存的必须是密文，严禁出现明文密码
    let (raw_enc,): (String,) =
        sqlx::query_as("SELECT password_enc FROM test_credentials WHERE id = ?")
            .bind(&created.id)
            .fetch_one(&engine.pool)
            .await
            .unwrap();
    assert!(!raw_enc.contains(secret_pw));
    assert_ne!(raw_enc, secret_pw);

    // 内存中解析占位符
    let template = format!(
        "u={{{{CRED:{}:username}}}} p={{{{CRED:{}:password}}}}",
        created.id, created.id
    );
    let resolved = engine
        .test_credentials
        .resolve_placeholders_in_memory(&template)
        .await;
    assert_eq!(resolved, format!("u=student_001 p={secret_pw}"));

    engine
        .test_credentials
        .delete_credential(&created.id)
        .await
        .unwrap();
    let list = engine.test_credentials.list_credentials().await.unwrap();
    assert!(list.is_empty());
}

#[tokio::test]
async fn approves_and_withdraws_requirement_baseline_and_queues_import_job() {
    use local_engine::requirements::{
        ApproveBaselineRequest, QueueImportJobRequest, SplitRequirementRequest,
    };

    let engine = setup_test_engine().await;
    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "首页推荐流基线".to_string(),
                content_md: "## 推荐流\n- 首页加载展示 10 条推荐卡片".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string()],
                default_target_url: "https://example.com".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 纯本地确认基线（未填飞书 Bitable Token 时完成本地基线冻结）
    let approved = engine
        .requirements
        .approve_baseline_and_sync(ApproveBaselineRequest {
            requirement_id: req.id.clone(),
            baseline_no: "BL-2026-Q2".to_string(),
            case_ids: vec![],
            base_app_token: String::new(),
            base_table_id: String::new(),
            feishu_bot_id: None,
        })
        .await
        .unwrap();
    assert_eq!(approved.baseline.status, "approved");
    let req_after = engine.requirements.get_requirement(&req.id).await.unwrap();
    assert_eq!(req_after.status, "approved");

    // 撤回基线
    let withdrawn = engine
        .requirements
        .withdraw_baseline(&approved.baseline.id, "范围变更需重评")
        .await
        .unwrap();
    assert_eq!(withdrawn.status, "withdrawn");
    assert_eq!(
        withdrawn.withdraw_reason.as_deref(),
        Some("范围变更需重评")
    );
    let req_reverted = engine.requirements.get_requirement(&req.id).await.unwrap();
    assert_eq!(req_reverted.status, "draft");

    // 提交飞书导入任务（离线无机器人时应安全进入 failed 状态并记录原因）
    let job = engine
        .requirements
        .queue_import_job(QueueImportJobRequest {
            doc_url_or_token: "https://feishu.cn/docx/doxcnFakeToken123".to_string(),
            revision: "rev-1".to_string(),
            default_platform: "web".to_string(),
            platforms: vec!["web".to_string(), "harmony".to_string()],
            default_target_url: String::new(),
            feishu_bot_id: None,
            agent_id: None,
            publish_feishu_mindmap: false,
        })
        .await
        .unwrap();
    assert_eq!(job.platforms, vec!["web".to_string(), "harmony".to_string()]);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let jobs = engine.requirements.list_import_jobs().await.unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(matches!(jobs[0].state.as_str(), "failed" | "running" | "queued"));
}

#[tokio::test]
async fn runs_non_blocking_parallel_batch_tracks_progress_and_failed_case_ids() {
    use local_engine::requirements::{TestStepSpec, UpsertTestCaseRequest};
    use local_engine::test_runs::{format_case_execution_brief, ExecuteBatchTestRequest};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let engine = setup_test_engine().await;

    // 启动本地 HTTP 服务承接 2 条 Web 用例（1 通过 + 1 断言失败）
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..4 {
            let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(std::time::Duration::from_secs(15), listener.accept()).await
            else {
                break;
            };
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><head><title>Async Batch OK</title></head><body><h1>Batch Pass Target</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let devices = engine.edge.list_local_devices();
    let host_dev = devices
        .iter()
        .find(|d| d.platform.starts_with("desktop_"))
        .expect("expected host desktop device");

    let web_pass = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: None,
            acceptance_id: "AC-B1".to_string(),
            module_path: "MODULE-1/首页加载".to_string(),
            title: "Web 正常加载校验".to_string(),
            platform: "web".to_string(),
            priority: "P0".to_string(),
            preconditions: "服务已启动".to_string(),
            target_url: format!("http://{addr}/"),
            steps: vec![TestStepSpec {
                action: "访问测试页".to_string(),
                expected: "展示 Batch Pass Target".to_string(),
            }],
            assertion_spec: "visible_text:Batch Pass Target".to_string(),
            review_status: "approved".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();

    let web_fail = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: None,
            acceptance_id: "AC-B2".to_string(),
            module_path: "MODULE-1/异常断言".to_string(),
            title: "Web 预期失败校验".to_string(),
            platform: "web".to_string(),
            priority: "P1".to_string(),
            preconditions: "已登录学生账号 {{CRED:demo:username}}".to_string(),
            target_url: format!("http://{addr}/"),
            steps: vec![TestStepSpec {
                action: "校验不存在文案".to_string(),
                expected: "用于验证失败记录捕获".to_string(),
            }],
            assertion_spec: "visible_text:TEXT_DEFINITELY_MISSING_XYZ".to_string(),
            review_status: "approved".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();

    // 验证结构化用例上下文保留了前置条件、模块路径、编号与分步预期
    let brief = format_case_execution_brief(&web_fail);
    assert!(brief.contains("[AC-B2]"));
    assert!(brief.contains("MODULE-1/异常断言"));
    assert!(brief.contains("{{CRED:demo:username}}"));
    assert!(brief.contains("用于验证失败记录捕获"));

    let desk_case = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: None,
            acceptance_id: "AC-B3".to_string(),
            module_path: "MODULE-2/桌面采集".to_string(),
            title: "宿主机桌面画面采集".to_string(),
            platform: host_dev.platform.clone(),
            priority: "P0".to_string(),
            preconditions: "宿主机屏幕已就绪".to_string(),
            target_url: String::new(),
            steps: vec![],
            assertion_spec: "画面正常采集".to_string(),
            review_status: "approved".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();

    // 1. 启动非阻塞跨平台并行批次（Web 通道 + Desktop 通道并行）
    let started = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("跨端异步批次验收".to_string()),
            requirement_id: None,
            test_case_ids: vec![
                web_pass.id.clone(),
                web_fail.id.clone(),
                desk_case.id.clone(),
            ],
            platforms: vec!["web".to_string(), host_dev.platform.clone()],
            device_refs: vec![host_dev.edge_ref.clone()],
            mode: "realtime_stream".to_string(),
            agent_id: None,
            data_plan_id: None,
            goal: String::new(),
            target_url: None,
            target_app_bundle: None,
            stop_on_failure: false,
            max_steps: 2,
            stream_fps: 2,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(false),
        })
        .await
        .unwrap();
    assert_eq!(started.total_items, 3);

    // 轮询直至后台批次结束（最多 20 秒）
    let mut final_batch = started.clone();
    for _ in 0..80 {
        final_batch = engine.test_runs.get_batch(&started.id).await.unwrap();
        if final_batch.status != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    server.abort();

    assert_eq!(final_batch.status, "partial");
    assert_eq!(final_batch.completed_items, 3);
    assert_eq!(final_batch.passed_items, 2);
    assert_eq!(final_batch.failed_items, 1);
    assert_eq!(final_batch.failed_case_ids, vec![web_fail.id.clone()]);
    assert_eq!(final_batch.run_ids.len(), 3);

    // 每条 run 都必须绑定了 batch_id
    for rid in &final_batch.run_ids {
        let d = engine.test_runs.get_run_detail(rid).await.unwrap();
        assert_eq!(d.run.batch_id.as_deref(), Some(final_batch.id.as_str()));
    }

    // 2. 验证 stop_on_failure 快停模式（2 条无 URL 的 Web 用例 -> 第 1 条失败后第 2 条被跳过）
    let bad1 = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: None,
            acceptance_id: "AC-S1".to_string(),
            module_path: "快停测试".to_string(),
            title: "无地址用例 1".to_string(),
            platform: "web".to_string(),
            priority: "P0".to_string(),
            preconditions: String::new(),
            target_url: String::new(),
            steps: vec![],
            assertion_spec: "status_ok".to_string(),
            review_status: "approved".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();
    let bad2 = engine
        .requirements
        .create_test_case(UpsertTestCaseRequest {
            requirement_id: None,
            acceptance_id: "AC-S2".to_string(),
            module_path: "快停测试".to_string(),
            title: "无地址用例 2".to_string(),
            platform: "web".to_string(),
            priority: "P0".to_string(),
            preconditions: String::new(),
            target_url: String::new(),
            steps: vec![],
            assertion_spec: "status_ok".to_string(),
            review_status: "approved".to_string(),
            expected_revision: None,
            change_reason: None,
        })
        .await
        .unwrap();
    let stop_batch = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("快停模式验收".to_string()),
            requirement_id: None,
            test_case_ids: vec![bad1.id.clone(), bad2.id.clone()],
            platforms: vec!["web".to_string()],
            device_refs: vec![],
            mode: "turn_based".to_string(),
            agent_id: None,
            data_plan_id: None,
            goal: String::new(),
            target_url: None,
            target_app_bundle: None,
            stop_on_failure: true,
            max_steps: 2,
            stream_fps: 2,
            dhash_threshold: 4,
            hybrid_ui_tree: None,
        })
        .await
        .unwrap();
    let mut stop_final = stop_batch.clone();
    for _ in 0..40 {
        stop_final = engine.test_runs.get_batch(&stop_batch.id).await.unwrap();
        if stop_final.status != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }
    assert_eq!(stop_final.status, "failed");
    assert_eq!(stop_final.completed_items, 2);
    assert_eq!(stop_final.failed_items, 1);
    assert_eq!(stop_final.skipped_items, 1);
    assert_eq!(stop_final.failed_case_ids, vec![bad1.id]);
}

#[tokio::test]
async fn data_prep_builtin_agent_dynamic_mcp_binding_and_stage3_context_stay_secret_safe() {
    use local_engine::agent_runtime::resolve_agent_capabilities;
    use local_engine::mcp::UpsertMcpServerRequest;
    use local_engine::requirements::SplitRequirementRequest;
    use local_engine::skills::UpsertSkillRequest;
    use local_engine::test_credentials::CreateTestCredentialRequest;
    use local_engine::test_data::{
        GenerateTestDataPlanRequest, TestAccountBindingDto, UpsertTestDataItemRequest,
    };

    let engine = setup_test_engine().await;

    // 1. 内置 data_prep Agent 与 SKILL 自动种子化，且遵守每类别单生效规则
    let agents = engine.agents.list_agents().await.unwrap();
    let data_agent = agents
        .iter()
        .find(|a| a.id == "agt_builtin_data_prep")
        .expect("expected builtin data_prep agent");
    assert_eq!(data_agent.category, "data_prep");
    assert!(data_agent.enabled);
    assert!(data_agent
        .bound_skill_ids
        .contains(&"skl_builtin_data_prep".to_string()));

    // 2. 新建自定义 MCP 与声明 required_mcps 的自定义 SKILL，验证动态挂载自动合并
    let custom_mcp = engine
        .mcps
        .create_server(UpsertMcpServerRequest {
            name: "teaching_prep_mcp".to_string(),
            transport: "streamable_http".to_string(),
            endpoint_url: "https://mock.local/mcp".to_string(),
            credential: None,
            tool_policies: std::collections::BTreeMap::new(),
            enabled: true,
        })
        .await
        .unwrap();
    sqlx::query("UPDATE mcp_servers SET discovered_tools = ? WHERE id = ?")
        .bind(r#"[{"name":"create_lesson","description":"创建备授课课时","input_schema":{"type":"object"}}]"#)
        .bind(&custom_mcp.id)
        .execute(&engine.pool)
        .await
        .unwrap();

    let extra_skill = engine
        .skills
        .create_skill(UpsertSkillRequest {
            name: "备授课造数规范".to_string(),
            category: "data_prep".to_string(),
            description: "声明依赖 teaching_prep_mcp".to_string(),
            content_md: "# 备授课造数\n- 先建课时后建练习".to_string(),
            required_mcps: vec!["teaching_prep_mcp".to_string()],
            enabled: true,
        })
        .await
        .unwrap();
    engine
        .agents
        .update_agent(
            &data_agent.id,
            UpsertAgentRequest {
                name: data_agent.name.clone(),
                category: data_agent.category.clone(),
                description: data_agent.description.clone(),
                system_prompt: data_agent.system_prompt.clone(),
                model_id: data_agent.model_id.clone(),
                temperature: data_agent.temperature,
                max_steps: data_agent.max_steps,
                bound_skill_ids: vec!["skl_builtin_data_prep".to_string(), extra_skill.id.clone()],
                bound_mcp_ids: vec![], // 故意留空，验证通过 Skill required_mcps 动态拉起
                feishu_bot_id: None,
                enabled: true,
            },
        )
        .await
        .unwrap();

    let caps = resolve_agent_capabilities(
        &engine.pool,
        &engine.skills,
        &engine.mcps,
        None,
        "data_prep",
        false,
    )
    .await;
    assert_eq!(caps.skills.len(), 2);
    assert_eq!(caps.mcps.len(), 1);
    assert_eq!(caps.mcp_tools.len(), 1);
    assert!(caps.mcp_tools[0].exposed_name.contains("create_lesson"));
    let instr = caps.build_instruction_block("阶段二测试数据构造");
    assert!(instr.contains("备授课造数规范"));
    assert!(instr.contains("create_lesson"));

    // 3. 创建测试需求 + 加密测试凭据，生成跨系统造数计划并补充实造结果
    let secret_pwd = "TopSecret_DataPrep_98765!";
    let cred = engine
        .test_credentials
        .create_credential(CreateTestCredentialRequest {
            label: "测试环境 · 测试学生2".to_string(),
            target_scope: "测试班级1-86210".to_string(),
            username: "18720261102".to_string(),
            password: secret_pwd.to_string(),
            notes: "测试学生".to_string(),
        })
        .await
        .unwrap();

    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "成长页跨系统造数联调需求".to_string(),
                content_md: "# 1. 学习概览\nAC-01 需展示备授课布置的课时与练习完成数与正确率。".to_string(),
                source_type: "manual".to_string(),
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
        .unwrap();
    assert!(
        req.split_mcp_audits
            .iter()
            .any(|a| a.tool_name == "mounted_skills"),
        "expected Stage-1 mounted SKILL audit persisted on RequirementDto"
    );
    let case_ids: Vec<String> = req.cases.iter().map(|c| c.id.clone()).collect();

    let plan_detail = engine
        .test_data
        .generate_plan_for_requirement(GenerateTestDataPlanRequest {
            requirement_id: req.id.clone(),
            name: Some("成长页测试环境造数账本".to_string()),
            environment: "test".to_string(),
            account_source_doc_url: None,
            default_password: None,
            test_case_ids: case_ids.clone(),
            agent_id: None,
            extra_instructions: None,
        })
        .await
        .unwrap();
    assert!(!plan_detail.items.is_empty());
    assert_eq!(plan_detail.mounted_mcp_tools_count, 1);

    let seeded_item = engine
        .test_data
        .upsert_item(
            &plan_detail.plan.id,
            UpsertTestDataItemRequest {
                id: None,
                seq_order: 9,
                title: "备授课创建数学课时并完成梯度作答".to_string(),
                system_name: "备授课系统".to_string(),
                execution_mode: "web_ui".to_string(),
                target_url: "https://xy-test.yangcong345.com".to_string(),
                target_app_bundle: "com.yangcong345.zhike".to_string(),
                required_account_role: "student_c1_active".to_string(),
                credential_id: Some(cred.id.clone()),
                linked_case_ids: case_ids.clone(),
                spec_md: "创建 1 节课时 + 1 份练习".to_string(),
                expected_artifact: "课时 ID 与练习 ID".to_string(),
                status: "ready".to_string(),
                actual_result_md: "已创建课时 LS-20261229-01 与练习 EX-20261229-02，学生 18720261102 完成率 80%".to_string(),
            },
        )
        .await
        .unwrap();
    assert_eq!(seeded_item.status, "ready");
    assert_eq!(seeded_item.execution_mode, "web_ui");
    assert_eq!(seeded_item.target_url, "https://xy-test.yangcong345.com");
    assert_eq!(seeded_item.target_app_bundle, "com.yangcong345.zhike");

    // 验证非阻塞异步启动与随时中止接口（供桌面客户端调用）
    let pending_item = engine
        .test_data
        .upsert_item(
            &plan_detail.plan.id,
            UpsertTestDataItemRequest {
                id: None,
                seq_order: 10,
                title: "异步造数取消验证项".to_string(),
                system_name: "备授课系统".to_string(),
                execution_mode: "web_ui".to_string(),
                target_url: "https://school-test.yangcongxueyuan.com/".to_string(),
                target_app_bundle: String::new(),
                required_account_role: "teacher_math".to_string(),
                credential_id: None,
                linked_case_ids: Vec::new(),
                spec_md: "验证 start_execute_plan 与 cancel_plan".to_string(),
                expected_artifact: "测试".to_string(),
                status: "pending".to_string(),
                actual_result_md: String::new(),
            },
        )
        .await
        .unwrap();
    let started = engine
        .test_data
        .start_execute_plan(local_engine::test_data::ExecuteTestDataPlanRequest {
            plan_id: plan_detail.plan.id.clone(),
            item_ids: vec![pending_item.id.clone()],
            web_target_url: Some("https://school-test.yangcongxueyuan.com/".to_string()),
            web_headless: Some(true),
            device_ref: None,
            target_app_bundle: None,
            agent_id: None,
            auto_sync_feishu: false,
            feishu_bot_id: None,
        })
        .await
        .unwrap();
    assert_eq!(started.plan.status, "running");
    let _ = engine.test_data.cancel_plan(&plan_detail.plan.id).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let after_cancel = engine.test_data.get_plan_detail(&plan_detail.plan.id).await.unwrap();
    assert_ne!(after_cancel.plan.status, "running");

    let updated_plan = engine
        .test_data
        .update_plan_account_bindings(
            &plan_detail.plan.id,
            vec![TestAccountBindingDto {
                role_key: "student_c1_active".to_string(),
                role_label: "一班主测学生".to_string(),
                environment: "test".to_string(),
                credential_id: Some(cred.id.clone()),
                username_display: "18720261102".to_string(),
                class_or_scope: "测试班级1-86210".to_string(),
                source: "vault".to_string(),
                status: "ready".to_string(),
                notes: String::new(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(updated_plan.plan.account_bindings.len(), 1);

    // 4. 阶段三执行上下文注入校验：包含实造实体与加密占位符，绝不泄露明文密码
    let stage3_ctx = engine
        .test_data
        .build_execution_context_for_cases(
            Some(&plan_detail.plan.id),
            Some(&req.id),
            case_ids.first().map(String::as_str),
        )
        .await
        .expect("expected stage 3 execution context");
    assert!(stage3_ctx.contains("LS-20261229-01"));
    assert!(stage3_ctx.contains(&format!("{{{{CRED:{}:username}}}}", cred.id)));
    assert!(stage3_ctx.contains(&format!("{{{{CRED:{}:password}}}}", cred.id)));
    assert!(
        !stage3_ctx.contains(secret_pwd),
        "plaintext password MUST NEVER appear in stage 3 test context"
    );

    // 5. Web Playwright 通道关联 data_plan_id 校验：记录白盒账本上下文步骤且零明文密码泄露
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = "<!doctype html><html><head><title>DataPrep Web</title></head><body><h1>Lesson LS-20261229-01 Ready</h1></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    let web_run = engine
        .test_runs
        .execute_web_test(local_engine::test_runs::ExecuteWebTestRequest {
            name: Some("Web 通道关联造数账本验收".to_string()),
            requirement_id: Some(req.id.clone()),
            test_case_ids: vec![],
            target_url: Some(format!("http://{addr}/")),
            assertion: Some("visible_text:Lesson LS-20261229-01 Ready".to_string()),
            agent_id: Some("agt_builtin_test".to_string()),
            data_plan_id: Some(plan_detail.plan.id.clone()),
        })
        .await
        .unwrap();
    srv.abort();
    assert_eq!(web_run.run.status, "passed");
    let ctx_step = web_run
        .steps
        .iter()
        .find(|s| s.title.contains("造数账本上下文"))
        .expect("expected white-box data_plan_id context step on Web Playwright run");
    assert!(ctx_step.detail.contains("LS-20261229-01"));
    assert!(!ctx_step.detail.contains(secret_pwd));
}

#[tokio::test]
async fn queue_resplit_job_runs_asynchronously_with_realtime_progress_and_events() {
    use local_engine::requirements::{ResplitRequirementRequest, SplitRequirementRequest};
    use local_engine::EngineEvent;

    let engine = setup_test_engine().await;
    let mut rx = engine.subscribe_events();

    let created = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "异步重新拆分进度验收需求".to_string(),
                content_md: "# MODULE-1 核心模块\n- AC-01 验证异步重新拆分进度条正常推进\n- AC-02 验证拆分完成后版本号自动递增\n".to_string(),
                source_type: "manual".to_string(),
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
        .unwrap();
    assert_eq!(created.source_revision, "rev-1");

    // 1. 异步提交重新拆分任务，应立即返回 queued/running 任务记录与初始进度
    let queued = engine
        .requirements
        .queue_resplit_job(ResplitRequirementRequest {
            requirement_id: created.id.clone(),
            agent_id: Some("agt_builtin_prd".to_string()),
            platforms: vec!["android".to_string(), "harmony".to_string()],
            publish_feishu_mindmap: false,
            feishu_bot_id: None,
        })
        .await
        .unwrap();
    assert_eq!(queued.source_type, "resplit");
    assert_eq!(queued.requirement_id.as_deref(), Some(created.id.as_str()));
    assert_eq!(queued.revision, "rev-2");
    assert!(queued.progress_percent >= 2);
    assert!(!queued.progress_message.trim().is_empty());

    // 2. 等待后台异步任务完成并检查进度字段与落库结果
    let mut finished_job = None;
    for _ in 0..80 {
        let jobs = engine.requirements.list_import_jobs().await.unwrap();
        if let Some(j) = jobs.into_iter().find(|j| j.id == queued.id) {
            if j.state == "succeeded" || j.state == "failed" {
                finished_job = Some(j);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let finished = finished_job.expect("expected async resplit job to complete");
    assert_eq!(finished.state, "succeeded", "err: {:?}", finished.error_message);
    assert_eq!(finished.stage, "done");
    assert_eq!(finished.progress_percent, 100);
    assert!(finished.progress_current > 0);
    assert_eq!(finished.progress_current, finished.progress_total);
    assert!(finished.progress_message.contains("rev-2"));

    let updated = engine.requirements.get_requirement(&created.id).await.unwrap();
    assert_eq!(updated.source_revision, "rev-2");
    assert!(updated.cases.iter().any(|c| c.platform == "harmony"));
    assert!(updated.cases.iter().any(|c| c.platform == "android"));

    // 3. 确认已广播细粒度进度事件 requirement_jobs 与最终刷新事件 requirements
    let mut saw_jobs_event = false;
    let mut saw_req_event = false;
    while let Ok(evt) = rx.try_recv() {
        if let EngineEvent::DataChanged { domain } = evt {
            if domain == "requirement_jobs" {
                saw_jobs_event = true;
            } else if domain == "requirements" {
                saw_req_event = true;
            }
        }
    }
    assert!(saw_jobs_event, "expected requirement_jobs progress events");
    assert!(saw_req_event, "expected requirements completion event");
}

#[tokio::test]
async fn decision_model_auto_classification_and_system1_system2_isolation() {
    use local_engine::models::{classify_discovered_model, UpsertLlmModelRequest};

    let engine = setup_test_engine().await;

    // 1. 远端模型自动发现识别 Jev / systemone 为 decision 能力
    let classified = classify_discovered_model(
        "jev-1.16.0".to_string(),
        Some("task plugin".to_string()),
        vec!["openai".to_string(), "systemone".to_string()],
        false,
    );
    assert_eq!(classified.capabilities, vec!["decision".to_string()]);
    assert!(classified.capability_reason.contains("决策"));

    // 2. 同时配置一个常规大模型（System 2）和一个决策模型（System 1）
    let chat_m = engine
        .models
        .create_model(UpsertLlmModelRequest {
            name: "DeepSeek V4.1 Flash".to_string(),
            provider: "openai_compatible".to_string(),
            base_url: "https://mock.local/v1".to_string(),
            model_name: "deepseek-v4.1-flash".to_string(),
            api_key: Some("sk-chat".to_string()),
            supports_vision: true,
            capabilities: vec!["chat".to_string(), "vision".to_string()],
            embedding_dimensions: None,
            embedding_space_key: None,
            is_default: false,
            enabled: true,
        })
        .await
        .unwrap();

    // 即使把 Jev 设为 is_default=true，System 2 resolve_model 也绝不能误选纯决策模型
    let jev_m = engine
        .models
        .create_model(UpsertLlmModelRequest {
            name: "Jev 1.16.0".to_string(),
            provider: "openai_compatible".to_string(),
            base_url: "https://mock.local".to_string(),
            model_name: "jev-1.16.0".to_string(),
            api_key: Some("sk-jev".to_string()),
            supports_vision: false,
            capabilities: vec!["decision".to_string()],
            embedding_dimensions: None,
            embedding_space_key: None,
            is_default: true,
            enabled: true,
        })
        .await
        .unwrap();
    assert_eq!(jev_m.capabilities, vec!["decision".to_string()]);

    let sys2 = engine
        .models
        .resolve_model(None)
        .await
        .unwrap()
        .expect("System 2 chat model resolved");
    assert_eq!(sys2.id, chat_m.id);

    let sys1 = engine
        .models
        .resolve_decision_model()
        .await
        .unwrap()
        .expect("System 1 decision model resolved");
    assert_eq!(sys1.id, jev_m.id);
    assert_eq!(sys1.model_name, "jev-1.16.0");
}

#[tokio::test]
async fn failed_import_job_supports_edit_retry_and_delete_and_plan_emits_progress() {
    use local_engine::requirements::{QueueImportJobRequest, SplitRequirementRequest};
    use local_engine::test_data::GenerateTestDataPlanRequest;
    use local_engine::EngineEvent;

    let engine = setup_test_engine().await;

    // 1. 提交离线必定失败的飞书导入任务，等待进入 failed
    let job = engine
        .requirements
        .queue_import_job(QueueImportJobRequest {
            doc_url_or_token: "https://feishu.cn/docx/doxcnInitialBad".to_string(),
            revision: "rev-1".to_string(),
            default_platform: "web".to_string(),
            platforms: vec!["web".to_string()],
            default_target_url: "https://old.example.com".to_string(),
            feishu_bot_id: None,
            agent_id: None,
            publish_feishu_mindmap: false,
        })
        .await
        .unwrap();
    assert_eq!(job.default_target_url, "https://old.example.com");

    for _ in 0..30 {
        let jobs = engine.requirements.list_import_jobs().await.unwrap();
        if jobs.iter().any(|j| j.id == job.id && j.state == "failed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 2. 编辑参数后原地二次重试（复用同一 job.id，不重复生成记录）
    let retried = engine
        .requirements
        .retry_import_job(
            &job.id,
            QueueImportJobRequest {
                doc_url_or_token: "https://feishu.cn/docx/doxcnEditedRetry".to_string(),
                revision: "rev-2".to_string(),
                default_platform: "android".to_string(),
                platforms: vec!["web".to_string(), "android".to_string()],
                default_target_url: "https://edited.example.com".to_string(),
                feishu_bot_id: None,
                agent_id: None,
                publish_feishu_mindmap: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(retried.id, job.id);
    assert_eq!(retried.source_ref, "https://feishu.cn/docx/doxcnEditedRetry");
    assert_eq!(retried.revision, "rev-2");
    assert_eq!(retried.default_target_url, "https://edited.example.com");
    assert_eq!(retried.platforms, vec!["web".to_string(), "android".to_string()]);

    for _ in 0..30 {
        let jobs = engine.requirements.list_import_jobs().await.unwrap();
        if jobs.iter().any(|j| j.id == job.id && j.state == "failed") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // 3. 删除失败任务
    let jobs_before_del = engine.requirements.list_import_jobs().await.unwrap();
    assert_eq!(jobs_before_del.len(), 1);
    engine.requirements.delete_import_job(&job.id).await.unwrap();
    let jobs_after_del = engine.requirements.list_import_jobs().await.unwrap();
    assert!(jobs_after_del.is_empty());

    // 4. AI 造数规划实时推送进度事件（至少包含 loading_context -> saving -> done=100%）
    let req = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "造数进度推送验收需求".to_string(),
                content_md: "## 备授课\n- 老师创建练习任务并布置到班级".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string()],
                default_target_url: "https://school-test.example.com".to_string(),
                agent_id: None,
            },
            None,
            None,
        )
        .await
        .unwrap();

    let mut rx = engine.subscribe_events();
    let detail = engine
        .test_data
        .generate_plan_for_requirement(GenerateTestDataPlanRequest {
            requirement_id: req.id.clone(),
            name: Some("进度验证计划".to_string()),
            environment: "test".to_string(),
            account_source_doc_url: None,
            default_password: None,
            test_case_ids: vec![],
            agent_id: None,
            extra_instructions: None,
        })
        .await
        .unwrap();
    assert!(!detail.items.is_empty());

    let mut stages = Vec::new();
    let mut saw_done_100 = false;
    while let Ok(evt) = rx.try_recv() {
        if let EngineEvent::TestDataPlanProgress {
            requirement_id,
            stage,
            percent,
            ..
        } = evt
        {
            if requirement_id == req.id {
                stages.push((stage.clone(), percent));
                if stage == "done" && percent == 100 {
                    saw_done_100 = true;
                }
            }
        }
    }
    assert!(
        stages.len() >= 3,
        "expected multiple real-time progress events, got: {stages:?}"
    );
    assert!(saw_done_100, "expected final done=100% progress event, got: {stages:?}");
}

#[tokio::test]
async fn bound_feishu_bot_sends_proactive_notifications_on_task_success_and_failure() {
    use local_engine::feishu_bots::UpsertFeishuBotRequest;
    use local_engine::requirements::{QueueImportJobRequest, SplitRequirementRequest};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    let engine = setup_test_engine().await;
    let sent_messages: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_clone = Arc::clone(&sent_messages);

    // 本地 Mock 飞书 OpenAPI 服务：承接 tenant_access_token 与 im/v1/messages 主动推送请求
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_server = tokio::spawn(async move {
        for _ in 0..24 {
            let Ok(Ok((mut sock, _))) =
                tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept()).await
            else {
                break;
            };
            let sent_inner = Arc::clone(&sent_clone);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req_str.lines().next().unwrap_or("");
                let body_part = req_str.split("\r\n\r\n").nth(1).unwrap_or("").to_string();

                let resp_json = if first_line.contains("/open-apis/auth/v3/tenant_access_token/internal") {
                    r#"{"code":0,"msg":"ok","tenant_access_token":"t-mock-token-123","expire":7200}"#
                } else if first_line.contains("/open-apis/im/v1/messages") {
                    sent_inner
                        .lock()
                        .await
                        .push((first_line.to_string(), body_part));
                    r#"{"code":0,"msg":"ok","data":{"message_id":"om_mock_001"}}"#
                } else {
                    r#"{"code":99991672,"msg":"mock doc forbidden"}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_json.len(),
                    resp_json
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    // 1. 创建绑定到 Mock 飞书网关的机器人（关闭长连接避免连真实 WS），并配置通知接收人
    let bot = engine
        .feishu_bots
        .create_bot(UpsertFeishuBotRequest {
            name: "PRD 通知测试机器人".to_string(),
            description: "用于验收主动通知".to_string(),
            app_id: "cli_mock_notify_001".to_string(),
            app_secret: Some("sec_mock_notify_001".to_string()),
            api_base: format!("http://{addr}"),
            notify_receive_id: Some("ou_tester_notify_001".to_string()),
            notify_receive_id_type: None, // 自动按 ou_ 推断为 open_id
            enabled: false,
        })
        .await
        .unwrap();
    assert_eq!(bot.notify_receive_id.as_deref(), Some("ou_tester_notify_001"));
    assert_eq!(bot.notify_receive_id_type, "open_id");

    // 启用数据库标志以便允许主动通知（不启动真实 WS 循环）
    sqlx::query("UPDATE feishu_bots SET enabled = 1 WHERE id = ?")
        .bind(&bot.id)
        .execute(&engine.pool)
        .await
        .unwrap();

    // 将机器人绑定到内置「需求拆分助手」Agent
    let agents = engine.agents.list_agents().await.unwrap();
    let prd_agent = agents
        .iter()
        .find(|a| a.category == "prd")
        .expect("builtin prd agent");
    engine
        .feishu_bots
        .bind_bot_to_agent(&bot.id, Some(&prd_agent.id))
        .await
        .unwrap();

    // 2. 手动触发一次「发送测试通知」
    let test_msg = engine
        .feishu_bots
        .send_test_notification(&bot.id)
        .await
        .unwrap();
    assert!(test_msg.contains("ou_tester_notify_001"));

    // 3. 触发一次需求拆分成功 -> 应自动发送「任务已完成」通知
    let _saved = engine
        .requirements
        .split_and_save_requirement(
            SplitRequirementRequest {
                title: "飞书主动通知验收需求".to_string(),
                content_md: "## 核心模块\n- 用户下单支付后展示订单详情".to_string(),
                source_type: "manual".to_string(),
                source_uri: None,
                default_platform: "web".to_string(),
                platforms: vec!["web".to_string()],
                default_target_url: "https://example.com".to_string(),
                agent_id: Some(prd_agent.id.clone()),
            },
            None,
            None,
        )
        .await
        .unwrap();

    // 4. 触发一次飞书导入任务失败 -> 应自动发送「任务执行失败」通知
    let _failed_job = engine
        .requirements
        .queue_import_job(QueueImportJobRequest {
            doc_url_or_token: "https://feishu.cn/docx/doxcnMockDenied".to_string(),
            revision: "rev-1".to_string(),
            default_platform: "web".to_string(),
            platforms: vec!["web".to_string()],
            default_target_url: String::new(),
            feishu_bot_id: Some(bot.id.clone()),
            agent_id: Some(prd_agent.id.clone()),
            publish_feishu_mindmap: false,
        })
        .await
        .unwrap();

    // 等待异步通知送达 Mock 服务
    for _ in 0..40 {
        if sent_messages.lock().await.len() >= 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }

    let captured = sent_messages.lock().await.clone();
    mock_server.abort();

    assert!(
        captured.len() >= 3,
        "expected >=3 proactive Feishu messages (test + success + failure), got {}: {captured:?}",
        captured.len()
    );
    assert!(captured
        .iter()
        .all(|(req_line, _)| req_line.contains("receive_id_type=open_id")));
    assert!(captured
        .iter()
        .any(|(_, body)| body.contains("通知测试") && body.contains("ou_tester_notify_001")));
    assert!(captured
        .iter()
        .any(|(_, body)| body.contains("任务已完成") && body.contains("飞书主动通知验收需求")));
    assert!(captured
        .iter()
        .any(|(_, body)| body.contains("任务执行失败") && body.contains("doxcnMockDenied")));
}
