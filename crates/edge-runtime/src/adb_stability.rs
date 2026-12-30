//! Android ADB 连接自愈与双网卡 LAN TCP 加速模块。
//!
//! 解决 macOS Apple Silicon + USB 2.0 Hub + 部分 Android 机型（如 OPPO SDM670 / ColorOS）
//! 普遍存在的两类底层硬件/网络顽疾：
//! 1. 大包 USB bulk-in 传输（`scrcpy` / `screencap` / `adb pull`）偶发 `LIBUSB_ERROR_OVERFLOW`
//!    / `data overrun`，残留字节卡死在手机端 USB Gadget FIFO，导致 `adb` 反复断连且无法重连：
//!    本模块通过动态加载本机 `libusb-1.0` 自动探测 USB ADB 接口（Class `0xff` / SubClass `0x42` /
//!    Protocol `0x01`），抽空残留 `bulk_in` FIFO、清 stall 并重置 USB 设备后重启 `adb` 守护进程。
//! 2. 双网卡宿主机（如 Wi-Fi `en0` 开启企业 AP 客户端隔离 + 有线以太网 `en16` 可路由至手机 Wi-Fi）：
//!    自动通过轻量 `adb shell` 读取手机 `wlan0` IP 与 `5555` 端口，优先直连 TCP；若默认路由受 AP
//!    隔离阻断，则基于标准 macOS `IP_BOUND_IF` 探测可达物理网卡并拉起进程内 `127.0.0.1:<port>`
//!    回环转发桥（零 `sudo`、零系统路由表修改），将高带宽投屏与操控无感升级到稳定的 LAN TCP 通道。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tracing::{info, warn};

/// 已为物理 USB 序列号建立的稳定 TCP 映射表。
#[derive(Debug, Clone)]
struct PromotedTcpBinding {
    /// `adb connect` 用的目标（如 `10.8.207.173:5555` 或 `127.0.0.1:51234`）
    tcp_serial: String,
    /// 手机真实 LAN IP（便于诊断日志与失效重建）
    #[allow(dead_code)]
    phone_ip: String,
    /// 若通过 `IP_BOUND_IF` 回环中继，记录对应网卡名（如 `en16`）
    #[allow(dead_code)]
    relay_iface: Option<String>,
}

#[derive(Default)]
struct AdbStabilityRegistry {
    /// `usb_serial -> PromotedTcpBinding`
    usb_to_tcp: HashMap<String, PromotedTcpBinding>,
    /// `tcp_serial -> usb_serial`
    tcp_to_usb: HashMap<String, String>,
    /// 失败/尝试冷却：`usb_serial -> last_attempt`
    promote_cooldown: HashMap<String, Instant>,
    /// USB FIFO 自愈冷却（全局 20s，避免高频扫描反复重启 adb）
    last_usb_heal: Option<Instant>,
}

fn registry() -> &'static Mutex<AdbStabilityRegistry> {
    static REG: OnceLock<Mutex<AdbStabilityRegistry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(AdbStabilityRegistry::default()))
}

/// 查询某 USB 序列号是否已有已建立的稳定 TCP 映射。
pub fn promoted_tcp_for_usb(usb_serial: &str) -> Option<String> {
    let guard = registry().lock().ok()?;
    guard
        .usb_to_tcp
        .get(usb_serial)
        .map(|b| b.tcp_serial.clone())
}

/// 反查某 TCP 序列号对应的物理 USB 序列号（用于抑制重复的 `usb_pending` 提示与去重）。
pub fn usb_serial_for_tcp(tcp_serial: &str) -> Option<String> {
    let guard = registry().lock().ok()?;
    guard.tcp_to_usb.get(tcp_serial).cloned()
}

/// 返回当前所有受管 TCP 映射对应的物理 USB 序列号快照。
pub fn all_known_usb_serials_backed_by_live_tcp(live_ready_serials: &[String]) -> Vec<String> {
    let Ok(guard) = registry().lock() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for live in live_ready_serials {
        if let Some(usb) = guard.tcp_to_usb.get(live) {
            out.push(usb.clone());
        }
    }
    out
}

