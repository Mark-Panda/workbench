use std::process::Command;

use shared_protocol::DependencyHealthItem;

use crate::discovery::{
    find_adb_binary, find_ffmpeg_binary, find_hdc_binary, find_local_chromium_executable,
    find_scrcpy_binary,
};

/// 本地边缘环境医生：探测本机运行所需工具链（不下载可执行文件，不做网络扫描）。
pub fn run_environment_doctor() -> Vec<DependencyHealthItem> {
    let mut items = vec![
        probe_binary("git", "Git 工作区隔离", &["--version"], true),
        probe_binary("node", "Node.js 运行时", &["--version"], true),
        probe_binary("pnpm", "pnpm 工作区工具", &["--version"], false),
        probe_binary("rg", "ripgrep 代码检索", &["--version"], false),
        probe_resolved_path(
            "adb",
            "Android / 华为 ADB 调试桥",
            find_adb_binary(),
            &["version"],
            false,
        ),
        probe_resolved_path(
            "hdc",
            "HarmonyOS NEXT HDC 调试桥",
            find_hdc_binary(),
            &["-v"],
            false,
        ),
        probe_resolved_path(
            "ffmpeg",
            "FFmpeg H.264 硬件编码",
            find_ffmpeg_binary(),
            &["-version"],
            false,
        ),
        probe_resolved_path(
            "scrcpy",
            "scrcpy 真机投屏",
            find_scrcpy_binary(),
            &["--version"],
            false,
        ),
    ];

    let chromium = find_local_chromium_executable();
    items.push(match chromium {
        Some(path) => DependencyHealthItem {
            id: "chromium".to_string(),
            name: "Chromium / Playwright 浏览器".to_string(),
            status: "ok".to_string(),
            version: Some("detected".to_string()),
            detail: format!(
                "已检测到本机浏览器（{}）",
                path.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("chromium")
            ),
        },
        None => DependencyHealthItem {
            id: "chromium".to_string(),
            name: "Chromium / Playwright 浏览器".to_string(),
            status: "missing".to_string(),
            version: None,
            detail: "未找到 Chromium，请运行 Playwright 浏览器安装或配置 CHROMIUM_EXECUTABLE_PATH"
                .to_string(),
        },
    });

    // 宿主机 PC 桌面远控权限巡检（官方 OS API，绝不绕过系统 TCC）
    let host_probe = crate::host_pc_driver::probe_host_pc();
    items.push(DependencyHealthItem {
        id: "host_screen_recording".to_string(),
        name: "宿主机屏幕录制权限（WebRTC 桌面采集）".to_string(),
        status: if host_probe.screen_recording_granted {
            "ok".to_string()
        } else {
            "needs_authorization".to_string()
        },
        version: Some(format!(
            "{}x{}",
            host_probe.display_width, host_probe.display_height
        )),
        detail: if host_probe.screen_recording_granted {
            format!(
                "已授权（{} · AVFoundation 屏幕索引：{:?}）",
                host_probe.platform, host_probe.avfoundation_screen_index
            )
        } else {
            "未授予系统「屏幕录制」权限：请在 系统设置 → 隐私与安全性 → 屏幕录制 中勾选桌面端"
                .to_string()
        },
    });
    items.push(DependencyHealthItem {
        id: "host_accessibility".to_string(),
        name: "宿主机辅助功能权限（真实键鼠注入）".to_string(),
        status: if host_probe.accessibility_granted {
            "ok".to_string()
        } else {
            "needs_authorization".to_string()
        },
        version: host_probe.os_version.clone(),
        detail: if host_probe.accessibility_granted {
            "已授权（AXIsProcessTrusted=true，可向宿主机投递真实 CGEvent 键鼠事件）".to_string()
        } else {
            "未授予系统「辅助功能」权限（AXIsProcessTrusted=false）：键鼠注入会被安全阻断，仅剪贴板同步可用".to_string()
        },
    });

    items
}

fn probe_binary(id: &str, name: &str, args: &[&str], required: bool) -> DependencyHealthItem {
    let Some(bin) = crate::discovery::resolve_tool_binary(id, None, &[]) else {
        return DependencyHealthItem {
            id: id.to_string(),
            name: name.to_string(),
            status: if required {
                "missing".to_string()
            } else {
                "optional_missing".to_string()
            },
            version: None,
            detail: if required {
                format!("未检测到必需工具 `{id}`")
            } else {
                format!("未安装可选扩展工具 `{id}`（不影响当前 Web 回归能力）")
            },
        };
    };
    match Command::new(&bin).args(args).output() {
        Ok(out) if out.status.success() => {
            let raw = String::from_utf8_lossy(&out.stdout);
            let first_line = raw
                .lines()
                .next()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            DependencyHealthItem {
                id: id.to_string(),
                name: name.to_string(),
                status: "ok".to_string(),
                version: first_line.clone(),
                detail: format!(
                    "{} ({})",
                    first_line.unwrap_or_else(|| "可用".to_string()),
                    bin.display()
                ),
            }
        }
        _ => DependencyHealthItem {
            id: id.to_string(),
            name: name.to_string(),
            status: if required {
                "missing".to_string()
            } else {
                "optional_missing".to_string()
            },
            version: None,
            detail: format!("找到 `{}` 但执行探测未返回成功", bin.display()),
        },
    }
}

fn probe_resolved_path(
    id: &str,
    name: &str,
    path: Option<std::path::PathBuf>,
    args: &[&str],
    required: bool,
) -> DependencyHealthItem {
    let Some(bin) = path else {
        return DependencyHealthItem {
            id: id.to_string(),
            name: name.to_string(),
            status: if required {
                "missing".to_string()
            } else {
                "optional_missing".to_string()
            },
            version: None,
            detail: format!("未检测到工具 `{id}`"),
        };
    };
    let mut cmd = Command::new(&bin);
    if let Some(parent) = bin.parent() {
        cmd.env("DYLD_LIBRARY_PATH", parent);
    }
    match cmd.args(args).output() {
        Ok(out) if out.status.success() => {
            let raw = String::from_utf8_lossy(&out.stdout);
            let first = raw
                .lines()
                .next()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            DependencyHealthItem {
                id: id.to_string(),
                name: name.to_string(),
                status: "ok".to_string(),
                version: first.clone(),
                detail: format!(
                    "{} ({})",
                    first.unwrap_or_else(|| "可用".to_string()),
                    bin.display()
                ),
            }
        }
        _ => DependencyHealthItem {
            id: id.to_string(),
            name: name.to_string(),
            status: "optional_missing".to_string(),
            version: None,
            detail: format!("找到 `{}` 但执行探测未返回成功", bin.display()),
        },
    }
}
