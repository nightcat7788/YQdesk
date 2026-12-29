//! Endpoint construction (`Bbr3` + self-hosted relay priority), multi-source
//! target resolution (alias/hostname, 9-digit ID, LAN IP, `YQ1.*` ticket),
//! headless `SetVideoPaused { paused: true }` handshake, `devices`, and `doctor`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::time::Duration;

use iroh::{EndpointAddr, RelayUrl};
use serde::Serialize;
use yq_core::directory::{DeviceRow, Directory, DirectoryError, HttpDirectory};
use yq_core::discovery::{
    self, BEACON_PORT, LanDevice, lan_endpoint_addr, probe_lan, probe_targets, resolve_input,
};
use yq_core::doctor::{DoctorConfig, run_network_doctor};
use yq_core::pin::PinStore;
use yq_core::protocol::{
    Capabilities, Codec, ControlMessage, FEATURE_AUDIO, FEATURE_AUDIO_RED, FEATURE_FEC,
    FEATURE_TRUE_COLOR_444, our_features, permission,
};
use yq_core::ticket::Ticket;
use yq_core::transport::controller::{
    ConnectError, ControllerSession, PasswordInput, connect_controller_addr,
    connect_controller_report,
};
use yq_core::transport::endpoint::{
    CongestionControl, EndpointConfig, NodeEndpoint, RelayOpt, TransportError, build_endpoint,
};

use crate::config::{CliContext, current_platform};

const RELAY_QUERY_TIMEOUT: Duration = Duration::from_millis(2_200);
const LAN_SCAN_WINDOW: Duration = Duration::from_millis(650);

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliDeviceEntry {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub alias: String,
    pub platform: String,
    pub online: bool,
    pub same_account: bool,
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lan_addr: String,
}