/// 解析 `ip -4 addr show wlan0; echo "---"; getprop service.adb.tcp.port` 输出。
pub fn parse_wlan0_ipv4_and_tcp_port(raw: &str) -> (Option<String>, Option<u16>) {
    let mut ip: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut in_port_section = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "---" {
            in_port_section = true;
            continue;
        }
        if !in_port_section {
            if let Some(idx) = trimmed.find("inet ") {
                let after = &trimmed[idx + 5..];
                if let Some(token) = after.split_whitespace().next() {
                    let candidate = token.split('/').next().unwrap_or(token).trim();
                    if is_usable_lan_ipv4(candidate) {
                        ip = Some(candidate.to_string());
                    }
                }
            }
        } else if !trimmed.is_empty() {
            if let Ok(p) = trimmed.parse::<u16>() {
                if p > 0 {
                    port = Some(p);
                }
            }
        }
    }
    (ip, port)
}

fn is_usable_lan_ipv4(ip: &str) -> bool {
    let Ok(addr) = ip.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    !addr.is_loopback() && !addr.is_link_local() && !addr.is_unspecified()
}

/// 尝试为在线 USB Android 设备自动升级建立稳定的 LAN TCP ADB 连接（含双网卡 `IP_BOUND_IF` 回环中继）。
///
/// 若当前已存在可用连接则立即复用；若本次升级失败，将在 25 秒内冷却避免拖慢设备扫描。
pub fn ensure_stable_adb_tcp_for_usb_device(
    adb_bin: &Path,
    usb_serial: &str,
    live_ready_serials: &[String],
) -> Option<String> {
    if usb_serial.contains(':') {
        return None;
    }
    // 1. 若已有映射且已在当前 `adb devices` 中在线，直接复用
    {
        if let Ok(guard) = registry().lock() {
            if let Some(binding) = guard.usb_to_tcp.get(usb_serial) {
                if live_ready_serials.iter().any(|s| s == &binding.tcp_serial) {
                    return Some(binding.tcp_serial.clone());
                }
            }
            if let Some(last) = guard.promote_cooldown.get(usb_serial) {
                if last.elapsed() < Duration::from_secs(25) {
                    return None;
                }
            }
        }
    }

    // 记入冷却时间戳（无论成败避免频繁重复探测）
    if let Ok(mut guard) = registry().lock() {
        guard
            .promote_cooldown
            .insert(usb_serial.to_string(), Instant::now());
    }

    // 若之前已创建了回环转发，先尝试快捷 reconnect（避免重复开端口）
    let existing_binding = registry()
        .lock()
        .ok()
        .and_then(|g| g.usb_to_tcp.get(usb_serial).cloned());
    if let Some(ref existing) = existing_binding {
        if try_adb_connect_quick(adb_bin, &existing.tcp_serial) {
            return Some(existing.tcp_serial.clone());
        }
    }

    // 2. 用极轻量单次 shell 命令获取手机 wlan0 IP 与当前 TCP ADB 端口（仅 ~120 字节，绝不触发 USB overrun）
    let out = Command::new(adb_bin)
        .args([
            "-s",
            usb_serial,
            "shell",
            "ip -4 addr show wlan0; echo ---; getprop service.adb.tcp.port",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (Some(phone_ip), current_port) = parse_wlan0_ipv4_and_tcp_port(&stdout) else {
        return None;
    };

    let target_port: u16 = match current_port {
        Some(p) if p >= 1024 => p,
        _ => {
            let tcpip_ok = Command::new(adb_bin)
                .args(["-s", usb_serial, "tcpip", "5555"])
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !tcpip_ok {
                return None;
            }
            std::thread::sleep(Duration::from_millis(1200));
            5555
        }
    };

    // 3. 优先尝试直接 TCP 连接 `<phone_ip>:<target_port>`
    let direct_target = format!("{phone_ip}:{target_port}");
    if probe_tcp_direct(&phone_ip, target_port, Duration::from_millis(700)) {
        if try_adb_connect_quick(adb_bin, &direct_target) {
            info!(
                usb_serial = %usb_serial,
                tcp_target = %direct_target,
                "promoted USB Android device to direct LAN TCP ADB"
            );
            record_binding(
                usb_serial,
                PromotedTcpBinding {
                    tcp_serial: direct_target.clone(),
                    phone_ip,
                    relay_iface: None,
                },
            );
            return Some(direct_target);
        }
    }

    // 4. 直连不通时（典型场景：企业 Wi-Fi 开启 AP 客户端隔离，但宿主机有线网卡 `en16` 可路由至手机）：
    //    在 macOS 上通过标准 `IP_BOUND_IF` 探测可达物理网卡并拉起进程内回环转发 `127.0.0.1:<port>`。
    #[cfg(target_os = "macos")]
    {
        if let Some((iface_name, if_idx)) =
            find_reachable_macos_interface(&phone_ip, target_port, Duration::from_millis(700))
        {
            if let Ok(local_port) = spawn_macos_bound_if_relay(phone_ip.clone(), target_port, if_idx)
            {
                let relay_serial = format!("127.0.0.1:{local_port}");
                if try_adb_connect_quick(adb_bin, &relay_serial) {
                    info!(
                        usb_serial = %usb_serial,
                        phone_ip = %phone_ip,
                        iface = %iface_name,
                        relay = %relay_serial,
                        "promoted USB Android device to dual-homed IP_BOUND_IF TCP ADB relay"
                    );
                    record_binding(
                        usb_serial,
                        PromotedTcpBinding {
                            tcp_serial: relay_serial.clone(),
                            phone_ip,
                            relay_iface: Some(iface_name),
                        },
                    );
                    return Some(relay_serial);
                }
            }
        }
    }

    None
}

fn record_binding(usb_serial: &str, binding: PromotedTcpBinding) {
    if let Ok(mut guard) = registry().lock() {
        if let Some(old) = guard.usb_to_tcp.insert(usb_serial.to_string(), binding.clone()) {
            if old.tcp_serial != binding.tcp_serial {
                guard.tcp_to_usb.remove(&old.tcp_serial);
            }
        }
        guard
            .tcp_to_usb
            .insert(binding.tcp_serial, usb_serial.to_string());
    }
}

fn probe_tcp_direct(ip: &str, port: u16, timeout: Duration) -> bool {
    let Ok(addr) = format!("{ip}:{port}").parse::<std::net::SocketAddr>() else {
        return false;
    };
    std::net::TcpStream::connect_timeout(&addr, timeout).is_ok()
}

fn try_adb_connect_quick(adb_bin: &Path, tcp_target: &str) -> bool {
    let Ok(out) = Command::new(adb_bin)
        .args(["connect", tcp_target])
        .output()
    else {
        return false;
    };
    let text = format!(
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let connected_msg = text.contains("connected to") || text.contains("already connected to");
    if !connected_msg {
        return false;
    }
    // 复验设备确实处于 device 状态（非 offline/unauthorized）
    Command::new(adb_bin)
        .args(["-s", tcp_target, "get-state"])
        .output()
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "device")
        .unwrap_or(false)
}

/// 尝试为卡死在 `LIBUSB_ERROR_OVERFLOW` / `data overrun` 的 macOS USB Android 设备自动清 FIFO 并重启 ADB。
/// 返回 `true` 表示确实对至少一个 USB ADB 接口执行了抽空与重置。
pub fn try_recover_stuck_macos_usb_adb(adb_bin: &Path) -> bool {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = adb_bin;
        false
    }
    #[cfg(target_os = "macos")]
    {
        {
            let Ok(mut guard) = registry().lock() else {
                return false;
            };
            if let Some(last) = guard.last_usb_heal {
                if last.elapsed() < Duration::from_secs(20) {
                    return false;
                }
            }
            guard.last_usb_heal = Some(Instant::now());
        }

        let Some(lib_path) = find_macos_libusb_dylib() else {
            return false;
        };

        // 先停止可能卡住 USB 句柄的 adb server，再抽空手机端残留 bulk_in 字节并复位设备
        let _ = Command::new(adb_bin).arg("kill-server").output();
        std::thread::sleep(Duration::from_millis(250));

        let healed = unsafe { drain_and_reset_usb_adb_interfaces(&lib_path) };

        // 无论是否需要抽空，都以 ADB_LIBUSB=1 重新拉起干净的 adb 守护进程
        let mut start_cmd = Command::new(adb_bin);
        start_cmd.arg("start-server");
        if std::env::var_os("ADB_LIBUSB").is_none() {
            start_cmd.env("ADB_LIBUSB", "1");
        }
        let _ = start_cmd.output();
        std::thread::sleep(Duration::from_millis(800));

        if healed > 0 {
            info!(
                healed_devices = healed,
                libusb = %lib_path.display(),
                "recovered stuck macOS USB ADB device(s) by draining bulk_in FIFO and resetting USB"
            );
            true
        } else {
            false
        }
    }
}

#[cfg(target_os = "macos")]
fn find_macos_libusb_dylib() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("/opt/homebrew/lib/libusb-1.0.dylib"),
        PathBuf::from("/opt/homebrew/lib/libusb-1.0.0.dylib"),
        PathBuf::from("/usr/local/lib/libusb-1.0.dylib"),
    ];
    if let Ok(storage) = shared_protocol::WorkbenchStoragePaths::default_home() {
        candidates.push(
            storage
                .root_dir()
                .join("tools")
                .join("hdc")
                .join("libusb_shared.dylib"),
        );
    }
    candidates.into_iter().find(|p| p.is_file())
}

