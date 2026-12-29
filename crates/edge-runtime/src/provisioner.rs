use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use shared_protocol::{
    DeviceAutoDebugReport, DeviceDebugCheckStep, DeviceReadiness, HostPackageCheckItem,
    HostProvisionReport, LocalDeviceSummary, WorkbenchStoragePaths,
};
use tracing::{info, warn};

use crate::discovery::{
    find_adb_binary, find_ffmpeg_binary, find_hdc_binary, find_local_chromium_executable,
    find_scrcpy_binary, parse_adb_devices_output, parse_hdc_targets_verbose_output,
    resolve_tool_binary,
};
use crate::runtime::EdgeRuntime;

/// 仅检测当前宿主机自动化测试所需依赖包是否齐全（不执行安装或重启），并标注已连接设备对应的必需项。
pub fn inspect_host_readiness(runtime: &EdgeRuntime) -> HostProvisionReport {
    let devices = runtime.list_local_devices();
    let connected_platforms = detect_connected_platforms(&devices);
    let packages = collect_package_checks(&connected_platforms);
    let all_connected_ready = packages
        .iter()
        .filter(|p| p.required_for_connected)
        .all(|p| p.status == "ready")
        && devices.iter().all(|d| {
            !matches!(d.platform.as_str(), "harmony" | "android")
                || d.readiness == DeviceReadiness::Ready
        });

    let missing_required: Vec<&str> = packages
        .iter()
        .filter(|p| p.required_for_connected && p.status != "ready")
        .map(|p| p.name.as_str())
        .collect();
    let summary = if missing_required.is_empty() {
        format!(
            "宿主机自动化依赖齐备（已识别平台：{}）。",
            connected_platforms.join("、")
        )
    } else {
        format!(
            "检测到 {} 项当前设备必需依赖未就绪：{}，可点击「一键自动安装并调试设备」。",
            missing_required.len(),
            missing_required.join("、")
        )
    };

    HostProvisionReport {
        connected_platforms,
        packages,
        installed_actions: Vec::new(),
        device_reports: Vec::new(),
        all_connected_ready,
        summary,
    }
}

/// 一键自动检测宿主机自动化依赖、按已连接设备（或指定目标平台）自动安装缺失工具包，
/// 并主动调试所有已连接设备（拉起守护进程、重连 offline 设备、执行截屏与控件树双通道通讯验活）。
pub fn auto_provision_and_debug_host(
    runtime: &EdgeRuntime,
    install_missing: bool,
    requested_platforms: &[String],
) -> HostProvisionReport {
    let storage = runtime.storage_paths().clone();
    let initial_devices = runtime.list_local_devices();
    let mut connected_platforms = detect_connected_platforms(&initial_devices);
    for rp in requested_platforms {
        let p = rp.trim().to_ascii_lowercase();
        if !p.is_empty() && !connected_platforms.contains(&p) {
            connected_platforms.push(p);
        }
    }

    let mut installed_actions = Vec::new();
    let pre_packages = collect_package_checks(&connected_platforms);

    if install_missing {
        for pkg in &pre_packages {
            if pkg.status == "ready" || !pkg.auto_installable {
                continue;
            }
            let explicitly_requested = requested_platforms
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&pkg.target_platform));
            if !pkg.required_for_connected && !explicitly_requested {
                continue;
            }
            info!(package = %pkg.id, platform = %pkg.target_platform, "auto-installing missing host automation package");
            let res = match pkg.id.as_str() {
                "hdc" => install_hdc_toolchain(&storage),
                "adb" => install_adb_platform_tools(&storage),
                "chromium" => install_playwright_chromium(),
                "ffmpeg" => install_brew_formula("ffmpeg"),
                "scrcpy" => install_brew_formula("scrcpy"),
                "libimobiledevice" => install_brew_formula("libimobiledevice"),
                _ => Err("该依赖需在操作系统设置中手动授权".to_string()),
            };
            match res {
                Ok(detail) => installed_actions.push(format!("✅ [{}] {detail}", pkg.name)),
                Err(err) => {
                    warn!(package = %pkg.id, error = %err, "auto-install failed");
                    installed_actions.push(format!("⚠️ [{}] 自动安装失败：{err}", pkg.name));
                }
            }
        }
    }

    // 主动拉起 adb/hdc 守护进程并恢复 offline 设备
    ensure_bridge_daemons_healthy(&mut installed_actions, &connected_platforms);

    // 重新扫描设备并逐台执行真实通讯验证
    let devices = runtime.list_local_devices();
    let refreshed_platforms = detect_connected_platforms(&devices);
    for p in refreshed_platforms {
        if !connected_platforms.contains(&p) {
            connected_platforms.push(p);
        }
    }
    let packages = collect_package_checks(&connected_platforms);

    let mut device_reports = Vec::new();
    for dev in &devices {
        device_reports.push(debug_single_device(runtime, dev));
    }

    let required_pkgs_ok = packages
        .iter()
        .filter(|p| p.required_for_connected)
        .all(|p| p.status == "ready");
    let connected_mobile_ok = device_reports
        .iter()
        .filter(|r| matches!(r.platform.as_str(), "harmony" | "android" | "web"))
        .all(|r| r.comm_ok);
    let all_connected_ready = required_pkgs_ok && connected_mobile_ok;

    let ok_devs = device_reports.iter().filter(|r| r.comm_ok).count();
    let summary = format!(
        "自动体检与设备调试完成：已验证 {}/{} 台设备通讯正常，依赖就绪 {}/{} 项{}。",
        ok_devs,
        device_reports.len(),
        packages.iter().filter(|p| p.status == "ready").count(),
        packages.len(),
        if installed_actions.is_empty() {
            String::new()
        } else {
            format!("，执行了 {} 项自动安装/恢复动作", installed_actions.len())
        }
    );

    HostProvisionReport {
        connected_platforms,
        packages,
        installed_actions,
        device_reports,
        all_connected_ready,
        summary,
    }
}