fn normalize_short_id(raw: &str) -> Option<String> {
    let digits: String = raw
        .trim()
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '-' | '\u{2009}' | '\u{00A0}'))
        .collect();
    (digits.len() == 9 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

fn detect_local_outbound_ips() -> Vec<IpAddr> {
    let mut ips = Vec::new();
    if let Ok(sock) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        && sock.connect(("8.8.8.8", 80)).is_ok()
        && let Ok(local) = sock.local_addr()
        && !local.ip().is_unspecified()
    {
        ips.push(local.ip());
    }
    ips
}

async fn ensure_registered(ctx: &CliContext, dir: &HttpDirectory) -> Result<(), DirectoryError> {
    dir.register(
        &ctx.node_key.key,
        &ctx.device_display_name(),
        current_platform(),
        &ctx.registration_code,
    )
    .await
    .map(|_| ())
}

async fn resolve_preferred_relay(ctx: &CliContext) -> RelayOpt {
    let Ok(Some(dir)) = ctx.build_directory() else {
        return RelayOpt::Default;
    };
    let fut = async {
        match dir.relay(&ctx.node_key.key).await {
            Err(DirectoryError::Status(401)) => {
                ensure_registered(ctx, &dir).await?;
                dir.relay(&ctx.node_key.key).await
            }
            other => other,
        }
    };
    match tokio::time::timeout(RELAY_QUERY_TIMEOUT, fut).await {
        Ok(Ok(Some(url))) => {
            let trimmed = url.trim().to_owned();
            if !trimmed.is_empty() && RelayUrl::from_str(&trimmed).is_ok() {
                RelayOpt::CustomWithFallback(trimmed)
            } else {
                RelayOpt::Default
            }
        }
        _ => RelayOpt::Default,
    }
}

/// Builds a controller `NodeEndpoint` using `CongestionControl::Bbr3` and
/// self-hosted relay priority (`CustomWithFallback` -> `Default` -> `Disabled`).
pub async fn build_cli_endpoint(ctx: &CliContext) -> Result<NodeEndpoint, String> {
    let mut relay = resolve_preferred_relay(ctx).await;
    loop {
        let cfg = EndpointConfig {
            relay: relay.clone(),
            bind: None,
            accept: false,
            secret_key: Some(ctx.node_key.key.clone()),
            cc: CongestionControl::Bbr3,
        };
        match build_endpoint(&cfg).await {
            Ok(ep) => return Ok(ep),
            Err(err) => {
                let next = match (&relay, &err) {
                    (
                        RelayOpt::CustomWithFallback(_) | RelayOpt::Custom(_),
                        TransportError::Offline,
                    ) => Some(RelayOpt::Disabled),
                    (RelayOpt::CustomWithFallback(_) | RelayOpt::Custom(_), _) => {
                        Some(RelayOpt::Default)
                    }
                    (RelayOpt::Default, _) => Some(RelayOpt::Disabled),
                    (RelayOpt::Disabled, _) => None,
                };
                match next {
                    Some(n) => relay = n,
                    None => return Err(format!("初始化本地 QUIC 端点失败：{err}")),
                }
            }
        }
    }
}

async fn scan_lan(ctx: &CliContext, extra_ip: Option<IpAddr>) -> Vec<LanDevice> {
    let local_id = ctx.node_key.key.public();
    let local_ips = detect_local_outbound_ips();
    let mut targets = discovery::build_probe_targets(&local_ips, BEACON_PORT);
    if let Some(ip) = extra_ip {
        let unicast = SocketAddr::new(ip, BEACON_PORT);
        if !targets.contains(&unicast) {
            targets.insert(0, unicast);
        }
    }
    probe_targets(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        &targets,
        LAN_SCAN_WINDOW,
        Some(&local_id),
    )
    .await
    .or_else(|_| std::result::Result::<Vec<LanDevice>, ()>::Ok(Vec::new()))
    .unwrap_or_default()
}

async fn fetch_directory_rows(ctx: &CliContext) -> (Vec<DeviceRow>, bool) {
    let Ok(Some(dir)) = ctx.build_directory() else {
        return (Vec::new(), false);
    };
    if let Some(tok) = ctx.active_account_token()
        && let Ok(rows) = dir.account_devices(&tok).await
    {
        return (rows, true);
    }
    let rows = match dir.devices(&ctx.node_key.key).await {
        Ok(r) => r,
        Err(DirectoryError::Status(401)) => {
            if ensure_registered(ctx, &dir).await.is_ok() {
                dir.devices(&ctx.node_key.key).await.unwrap_or_default()
            } else {
                Vec::new()
            }
        }
        Err(_) => Vec::new(),
    };
    (rows, false)
}

/// Collects bound account devices, directory devices, recent devices, and
/// optional LAN peers.
pub async fn collect_devices(ctx: &CliContext, include_lan: bool) -> Vec<CliDeviceEntry> {
    let local_pk = ctx.node_key.key.public().to_string();
    let ((dir_rows, from_account), lan_list) = tokio::join!(fetch_directory_rows(ctx), async {
        if include_lan {
            let ips = detect_local_outbound_ips();
            probe_lan(
                &ips,
                BEACON_PORT,
                LAN_SCAN_WINDOW,
                Some(&ctx.node_key.key.public()),
            )
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        }
    });

    merge_cli_devices(
        dir_rows,
        from_account,
        &local_pk,
        &ctx.account_peers.peer_endpoint_ids,
        lan_list,
        &ctx.settings.recent_devices,
    )
}

/// Merges directory/account rows with discovered LAN peers without allowing
/// spoofed LAN `short_id` values to hijack rows that carry a non-empty
/// Ed25519 `public_key`.
pub(crate) fn merge_cli_devices(
    dir_rows: Vec<DeviceRow>,
    from_account: bool,
    local_pk: &str,
    account_peer_ids: &[String],
    lan_list: Vec<LanDevice>,
    recent_devices: &[yq_core::settings::RecentDevice],
) -> Vec<CliDeviceEntry> {
    let mut rows: Vec<(CliDeviceEntry, String)> = Vec::new();
    for row in dir_rows {
        if row.public_key.eq_ignore_ascii_case(local_pk) {
            continue;
        }
        let same_acct = from_account
            || account_peer_ids
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&row.public_key));
        let pk = row.public_key;
        rows.push((
            CliDeviceEntry {
                id: row.short_id,
                name: row.name,
                alias: row.alias,
                platform: row.platform,
                online: row.online,
                same_account: same_acct,
                source: if from_account {
                    "account".to_owned()
                } else {
                    "directory".to_owned()
                },
                lan_addr: String::new(),
            },
            pk,
        ));
    }

    for lan in lan_list {
        let lan_pk = discovery::id_from_txt(&lan.id_b64)
            .map(|id| id.to_string())
            .unwrap_or_default();
        let matched = rows.iter_mut().find(|(entry, pk)| {
            let pk_trimmed = pk.trim();
            if !pk_trimmed.is_empty() {
                !lan_pk.is_empty() && pk_trimmed.eq_ignore_ascii_case(&lan_pk)
            } else {
                !lan.short_id.is_empty() && entry.id == lan.short_id
            }
        });
        if let Some((existing, _)) = matched {
            existing.online = true;
            existing.lan_addr = lan.addr.to_string();
            continue;
        }
        let collides_existing_id =
            !lan.short_id.is_empty() && rows.iter().any(|(d, _)| d.id == lan.short_id);
        rows.push((
            CliDeviceEntry {
                id: if lan.short_id.is_empty() || collides_existing_id {
                    format!("lan:{}", lan.id_b64)
                } else {
                    lan.short_id
                },
                name: if lan.name.is_empty() {
                    lan.addr.ip().to_string()
                } else {
                    lan.name
                },
                alias: String::new(),
                platform: lan.platform,
                online: true,
                same_account: false,
                source: "lan".to_owned(),
                lan_addr: lan.addr.to_string(),
            },
            lan_pk,
        ));
    }

    let mut out: Vec<CliDeviceEntry> = rows.into_iter().map(|(e, _)| e).collect();
    for recent in recent_devices {
        if !out.iter().any(|d| d.id == recent.id) {
            out.push(CliDeviceEntry {
                id: recent.id.clone(),
                name: recent.name.clone(),
                alias: String::new(),
                platform: recent.platform.clone(),
                online: false,
                same_account: false,
                source: "recent".to_owned(),
                lan_addr: String::new(),
            });
        }
    }

    out
}