// ============================================================================
// macOS 原生 IP_BOUND_IF 双网卡回环中继（纯 POSIX，零 sudo）
// ============================================================================

#[cfg(target_os = "macos")]
const MACOS_IP_BOUND_IF: libc::c_int = 25;

#[cfg(target_os = "macos")]
fn list_candidate_macos_ipv4_interfaces() -> Vec<(String, u32)> {
    let mut ifaddrs: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut ifaddrs) } != 0 || ifaddrs.is_null() {
        return Vec::new();
    }
    let mut seen = std::collections::HashSet::new();
    let mut list = Vec::new();
    let mut cur = ifaddrs;
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_name.is_null() || ifa.ifa_addr.is_null() {
            continue;
        }
        let flags = ifa.ifa_flags as i32;
        if (flags & libc::IFF_UP) == 0
            || (flags & libc::IFF_RUNNING) == 0
            || (flags & libc::IFF_LOOPBACK) != 0
        {
            continue;
        }
        let sa_family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
        if sa_family != libc::AF_INET {
            continue;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .to_string();
        // 仅探测真实以太网/Wi-Fi 物理网卡 `en*`，跳过虚拟网桥、VPN 隧道与 AWDL
        if !name.starts_with("en") || !seen.insert(name.clone()) {
            continue;
        }
        let idx = unsafe { libc::if_nametoindex(ifa.ifa_name) };
        if idx > 0 {
            list.push((name, idx));
        }
    }
    unsafe { libc::freeifaddrs(ifaddrs) };
    // 优先探测非 `en0`（如外接有线网卡 `en16` / `en7`），再回退 `en0`
    list.sort_by_key(|(name, _)| (name == "en0", name.clone()));
    list
}