fn detect_connected_platforms(devices: &[LocalDeviceSummary]) -> Vec<String> {
    let mut set = BTreeSet::new();
    set.insert("web".to_string());
    for d in devices {
        set.insert(d.platform.clone());
    }
    set.into_iter().collect()
}

fn collect_package_checks(connected_platforms: &[String]) -> Vec<HostPackageCheckItem> {
    let has = |plat: &str| connected_platforms.iter().any(|p| p == plat);
    let has_brew = resolve_tool_binary("brew", None, &[]).is_some();

    let mut items = Vec::new();

    // 1. Node.js
    let node_bin = resolve_tool_binary("node", None, &[]);
    let node_ver = node_bin.as_deref().and_then(|b| run_version_cmd(b, &["--version"], false));
    items.push(HostPackageCheckItem {
        id: "node".to_string(),
        name: "Node.js 运行时".to_string(),
        target_platform: "web".to_string(),
        required_for_connected: true,
        status: if node_bin.is_some() { "ready" } else { "missing" }.to_string(),
        installed_path: node_bin.map(|p| p.to_string_lossy().to_string()),
        version: node_ver.clone(),
        auto_installable: false,
        detail: node_ver.unwrap_or_else(|| "未检测到 Node.js，请先安装 Node.js 18+".to_string()),
    });

    // 2. Chromium / Playwright
    let chromium = find_local_chromium_executable();
    items.push(HostPackageCheckItem {
        id: "chromium".to_string(),
        name: "Chromium / Playwright 浏览器".to_string(),
        target_platform: "web".to_string(),
        required_for_connected: true,
        status: if chromium.is_some() { "ready" } else { "missing" }.to_string(),
        installed_path: chromium.as_ref().map(|p| p.to_string_lossy().to_string()),
        version: chromium.as_ref().map(|_| "installed".to_string()),
        auto_installable: node_bin_present(),
        detail: chromium
            .map(|p| format!("就绪 ({})", p.display()))
            .unwrap_or_else(|| "未检测到本机 Chromium，可自动执行 playwright-core install chromium".to_string()),
    });

    // 3. HarmonyOS HDC
    let hdc = find_hdc_binary();
    let hdc_ver = hdc.as_deref().and_then(|b| run_version_cmd(b, &["-v"], true));
    items.push(HostPackageCheckItem {
        id: "hdc".to_string(),
        name: "HarmonyOS HDC 调试工具链".to_string(),
        target_platform: "harmony".to_string(),
        required_for_connected: has("harmony"),
        status: if hdc.is_some() && hdc_ver.is_some() {
            "ready"
        } else {
            "missing"
        }
        .to_string(),
        installed_path: hdc.as_ref().map(|p| p.to_string_lossy().to_string()),
        version: hdc_ver.clone(),
        auto_installable: cfg!(target_os = "macos"),
        detail: match (&hdc, &hdc_ver) {
            (Some(p), Some(v)) => format!("{v} ({})", p.display()),
            _ => "未安装鸿蒙 hdc 工具链，可自动从官方 OpenHarmony 镜像安装至 ~/ai-workbench/tools/hdc/".to_string(),
        },
    });

    // 4. Android ADB
    let adb = find_adb_binary();
    let adb_ver = adb.as_deref().and_then(|b| run_version_cmd(b, &["version"], false));
    items.push(HostPackageCheckItem {
        id: "adb".to_string(),
        name: "Android ADB 调试桥 (platform-tools)".to_string(),
        target_platform: "android".to_string(),
        required_for_connected: has("android"),
        status: if adb.is_some() && adb_ver.is_some() {
            "ready"
        } else {
            "missing"
        }
        .to_string(),
        installed_path: adb.as_ref().map(|p| p.to_string_lossy().to_string()),
        version: adb_ver.clone(),
        auto_installable: true,
        detail: match (&adb, &adb_ver) {
            (Some(p), Some(v)) => format!("{v} ({})", p.display()),
            _ => "未安装 Android adb，可自动从 Google 官方 platform-tools 安装至 ~/ai-workbench/tools/android-platform-tools/".to_string(),
        },
    });

    // 5. FFmpeg (Skydive 实时流硬件帧解码)
    let ffmpeg = find_ffmpeg_binary();
    let ffmpeg_ver = ffmpeg
        .as_deref()
        .and_then(|b| run_version_cmd(b, &["-version"], false));
    items.push(HostPackageCheckItem {
        id: "ffmpeg".to_string(),
        name: "FFmpeg（Skydive 实时流帧处理）".to_string(),
        target_platform: "desktop_macos".to_string(),
        required_for_connected: has("android") || has("desktop_macos"),
        status: if ffmpeg.is_some() { "ready" } else { "missing" }.to_string(),
        installed_path: ffmpeg.as_ref().map(|p| p.to_string_lossy().to_string()),
        version: ffmpeg_ver.clone(),
        auto_installable: has_brew,
        detail: ffmpeg_ver.unwrap_or_else(|| {
            if has_brew {
                "未安装 ffmpeg，可自动通过 Homebrew 安装以开启 Skydive 硬件实时帧流".to_string()
            } else {
                "未安装 ffmpeg（Skydive 将自动回退高频快照流模式）".to_string()
            }
        }),
    });

    // 6. scrcpy (Android 60fps Skydive)
    let scrcpy = find_scrcpy_binary();
    let scrcpy_ver = scrcpy
        .as_deref()
        .and_then(|b| run_version_cmd(b, &["--version"], false));
    items.push(HostPackageCheckItem {
        id: "scrcpy".to_string(),
        name: "scrcpy（Android Skydive 60fps 实时流）".to_string(),
        target_platform: "android".to_string(),
        required_for_connected: has("android"),
        status: if scrcpy.is_some() { "ready" } else { "missing" }.to_string(),
        installed_path: scrcpy.as_ref().map(|p| p.to_string_lossy().to_string()),
        version: scrcpy_ver.clone(),
        auto_installable: has_brew,
        detail: scrcpy_ver
            .unwrap_or_else(|| "连接 Android 真机时推荐安装 scrcpy 以启用 Skydive 实时流".to_string()),
    });

    // 7. iOS libimobiledevice (仅当检测到 iOS 时标为必需)
    let idevice = resolve_tool_binary("idevice_id", None, &[]);
    items.push(HostPackageCheckItem {
        id: "libimobiledevice".to_string(),
        name: "libimobiledevice (iOS USB 调试)".to_string(),
        target_platform: "ios".to_string(),
        required_for_connected: has("ios"),
        status: if idevice.is_some() { "ready" } else { "missing" }.to_string(),
        installed_path: idevice.as_ref().map(|p| p.to_string_lossy().to_string()),
        version: idevice.as_ref().map(|_| "installed".to_string()),
        auto_installable: has_brew,
        detail: if idevice.is_some() {
            "已检测到 idevice_id".to_string()
        } else {
            "连接 iOS 真机时可自动通过 Homebrew 安装 libimobiledevice".to_string()
        },
    });

    // 8. 宿主机 macOS 屏幕录制与辅助功能权限
    let host_probe = crate::host_pc_driver::probe_host_pc();
    let host_ready = host_probe.screen_recording_granted && host_probe.accessibility_granted;
    items.push(HostPackageCheckItem {
        id: "host_permissions".to_string(),
        name: "宿主机屏幕录制与辅助功能权限".to_string(),
        target_platform: host_probe.platform.clone(),
        required_for_connected: false,
        status: if host_ready {
            "ready"
        } else {
            "needs_authorization"
        }
        .to_string(),
        installed_path: None,
        version: host_probe.os_version,
        auto_installable: false,
        detail: if host_ready {
            "屏幕录制与辅助功能权限均已授权".to_string()
        } else {
            format!(
                "屏幕录制={}，辅助功能={}（如需自动化操控本机桌面，请在系统设置 → 隐私与安全性授权）",
                if host_probe.screen_recording_granted { "已授权" } else { "未授权" },
                if host_probe.accessibility_granted { "已授权" } else { "未授权" }
            )
        },
    });

    items
}

