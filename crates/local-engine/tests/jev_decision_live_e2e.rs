use std::path::PathBuf;
use std::sync::Arc;

use edge_runtime::EdgeRuntime;
use local_engine::models::DiscoverRemoteModelsRequest;
use local_engine::LocalEngine;
use serde_json::json;
use shared_protocol::WorkbenchStoragePaths;

fn resolve_real_key_fallback_dir() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME env");
    PathBuf::from(home).join("Library/Application Support/com.aiworkbench.desktop")
}

#[tokio::test]
#[ignore = "live probe of Jev 1.16.0 gateway endpoints on ops-ai-gateway.yc345.tv"]
async fn probe_jev_gateway_protocol() {
    local_engine::init_tls_crypto_provider();
    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real engine");

    let jev = engine
        .models
        .resolve_model(Some("mdl_env_default"))
        .await
        .expect("resolve jev")
        .expect("jev model exists");
    println!(
        "Resolved Jev model: id={} name={} provider={} base_url={} model_name={} has_key={}",
        jev.id,
        jev.name,
        jev.provider,
        jev.base_url,
        jev.model_name,
        jev.api_key.is_some()
    );

    // 1. Check /v1/models metadata for jev
    if let Ok(disc) = engine
        .models
        .discover_remote_models(DiscoverRemoteModelsRequest {
            provider: jev.provider.clone(),
            base_url: jev.base_url.clone(),
            api_key: None,
            saved_model_id: Some(jev.id.clone()),
        })
        .await
    {
        for item in disc.items {
            if item.upstream_model_id.to_ascii_lowercase().contains("jev") {
                println!(
                    "  discovered jev item: id={} owned_by={:?} endpoints={:?}",
                    item.upstream_model_id, item.owned_by, item.supported_endpoint_types
                );
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .unwrap();
    let base = jev.base_url.trim_end_matches('/');
    let key = jev.api_key.as_deref().unwrap_or("");

    let systemone_payload = json!({
        "model": jev.model_name,
        "state": {
            "screen_summary": "洋葱智课登录页，账号框已填入18720261101，密码框已填8位掩码点，黄色登录按钮可用，无弹窗遮挡。",
            "goal": "点击登录按钮进入首页"
        },
        "questions": {
            "has_popup": {
                "type": "noul",
                "instructions": "当前画面是否存在阻断操作的弹窗或广告？"
            },
            "next_target": {
                "type": "choice",
                "instructions": "选择最应该点击的控件",
                "criteria": {
                    "e1": "账号输入框",
                    "e2": "密码输入框",
                    "e3": "登录按钮"
                }
            },
            "readiness": {
                "type": "score",
                "instructions": "评估当前页面是否已就绪执行登录",
                "criteria": ["未就绪", "部分就绪", "完全就绪"]
            }
        }
    });

    for path in ["/v1/systemone", "/systemone", "/v1/decisions", "/api/v1/systemone"] {
        let url = format!("{base}{path}");
        let t0 = std::time::Instant::now();
        match client
            .post(&url)
            .bearer_auth(key)
            .json(&systemone_payload)
            .send()
            .await
        {
            Ok(resp) => {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                println!(
                    "\n[POST {path}] HTTP {} ({}ms):\n{}",
                    st.as_u16(),
                    t0.elapsed().as_millis(),
                    txt.chars().take(1200).collect::<String>()
                );
            }
            Err(e) => println!("\n[POST {path}] ERROR: {e}"),
        }
    }

    // Also test multimodal image on /v1/systemone if available
    let tiny_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let img_payload = json!({
        "model": jev.model_name,
        "state": {
            "text": "红色像素测试图",
            "screenshot": format!("data:image/png;base64,{tiny_png_b64}")
        },
        "questions": {
            "is_image_readable": {
                "type": "noul",
                "instructions": "输入状态中是否包含图片或文本信息？"
            }
        }
    });
    let t0 = std::time::Instant::now();
    if let Ok(resp) = client
        .post(format!("{base}/v1/systemone"))
        .bearer_auth(key)
        .header("TypeSafe-Danger-Zone-Images", "true")
        .json(&img_payload)
        .send()
        .await
    {
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        println!(
            "\n[POST /v1/systemone + image header] HTTP {} ({}ms):\n{}",
            st.as_u16(),
            t0.elapsed().as_millis(),
            txt.chars().take(800).collect::<String>()
        );
    }

    // Also test real OPPO Growth Page JPEG screenshot on /v1/systemone
    let shot_path = PathBuf::from(std::env::var("HOME").unwrap())
        .join("ai-workbench/artifacts/run_01MB2HR9EAX4F9M4PFXVS30PTK_step_15.jpg");
    if let Ok(bytes) = std::fs::read(&shot_path) {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let real_img_payload = json!({
            "model": jev.model_name,
            "state": {
                "screenshot": "screen_img_1"
            },
            "assets": {
                "screen_img_1": {
                    "type": "image",
                    "format": "jpg",
                    "data_base64": b64
                }
            },
            "questions": {
                "is_empty_state": {
                    "type": "noul",
                    "instructions": "Look at `screenshot`. Is the page currently showing an empty state ('啥？一点没学啊？') with no learning data?"
                },
                "is_login_page": {
                    "type": "noul",
                    "instructions": "Look at `screenshot`. Is this a login page with username/password inputs?"
                },
                "active_tab": {
                    "type": "choice",
                    "instructions": "Look at the top navigation tabs in `screenshot`. Which tab is currently selected?",
                    "criteria": {
                        "home": "首页",
                        "study": "学习",
                        "growth": "成长"
                    }
                }
            }
        });
        let t0 = std::time::Instant::now();
        if let Ok(resp) = client
            .post(format!("{base}/v1/systemone"))
            .bearer_auth(key)
            .header("TypeSafe-Danger-Zone-Images", "true")
            .json(&real_img_payload)
            .send()
            .await
        {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            println!(
                "\n[POST /v1/systemone REAL OPPO SCREENSHOT ({} bytes)] HTTP {} ({}ms):\n{}",
                bytes.len(),
                st.as_u16(),
                t0.elapsed().as_millis(),
                txt.chars().take(1200).collect::<String>()
            );
        }
    }

    // Also probe /v1/chat/completions to see how gateway routes jev there
    let chat_payload = json!({
        "model": jev.model_name,
        "messages": [
            {"role": "user", "content": "Respond with OK if reachable."}
        ],
        "max_tokens": 32
    });
    let t0 = std::time::Instant::now();
    if let Ok(resp) = client
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(key)
        .json(&chat_payload)
        .send()
        .await
    {
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        println!(
            "\n[POST /v1/chat/completions] HTTP {} ({}ms):\n{}",
            st.as_u16(),
            t0.elapsed().as_millis(),
            txt.chars().take(800).collect::<String>()
        );
    }
}

#[tokio::test]
#[ignore = "live end-to-end verification of Jev 1.16.0 probe, benchmark, MCP routing, PRD screening, and 170-case batch execution on real OPPO PBEM00"]
async fn live_jev_probe_benchmark_and_170_case_batch_e2e() {
    use local_engine::agent_runtime::resolve_agent_capabilities;
    use local_engine::test_runs::ExecuteBatchTestRequest;
    use shared_protocol::DeviceReadiness;
    use std::time::Duration;

    local_engine::init_tls_crypto_provider();
    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    // 1. 验证 Jev 1.16.0 已被自动升级为 decision 能力，连通探测 + 3 题基准评测全部真实通过
    let jev_dto = engine
        .models
        .get_model("mdl_env_default")
        .await
        .expect("jev model exists");
    println!(
        "\n[1/5 模型能力] {} ({}) caps={:?}",
        jev_dto.name, jev_dto.model_name, jev_dto.capabilities
    );
    assert!(
        jev_dto.capabilities.iter().any(|c| c == "decision"),
        "expected Jev model to have decision capability"
    );

    let probe = engine
        .models
        .probe_model(&jev_dto.id)
        .await
        .expect("probe jev");
    println!("[2/5 连通探测] ok={} latency={}ms detail={}", probe.ok, probe.latency_ms, probe.detail);
    assert!(probe.ok, "Jev probe failed: {}", probe.detail);

    let bench = engine
        .models
        .run_model_benchmark(&jev_dto.id)
        .await
        .expect("benchmark jev");
    println!(
        "[3/5 基准评测] suite={} passed={}/{} avg_latency={}ms",
        bench.suite_version, bench.passed_cases, bench.total_cases, bench.avg_latency_ms
    );
    for c in &bench.cases {
        println!("  - {}: passed={} ({}ms) {:?}", c.case_id, c.passed, c.latency_ms, c.reason_code);
    }
    assert_eq!(bench.passed_cases, bench.total_cases, "all 3 Jev decision benchmark cases must pass");

    // 2. 验证 P1 动态 MCP 工具路由（31 -> <=14）与 P2 PRD 非功能段预过滤
    let test_caps = resolve_agent_capabilities(
        &engine.pool,
        &engine.skills,
        &engine.mcps,
        Some("agt_builtin_test"),
        "test",
        false,
    )
    .await;
    if test_caps.mcp_tools.len() > 14 {
        let routing = engine
            .decision
            .select_relevant_mcp_tools(
                "验证智课学生端成长页学习概览、未完成课堂与历史周数据口径，需查询测试学生课堂与练习任务记录",
                &test_caps.mcp_tools,
                14,
            )
            .await
            .expect("Jev MCP routing returned Some");
        println!(
            "[4/5 MCP 动态路由] {} -> {} tools ({}ms): {:?}",
            routing.total_tools,
            routing.kept_indices.len(),
            routing.latency_ms,
            routing.kept_names
        );
        assert!(routing.kept_indices.len() <= 14 && routing.kept_indices.len() >= 8);
    }
    let meta_sec = engine
        .decision
        .screen_prd_section_testability(
            "智课学生端成长页需求文档",
            "版本变更记录",
            "| 版本号 | 日期 | 变更说明 | 负责人 |\n| v1.0 | 2026-10-01 | 初稿 | 张三 |\n| v1.1 | 2026-10-12 | 补充原型链接 | 李四 |",
        )
        .await
        .expect("PRD screening returned Some");
    println!(
        "[4.5/5 PRD 分段预过滤] kind={}({:.2}) testable_prob={:.2} should_skip={} ({}ms)",
        meta_sec.section_kind,
        meta_sec.section_kind_conf,
        meta_sec.has_testable_rules_prob,
        meta_sec.should_skip_section(),
        meta_sec.latency_ms
    );

    // 3. 针对「智课学生端成长页需求文档」全部 170 条测试用例发起真实批量执行，
    // 实测前 3 条连续真机执行（验证 Jev 多模态快判、前台应用复用、MCP 路由、失败秒级归因与批量防休眠）后安全中止剩余队列。
    let req_id = "req_01MB0CFWBT1XS7D0S7D2BPAEYG";
    let all_cases: Vec<_> = engine
        .requirements
        .list_test_cases(Some(req_id))
        .await
        .expect("list 170 cases")
        .into_iter()
        .filter(|c| !c.archived)
        .collect();
    println!("\n[5/5 170 条批量真实触发] 需求 {} 活跃用例总数 = {}", req_id, all_cases.len());
    assert_eq!(all_cases.len(), 170, "expected 170 active cases");

    let devices = engine.edge.list_local_devices();
    let android_dev = devices
        .iter()
        .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        .expect("expected ready Android OPPO device");
    println!(
        "  目标真机: {} ({}, transport={})",
        android_dev.display_name, android_dev.edge_ref, android_dev.transport_mode
    );

    let batch = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("智课学生端成长页 170 条全量批量验证（Jev System 1 + DeepSeek System 2）".to_string()),
            requirement_id: Some(req_id.to_string()),
            test_case_ids: all_cases.iter().map(|c| c.id.clone()).collect(),
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            goal: String::new(),
            target_url: None,
            target_app_bundle: Some("com.yangcong345.zhike".to_string()),
            data_plan_id: Some("tdp_01MB0PXKAKWZ7SVWQSWC9CRVEG".to_string()),
            agent_id: Some("agt_builtin_test".to_string()),
            mode: "realtime_stream".to_string(),
            max_steps: 14,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
            stop_on_failure: false,
        })
        .await
        .expect("start 170-case batch");
    println!("  已启动 170 条批量任务: batch_id={} total_items={}", batch.id, batch.total_items);
    assert_eq!(batch.total_items, 170);

    // 观察连续 3 条用例在真机上完整跑完（验证多用例串联稳定性、Jev 决策介入、前台复用与零断连）
    let mut cancelled_by_test = false;
    let started = std::time::Instant::now();
    let final_batch = loop {
        tokio::time::sleep(Duration::from_secs(4)).await;
        let b = engine.test_runs.get_batch(&batch.id).await.unwrap();
        println!(
            "  [{:3}s] status={} completed={}/{} (pass={} fail={} skip={}) | {}",
            started.elapsed().as_secs(),
            b.status,
            b.completed_items,
            b.total_items,
            b.passed_items,
            b.failed_items,
            b.skipped_items,
            b.current_item_label
        );
        if b.status != "running" {
            break b;
        }
        if b.completed_items >= 3 && !cancelled_by_test {
            println!("  -> 已完成前 {} 条连续真机用例验证，触发安全中止以检验长批次 cancel_batch 行为...", b.completed_items);
            let ok = engine.test_runs.cancel_batch(&batch.id).await.unwrap();
            assert!(ok, "cancel_batch should succeed");
            cancelled_by_test = true;
        }
        if started.elapsed() > Duration::from_secs(480) {
            let _ = engine.test_runs.cancel_batch(&batch.id).await;
            break engine.test_runs.get_batch(&batch.id).await.unwrap();
        }
    };

    println!(
        "\n=== 170 条批次实测汇总 ===\nbatch_id={} status={} completed={}/{} passed={} failed={} skipped={} runs={}",
        final_batch.id,
        final_batch.status,
        final_batch.completed_items,
        final_batch.total_items,
        final_batch.passed_items,
        final_batch.failed_items,
        final_batch.skipped_items,
        final_batch.run_ids.len()
    );

    let mut jev_screen_steps = 0usize;
    let mut jev_triage_steps = 0usize;
    let mut jev_mcp_route_steps = 0usize;
    let mut reused_foreground_count = 0usize;

    for rid in &final_batch.run_ids {
        let detail = engine.test_runs.get_run_detail(rid).await.unwrap();
        println!(
            "\n--- RUN {} | {} | status={} | steps={} | frames={}/{} ---",
            detail.run.id,
            detail.run.name,
            detail.run.status,
            detail.steps.len(),
            detail.run.stream_frames_observed,
            detail.run.stream_frames_skipped_static
        );
        println!("  verdict: {}", detail.run.verdict.replace('\n', " ").chars().take(260).collect::<String>());
        for st in &detail.steps {
            if st.detail.contains("[Jev 决策") {
                jev_screen_steps += 1;
            }
            if st.action_summary.starts_with("jev_triage(") {
                jev_triage_steps += 1;
            }
            if st.action_summary == "jev_mcp_routing" {
                jev_mcp_route_steps += 1;
            }
            if st.action_summary.starts_with("reuse_foreground(") {
                reused_foreground_count += 1;
            }
            println!(
                "    Step #{}: [{}] {} ({}ms, ui={}, diff={}) | {}",
                st.step_index,
                st.outcome,
                st.title,
                st.duration_ms,
                st.ui_nodes_count,
                st.changed_bits,
                st.detail.chars().take(160).collect::<String>()
            );
        }
    }

    println!(
        "\n=== Jev System 1 实测介入统计 ===\n  jev_screen_steps={}\n  jev_mcp_route_steps={}\n  jev_triage_steps={}\n  reused_foreground_count={}",
        jev_screen_steps, jev_mcp_route_steps, jev_triage_steps, reused_foreground_count
    );
    assert!(jev_screen_steps > 0, "expected Jev System 1 screen decisions during real execution");
}

#[tokio::test]
#[ignore = "live regression verification of all 6 fixes on real 170-case batch against OPPO PBEM00"]
async fn live_170_case_fixes_regression_verify() {
    use local_engine::test_runs::ExecuteBatchTestRequest;
    use shared_protocol::DeviceReadiness;
    use std::time::Duration;

    local_engine::init_tls_crypto_provider();
    let storage = WorkbenchStoragePaths::default_home().expect("default ~/ai-workbench");
    let edge = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(edge_runtime::credentials::OsKeychainStore::new()),
    );
    let engine = LocalEngine::open(storage, &resolve_real_key_fallback_dir(), edge)
        .await
        .expect("open real ~/ai-workbench engine");

    // 确认启动自愈已清理历史残留 running 记录
    let stale_running_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM test_runs WHERE status = 'running'")
            .fetch_one(&engine.pool)
            .await
            .unwrap();
    println!("[0/3 启动孤立单测自愈检查] stale_running_before={stale_running_before}");
    assert_eq!(stale_running_before, 0, "startup reconciliation should clear orphan running runs");

    let req_id = "req_01MB0CFWBT1XS7D0S7D2BPAEYG";
    let all_cases: Vec<_> = engine
        .requirements
        .list_test_cases(Some(req_id))
        .await
        .expect("list 170 cases")
        .into_iter()
        .filter(|c| !c.archived)
        .collect();
    assert_eq!(all_cases.len(), 170);

    let devices = engine.edge.list_local_devices();
    let android_dev = devices
        .iter()
        .find(|d| d.platform == "android" && d.readiness == DeviceReadiness::Ready)
        .expect("expected ready Android OPPO device");

    let batch = engine
        .test_runs
        .start_batch_tests(ExecuteBatchTestRequest {
            name: Some("智课成长页 170 条修复复验（ffmpeg首帧+自适应WebView+步骤号+防漏取消）".to_string()),
            requirement_id: Some(req_id.to_string()),
            test_case_ids: all_cases.iter().map(|c| c.id.clone()).collect(),
            platforms: vec!["android".to_string()],
            device_refs: vec![android_dev.edge_ref.clone()],
            goal: String::new(),
            target_url: None,
            target_app_bundle: Some("com.yangcong345.zhike".to_string()),
            data_plan_id: Some("tdp_01MB0PXKAKWZ7SVWQSWC9CRVEG".to_string()),
            agent_id: Some("agt_builtin_test".to_string()),
            mode: "realtime_stream".to_string(),
            max_steps: 10,
            stream_fps: 3,
            dhash_threshold: 4,
            hybrid_ui_tree: Some(true),
            stop_on_failure: false,
        })
        .await
        .expect("start 170-case verification batch");
    println!("[1/3 启动 170 条复验批次] batch_id={} total_items={}", batch.id, batch.total_items);

    let mut cancelled = false;
    let started = std::time::Instant::now();
    let final_batch = loop {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let b = engine.test_runs.get_batch(&batch.id).await.unwrap();
        println!(
            "  [{:3}s] status={} completed={}/{} (pass={} fail={} skip={}) | {}",
            started.elapsed().as_secs(),
            b.status,
            b.completed_items,
            b.total_items,
            b.passed_items,
            b.failed_items,
            b.skipped_items,
            b.current_item_label
        );
        if b.status != "running" {
            break b;
        }
        if b.completed_items >= 2 && !cancelled {
            println!("  -> 前 2 条连续用例已完成，触发 cancel_batch 检验防竞态取消...");
            let ok = engine.test_runs.cancel_batch(&batch.id).await.unwrap();
            assert!(ok);
            cancelled = true;
        }
        if started.elapsed() > Duration::from_secs(300) {
            let _ = engine.test_runs.cancel_batch(&batch.id).await;
            break engine.test_runs.get_batch(&batch.id).await.unwrap();
        }
    };
    // 稍等 1.5s 确认后台 lane 彻底收尾且无孤立 running 子单测
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let running_after_cancel: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM test_runs WHERE batch_id = ? AND status = 'running'",
    )
    .bind(&batch.id)
    .fetch_one(&engine.pool)
    .await
    .unwrap();
    println!(
        "\n[2/3 取消收尾检查] batch_status={} completed={}/{} running_child_runs={}",
        final_batch.status, final_batch.completed_items, final_batch.total_items, running_after_cancel
    );
    assert_eq!(running_after_cancel, 0, "cancel_batch must leave zero orphan running child runs");

    let mut step2_latencies: Vec<i32> = Vec::new();
    let mut skipped_ui_steps = 0usize;
    let mut jev_steps = 0usize;
    let mut step_index_gaps = 0usize;

    for rid in &final_batch.run_ids {
        let detail = engine.test_runs.get_run_detail(rid).await.unwrap();
        if detail.run.status == "cancelled" {
            continue;
        }
        println!(
            "\n--- RUN {} | {} | status={} | steps={} | frames={}/{} ---",
            detail.run.id,
            detail.run.name,
            detail.run.status,
            detail.steps.len(),
            detail.run.stream_frames_observed,
            detail.run.stream_frames_skipped_static
        );
        let mut prev_idx = 0;
        for st in &detail.steps {
            if st.step_index != prev_idx + 1 {
                step_index_gaps += 1;
                println!("  !! STEP INDEX GAP: prev={} cur={}", prev_idx, st.step_index);
            }
            prev_idx = st.step_index;
            if st.step_index == 2 {
                step2_latencies.push(st.duration_ms);
            }
            if st.title.starts_with("第 ") && st.ui_nodes_count == 0 {
                skipped_ui_steps += 1;
            }
            if st.detail.contains("[Jev 决策") {
                jev_steps += 1;
            }
            println!(
                "    Step #{}: [{}] {} ({}ms, ui={}, diff={}) | {}",
                st.step_index,
                st.outcome,
                st.title,
                st.duration_ms,
                st.ui_nodes_count,
                st.changed_bits,
                st.detail.chars().take(150).collect::<String>()
            );
        }
    }

    println!(
        "\n[3/3 修复复验汇总] step2_latencies={:?}ms, step_index_gaps={}, adaptive_webview_ui_skips={}, jev_steps={}",
        step2_latencies, step_index_gaps, skipped_ui_steps, jev_steps
    );
    assert_eq!(step_index_gaps, 0, "all step_index values must be strictly contiguous 1..=N");
    assert!(jev_steps > 0, "Jev System 1 screen decisions must be active");
    assert!(
        step2_latencies.iter().all(|&ms| ms < 9500),
        "Step #2 should no longer suffer 15s ffmpeg nobuffer timeout: {:?}",
        step2_latencies
    );
}