#[cfg(target_os = "macos")]
fn connect_tcp_bound_if(
    ip: &str,
    port: u16,
    if_idx: u32,
    timeout: Duration,
) -> std::io::Result<std::net::TcpStream> {
    use std::os::fd::FromRawFd;

    let ipv4: std::net::Ipv4Addr = ip
        .parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid ipv4"))?;

    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let idx_val: u32 = if_idx;
    let rc_bind = unsafe {
        libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            MACOS_IP_BOUND_IF,
            (&idx_val as *const u32).cast(),
            std::mem::size_of::<u32>() as libc::socklen_t,
        )
    };
    if rc_bind != 0 {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }

    // 非阻塞建连 + poll 实现精确超时控制
    let orig_flags = unsafe { libc::fcntl(fd, libc::F_GETFL, 0) };
    if orig_flags < 0
        || unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags | libc::O_NONBLOCK) } < 0
    {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }

    let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
    sin.sin_family = libc::AF_INET as libc::sa_family_t;
    sin.sin_port = port.to_be();
    sin.sin_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes(ipv4.octets()),
    };

    let rc_conn = unsafe {
        libc::connect(
            fd,
            (&sin as *const libc::sockaddr_in).cast(),
            std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if rc_conn != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINPROGRESS) {
            unsafe { libc::close(fd) };
            return Err(err);
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let wait_ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
        let pr = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
        if pr <= 0 {
            unsafe { libc::close(fd) };
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "bound-if TCP connect timed out",
            ));
        }
        let mut so_err: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let gr = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut so_err as *mut libc::c_int).cast(),
                &mut len,
            )
        };
        if gr != 0 || so_err != 0 {
            unsafe { libc::close(fd) };
            return Err(std::io::Error::from_raw_os_error(so_err));
        }
    }

    // 恢复阻塞模式供 std::io::copy 使用
    let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, orig_flags) };
    let stream = unsafe { std::net::TcpStream::from_raw_fd(fd) };
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