enum ResolvedDial {
    Ticket(Ticket),
    Addr { label: String, addr: EndpointAddr },
}

async fn lookup_short_id(ctx: &CliContext, short_id: &str) -> Result<EndpointAddr, String> {
    let Some(dir) = ctx.build_directory()? else {
        return Err("尚未配置目录服务器地址，无法解析 9 位设备 ID".to_owned());
    };
    let reply = match dir.lookup(&ctx.node_key.key, short_id).await {
        Ok(r) => r,
        Err(DirectoryError::Status(401)) => {
            ensure_registered(ctx, &dir)
                .await
                .map_err(|e| format!("向目录服务器注册失败：{e}"))?;
            dir.lookup(&ctx.node_key.key, short_id)
                .await
                .map_err(|e| format!("查询设备 {short_id} 失败：{e}"))?
        }
        Err(DirectoryError::Status(404)) => {
            return Err(format!(
                "未找到 9 位设备 ID：{short_id}（设备不存在或尚未上线）"
            ));
        }
        Err(e) => return Err(format!("查询设备 {short_id} 失败：{e}")),
    };
    let expected_pk = iroh::PublicKey::from_str(reply.public_key.trim())
        .map_err(|e| format!("目录服务器返回无效设备公钥：{e}"))?;
    let addr = reply
        .endpoint_addr
        .ok_or_else(|| format!("设备 {short_id} 当前离线或尚未上报可用连接地址"))?;
    if addr.id != expected_pk {
        return Err(format!(
            "安全校验失败：设备 {short_id} 发布的节点公钥与注册身份不一致"
        ));
    }
    Ok(addr)
}