fn node_bin_present() -> bool {
    resolve_tool_binary("node", None, &[]).is_some()
}

fn run_version_cmd(bin: &Path, args: &[&str], set_dyld: bool) -> Option<String> {
    let mut cmd = Command::new(bin);
    if set_dyld {
        if let Some(parent) = bin.parent() {
            cmd.env("DYLD_LIBRARY_PATH", parent);
        }
    }
    let out = cmd.args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn ensure_bridge_daemons_healthy(actions: &mut Vec<String>, platforms: &[String]) {
    if platforms.iter().any(|p| p == "harmony") {
        if let Some(hdc_bin) = find_hdc_binary() {
            let run_hdc = |args: &[&str]| {
                let mut cmd = Command::new(&hdc_bin);
                if let Some(parent) = hdc_bin.parent() {
                    cmd.env("DYLD_LIBRARY_PATH", parent);
                }
                cmd.args(args).output()
            };
            let _ = run_hdc(&["start"]);
            if let Ok(out) = run_hdc(&["list", "targets", "-v"]) {
                let txt = String::from_utf8_lossy(&out.stdout);
                let has_offline = parse_hdc_targets_verbose_output(&txt)
                    .iter()
                    .any(|(_, _, st)| st.eq_ignore_ascii_case("offline"));
                if has_offline {
                    let _ = run_hdc(&["kill", "-r"]);
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    actions.push("🔄 检测到离线鸿蒙设备，已自动重启 HDC 守护服务（hdc kill -r）".to_string());
                }
            }
        }
    }

    if platforms.iter().any(|p| p == "android") {
        if let Some(adb_bin) = find_adb_binary() {
            let _ = Command::new(&adb_bin).arg("start-server").output();
            if let Ok(out) = Command::new(&adb_bin).args(["devices", "-l"]).output() {
                let txt = String::from_utf8_lossy(&out.stdout);
                let has_offline = parse_adb_devices_output(&txt)
                    .iter()
                    .any(|(_, st, _)| st == "offline");
                if has_offline {
                    let _ = Command::new(&adb_bin).args(["reconnect", "offline"]).output();
                    std::thread::sleep(std::time::Duration::from_millis(800));
                    actions.push("🔄 检测到离线 Android 设备，已自动执行 adb reconnect offline".to_string());
                }
            }
        }
    }
}

fn debug_single_device(runtime: &EdgeRuntime, dev: &LocalDeviceSummary) -> DeviceAutoDebugReport {
    let mut checks = Vec::new();

    if dev.edge_ref.starts_with("usb_pending:") {
        checks.push(DeviceDebugCheckStep {
            check_name: "USB 物理枚举".to_string(),
            ok: true,
            detail: format!("USB 总线已识别 {}", dev.display_name),
        });
        checks.push(DeviceDebugCheckStep {
            check_name: "调试通道状态".to_string(),
            ok: false,
            detail: dev.readiness_reason.clone(),
        });
        return DeviceAutoDebugReport {
            edge_ref: dev.edge_ref.clone(),
            display_name: dev.display_name.clone(),
            platform: dev.platform.clone(),
            comm_ok: false,
            action_taken: "已检测 USB 设备但调试桥尚未连通".to_string(),
            next_hint: Some(dev.readiness_reason.clone()),
            checks,
        };
    }

    match dev.platform.as_str() {
        "harmony" => {
            let is_ready = dev.readiness == DeviceReadiness::Ready;
            checks.push(DeviceDebugCheckStep {
                check_name: "HDC 授权连接".to_string(),
                ok: is_ready,
                detail: dev.readiness_reason.clone(),
            });
            if !is_ready {
                return DeviceAutoDebugReport {
                    edge_ref: dev.edge_ref.clone(),
                    display_name: dev.display_name.clone(),
                    platform: dev.platform.clone(),
                    comm_ok: false,
                    action_taken: "HDC 服务已启动，等待手机端授权".to_string(),
                    next_hint: Some("请解锁鸿蒙真机并在弹窗中点击「允许（始终允许）USB 调试」".to_string()),
                    checks,
                };
            }
            let obs = runtime.capture_device_observation(&dev.edge_ref, Some("harmony"), true, 640);
            let apps = runtime.list_device_apps(&dev.edge_ref, Some("harmony"));
            checks.push(DeviceDebugCheckStep {
                check_name: "实时截屏通道 (snapshot_display)".to_string(),
                ok: obs.ok && !obs.image_b64.is_empty(),
                detail: if obs.ok {
                    format!("成功采集 {}x{} 画面 (dHash={})", obs.width, obs.height, obs.dhash_hex)
                } else {
                    obs.error.clone().unwrap_or_else(|| "截屏失败".to_string())
                },
            });
            checks.push(DeviceDebugCheckStep {
                check_name: "原生控件树感知 (uitest dumpLayout)".to_string(),
                ok: !obs.ui_tree.is_empty(),
                detail: format!("识别到 {} 个有效界面控件节点", obs.ui_tree.len()),
            });
            checks.push(DeviceDebugCheckStep {
                check_name: "应用包管理通道 (bm dump)".to_string(),
                ok: !apps.is_empty(),
                detail: format!("枚举到 {} 个已安装应用包名", apps.len()),
            });
            let comm_ok = checks.iter().all(|c| c.ok);
            DeviceAutoDebugReport {
                edge_ref: dev.edge_ref.clone(),
                display_name: dev.display_name.clone(),
                platform: dev.platform.clone(),
                comm_ok,
                action_taken: "已完成 HDC 守护校验、真机截屏、控件树与包管理全链路验活".to_string(),
                next_hint: if comm_ok {
                    None
                } else {
                    Some("请确认鸿蒙手机处于亮屏解锁状态，且未弹出系统权限拦截框".to_string())
                },
                checks,
            }
        }
        "android" => {
            let is_ready = dev.readiness == DeviceReadiness::Ready;
            checks.push(DeviceDebugCheckStep {
                check_name: "ADB USB 调试授权".to_string(),
                ok: is_ready,
                detail: dev.readiness_reason.clone(),
            });
            if !is_ready {
                return DeviceAutoDebugReport {
                    edge_ref: dev.edge_ref.clone(),
                    display_name: dev.display_name.clone(),
                    platform: dev.platform.clone(),
                    comm_ok: false,
                    action_taken: "ADB 服务已启动，等待手机端确认 USB 调试".to_string(),
                    next_hint: Some("请在 Android 真机屏幕点击「允许 USB 调试」".to_string()),
                    checks,
                };
            }
            let obs = runtime.capture_device_observation(&dev.edge_ref, Some("android"), true, 640);
            checks.push(DeviceDebugCheckStep {
                check_name: "实时截屏通道 (screencap)".to_string(),
                ok: obs.ok && !obs.image_b64.is_empty(),
                detail: if obs.ok {
                    format!("成功采集 {}x{} 画面", obs.width, obs.height)
                } else {
                    obs.error.clone().unwrap_or_else(|| "截屏失败".to_string())
                },
            });
            checks.push(DeviceDebugCheckStep {
                check_name: "控件树通道 (uiautomator)".to_string(),
                ok: !obs.ui_tree.is_empty(),
                detail: format!("识别到 {} 个界面节点", obs.ui_tree.len()),
            });
            let comm_ok = obs.ok && !obs.image_b64.is_empty();
            DeviceAutoDebugReport {
                edge_ref: dev.edge_ref.clone(),
                display_name: dev.display_name.clone(),
                platform: dev.platform.clone(),
                comm_ok,
                action_taken: "已完成 ADB 守护、截屏与控件树通讯验证".to_string(),
                next_hint: if comm_ok {
                    None
                } else {
                    Some("请确认 Android 手机已亮屏解锁".to_string())
                },
                checks,
            }
        }
        "web" => {
            let ok = dev.readiness == DeviceReadiness::Ready;
            checks.push(DeviceDebugCheckStep {
                check_name: "Chromium / Playwright 槽位".to_string(),
                ok,
                detail: dev.readiness_reason.clone(),
            });
            DeviceAutoDebugReport {
                edge_ref: dev.edge_ref.clone(),
                display_name: dev.display_name.clone(),
                platform: dev.platform.clone(),
                comm_ok: ok,
                action_taken: "已校验本机 Chromium 与 Node 运行环境".to_string(),
                next_hint: if ok {
                    None
                } else {
                    Some("请点击「一键自动安装缺失依赖」自动安装 Chromium".to_string())
                },
                checks,
            }
        }
        _ => {
            let ok = dev.readiness == DeviceReadiness::Ready;
            checks.push(DeviceDebugCheckStep {
                check_name: "宿主机权限与采集状态".to_string(),
                ok,
                detail: dev.readiness_reason.clone(),
            });
            DeviceAutoDebugReport {
                edge_ref: dev.edge_ref.clone(),
                display_name: dev.display_name.clone(),
                platform: dev.platform.clone(),
                comm_ok: ok,
                action_taken: "已巡检宿主机系统权限".to_string(),
                next_hint: if ok {
                    None
                } else {
                    Some("请在系统设置 → 隐私与安全性中为桌面端授予屏幕录制与辅助功能权限".to_string())
                },
                checks,
            }
        }
    }
}

/// 从华为云官方 OpenHarmony 镜像下载并按 SHA256 校验，仅提取 `hdc` 与 `libusb_shared.dylib` 至 `~/ai-workbench/tools/hdc/`。
fn install_hdc_toolchain(storage: &WorkbenchStoragePaths) -> Result<String, String> {
    let target_dir = storage.root_dir().join("tools").join("hdc");
    let dl_dir = storage
        .tmp_dir()
        .join(format!("hdc_install_{}", ulid::Ulid::generate()));
    fs::create_dir_all(&target_dir).map_err(|e| format!("无法创建 tools/hdc 目录: {e}"))?;
    fs::create_dir_all(&dl_dir).map_err(|e| format!("无法创建临时下载目录: {e}"))?;

    let sdk_url = if cfg!(target_arch = "aarch64") {
        "https://repo.huaweicloud.com/openharmony/os/7.0-Release/L2-SDK-MAC-M1-PUBLIC.tar.gz"
    } else {
        "https://repo.huaweicloud.com/openharmony/os/6.1-Release/ohos-sdk-mac-public.tar.gz"
    };
    let script = format!(
        "set -euo pipefail; \
         cd \"{dl}\"; \
         curl -fsSL \"{url}.sha256\" -o sdk.sha256; \
         curl -fsSL \"{url}\" -o sdk.tar.gz; \
         EXPECTED=$(awk '{{print $1}}' sdk.sha256); \
         ACTUAL=$(shasum -a 256 sdk.tar.gz | awk '{{print $1}}'); \
         test \"$EXPECTED\" = \"$ACTUAL\"; \
         TC_ENTRY=$(tar -tzf sdk.tar.gz | grep -E 'toolchains.*\\.zip$' | head -n 1); \
         tar -xzf sdk.tar.gz \"$TC_ENTRY\"; \
         unzip -o -j \"$TC_ENTRY\" '*/hdc' '*/libusb_shared.dylib' -d \"{dst}\"; \
         chmod +x \"{dst}/hdc\"",
        dl = dl_dir.display(),
        url = sdk_url,
        dst = target_dir.display(),
    );

    let out = Command::new("/bin/bash").args(["-c", &script]).output();
    let _ = fs::remove_dir_all(&dl_dir);

    match out {
        Ok(o) if o.status.success() && target_dir.join("hdc").is_file() => Ok(format!(
            "已通过官方 SHA256 校验并安装至 {}",
            target_dir.join("hdc").display()
        )),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr)
            .trim()
            .chars()
            .take(240)
            .collect()),
        Err(e) => Err(format!("启动安装脚本失败: {e}")),
    }
}