#[cfg(target_os = "macos")]
fn find_reachable_macos_interface(
    phone_ip: &str,
    port: u16,
    timeout: Duration,
) -> Option<(String, u32)> {
    for (name, idx) in list_candidate_macos_ipv4_interfaces() {
        if connect_tcp_bound_if(phone_ip, port, idx, timeout).is_ok() {
            return Some((name, idx));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn spawn_macos_bound_if_relay(phone_ip: String, port: u16, if_idx: u32) -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let local_port = listener.local_addr()?.port();
    std::thread::Builder::new()
        .name(format!("adb-tcp-relay-{local_port}"))
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(client) = incoming else { continue };
                let _ = client.set_nodelay(true);
                let target_ip = phone_ip.clone();
                std::thread::spawn(move || {
                    let Ok(upstream) = connect_tcp_bound_if(
                        &target_ip,
                        port,
                        if_idx,
                        Duration::from_secs(3),
                    ) else {
                        return;
                    };
                    let Ok(mut c_read) = client.try_clone() else {
                        return;
                    };
                    let Ok(mut u_write) = upstream.try_clone() else {
                        return;
                    };
                    let mut u_read = upstream;
                    let mut c_write = client;
                    let t1 = std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c_read, &mut u_write);
                        let _ = u_write.shutdown(std::net::Shutdown::Write);
                    });
                    let _ = std::io::copy(&mut u_read, &mut c_write);
                    let _ = c_write.shutdown(std::net::Shutdown::Write);
                    let _ = t1.join();
                });
            }
        })
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    Ok(local_port)
}

// ============================================================================
// macOS 动态 libusb-1.0 USB ADB FIFO 抽空与复位（零额外编译链接依赖）
// ============================================================================

#[cfg(target_os = "macos")]
#[repr(C)]
struct LibusbEndpointDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_endpoint_address: u8,
    bm_attributes: u8,
    w_max_packet_size: u16,
    b_interval: u8,
    b_refresh: u8,
    b_synch_address: u8,
    extra: *const u8,
    extra_length: libc::c_int,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct LibusbInterfaceDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    b_interface_number: u8,
    b_alternate_setting: u8,
    b_num_endpoints: u8,
    b_interface_class: u8,
    b_interface_sub_class: u8,
    b_interface_protocol: u8,
    i_interface: u8,
    endpoint: *const LibusbEndpointDescriptor,
    extra: *const u8,
    extra_length: libc::c_int,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct LibusbInterface {
    altsetting: *const LibusbInterfaceDescriptor,
    num_altsetting: libc::c_int,
}

