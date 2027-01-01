use crate::service_ipc::OwnerGnbSpec;
use std::net::Ipv4Addr;
use std::time::Duration;
use yq_core::gnb::{GnbMode, parse_and_validate_gnb_node_route};

pub(super) const MISSING: &str = "缺少兼容的 Mac 版 OpenGNB，请使用包含 GNB 的 YQdesk 构建";
pub(super) const CUSTOM: &str = "Mac 版 GNB 仅支持同账号或房间组网";
pub(super) const APPLY: &str = "请点击「保存并应用」，在 Mac 系统窗口完成虚拟网卡的管理员授权。";
pub(super) const AUTH_TIMEOUT: &str =
    "Mac 虚拟网卡授权超时。请点击「保存并应用」，在 Mac 系统窗口完成管理员授权。";
pub(super) const AUTH_FAILED: &str = "Mac 管理员授权未完成，请核对系统提示后再点击「保存并应用」。";
pub(super) const LAUNCH_FAILED: &str = "Mac 未能启动虚拟网卡助手，请检查系统提示。";
pub(super) const HANDOFF_TIMEOUT: &str = "Mac 授权程序已退出，等待虚拟网卡助手连接超时。";
const OPEN_FAILED: &str = "Mac 无法创建或识别 utun 虚拟网卡。";
const ADDRESS_FAILED: &str = "Mac 已创建虚拟网卡，但无法设置地址或启用网卡。";
const ROUTE_FAILED: &str = "Mac 已启用虚拟网卡，但无法添加 GNB 网段路由。";
const ROUTE_MISMATCH: &str = "GNB 网段未指向新建虚拟网卡，请检查其他 VPN 的路由。";
const RECEIVE_FAILED: &str = "Mac 未能从网卡助手接收并验证虚拟网卡。";
pub(super) const AUTH_MESSAGES: [&str; 10] = [
    APPLY,
    AUTH_TIMEOUT,
    AUTH_FAILED,
    LAUNCH_FAILED,
    HANDOFF_TIMEOUT,
    OPEN_FAILED,
    ADDRESS_FAILED,
    ROUTE_FAILED,
    ROUTE_MISMATCH,
    RECEIVE_FAILED,
];

fn received_fd(fd: i32) -> Result<i32, &'static str> {
    match fd {
        0.. => Ok(fd),
        -3 => Err(OPEN_FAILED),
        -4 => Err(ADDRESS_FAILED),
        -5 => Err(ROUTE_FAILED),
        _ => Err(RECEIVE_FAILED),
    }
}

// The native launcher can exit successfully before the helper connects.
fn handoff_ready(
    code: Option<i32>,
    received: bool,
    waited: Duration,
) -> Result<bool, &'static str> {
    match code {
        Some(0) if received => Ok(true),
        Some(0) if waited < Duration::from_secs(8) => Ok(false),
        Some(0) => Err(HANDOFF_TIMEOUT),
        Some(10) => Err(AUTH_FAILED),
        Some(11) => Err(LAUNCH_FAILED),
        _ => Err("Mac 虚拟网卡助手异常退出，请检查系统授权提示并重试。"),
    }
}

pub(super) fn check_config(
    mode: GnbMode,
    probe: &yq_core::gnb::GnbBinaryProbe,
) -> Result<(), String> {
    if mode == GnbMode::CustomConf {
        return Err(CUSTOM.into());
    }
    if !probe.binary_found {
        return Err(MISSING.into());
    }
    Ok(())
}