async fn resolve_target(ctx: &CliContext, raw_target: &str) -> Result<ResolvedDial, String> {
    let trimmed = raw_target.trim();
    if trimmed.is_empty() {
        return Err("目标设备参数不能为空".to_owned());
    }

    // 1. Connection Ticket (`YQ1.*`)
    if trimmed.starts_with("YQ1.") {
        let ticket =
            Ticket::decode_from_string(trimmed).map_err(|e| format!("解析连接票据失败：{e}"))?;
        return Ok(ResolvedDial::Ticket(ticket));
    }

    // 2. Explicit 9-digit Short ID
    if let Some(sid) = normalize_short_id(trimmed) {
        let addr = lookup_short_id(ctx, &sid).await?;
        return Ok(ResolvedDial::Addr { label: sid, addr });
    }

    // 3. `lan:<id_b64>` or direct IP / socket literal
    if let Some(id_b64) = trimmed.strip_prefix("lan:").map(str::trim) {
        let found = scan_lan(ctx, None).await;
        if let Some(dev) = found.iter().find(|d| d.id_b64 == id_b64) {
            let addr = lan_endpoint_addr(dev).map_err(|e| e.to_string())?;
            return Ok(ResolvedDial::Addr {
                label: format!("lan:{id_b64}"),
                addr,
            });
        }
        return Err(format!("局域网未扫描到节点 lan:{id_b64}"));
    }

    let parsed_ip = trimmed
        .parse::<IpAddr>()
        .ok()
        .or_else(|| trimmed.parse::<SocketAddr>().ok().map(|s| s.ip()));
    if parsed_ip.is_some() || discovery::is_ipv6_literal(trimmed) {
        let found = scan_lan(ctx, parsed_ip).await;
        if let Some(dev) = resolve_input(trimmed, &found) {
            let addr = lan_endpoint_addr(&dev).map_err(|e| e.to_string())?;
            return Ok(ResolvedDial::Addr {
                label: dev.addr.ip().to_string(),
                addr,
            });
        }
        return Err(format!("局域网未发现地址为 {trimmed} 的在线 YQdesk 设备"));
    }

    // Names may be shared by distinct machines, including across sources.
    let ((dir_rows, _), lan) = tokio::join!(fetch_directory_rows(ctx), scan_lan(ctx, None));
    let local = ctx.node_key.key.public().to_string();
    match match_device_name(
        trimmed,
        &local,
        &dir_rows,
        &lan,
        &ctx.settings.recent_devices,
    )? {
        NameTarget::Directory { id, key } => {
            let addr = lookup_short_id(ctx, &id).await?;
            if let Some(expected) = key
                && addr.id != expected
            {
                return Err(format!("设备 {id} 的身份已变化，请重新确认设备 ID"));
            }
            Ok(ResolvedDial::Addr { label: id, addr })
        }
        NameTarget::Lan(dev) => Ok(ResolvedDial::Addr {
            label: format!("lan:{}", dev.id_b64),
            addr: lan_endpoint_addr(dev).map_err(|e| e.to_string())?,
        }),
    }
}

#[derive(Debug)]
enum NameTarget<'a> {
    Directory {
        id: String,
        key: Option<iroh::PublicKey>,
    },
    Lan(&'a LanDevice),
}

fn match_device_name<'a>(
    target: &str,
    local_pk: &str,
    directory: &[DeviceRow],
    lan: &'a [LanDevice],
    recent: &[yq_core::settings::RecentDevice],
) -> Result<NameTarget<'a>, String> {
    let needle = target.trim().to_lowercase();
    let mut exact = std::collections::BTreeMap::new();
    let mut partial = std::collections::BTreeMap::new();
    let mut consider = |names: &[&str], identity: String, candidate: NameTarget<'a>| {
        for name in names {
            let name = name.trim().to_lowercase();
            if name == needle {
                exact.entry(identity).or_insert(candidate);
                return;
            }
        }
        if names.iter().any(|n| n.to_lowercase().contains(&needle)) {
            partial.entry(identity).or_insert(candidate);
        }
    };

    let mut keys_by_id = std::collections::HashMap::new();
    for row in directory {
        let Some(id) = normalize_short_id(&row.short_id) else {
            continue;
        };
        let key = row.public_key.trim().parse::<iroh::PublicKey>().ok();
        keys_by_id.insert(id.clone(), key);
        if row.public_key.eq_ignore_ascii_case(local_pk) {
            continue;
        }
        let identity = key.map_or_else(|| format!("id:{id}"), |k| k.to_string());
        consider(
            &[&row.alias, &row.name],
            identity,
            NameTarget::Directory { id, key },
        );
    }
    // A LAN beacon's claimed short ID is not evidence of a shared identity.
    for dev in lan {
        if let Some(key) = discovery::id_from_txt(&dev.id_b64) {
            let identity = key.to_string();
            if !identity.eq_ignore_ascii_case(local_pk) {
                consider(&[&dev.name], identity, NameTarget::Lan(dev));
            }
        }
    }
    for rec in recent {
        if let Some(id) = normalize_short_id(&rec.id) {
            let key = keys_by_id.get(&id).copied().flatten();
            let identity = key.map_or_else(|| format!("id:{id}"), |k| k.to_string());
            if !identity.eq_ignore_ascii_case(local_pk) {
                consider(&[&rec.name], identity, NameTarget::Directory { id, key });
            }
        } else if let Some(lan_id) = rec.id.strip_prefix("lan:")
            && let Some(dev) = lan.iter().find(|dev| dev.id_b64 == lan_id)
            && let Some(key) = discovery::id_from_txt(lan_id)
        {
            consider(&[&rec.name], key.to_string(), NameTarget::Lan(dev));
        }
    }

    let mut matches = if exact.is_empty() { partial } else { exact }.into_values();
    match matches.len() {
        0 => Err(format!(
            "无法解析目标设备 '{target}'：请检查设备别名、9 位 ID、局域网 IP 或票据是否正确"
        )),
        1 => Ok(matches.next().expect("one matching device")),
        _ => {
            let mut ids: Vec<_> = matches
                .map(|candidate| match candidate {
                    NameTarget::Directory { id, .. } => id,
                    NameTarget::Lan(dev) => format!("lan:{}", dev.id_b64),
                })
                .collect();
            ids.sort();
            Err(format!(
                "目标名称 '{target}' 匹配到多台设备，请使用 9 位 ID 或 lan: 标识：{}",
                ids.join(", ")
            ))
        }
    }
}