/// 从 Google 官方下载 Android platform-tools (`adb`) 并解压至 `~/ai-workbench/tools/android-platform-tools/`。
fn install_adb_platform_tools(storage: &WorkbenchStoragePaths) -> Result<String, String> {
    let target_dir = storage
        .root_dir()
        .join("tools")
        .join("android-platform-tools");
    let dl_dir = storage
        .tmp_dir()
        .join(format!("adb_install_{}", ulid::Ulid::generate()));
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("无法创建 android-platform-tools 目录: {e}"))?;
    fs::create_dir_all(&dl_dir).map_err(|e| format!("无法创建临时目录: {e}"))?;

    let url = if cfg!(target_os = "macos") {
        "https://dl.google.com/android/repository/platform-tools-latest-darwin.zip"
    } else if cfg!(target_os = "linux") {
        "https://dl.google.com/android/repository/platform-tools-latest-linux.zip"
    } else {
        "https://dl.google.com/android/repository/platform-tools-latest-windows.zip"
    };

    let script = format!(
        "set -euo pipefail; \
         cd \"{dl}\"; \
         curl -fsSL \"{url}\" -o pt.zip; \
         unzip -o pt.zip -d extracted; \
         cp -R extracted/platform-tools/* \"{dst}/\"; \
         chmod +x \"{dst}/adb\"",
        dl = dl_dir.display(),
        url = url,
        dst = target_dir.display(),
    );
    let out = Command::new("/bin/bash").args(["-c", &script]).output();
    let _ = fs::remove_dir_all(&dl_dir);

    match out {
        Ok(o) if o.status.success() && target_dir.join("adb").is_file() => Ok(format!(
            "已安装至 {}",
            target_dir.join("adb").display()
        )),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr)
            .trim()
            .chars()
            .take(240)
            .collect()),
        Err(e) => Err(format!("启动安装脚本失败: {e}")),
    }
}