pub(super) fn lease_address(spec: &OwnerGnbSpec) -> Result<Ipv4Addr, String> {
    let pool = match GnbMode::parse(&spec.mode) {
        Some(GnbMode::Account) => 0,
        Some(GnbMode::Room) => 1,
        _ => return Err(CUSTOM.into()),
    };
    let (_, routes) = parse_and_validate_gnb_node_route(&spec.node_route)?;
    let mut nodes = std::collections::HashSet::new();
    let mut ips = std::collections::HashSet::new();
    let mut local = None;
    for route in routes {
        let [a, b, c, d] = route.virtual_ip.octets();
        if [a, b, c] != [10, 199, pool]
            || !(1..=250).contains(&d)
            || route.netmask.octets() != [255, 255, 0, 0]
            || !nodes.insert(route.node_id)
            || !ips.insert(route.virtual_ip)
        {
            return Err("GNB 路由超出当前专网或节点重复".into());
        }
        if route.node_id == spec.node_id {
            local = Some(route.virtual_ip);
        }
    }
    local
        .filter(|ip| spec.virtual_ip.parse() == Ok(*ip))
        .ok_or_else(|| "GNB 本机租约与路由表不一致".into())
}

fn fd_adapter(binary: &[u8]) -> bool {
    const MARKER: &[u8] = b"YQDESK_UTUN_FD_V1\0";
    binary.windows(MARKER.len()).any(|v| v == MARKER)
}

fn owns_route(route: &str, name: &str) -> bool {
    let mut interfaces = route
        .lines()
        .filter_map(|line| line.trim().strip_prefix("interface:"));
    !name.is_empty()
        && interfaces.next().map(str::trim) == Some(name)
        && interfaces.next().is_none()
}

#[cfg(target_os = "macos")]
pub(super) struct Tunnel {
    pub file: std::fs::File,
    pub name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reuse {
    Process,
    Tunnel,
    Neither,
}

pub(super) fn reuse(
    current: &OwnerGnbSpec,
    requested: &OwnerGnbSpec,
    apply: bool,
    map: &std::path::Path,
    interface_up: impl FnOnce() -> std::io::Result<bool>,
) -> Result<Reuse, String> {
    if current.virtual_ip != requested.virtual_ip
        || (apply && !interface_up().map_err(|e| format!("检查 Mac 虚拟网卡失败：{e}"))?)
    {
        return Ok(Reuse::Neither);
    }
    if current != requested {
        return Ok(Reuse::Tunnel);
    }
    // A poll can race initial map creation. Only repair on explicit Apply.
    if apply {
        match map.symlink_metadata() {
            Ok(m) if !m.is_file() => return Err("GNB 控制块不是普通文件".into()),
            Ok(m) if m.len() == 0 => return Ok(Reuse::Tunnel),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Reuse::Tunnel),
            Err(e) => return Err(format!("检查 GNB 控制块失败：{e}")),
            _ => {}
        }
    }
    Ok(Reuse::Process)
}

#[cfg(target_os = "macos")]
pub(super) fn probe(dir: &std::path::Path) -> yq_core::gnb::GnbBinaryProbe {
    use std::os::unix::fs::PermissionsExt;
    let mut p = yq_core::gnb::probe_gnb_in_dir(dir).unwrap_or_default();
    p.wintun_found = false;
    let executable = |path: &std::path::PathBuf| {
        path.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0 && m.len() <= 32 * 1024 * 1024)
    };
    p.binary_found = p.binary_found
        && p.gnb_ctl_exe.as_ref().is_some_and(executable)
        && p.gnb_exe.as_ref().is_some_and(|path| {
            executable(path) && std::fs::read(path).is_ok_and(|bytes| fd_adapter(&bytes))
        });
    p
}