fn format_connect_err(err: ConnectError) -> String {
    match err {
        ConnectError::PasswordRequired => {
            "对端需要验证码或固定访问密码，请附加 --code <验证码> 或 --password <密码>".to_owned()
        }
        ConnectError::Busy => "对端当前正忙或未开启允许远程协助".to_owned(),
        ConnectError::Expired => "连接票据已过期".to_owned(),
        ConnectError::AuthorizeTimeout => "等待对端用户点击确认超时".to_owned(),
        ConnectError::Timeout => "连接握手超时，请确认目标设备在线".to_owned(),
        other => format!("建立远控会话失败：{other}"),
    }
}

/// Resolves `raw_target`, establishes an encrypted `CONTROL` session over
/// `Bbr3` + self-hosted relay, and immediately sends
/// `ControlMessage::SetVideoPaused { paused: true }`.
pub async fn connect_headless(
    ctx: &CliContext,
    raw_target: &str,
    auth_secret: Option<&str>,
) -> Result<(NodeEndpoint, ControllerSession), String> {
    let dial = resolve_target(ctx, raw_target).await?;
    let node = build_cli_endpoint(ctx).await?;
    let caps = Capabilities {
        codecs: vec![Codec::H264 as u8],
        max_width: 1920,
        max_height: 1080,
    };
    let pins = PinStore::open(&ctx.data_dir).map_err(|e| format!("读取公钥钉扎存储失败：{e}"))?;

    let session_res = match dial {
        ResolvedDial::Ticket(ticket) => {
            connect_controller_report(&node, &ticket, caps, permission::CONTROL, None, || {}).await
        }
        ResolvedDial::Addr { label, addr } => {
            let pw = auth_secret
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| PasswordInput::new(s.to_owned()));
            let headless_features = our_features()
                & !(FEATURE_FEC | FEATURE_AUDIO | FEATURE_AUDIO_RED | FEATURE_TRUE_COLOR_444);
            connect_controller_addr(
                &node,
                &addr,
                caps,
                permission::CONTROL,
                Some((&pins, label.as_str())),
                pw.as_ref(),
                || {
                    eprintln!("等待远端设备人工确认授权…");
                },
                headless_features,
            )
            .await
        }
    };

    let session = match session_res {
        Ok(s) => s,
        Err(err) => {
            let _ = tokio::time::timeout(Duration::from_secs(1), node.endpoint.close()).await;
            return Err(format_connect_err(err));
        }
    };

    // Immediately pause video encoding on the controlled side, and while waiting
    // up to 1.5s for the peer's initial control frame, drain any initial video
    // streams so `uni_dispatcher` never head-of-line blocks `StreamKind::File`.
    let _ = session
        .send_control(ControlMessage::SetVideoPaused { paused: true })
        .await;
    let mut ready_rx = session.subscribe_control();
    let _ = tokio::time::timeout(Duration::from_millis(1_500), async {
        loop {
            tokio::select! {
                res = ready_rx.recv() => {
                    match res {
                        Ok(
                            ControlMessage::DisplayList { .. }
                            | ControlMessage::SystemHealth { .. }
                            | ControlMessage::SenderStats(_),
                        ) => break,
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                frame = session.next_frame_stream() => {
                    if let Ok(Some(f)) = frame {
                        f.abandon();
                    }
                }
            }
        }
    })
    .await;

    // Re-assert pause once peer control subscription is confirmed (compatible with older peers).
    let _ = session
        .send_control(ControlMessage::SetVideoPaused { paused: true })
        .await;

    Ok((node, session))
}

pub async fn run_devices_command(
    ctx: &CliContext,
    include_lan: bool,
    json_out: bool,
) -> Result<(), String> {
    let list = collect_devices(ctx, include_lan).await;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&list).map_err(|e| e.to_string())?
        );
        return Ok(());
    }
    if list.is_empty() {
        println!("当前未发现可用设备（可登录同账号或使用 --lan 扫描局域网）。");
        return Ok(());
    }
    println!(
        "{:<14} {:<8} {:<10} {:<10} NAME / ALIAS",
        "ID", "STATUS", "PLATFORM", "SOURCE"
    );
    for d in &list {
        let st = if d.online { "online" } else { "offline" };
        let disp = if !d.alias.is_empty() && d.alias != d.name {
            format!("{} ({})", d.alias, d.name)
        } else {
            d.name.clone()
        };
        let extra = if d.lan_addr.is_empty() {
            String::new()
        } else {
            format!(" [{}]", d.lan_addr)
        };
        println!(
            "{:<14} {:<8} {:<10} {:<10} {}{}",
            d.id, st, d.platform, d.source, disp, extra
        );
    }
    Ok(())
}