#[cfg(target_os = "macos")]
#[repr(C)]
struct LibusbConfigDescriptor {
    b_length: u8,
    b_descriptor_type: u8,
    w_total_length: u16,
    b_num_interfaces: u8,
    b_configuration_value: u8,
    i_configuration: u8,
    bm_attributes: u8,
    max_power: u8,
    interface: *const LibusbInterface,
    extra: *const u8,
    extra_length: libc::c_int,
}

#[cfg(target_os = "macos")]
unsafe fn drain_and_reset_usb_adb_interfaces(lib_path: &Path) -> usize {
    use std::ffi::{c_int, c_uchar, c_uint, c_void, CString};

    type FnInit = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
    type FnExit = unsafe extern "C" fn(*mut c_void);
    type FnGetDeviceList =
        unsafe extern "C" fn(*mut c_void, *mut *mut *mut c_void) -> libc::ssize_t;
    type FnFreeDeviceList = unsafe extern "C" fn(*mut *mut c_void, c_int);
    type FnGetActiveConfig =
        unsafe extern "C" fn(*mut c_void, *mut *mut LibusbConfigDescriptor) -> c_int;
    type FnFreeConfig = unsafe extern "C" fn(*mut LibusbConfigDescriptor);
    type FnOpen = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int;
    type FnClose = unsafe extern "C" fn(*mut c_void);
    type FnClaim = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnRelease = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnBulk = unsafe extern "C" fn(
        *mut c_void,
        c_uchar,
        *mut c_uchar,
        c_int,
        *mut c_int,
        c_uint,
    ) -> c_int;
    type FnClearHalt = unsafe extern "C" fn(*mut c_void, c_uchar) -> c_int;
    type FnReset = unsafe extern "C" fn(*mut c_void) -> c_int;

    let Ok(cpath) = CString::new(lib_path.to_string_lossy().as_bytes()) else {
        return 0;
    };
    let handle = libc::dlopen(cpath.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
    if handle.is_null() {
        return 0;
    }

    macro_rules! load_sym {
        ($name:literal, $ty:ty) => {{
            let sym = libc::dlsym(handle, concat!($name, "\0").as_ptr().cast());
            if sym.is_null() {
                libc::dlclose(handle);
                return 0;
            }
            std::mem::transmute::<*mut c_void, $ty>(sym)
        }};
    }

    let f_init = load_sym!("libusb_init", FnInit);
    let f_exit = load_sym!("libusb_exit", FnExit);
    let f_list = load_sym!("libusb_get_device_list", FnGetDeviceList);
    let f_free_list = load_sym!("libusb_free_device_list", FnFreeDeviceList);
    let f_get_cfg = load_sym!("libusb_get_active_config_descriptor", FnGetActiveConfig);
    let f_free_cfg = load_sym!("libusb_free_config_descriptor", FnFreeConfig);
    let f_open = load_sym!("libusb_open", FnOpen);
    let f_close = load_sym!("libusb_close", FnClose);
    let f_claim = load_sym!("libusb_claim_interface", FnClaim);
    let f_release = load_sym!("libusb_release_interface", FnRelease);
    let f_bulk = load_sym!("libusb_bulk_transfer", FnBulk);
    let f_clear_halt = load_sym!("libusb_clear_halt", FnClearHalt);
    let f_reset = load_sym!("libusb_reset_device", FnReset);

    let mut ctx: *mut c_void = std::ptr::null_mut();
    if f_init(&mut ctx) != 0 || ctx.is_null() {
        libc::dlclose(handle);
        return 0;
    }

    let mut devs: *mut *mut c_void = std::ptr::null_mut();
    let count = f_list(ctx, &mut devs);
    let mut healed_count = 0usize;

    if count > 0 && !devs.is_null() {
        let mut buf = vec![0u8; 16384];
        for i in 0..(count as usize) {
            let dev = *devs.add(i);
            if dev.is_null() {
                continue;
            }
            let mut cfg_ptr: *mut LibusbConfigDescriptor = std::ptr::null_mut();
            if f_get_cfg(dev, &mut cfg_ptr) != 0 || cfg_ptr.is_null() {
                continue;
            }
            let cfg = &*cfg_ptr;
            let mut adb_match: Option<(c_int, u8, u8)> = None;
            if !cfg.interface.is_null() {
                for iface_i in 0..(cfg.b_num_interfaces as usize) {
                    let iface = &*cfg.interface.add(iface_i);
                    if iface.altsetting.is_null() || iface.num_altsetting <= 0 {
                        continue;
                    }
                    for alt_i in 0..(iface.num_altsetting as usize) {
                        let alt = &*iface.altsetting.add(alt_i);
                        // 标准 Android ADB USB 接口三元组：0xFF / 0x42 / 0x01
                        if alt.b_interface_class == 0xff
                            && alt.b_interface_sub_class == 0x42
                            && alt.b_interface_protocol == 0x01
                            && !alt.endpoint.is_null()
                        {
                            let mut bulk_in = 0u8;
                            let mut bulk_out = 0u8;
                            for ep_i in 0..(alt.b_num_endpoints as usize) {
                                let ep = &*alt.endpoint.add(ep_i);
                                if (ep.bm_attributes & 0x03) == 0x02 {
                                    if (ep.b_endpoint_address & 0x80) != 0 {
                                        bulk_in = ep.b_endpoint_address;
                                    } else {
                                        bulk_out = ep.b_endpoint_address;
                                    }
                                }
                            }
                            if bulk_in != 0 && bulk_out != 0 {
                                adb_match = Some((alt.b_interface_number as c_int, bulk_in, bulk_out));
                                break;
                            }
                        }
                    }
                    if adb_match.is_some() {
                        break;
                    }
                }
            }
            f_free_cfg(cfg_ptr);

            let Some((iface_num, bulk_in, bulk_out)) = adb_match else {
                continue;
            };
            let mut dev_handle: *mut c_void = std::ptr::null_mut();
            if f_open(dev, &mut dev_handle) != 0 || dev_handle.is_null() {
                continue;
            }
            if f_claim(dev_handle, iface_num) == 0 {
                let mut total_drained = 0usize;
                for _ in 0..64 {
                    let mut transferred: c_int = 0;
                    let r = f_bulk(
                        dev_handle,
                        bulk_in,
                        buf.as_mut_ptr(),
                        buf.len() as c_int,
                        &mut transferred,
                        100,
                    );
                    if transferred > 0 {
                        total_drained += transferred as usize;
                    }
                    if r != 0 || transferred == 0 {
                        break;
                    }
                }
                let _ = f_clear_halt(dev_handle, bulk_in);
                let _ = f_clear_halt(dev_handle, bulk_out);
                let _ = f_release(dev_handle, iface_num);
                if total_drained > 0 {
                    warn!(
                        iface_num,
                        bulk_in = format!("0x{bulk_in:02x}"),
                        drained_bytes = total_drained,
                        "drained stuck USB ADB bulk_in FIFO bytes"
                    );
                }
            }
            let _ = f_reset(dev_handle);
            f_close(dev_handle);
            healed_count += 1;
        }
        f_free_list(devs, 1);
    }

    f_exit(ctx);
    libc::dlclose(handle);
    healed_count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wlan0_ipv4_and_adb_tcp_port_cleanly() {
        let sample = "32: wlan0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1460\n    inet 10.8.207.173/21 brd 10.8.207.255 scope global wlan0\n---\n5555\n";
        let (ip, port) = parse_wlan0_ipv4_and_tcp_port(sample);
        assert_eq!(ip.as_deref(), Some("10.8.207.173"));
        assert_eq!(port, Some(5555));

        let no_port = "inet 192.168.1.42/24 scope global wlan0\n---\n\n";
        let (ip2, port2) = parse_wlan0_ipv4_and_tcp_port(no_port);
        assert_eq!(ip2.as_deref(), Some("192.168.1.42"));
        assert_eq!(port2, None);

        let loopback = "inet 127.0.0.1/8 scope host lo\n---\n5555\n";
        let (ip3, _) = parse_wlan0_ipv4_and_tcp_port(loopback);
        assert!(ip3.is_none());
    }
}