#[cfg(target_os = "macos")]
pub(super) fn authorize(ip: Ipv4Addr, cancelled: impl Fn() -> bool) -> Result<Tunnel, String> {
    use sha2::{Digest, Sha256};
    use std::fs::{File, Permissions};
    use std::io::{ErrorKind, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    };
    use std::process::{Command, Stdio};
    use std::time::Instant;

    unsafe extern "C" {
        fn yq_receive_utun(stream: i32, name: *mut u8, capacity: u32) -> i32;
    }
    const HELPER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/yq-utun"));
    let io = |err: std::io::Error| format!("Mac 虚拟网卡初始化失败：{err}");
    let dir = tempfile::Builder::new()
        .prefix("yqdesk-")
        .rand_bytes(16)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in("/private/tmp")
        .map_err(io)?;
    let uid = dir.path().metadata().map_err(io)?.uid();
    std::fs::write(dir.path().join("helper"), HELPER).map_err(io)?;
    let listener = UnixListener::bind(dir.path().join("sock")).map_err(io)?;
    listener.set_nonblocking(true).map_err(io)?;
    let mut child = Command::new("/usr/bin/osascript")
        .args(["-e", include_str!("macos_utun.applescript")])
        .arg(dir.path())
        .arg(ip.to_string())
        .arg(uid.to_string())
        .arg(
            Sha256::digest(HELPER)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io)?;
    let start = Instant::now();
    let result = (|| {
        let mut tunnel = None;
        let mut exited_at = None;
        loop {
            if cancelled() {
                return Err("组网已停止，取消网卡授权".into());
            }
            if start.elapsed() > Duration::from_secs(120) {
                return Err(AUTH_TIMEOUT.into());
            }
            let status = child.try_wait().map_err(io)?;
            if tunnel.is_none() {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).map_err(io)?;
                        stream
                            .set_read_timeout(Some(Duration::from_secs(8)))
                            .map_err(io)?;
                        // The native receiver verifies the peer and takes exactly one SCM_RIGHTS fd.
                        let mut name = [0u8; 32];
                        let fd = unsafe {
                            yq_receive_utun(
                                stream.as_raw_fd(),
                                name.as_mut_ptr(),
                                name.len() as u32,
                            )
                        };
                        let file = unsafe { File::from_raw_fd(received_fd(fd)?) };
                        stream.write_all(b"K").map_err(io)?;
                        // route(8) can exit successfully when another VPN already owns the route.
                        let mut peer = ip.octets();
                        peer[3] = if peer[3] == 1 { 2 } else { 1 };
                        let route = Command::new("/sbin/route")
                            .args(["-n", "get", "-inet"])
                            .arg(Ipv4Addr::from(peer).to_string())
                            .output()
                            .map_err(io)?;
                        let interface = std::str::from_utf8(&name)
                            .unwrap_or_default()
                            .trim_end_matches('\0');
                        if !route.status.success()
                            || !owns_route(&String::from_utf8_lossy(&route.stdout), interface)
                        {
                            return Err(ROUTE_MISMATCH.into());
                        }
                        tunnel = Some(Tunnel {
                            file,
                            name: interface.to_owned(),
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => return Err(io(e)),
                }
            }
            // Drain a queued helper error before reporting a generic launcher exit.
            if let Some(status) = status {
                let waited = exited_at.get_or_insert_with(Instant::now).elapsed();
                if handoff_ready(status.code(), tunnel.is_some(), waited)? {
                    return tunnel.ok_or_else(|| HANDOFF_TIMEOUT.into());
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_verified_descriptors_reach_the_engine() {
        assert_eq!(received_fd(0), Ok(0));
        assert_eq!(received_fd(8), Ok(8));
        assert_eq!(received_fd(-3), Err(OPEN_FAILED));
        assert_eq!(received_fd(-4), Err(ADDRESS_FAILED));
        assert_eq!(received_fd(-5), Err(ROUTE_FAILED));
        assert_eq!(received_fd(-1), Err(RECEIVE_FAILED));
        assert_eq!(received_fd(-99), Err(RECEIVE_FAILED));
    }

    #[test]
    fn apply_repairs_only_the_broken_layer() {
        let dir = tempfile::tempdir().unwrap();
        let map = dir.path().join("gnb.map");
        let spec = OwnerGnbSpec {
            virtual_ip: "10.199.0.3".into(),
            ..Default::default()
        };
        let apply = |up| reuse(&spec, &spec, true, &map, || up);
        assert_eq!(
            reuse(&spec, &spec, false, &map, || panic!()),
            Ok(Reuse::Process)
        );
        assert_eq!(apply(Ok(true)), Ok(Reuse::Tunnel));
        std::fs::write(&map, b"").unwrap();
        assert_eq!(apply(Ok(true)), Ok(Reuse::Tunnel));
        std::fs::write(&map, b"live map").unwrap();
        assert_eq!(apply(Ok(true)), Ok(Reuse::Process));
        assert_eq!(apply(Ok(false)), Ok(Reuse::Neither));
        assert!(apply(Err(std::io::ErrorKind::Interrupted.into())).is_err());
        let mut updated = spec.clone();
        updated.listen_port = 4567;
        assert_eq!(
            reuse(&spec, &updated, false, &map, || panic!()),
            Ok(Reuse::Tunnel)
        );
        updated.virtual_ip = "10.199.1.3".into();
        assert_eq!(
            reuse(&spec, &updated, true, &map, || panic!()),
            Ok(Reuse::Neither)
        );
    }

    #[test]
    fn launcher_success_waits_for_the_verified_tunnel() {
        assert_eq!(handoff_ready(Some(0), false, Duration::ZERO), Ok(false));
        let later = Duration::from_millis(160);
        assert_eq!(handoff_ready(Some(0), false, later), Ok(false));
        assert_eq!(handoff_ready(Some(0), true, later), Ok(true));
        assert_eq!(
            handoff_ready(Some(0), false, Duration::from_secs(8)),
            Err(HANDOFF_TIMEOUT)
        );
        assert_eq!(handoff_ready(Some(10), true, later), Err(AUTH_FAILED));
        assert_eq!(handoff_ready(Some(11), false, later), Err(LAUNCH_FAILED));
        assert!(handoff_ready(None, true, later).is_err());
    }

    #[test]
    fn require_one_route_through_the_authorized_interface() {
        let route = "   destination: 10.199.0.0\n    interface: utun12\n";
        assert!(owns_route(route, "utun12"));
        assert!(!owns_route(route, "utun1"));
        assert!(!owns_route("interface: en0", "utun12"));
        assert!(!owns_route(&route.repeat(2), "utun12"));
        assert!(!owns_route("", "utun12"));
    }

    #[test]
    fn managed_adapter_required() {
        let mut probe = yq_core::gnb::GnbBinaryProbe::default();
        assert_eq!(check_config(GnbMode::Room, &probe).unwrap_err(), MISSING);
        probe.binary_found = true;
        assert!(check_config(GnbMode::Account, &probe).is_ok());
        assert_eq!(
            check_config(GnbMode::CustomConf, &probe).unwrap_err(),
            CUSTOM
        );
        assert!(!fd_adapter(b"gnb 1.7.0"));
        assert!(!fd_adapter(b"YQDESK_UTUN_FD_V10\0"));
        assert!(fd_adapter(b"gnb\0YQDESK_UTUN_FD_V1\0"));
    }

    #[test]
    fn only_the_local_member_of_the_selected_pool_can_request_a_tunnel() {
        let mut spec = OwnerGnbSpec {
            mode: "account".into(),
            node_id: 1001,
            virtual_ip: "10.199.0.1".into(),
            node_route: "1001|10.199.0.1|255.255.0.0,1002|10.199.0.2|255.255.0.0".into(),
            ..Default::default()
        };
        assert_eq!(lease_address(&spec).unwrap().octets(), [10, 199, 0, 1]);
        for route in [
            "1001|10.199.0.2|255.255.0.0",
            "1001|10.199.0.1|255.0.0.0",
            "1001|10.199.0.1|255.255.0.0,1002|10.199.0.1|255.255.0.0",
            "1001|10.199.0.1|255.255.0.0,1001|10.199.0.2|255.255.0.0",
            "1001|10.199.0.1|255.255.0.0,1002|192.168.0.2|255.255.0.0",
        ] {
            spec.node_route = route.into();
            assert!(lease_address(&spec).is_err());
        }
        spec.virtual_ip = "10.199.1.250".into();
        spec.node_route = "1001|10.199.1.250|255.255.0.0".into();
        assert!(lease_address(&spec).is_err());
        spec.mode = "room".into();
        assert_eq!(lease_address(&spec).unwrap().octets(), [10, 199, 1, 250]);
        spec.mode = "custom_conf".into();
        assert_eq!(lease_address(&spec).unwrap_err(), CUSTOM);
    }
}