/// Returns `true` when a directory server was configured (`!server_url.is_empty()`)
/// and the diagnostic report shows that server is unreachable.
pub(crate) fn doctor_report_server_unreachable(
    server_url: &str,
    report: &yq_core::doctor::DoctorReport,
) -> bool {
    if server_url.trim().is_empty() {
        return false;
    }
    report
        .items
        .iter()
        .any(|item| item.id == "directory" && item.status.eq_ignore_ascii_case("error"))
}

pub async fn run_doctor_command(ctx: &CliContext, json_out: bool) -> Result<i32, String> {
    let cfg = DoctorConfig {
        server_url: ctx.server_url.clone(),
        registration_code: ctx.registration_code.clone(),
        account_token: ctx.active_account_token(),
        secret_key: Some(ctx.node_key.key.clone()),
        device_name: ctx.device_display_name(),
        platform: current_platform().to_owned(),
        lan_discovery_enabled: ctx.settings.lan_discovery,
        direct_physical_nic: ctx.settings.direct_physical_nic,
        ..DoctorConfig::default()
    };
    let report = run_network_doctor(cfg).await;
    let exit_code = if doctor_report_server_unreachable(&ctx.server_url, &report) {
        1
    } else {
        0
    };
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
        return Ok(exit_code);
    }
    println!(
        "诊断评级: {} — {}",
        report.grade.to_uppercase(),
        report.summary
    );
    for item in &report.items {
        println!(
            "  [{:<5}] {:<24} ({:>4} ms) {}",
            item.status.to_uppercase(),
            item.label,
            item.latency_ms,
            item.detail
        );
    }
    if !report.advice.is_empty() {
        println!("建议: {}", report.advice);
    }
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use yq_core::doctor::{DoctorItem, DoctorReport};

    #[test]
    fn duplicate_names_and_aliases_require_an_explicit_id() {
        let mut rows = ["123456789", "987654321"].map(|id| DeviceRow {
            short_id: id.into(),
            public_key: SecretKey::generate().public().to_string(),
            name: "Office".into(),
            ..Default::default()
        });
        let error = match_device_name("office", "local", &rows, &[], &[]).unwrap_err();
        assert!(error.contains("123456789") && error.contains("987654321"));
        rows[1].name = "Office-2".into();
        assert!(matches!(
            match_device_name("OFFICE", "local", &rows, &[], &[]),
            Ok(NameTarget::Directory { id, .. }) if id == "123456789"
        ));
        rows[1].alias = "office".into();
        assert!(match_device_name("Office", "local", &rows, &[], &[]).is_err());
    }

    #[test]
    fn cross_source_matches_merge_only_for_the_same_identity() {
        let key = SecretKey::generate().public();
        let directory = [DeviceRow {
            short_id: "123456789".into(),
            public_key: key.to_string(),
            name: "Lab PC".into(),
            ..Default::default()
        }];
        let mut lan = [LanDevice {
            id_b64: discovery::txt_id(&key),
            addr: "192.168.1.20:48700".parse().unwrap(),
            addrs: vec![],
            name: "Lab PC".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        }];
        let mut recent = [yq_core::settings::RecentDevice {
            id: "123 456 789".into(),
            name: "Lab PC".into(),
            platform: "windows".into(),
            last_connected_unix_ms: 0,
        }];
        assert!(matches!(
            match_device_name("lab", "local", &directory, &lan, &recent),
            Ok(NameTarget::Directory { id, key: Some(found) }) if id == "123456789" && found == key
        ));
        recent[0].id = "987654321".into();
        assert!(match_device_name("lab", "local", &directory, &lan, &recent).is_err());
        lan[0].id_b64 = discovery::txt_id(&SecretKey::generate().public());
        for query in ["lab", "Lab PC"] {
            let error = match_device_name(query, "local", &directory, &lan, &[]).unwrap_err();
            assert!(error.contains("123456789") && error.contains(&lan[0].id_b64));
        }
        lan[0].name = "Lab".into();
        assert!(matches!(
            match_device_name("lab", "local", &directory, &lan, &[]),
            Ok(NameTarget::Lan(_))
        ));
    }

    #[test]
    fn merge_cli_devices_rejects_short_id_spoofing_when_directory_has_public_key() {
        let local_pk = SecretKey::generate().public().to_string();
        let victim_id = SecretKey::generate().public();
        let attacker_id = SecretKey::generate().public();

        let dir_rows = vec![DeviceRow {
            short_id: "222222222".into(),
            public_key: victim_id.to_string(),
            name: "VictimOffice".into(),
            online: false,
            ..Default::default()
        }];
        let spoofed = LanDevice {
            id_b64: discovery::txt_id(&attacker_id),
            name: "Attacker".into(),
            platform: "windows".into(),
            short_id: "222222222".into(),
            addr: "192.168.1.99:48700".parse().unwrap(),
            addrs: vec!["192.168.1.99:48700".parse().unwrap()],
        };
        let real_victim = LanDevice {
            id_b64: discovery::txt_id(&victim_id),
            name: "VictimOffice".into(),
            platform: "windows".into(),
            short_id: String::new(),
            addr: "192.168.1.20:48700".parse().unwrap(),
            addrs: vec!["192.168.1.20:48700".parse().unwrap()],
        };

        // 1. Spoofed beacon with victim's short_id MUST NOT overwrite victim row.
        let out1 = merge_cli_devices(dir_rows.clone(), true, &local_pk, &[], vec![spoofed], &[]);
        assert_eq!(out1.len(), 2);
        let victim_row = out1.iter().find(|d| d.id == "222222222").unwrap();
        assert!(!victim_row.online);
        assert!(victim_row.lan_addr.is_empty());
        assert!(
            out1.iter()
                .any(|d| d.id == format!("lan:{}", discovery::txt_id(&attacker_id)))
        );

        // 2. Genuine beacon matching public_key merges even if short_id is empty.
        let out2 = merge_cli_devices(dir_rows, true, &local_pk, &[], vec![real_victim], &[]);
        assert_eq!(out2.len(), 1);
        assert!(out2[0].online);
        assert_eq!(out2[0].lan_addr, "192.168.1.20:48700");
    }

    #[test]
    fn doctor_report_server_unreachable_flags_error_when_server_configured() {
        let unreachable_report = DoctorReport {
            grade: "poor".into(),
            items: vec![DoctorItem {
                id: "directory".into(),
                status: "error".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(doctor_report_server_unreachable(
            "https://desktop.homedns.net",
            &unreachable_report
        ));
        assert!(!doctor_report_server_unreachable("", &unreachable_report));

        let ok_report = DoctorReport {
            grade: "good".into(),
            items: vec![DoctorItem {
                id: "directory".into(),
                status: "ok".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(!doctor_report_server_unreachable(
            "https://desktop.homedns.net",
            &ok_report
        ));
    }
}
