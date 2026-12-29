use std::process::Command;
use std::sync::Arc;

use edge_runtime::credentials::InMemoryCredentialStore;
use edge_runtime::host_pc_driver::probe_host_pc;
use edge_runtime::mobile_driver::{HardwareDeviceExecutor, PhysicalTarget};
use edge_runtime::executor::EdgeDeviceExecutor;
use edge_runtime::EdgeRuntime;
use shared_protocol::{DevicePrivacyHygienePolicy, EdgeToCloudPacket, ViewportControlAction};

#[test]
fn real_host_local_edge_control_panel_e2e_verification() {
    let test_root =
        std::env::temp_dir().join(format!("aiw_host_e2e_root_{}", ulid::Ulid::generate()));
    let storage = shared_protocol::WorkbenchStoragePaths::from_root(test_root.clone())
        .expect("create isolated test workbench storage");
    let rt = EdgeRuntime::new_with_storage_and_store(
        storage.clone(),
        Arc::new(InMemoryCredentialStore::default()),
    );

    // 1. 实测防休眠锁（macOS 真实拉起并回收 /usr/bin/caffeinate -i -w <pid> 子进程）
    assert!(!rt.get_runtime_status().prevent_sleep);
    assert!(rt.set_sleep_inhibitor(true));
    assert!(rt.get_runtime_status().prevent_sleep);
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        let pgrep = Command::new("/usr/bin/pgrep")
            .args(["-f", &format!("caffeinate -i -w {pid}")])
            .output()
            .expect("pgrep available on macOS");
        let matched = String::from_utf8_lossy(&pgrep.stdout).trim().to_string();
        assert!(
            pgrep.status.success() && !matched.is_empty(),
            "expected live macOS caffeinate child process for pid {pid}"
        );
        println!("[Host Control 1/5] LIVE macOS caffeinate process verified: pids={matched}");
    }
    assert!(!rt.set_sleep_inhibitor(false));
    assert!(!rt.get_runtime_status().prevent_sleep);
    #[cfg(target_os = "macos")]
    {
        let pid = std::process::id().to_string();
        let pgrep_after = Command::new("/usr/bin/pgrep")
            .args(["-f", &format!("caffeinate -i -w {pid}")])
            .output()
            .expect("pgrep available on macOS");
        assert!(
            !pgrep_after.status.success(),
            "caffeinate child process must exit cleanly after disabling sleep inhibitor"
        );
        println!("[Host Control 1/5] macOS caffeinate terminated cleanly (0 leaked processes)");
    }

    // 2. 实测本地代码目录授权（仅允许 ~/ai-workbench/workspace 下目录：放行合法 Git 仓库，拦截外部路径与非法模式）
    let outside_dir =
        std::env::temp_dir().join(format!("wb-outside-ws-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&outside_dir).expect("create outside dir");
    assert!(
        rt.authorize_code_dir(&outside_dir, "read_only").is_err(),
        "directory outside ~/ai-workbench/workspace must be rejected"
    );
    let _ = std::fs::remove_dir_all(&outside_dir);

    let tmp_repo = storage
        .workspace_dir()
        .join(format!("wb-host-ws-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&tmp_repo).expect("create tmp repo");
    assert!(Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&tmp_repo)
        .status()
        .expect("git init")
        .success());
    std::fs::write(tmp_repo.join(".aiignore"), ".env\n*.pem\n# comment\n").expect("write aiignore");

    let ws_git = rt
        .authorize_code_dir(&tmp_repo, "git_worktree")
        .expect("git_worktree authorization should succeed on real git repo inside workspace");
    assert_eq!(ws_git.isolation_mode, "git_worktree");
    assert_eq!(ws_git.git_branch.as_deref(), Some("main"));
    assert_eq!(ws_git.aiignore_count, 2);
    println!(
        "[Host Control 2/5] Authorized real git_worktree workspace: path={}, branch={:?}, aiignore={}",
        ws_git.workspace_path, ws_git.git_branch, ws_git.aiignore_count
    );

    assert!(
        rt.authorize_code_dir(&tmp_repo, "direct_write").is_err(),
        "unsupported direct_write mode must be rejected"
    );
    let tmp_non_git = storage
        .workspace_dir()
        .join(format!("wb-host-nongit-{}", ulid::Ulid::generate()));
    std::fs::create_dir_all(&tmp_non_git).expect("create non-git dir");
    assert!(
        rt.authorize_code_dir(&tmp_non_git, "git_worktree").is_err(),
        "non-git dir must fail git_worktree mode"
    );
    let ws_ro = rt
        .authorize_code_dir(&tmp_non_git, "read_only")
        .expect("read_only works on non-git dir inside workspace");
    assert_eq!(ws_ro.isolation_mode, "read_only");
    assert_eq!(rt.list_authorized_workspaces().len(), 2);
    let _ = std::fs::remove_dir_all(&test_root);

    // 3. 实测环境医生（包含真实工具链与 macOS 宿主机屏幕录制/辅助功能 TCC 检查）
    let doctor = rt.run_env_doctor();
    assert!(doctor.iter().any(|i| i.id == "git" && i.status == "ok"));
    assert!(doctor.iter().any(|i| i.id == "host_screen_recording"));
    assert!(doctor.iter().any(|i| i.id == "host_accessibility"));
    println!(
        "[Host Control 3/5] Live Environment Doctor ({} checks):",
        doctor.len()
    );
    for item in &doctor {
        println!("    - [{}] {}: {}", item.status, item.name, item.detail);
    }

    // 4. 实测本机设备发现（含宿主机 PC 桌面槽位）与机主紧急收回（Kill Switch）
    let devices = rt.list_local_devices();
    let host_dev = devices
        .iter()
        .find(|d| d.edge_ref.starts_with("desktop:"))
        .expect("host PC desktop slot must be discovered");
    assert!(
        !host_dev.allow_schedule,
        "host PC must default allow_schedule=false"
    );
    assert_eq!(host_dev.visibility_scope, "owner_only");
    println!(
        "[Host Control 4/5] Discovered host PC slot: {} (platform={}, readiness={:?}, reason={})",
        host_dev.display_name, host_dev.platform, host_dev.readiness, host_dev.readiness_reason
    );

    rt.update_device_policy(
        &host_dev.edge_ref,
        true,
        "owner_only",
        DevicePrivacyHygienePolicy::default(),
    )
    .expect("enable local schedule");
    assert!(
        rt.list_local_devices()
            .iter()
            .find(|d| d.edge_ref == host_dev.edge_ref)
            .unwrap()
            .allow_schedule
    );

    let revoked = rt.owner_force_revoke(&host_dev.edge_ref, "机主实测一键收回");
    assert!(revoked.hygiene_applied);
    assert!(
        !rt.list_local_devices()
            .iter()
            .find(|d| d.edge_ref == host_dev.edge_ref)
            .unwrap()
            .allow_schedule
    );
    println!(
        "[Host Control 4/5] Owner Force Revoke verified: hygiene_applied={}, allow_schedule reset to false",
        revoked.hygiene_applied
    );

    // 5. 实测 HardwareDeviceExecutor 多目标隔离路由 + 宿主机真实硬件遥测 + 剪贴板读写与洗消
    let exec = HardwareDeviceExecutor::default();
    let probe = probe_host_pc();
    exec.remember_device_route(
        "dev_host_test",
        Some(&probe.platform),
        Some(&probe.edge_ref),
    );
    exec.remember_device_route("dev_web_test", Some("web"), Some("web:playwright-default"));
    assert_eq!(
        exec.resolve_physical_target("dev_host_test"),
        Some(PhysicalTarget::HostPc {
            platform: probe.platform.clone()
        })
    );
    assert!(
        matches!(
            exec.resolve_physical_target("dev_web_test"),
            Some(PhysicalTarget::LocalBrowser { .. }) | None
        ),
        "web slot must NOT hijack attached physical Android/Host devices"
    );

    if let EdgeToCloudPacket::TelemetryTick {
        cpu_pct,
        mem_mb,
        battery_pct,
        ..
    } = exec.read_telemetry("dev_host_test")
    {
        assert!(mem_mb > 0, "expected real host memory usage > 0 MB");
        println!(
            "[Host Control 5/5] Live host PC telemetry: cpu={cpu_pct:.1}%, used_mem={mem_mb} MB, battery={battery_pct:?}%, display={}x{}",
            probe.display_width, probe.display_height
        );
    } else {
        panic!("expected TelemetryTick");
    }

    // 保留并恢复宿主机原剪贴板，避免覆盖用户已复制内容
    #[cfg(target_os = "macos")]
    let orig_clip = Command::new("/usr/bin/pbpaste")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| o.stdout);

    let marker = format!("wb-host-clip-{}", ulid::Ulid::generate());
    let (clip_ok, clip_msg, _) = exec.execute_control(
        "dev_host_test",
        &ViewportControlAction::SyncClipboard {
            text: marker.clone(),
        },
    );
    assert!(clip_ok, "host clipboard sync failed: {clip_msg}");
    #[cfg(target_os = "macos")]
    {
        let read_back = String::from_utf8_lossy(
            &Command::new("/usr/bin/pbpaste")
                .output()
                .expect("pbpaste")
                .stdout,
        )
        .to_string();
        assert_eq!(read_back, marker, "pbpaste must match synced text");
    }

    let (hyg_ok, hyg_detail) = exec.execute_hygiene(
        "dev_host_test",
        &DevicePrivacyHygienePolicy::default(),
        "live_host_test_release",
    );
    assert!(hyg_ok && hyg_detail.contains("host_pc_hygiene_ok"));
    #[cfg(target_os = "macos")]
    {
        let after_hyg = String::from_utf8_lossy(
            &Command::new("/usr/bin/pbpaste")
                .output()
                .expect("pbpaste")
                .stdout,
        )
        .to_string();
        assert!(after_hyg.is_empty(), "host hygiene must clear clipboard");
        // 恢复原剪贴板
        if let Some(orig) = orig_clip {
            if let Ok(mut child) = Command::new("/usr/bin/pbcopy")
                .stdin(std::process::Stdio::piped())
                .spawn()
            {
                use std::io::Write;
                if let Some(mut s) = child.stdin.take() {
                    let _ = s.write_all(&orig);
                }
                let _ = child.wait();
            }
        }
    }
    println!("[Host Control 5/5] Live macOS clipboard sync + hygiene wipe verified: {hyg_detail}");
}