fn install_playwright_chromium() -> Result<String, String> {
    let npx = resolve_tool_binary("npx", None, &[])
        .ok_or_else(|| "未检测到 npx，无法自动安装 Chromium".to_string())?;
    let out = Command::new(&npx)
        .args(["--yes", "playwright-core", "install", "chromium"])
        .output()
        .map_err(|e| format!("调用 playwright-core 失败: {e}"))?;
    if out.status.success() {
        Ok("已通过 playwright-core 安装 Chromium 浏览器".to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(240)
            .collect())
    }
}

fn install_brew_formula(formula: &str) -> Result<String, String> {
    let brew = resolve_tool_binary("brew", None, &[])
        .ok_or_else(|| "未检测到 Homebrew，请手动安装或先安装 Homebrew".to_string())?;
    let out = Command::new(&brew)
        .args(["install", formula])
        .output()
        .map_err(|e| format!("执行 brew install {formula} 失败: {e}"))?;
    if out.status.success() {
        Ok(format!("已通过 Homebrew 安装 {formula}"))
    } else {
        Err(String::from_utf8_lossy(&out.stderr)
            .trim()
            .chars()
            .take(240)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::InMemoryCredentialStore;
    use std::sync::Arc;

    #[test]
    fn inspects_host_readiness_without_side_effects() {
        let dir = std::env::temp_dir().join(format!("aiw_prov_{}", ulid::Ulid::generate()));
        let storage = WorkbenchStoragePaths::from_root(dir.clone()).unwrap();
        let rt = EdgeRuntime::new_with_storage_and_store(
            storage,
            Arc::new(InMemoryCredentialStore::default()),
        );
        let report = inspect_host_readiness(&rt);
        assert!(report.connected_platforms.contains(&"web".to_string()));
        assert!(report.packages.iter().any(|p| p.id == "hdc"));
        assert!(report.packages.iter().any(|p| p.id == "adb"));
        assert!(report.packages.iter().any(|p| p.id == "chromium"));
        let _ = fs::remove_dir_all(&dir);
    }
}
