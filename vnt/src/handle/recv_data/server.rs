use anyhow::anyhow;
use std::collections::HashMap;
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
#[cfg(feature = "server_encrypt")]
use std::time::Instant;
#[cfg(any(
    feature = "server_encrypt",
    all(feature = "integrated_tun", target_os = "android")
))]
use std::time::Duration;

use crossbeam_utils::atomic::AtomicCell;
use packet::icmp::{icmp, Kind};
use packet::ip::ipv4;
use packet::ip::ipv4::packet::IpV4Packet;
#[cfg(all(feature = "integrated_tun", target_os = "android"))]
use parking_lot::Condvar;
use parking_lot::Mutex;
use protobuf::Message;

use crate::channel::context::ChannelContext;
use crate::channel::{Route, RouteKey};
use crate::cipher::Cipher;
#[cfg(feature = "server_encrypt")]
use crate::cipher::RsaCipher;
use crate::external_route::ExternalRoute;
use crate::handle::callback::{ErrorInfo, ErrorType, HandshakeInfo, RegisterInfo, VntCallback};
#[cfg(feature = "server_encrypt")]
use crate::handle::handshaker;
use crate::handle::handshaker::Handshake;
use crate::handle::recv_data::PacketHandler;
use crate::handle::{registrar, BaseConfigInfo, ConnectStatus, CurrentDeviceInfo, PeerDeviceInfo};
use crate::nat::NatTest;
use crate::proto::message::{DeviceList, HandshakeResponse, RegistrationResponse};
use crate::protocol::body::ENCRYPTION_RESERVED;
use crate::protocol::control_packet::{self, ControlPacket};
use crate::protocol::error_packet::InErrorPacket;
use crate::protocol::{ip_turn_packet, service_packet, NetPacket, Protocol, MAX_TTL};
use crate::tun_tap_device::vnt_device::DeviceWrite;
use crate::util::{run_hook, HookInfo};
use crate::{proto, PeerClientInfo};

/// 处理来源于服务端的包
#[derive(Clone)]
pub struct ServerPacketHandler<Call, Device> {
    #[cfg(feature = "server_encrypt")]
    rsa_cipher: Arc<Mutex<Option<RsaCipher>>>,
    server_cipher: Cipher,
    current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
    device: Device,
    device_map: Arc<Mutex<(u16, HashMap<Ipv4Addr, PeerDeviceInfo>)>>,
    config_info: BaseConfigInfo,
    nat_test: NatTest,
    callback: Call,
    #[cfg(feature = "server_encrypt")]
    up_key_time: Arc<AtomicCell<Instant>>,
    external_route: ExternalRoute,
    handshake: Handshake,
    #[cfg(feature = "integrated_tun")]
    tun_device_helper: crate::tun_tap_device::tun_create_helper::TunDeviceHelper,
    // Android：子网路由变化后重建 VPN 接口的节流器（200ms 合并窗口）
    #[cfg(all(feature = "integrated_tun", target_os = "android"))]
    route_rebuild: RouteRebuildThrottle<Call>,
    // Android：串行化“重建 VPN 接口”，避免主流程与节流线程同时 establish
    #[cfg(all(feature = "integrated_tun", target_os = "android"))]
    tun_rebuild_serial: Arc<Mutex<()>>,
}

impl<Call: VntCallback, Device> ServerPacketHandler<Call, Device> {
    pub fn new(
        #[cfg(feature = "server_encrypt")] rsa_cipher: Arc<Mutex<Option<RsaCipher>>>,
        server_cipher: Cipher,
        current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
        device: Device,
        device_map: Arc<Mutex<(u16, HashMap<Ipv4Addr, PeerDeviceInfo>)>>,
        config_info: BaseConfigInfo,
        nat_test: NatTest,
        callback: Call,
        external_route: ExternalRoute,
        handshake: Handshake,
        #[cfg(feature = "integrated_tun")]
        tun_device_helper: crate::tun_tap_device::tun_create_helper::TunDeviceHelper,
    ) -> Self {
        #[cfg(all(feature = "integrated_tun", target_os = "android"))]
        let tun_rebuild_serial = Arc::new(Mutex::new(()));
        #[cfg(all(feature = "integrated_tun", target_os = "android"))]
        let route_rebuild = RouteRebuildThrottle::new(AndroidTunRebuildCtx {
            mtu: config_info.mtu,
            allow_wire_guard: config_info.allow_wire_guard,
            current_device: current_device.clone(),
            external_route: external_route.clone(),
            callback: callback.clone(),
            tun_device_helper: tun_device_helper.clone(),
            serial: tun_rebuild_serial.clone(),
        });
        Self {
            #[cfg(feature = "server_encrypt")]
            rsa_cipher,
            server_cipher,
            current_device,
            device,
            device_map,
            config_info,
            nat_test,
            callback,
            #[cfg(feature = "server_encrypt")]
            up_key_time: Arc::new(AtomicCell::new(
                Instant::now()
                    .checked_sub(Duration::from_secs(60))
                    .unwrap_or(Instant::now()),
            )),
            external_route,
            handshake,
            #[cfg(feature = "integrated_tun")]
            tun_device_helper,
            #[cfg(all(feature = "integrated_tun", target_os = "android"))]
            route_rebuild,
            #[cfg(all(feature = "integrated_tun", target_os = "android"))]
            tun_rebuild_serial,
        }
    }
}

impl<Call: VntCallback, Device: DeviceWrite> PacketHandler for ServerPacketHandler<Call, Device> {
    fn handle(
        &self,
        mut net_packet: NetPacket<&mut [u8]>,
        _extend: NetPacket<&mut [u8]>,
        route_key: RouteKey,
        context: &ChannelContext,
        current_device: &CurrentDeviceInfo,
    ) -> anyhow::Result<()> {
        if !current_device.is_server_addr(route_key.addr) {
            //拦截不是服务端的流量
            log::warn!(
                "route_key={:?},不是来源于服务端地址{}",
                route_key,
                current_device.connect_server
            );
        }
        context
            .route_table
            .update_read_time(&net_packet.source(), &route_key);
        if net_packet.protocol() == Protocol::Error
            && net_packet.transport_protocol() == {
                #[cfg(any(target_os = "ios", target_os = "tvos"))]
                {
                    let protocol_value: u8 = crate::protocol::error_packet::Protocol::NoKey.into();
                    protocol_value
                }
                #[cfg(not(any(target_os = "ios", target_os = "tvos")))]
                {
                    crate::protocol::error_packet::Protocol::NoKey.into()
                }
            }
        {
            //服务端通知客户端上传密钥
            #[cfg(feature = "server_encrypt")]
            {
                let mutex_guard = self.rsa_cipher.lock();
                if let Some(rsa_cipher) = mutex_guard.as_ref() {
                    let last = self.up_key_time.load();
                    if last.elapsed() < Duration::from_secs(1)
                        || self
                            .up_key_time
                            .compare_exchange(last, Instant::now())
                            .is_err()
                    {
                        //短时间不重复上传服务端密钥
                        return Ok(());
                    }
                    if let Some(key) = self.server_cipher.key() {
                        log::info!("上传密钥到服务端:{:?}", route_key);
                        let packet = handshaker::secret_handshake_request_packet(
                            rsa_cipher,
                            self.config_info.token.clone(),
                            key,
                        )?;
                        context.send_by_key(&packet, route_key)?;
                    }
                }
            }
            return Ok(());
        } else if net_packet.protocol() == Protocol::Service
            && net_packet.transport_protocol() == {
                #[cfg(any(target_os = "ios", target_os = "tvos"))]
                {
                    let protocol_value: u8 = service_packet::Protocol::HandshakeResponse.into();
                    protocol_value
                }
                #[cfg(not(any(target_os = "ios", target_os = "tvos")))]
                {
                    service_packet::Protocol::HandshakeResponse.into()
                }
            }
        {
            let response = HandshakeResponse::parse_from_bytes(net_packet.payload())
                .map_err(|e| anyhow!("HandshakeResponse {:?}", e))?;
            log::info!("握手响应:{:?},{}", route_key, response);
            //设置为默认通道
            context.set_default_route_key(route_key);
            //如果开启了加密，则发送加密握手请求
            #[cfg(feature = "server_encrypt")]
            if let Some(key) = self.server_cipher.key() {
                {
                    let guard = self.rsa_cipher.lock();
                    if let Some(rsa_cipher) = guard.as_ref() {
                        if rsa_cipher.finger() == &response.key_finger {
                            let packet = handshaker::secret_handshake_request_packet(
                                rsa_cipher,
                                self.config_info.token.clone(),
                                key,
                            )?;
                            drop(guard);
                            context.send_by_key(&packet, route_key)?;
                            return Ok(());
                        }
                        log::warn!(
                            "拒绝服务端密钥对变化,原指纹:{:?}，新指纹:{:?}，addr:{:?}",
                            rsa_cipher.finger(),
                            response.key_finger,
                            route_key
                        );
                        return Ok(());
                    }
                    drop(guard);
                }
                let rsa_cipher = RsaCipher::new(&response.public_key)?;
                if rsa_cipher.finger() != &response.key_finger {
                    log::info!(
                        "服务端密钥和指纹不匹 配拒绝握手,指纹1:{:?}，指纹2:{:?}",
                        rsa_cipher.finger(),
                        response.key_finger
                    );
                    return Ok(());
                }
                let handshake_info = HandshakeInfo::new(
                    rsa_cipher.public_key()?.clone(),
                    response.key_finger,
                    response.version,
                );
                log::info!("加密握手请求:{:?}", handshake_info);

                if self.callback.handshake(handshake_info) {
                    let packet = handshaker::secret_handshake_request_packet(
                        &rsa_cipher,
                        self.config_info.token.clone(),
                        key,
                    )?;
                    context.send_by_key(&packet, route_key)?;
                    self.rsa_cipher.lock().replace(rsa_cipher);
                }
                return Ok(());
            }
            #[cfg(feature = "server_encrypt")]
            if let Ok(rsa_cipher) = RsaCipher::new(&response.public_key) {
                self.rsa_cipher.lock().replace(rsa_cipher);
            }
            let handshake_info = HandshakeInfo::new_no_secret(response.version);
            if self.callback.handshake(handshake_info) {
                //没有加密，则发送注册请求
                self.register(current_device, context, route_key)?;
            }

            return Ok(());
        }
        // 服务端地址回显响应不带加密上下文，且 TCP/WS 控制连接时 route_key.index() 不是 UDP 主端口索引，需按控制协议区分更新
        let addr_response_protocol: u8 = control_packet::Protocol::AddrResponse.into();
        if !net_packet.is_encrypt()
            && net_packet.protocol() == Protocol::Control
            && net_packet.transport_protocol() == addr_response_protocol
        {
            if !current_device.is_server_addr(route_key.addr) {
                log::warn!("忽略非服务端地址的未加密AddrResponse:{:?}", route_key.addr);
                return Ok(());
            }
            let addr_packet = control_packet::AddrPacket::new(net_packet.payload())?;
            let ip = addr_packet.ipv4();
            let port = addr_packet.port();
            if self.nat_test.update_addr(route_key.index(), ip, port) {
                log::info!("服务端回显公网地址:{ip}:{port},index={}", route_key.index());
            }
            return Ok(());
        }
        //服务端数据解密
        self.server_cipher.decrypt_ipv4(&mut net_packet)?;
        match net_packet.protocol() {
            Protocol::Service => {
                self.service(context, current_device, net_packet, route_key)?;
            }
            Protocol::Error => {
                self.error(context, current_device, net_packet, route_key)?;
            }
            Protocol::Control => {
                self.control(context, current_device, net_packet, route_key)?;
            }
            Protocol::IpTurn => {
                match ip_turn_packet::Protocol::from(net_packet.transport_protocol()) {
                    ip_turn_packet::Protocol::Ipv4 => {
                        let ipv4 = IpV4Packet::new(net_packet.payload())?;
                        match ipv4.protocol() {
                            ipv4::protocol::Protocol::Icmp => {
                                if ipv4.destination_ip() == current_device.virtual_ip {
                                    let icmp_packet = icmp::IcmpPacket::new(ipv4.payload())?;
                                    if icmp_packet.kind() == Kind::EchoReply {
                                        //网关ip ping的回应
                                        self.device.write(net_packet.payload())?;
                                        return Ok(());
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    ip_turn_packet::Protocol::WGIpv4 => {
                        if self.config_info.allow_wire_guard {
                            self.device.write(net_packet.payload())?;
                        }
                    }
                    ip_turn_packet::Protocol::Ipv4Broadcast => {}
                    ip_turn_packet::Protocol::Unknown(_) => {}
                }
            }
            Protocol::OtherTurn => {}
            Protocol::Unknown(_) => {}
        }
        Ok(())
    }
}

impl<Call: VntCallback, Device: DeviceWrite> ServerPacketHandler<Call, Device> {
    fn service(
        &self,
        context: &ChannelContext,
        current_device: &CurrentDeviceInfo,
        net_packet: NetPacket<&mut [u8]>,
        route_key: RouteKey,
    ) -> anyhow::Result<()> {
        match service_packet::Protocol::from(net_packet.transport_protocol()) {
            service_packet::Protocol::RegistrationResponse => {
                let response = RegistrationResponse::parse_from_bytes(net_packet.payload())
                    .map_err(|e| {
                        io::Error::new(
                            io::ErrorKind::Other,
                            format!("RegistrationResponse {:?}", e),
                        )
                    })?;
                let virtual_ip = Ipv4Addr::from(response.virtual_ip);
                let virtual_netmask = Ipv4Addr::from(response.virtual_netmask);
                let virtual_gateway = Ipv4Addr::from(response.virtual_gateway);
                let virtual_network =
                    Ipv4Addr::from(response.virtual_ip & response.virtual_netmask);
                let register_info = RegisterInfo::new(virtual_ip, virtual_netmask, virtual_gateway);
                log::info!("注册成功：{:?}", register_info);
                // 被服务端忽略的本机上报网段：顺带在本次下发的设备列表里找出占用同一网段的对端节点，
                // 便于 --info / 日志直接指明是与哪个虚拟IP的节点冲突(管理员手动停用时则无对端)
                let mut ignored_list: Vec<(u32, u32, Option<u32>)> = Vec::new();
                for subnet in response.ignored_out_ips.iter() {
                    let network = subnet.network & subnet.mask;
                    let mask = subnet.mask;
                    let mut owner: Option<u32> = None;
                    for dev in response.device_info_list.iter() {
                        // device_status: 0 在线, 非 0 离线；离线的设备不视为占用网段
                        if dev.device_status != 0 {
                            continue;
                        }
                        if dev
                            .out_ips
                            .iter()
                            .any(|s| s.mask == mask && (s.network & s.mask) == network)
                        {
                            owner = Some(dev.virtual_ip);
                            break;
                        }
                    }
                    ignored_list.push((network, mask, owner));
                }
                self.external_route.set_ignored_out_ips(ignored_list.clone());
                if !ignored_list.is_empty() {
                    let ignored: Vec<String> = ignored_list
                        .iter()
                        .map(|(network, mask, owner)| match owner {
                            Some(ip) => format!(
                                "{}/{} [与节点 {} 冲突]",
                                Ipv4Addr::from(*network),
                                mask.count_ones(),
                                Ipv4Addr::from(*ip)
                            ),
                            None => format!("{}/{}", Ipv4Addr::from(*network), mask.count_ones()),
                        })
                        .collect();
                    log::warn!("以下子网网段与同组其他客户端冲突，服务端已忽略：{:?}", ignored);
                }
                if self.callback.register(register_info) {
                    let route = Route::from_default_rt(route_key, 1);
                    context
                        .route_table
                        .add_route_if_absent(virtual_gateway, route);
                    let public_ip = response.public_ip.into();
                    let public_port = response.public_port as u16;
                    if route_key.protocol().is_udp() {
                        self.nat_test
                            .update_addr(route_key.index(), public_ip, public_port);
                    } else {
                        // TCP/WS 注册连接的端口不是主 UDP 端口，只记录公网 IP；UDP 端口由 AddrRequest 回显更新
                        self.nat_test.update_public_ip(public_ip);
                    }
                    if route_key.protocol().is_tcp() {
                        log::info!("更新公网tcp端口 {public_port}");
                        self.nat_test.update_tcp_port(public_port);
                    }
                    let old = current_device;
                    let mut cur = *current_device;
                    loop {
                        let mut new_current_device = cur;
                        new_current_device.update(virtual_ip, virtual_netmask, virtual_gateway);
                        new_current_device.virtual_ip = virtual_ip;
                        new_current_device.virtual_netmask = virtual_netmask;
                        new_current_device.virtual_gateway = virtual_gateway;
                        new_current_device.status = ConnectStatus::Connected;
                        if let Err(c) = self
                            .current_device
                            .compare_exchange(cur, new_current_device)
                        {
                            cur = c;
                        } else {
                            break;
                        }
                    }

                    if old.virtual_ip != virtual_ip
                        || old.virtual_gateway != virtual_gateway
                        || old.virtual_netmask != virtual_netmask
                    {
                        if old.virtual_ip != Ipv4Addr::UNSPECIFIED {
                            log::info!("ip发生变化,old:{:?},response={:?}", old, response);
                        }
                        let device_config = crate::handle::callback::DeviceConfig::new(
                            #[cfg(feature = "integrated_tun")]
                            #[cfg(target_os = "windows")]
                            self.config_info.tap,
                            #[cfg(feature = "integrated_tun")]
                            #[cfg(any(
                                target_os = "windows",
                                target_os = "linux",
                                target_os = "macos"
                            ))]
                            self.config_info.device_name.clone(),
                            self.config_info.mtu,
                            virtual_ip,
                            virtual_netmask,
                            virtual_gateway,
                            virtual_network,
                            self.external_route.to_route(),
                        );
                        #[cfg(not(feature = "integrated_tun"))]
                        self.callback.create_device(device_config);
                        #[cfg(feature = "integrated_tun")]
                        {
                            // Android 的停止/重建统一在 rebuild_android_tun_device 内部完成
                            #[cfg(not(target_os = "android"))]
                            self.tun_device_helper.stop();
                            #[cfg(any(
                                target_os = "windows",
                                target_os = "linux",
                                target_os = "macos"
                            ))]
                            match crate::tun_tap_device::create_device(
                                device_config,
                                &self.callback,
                            ) {
                                Ok(device) => {
                                    let tun_info = crate::handle::callback::DeviceInfo::new(
                                        device.name().unwrap_or("unknown".into()),
                                        "".into(),
                                    );
                                    log::info!("tun信息{:?}", tun_info);
                                    self.callback.create_tun(tun_info);
                                    self.tun_device_helper
                                        .start(device, self.config_info.allow_wire_guard)?;
                                }
                                Err(e) => {
                                    log::error!("{:?}", e);
                                    self.callback.error(e);
                                }
                            }
                            #[cfg(target_os = "android")]
                            {
                                // 虚拟IP变化必须立即生效；与“子网路由变化重建”共用同一把串行锁
                                let _serial = self.tun_rebuild_serial.lock();
                                rebuild_android_tun_device(
                                    self.config_info.mtu,
                                    self.config_info.allow_wire_guard,
                                    virtual_ip,
                                    virtual_netmask,
                                    virtual_gateway,
                                    virtual_network,
                                    &self.external_route,
                                    &self.callback,
                                    &self.tun_device_helper,
                                );
                            }
                        }
                    }
                    self.set_device_info_list(response.device_info_list, response.epoch as _);
                    if old.status.offline() {
                        self.run_hook(
                            "up",
                            Some(route_key),
                            context
                                .local_port_by_key(&route_key)
                                .or_else(|| context.default_local_port()),
                            None,
                            Some(virtual_ip),
                            None,
                            "registered",
                        );
                        self.callback.success();
                    }
                }
            }
            service_packet::Protocol::PushDeviceList => {
                let response = DeviceList::parse_from_bytes(net_packet.payload()).map_err(|e| {
                    io::Error::new(io::ErrorKind::Other, format!("PushDeviceList {:?}", e))
                })?;
                self.set_device_info_list(response.device_info_list, response.epoch as _);
            }
            service_packet::Protocol::SecretHandshakeResponse => {
                log::info!("SecretHandshakeResponse");
                //加密握手结束，发送注册数据
                self.register(current_device, context, route_key)?;
            }
            _ => {
                log::warn!(
                    "service_packet::Protocol::Unknown = {:?}",
                    net_packet.head()
                );
            }
        }
        Ok(())
    }
    fn set_device_info_list(&self, device_info_list: Vec<proto::message::DeviceInfo>, epoch: u16) {
        let my_ip = self.current_device.load().virtual_ip;
        let ip_list: Vec<PeerDeviceInfo> = device_info_list
            .into_iter()
            .map(|info| {
                let out_ips = info
                    .out_ips
                    .iter()
                    .map(|subnet| (subnet.network, subnet.mask))
                    .collect::<Vec<(u32, u32)>>();
                PeerDeviceInfo::new(
                    Ipv4Addr::from(info.virtual_ip),
                    info.name,
                    info.device_status as u8,
                    info.client_secret,
                    info.client_secret_hash,
                    info.wireguard,
                    out_ips,
                )
            })
            .collect();
        {
            let mut dev = self.device_map.lock();
            //这里可能会收到旧的消息，但是随着时间推移总会收到新的
            dev.0 = epoch;
            dev.1.clear();
            for info in ip_list.clone() {
                dev.1.insert(info.virtual_ip, info);
            }
        }
        //汇总其他客户端上报的子网路由：目标网段 -> 对端虚拟ip
        //本机自己上报的子网代理网段（含自动上报的本机LAN、手动上报的其它网段）：
        //服务端在设备注册时只保证"同一网段全组仅一台设备下发"，本机某网段被停用时，
        //占用该网段的对端会把它下发回来；若本机接受该条路由，访问自身网段会被绕行到对端，
        //相当于本机网段被对端劫持，因此凡与本机上报网段重叠的下发路由逐条剔除，其余照常接受。
        let my_out_ips: Vec<(u32, u32)> = self
            .config_info
            .out_ips
            .iter()
            .filter(|(_, mask)| *mask != 0)
            .map(|(network, mask)| (*mask & *network, *mask))
            .collect();
        let mut peer_routes = Vec::new();
        //关闭"自动应用其他节点上报的子网路由"后，不再自动添加这些路由(此时只保留 -i 手动设置的入站网段)
        if self.config_info.auto_peer_route {
            for info in ip_list.iter() {
                if info.virtual_ip == my_ip {
                    //跳过本机自己上报的网段
                    continue;
                }
                for (network, mask) in info.out_ips.iter() {
                    if *mask == 0 {
                        continue;
                    }
                    let net = *mask & *network;
                    //按掩码归一化后与本机任一上报网段有地址重叠，即认定冲突并丢弃该条
                    if my_out_ips
                        .iter()
                        .any(|(dest, m)| (*m & *mask) & *dest == (*m & *mask) & net)
                    {
                        log::warn!(
                            "服务端下发的子网路由 {}/{} 与本机上报网段重叠，已丢弃该条(目标节点 {})",
                            Ipv4Addr::from(net),
                            mask.count_ones(),
                            info.virtual_ip
                        );
                        continue;
                    }
                    peer_routes.push((net, *mask, info.virtual_ip));
                }
            }

        }
        let (added, removed) = self.external_route.set_peer_routes(peer_routes);
        self.sync_system_route(&added, &removed);
        self.callback.peer_client_list(
            ip_list
                .into_iter()
                .map(|v| PeerClientInfo::new(v.virtual_ip, v.name, v.status, v.client_secret))
                .collect(),
        );
    }
    /// 把服务端下发的其他客户端子网路由同步到系统路由表(仅 linux)
    #[cfg(all(feature = "integrated_tun", target_os = "linux"))]
    fn sync_system_route(&self, added: &[(u32, u32)], removed: &[(u32, u32)]) {
        if added.is_empty() && removed.is_empty() {
            return;
        }
        let device_name = self
            .config_info
            .device_name
            .clone()
            .unwrap_or_else(|| "vnt-tun".to_string());
        for (network, mask) in added {
            let dest = Ipv4Addr::from(*network);
            let netmask = Ipv4Addr::from(*mask);
            match crate::tun_tap_device::add_route(&device_name, dest, netmask) {
                Ok(_) => log::info!(
                    "已下发子网路由 {}/{} dev {}",
                    dest,
                    u32::from(netmask).count_ones(),
                    device_name
                ),
                Err(e) => log::warn!("添加子网路由失败 {}/{} {:?}", dest, u32::from(netmask).count_ones(), e),
            }
        }
        for (network, mask) in removed {
            let dest = Ipv4Addr::from(*network);
            let netmask = Ipv4Addr::from(*mask);
            if let Err(e) = crate::tun_tap_device::delete_route(&device_name, dest, netmask) {
                log::warn!("删除子网路由失败 {}/{} {:?}", dest, u32::from(netmask).count_ones(), e);
            }
        }
    }
    /// 把服务端下发的其他客户端子网路由同步到系统路由表(仅 windows)
    #[cfg(all(feature = "integrated_tun", target_os = "windows"))]
    fn sync_system_route(&self, added: &[(u32, u32)], removed: &[(u32, u32)]) {
        if added.is_empty() && removed.is_empty() {
            return;
        }
        let device_name = self
            .config_info
            .device_name
            .clone()
            .unwrap_or_else(|| "vnt-tun".to_string());
        let route_index = match crate::channel::socket::get_interface(device_name.clone()) {
            Ok((iface, _ip)) => iface.index,
            Err(e) => {
                log::warn!("无法获取网卡 {} 的接口索引，已跳过子网路由同步: {:?}", device_name, e);
                return;
            }
        };
        for (network, mask) in added {
            let dest = Ipv4Addr::from(*network);
            let netmask = Ipv4Addr::from(*mask);
            match crate::tun_tap_device::add_route(route_index, dest, netmask) {
                Ok(_) => log::info!("已下发子网路由 {}/{} if {}", dest, u32::from(netmask).count_ones(), route_index),
                Err(e) => log::warn!("添加子网路由失败 {}/{} {:?}", dest, u32::from(netmask).count_ones(), e),
            }
        }
        for (network, mask) in removed {
            let dest = Ipv4Addr::from(*network);
            let netmask = Ipv4Addr::from(*mask);
            if let Err(e) = crate::tun_tap_device::delete_route(route_index, dest, netmask) {
                log::warn!("删除子网路由失败 {}/{} {:?}", dest, u32::from(netmask).count_ones(), e);
            }
        }
    }
    /// 把服务端下发的其他客户端子网路由同步到系统路由表(仅 android)
    ///
    /// Android 的全网流量必须走 VpnService，而 VpnService.Builder.addRoute 只能在
    /// establish() 之前声明、接口建立后无法再增删路由；因此不能像 Linux/Windows 那样
    /// 直接下发 route 命令，只能“重建一次 VPN 接口”，把最新的“手动入站网段 + 已下发子网路由”
    /// 重新声明进去。重建代价较高（App 侧要重新 establish），这里走 200ms 合并窗口，
    /// 把一波设备上下线/网段变更合并成一次重建。
    #[cfg(all(feature = "integrated_tun", target_os = "android"))]
    fn sync_system_route(&self, added: &[(u32, u32)], removed: &[(u32, u32)]) {
        if added.is_empty() && removed.is_empty() {
            return;
        }
        log::info!(
            "安卓子网路由变化 added={:?} removed={:?}，进入 {}ms 合并窗口后重建 VPN 接口",
            added,
            removed,
            ANDROID_ROUTE_REBUILD_THROTTLE_MS
        );
        self.route_rebuild.request();
    }
    #[cfg(not(all(
        feature = "integrated_tun",
        any(target_os = "linux", target_os = "windows", target_os = "android")
    )))]
    fn sync_system_route(&self, _added: &[(u32, u32)], _removed: &[(u32, u32)]) {}
    fn register(
        &self,
        current_device: &CurrentDeviceInfo,
        context: &ChannelContext,
        route_key: RouteKey,
    ) -> anyhow::Result<()> {
        if current_device.status.online() {
            log::info!("已连接的不需要注册，{:?}", self.config_info);
            return Ok(());
        }
        //设置为默认通道
        context.set_default_route_key(route_key);
        let token = self.config_info.token.clone();
        let device_id = self.config_info.device_id.clone();
        let name = self.config_info.name.clone();
        let client_secret = self
            .config_info
            .client_secret_hash
            .as_ref()
            .map(|v| v.as_ref());
        let mut ip = self.config_info.ip;
        if ip.is_none() {
            ip = Some(current_device.virtual_ip)
        }
        let response = registrar::registration_request_packet(
            &self.server_cipher,
            token,
            device_id,
            name,
            ip,
            false,
            false,
            client_secret,
            self.config_info.out_ips.as_slice(),
        )?;
        log::info!("发送注册请求，{:?}", self.config_info);
        //注册请求只发送到默认通道
        context.send_default(&response, current_device.connect_server)?;
        Ok(())
    }
    fn error(
        &self,
        context: &ChannelContext,
        _current_device: &CurrentDeviceInfo,
        net_packet: NetPacket<&mut [u8]>,
        route_key: RouteKey,
    ) -> io::Result<()> {
        match InErrorPacket::new(net_packet.transport_protocol(), net_packet.payload())? {
            InErrorPacket::TokenError => {
                // token错误，可能是服务端设置了白名单
                let err = ErrorInfo::new(ErrorType::TokenError);
                self.callback.error(err);
            }
            InErrorPacket::Disconnect => {
                crate::handle::change_status(&self.current_device, ConnectStatus::Connecting);
                let err = ErrorInfo::new(ErrorType::Disconnect);
                self.callback.error(err);
                self.run_hook(
                    "down",
                    Some(route_key),
                    context
                        .local_port_by_key(&route_key)
                        .or_else(|| context.default_local_port()),
                    None,
                    Some(_current_device.virtual_ip),
                    None,
                    "server_disconnect",
                );
                //掉线epoch要归零
                {
                    let mut dev = self.device_map.lock();
                    dev.0 = 0;
                    drop(dev);
                }
                self.handshake
                    .send(context, self.config_info.server_secret, route_key.addr)?;
                // self.register(current_device, context, route_key)?;
            }
            InErrorPacket::AddressExhausted => {
                // 地址用尽
                let err = ErrorInfo::new(ErrorType::AddressExhausted);
                self.callback.error(err);
            }
            InErrorPacket::OtherError(e) => {
                let err = ErrorInfo::new_msg(ErrorType::Unknown, e.message()?);
                self.callback.error(err);
            }
            InErrorPacket::IpAlreadyExists => {
                let err = ErrorInfo::new(ErrorType::IpAlreadyExists);
                self.callback.error(err);
            }
            InErrorPacket::InvalidIp => {
                let err = ErrorInfo::new(ErrorType::InvalidIp);
                self.callback.error(err);
            }
            InErrorPacket::NoKey => {
                //这个类型最开头已经处理过，这里忽略
            }
        }
        Ok(())
    }
    fn control(
        &self,
        context: &ChannelContext,
        current_device: &CurrentDeviceInfo,
        net_packet: NetPacket<&mut [u8]>,
        route_key: RouteKey,
    ) -> anyhow::Result<()> {
        match ControlPacket::new(net_packet.transport_protocol(), net_packet.payload())? {
            ControlPacket::PongPacket(pong_packet) => {
                let current_time = crate::handle::now_time() as u16;
                if current_time < pong_packet.time() {
                    return Ok(());
                }
                let metric = net_packet.source_ttl() - net_packet.ttl() + 1;
                let rt = (current_time - pong_packet.time()) as i64;
                let route = Route::from(route_key, metric, rt);
                context.route_table.add_route(net_packet.source(), route);
                let epoch = self.device_map.lock().0;
                if pong_packet.epoch() != epoch {
                    //纪元不一致，可能有新客户端连接，向服务端拉取客户端列表
                    let mut poll_device = NetPacket::new_encrypt([0; 12 + ENCRYPTION_RESERVED])?;
                    poll_device.set_source(current_device.virtual_ip);
                    poll_device.set_destination(current_device.virtual_gateway);
                    poll_device.set_default_version();
                    poll_device.set_gateway_flag(true);
                    poll_device.first_set_ttl(MAX_TTL);
                    poll_device.set_protocol(Protocol::Service);
                    poll_device
                        .set_transport_protocol(service_packet::Protocol::PullDeviceList.into());
                    self.server_cipher.encrypt_ipv4(&mut poll_device)?;
                    //发送到默认服务端即可
                    context.send_default(&poll_device, current_device.connect_server)?;
                }
            }
            ControlPacket::AddrResponse(addr_packet) => {
                //更新本地公网ipv4
                self.nat_test.update_addr(
                    route_key.index(),
                    addr_packet.ipv4(),
                    addr_packet.port(),
                );
            }
            _ => {}
        }
        Ok(())
    }
    fn run_hook(
        &self,
        event: &'static str,
        route_key: Option<RouteKey>,
        local_port: Option<u16>,
        old_local_port: Option<u16>,
        virtual_ip: Option<Ipv4Addr>,
        reconnect_count: Option<usize>,
        reason: &'static str,
    ) {
        let Some(mut hook) = HookInfo::new(self.config_info.hook.as_deref(), event) else {
            return;
        };
        #[cfg(all(
            feature = "integrated_tun",
            any(target_os = "windows", target_os = "linux", target_os = "macos")
        ))]
        {
            hook = hook.tun_name(Some(
                self.config_info
                    .device_name
                    .clone()
                    .unwrap_or_else(|| "vnt-tun".into()),
            ));
        }
        hook = hook
            .local_port(local_port)
            .old_local_port(old_local_port)
            .device_name(Some(self.config_info.name.clone()))
            .device_id(Some(self.config_info.device_id.clone()))
            .server_addr(Some(self.config_info.server_addr.clone()))
            .virtual_ip(virtual_ip.filter(|ip| !ip.is_unspecified()))
            .reconnect_count(reconnect_count)
            .reason(reason);
        if let Some(route_key) = route_key {
            hook = hook
                .remote_addr(Some(route_key.addr))
                .protocol(match route_key.protocol() {
                    crate::channel::ConnectProtocol::UDP => "udp",
                    crate::channel::ConnectProtocol::TCP => "tcp",
                    crate::channel::ConnectProtocol::WS => "ws",
                    crate::channel::ConnectProtocol::WSS => "wss",
                });
        }
        run_hook(hook);
    }
}

// ==================== Android：子网路由同步（重建 VPN 接口 + 200ms 节流） ====================

/// 安卓子网路由变化的合并窗口（毫秒）。
/// 一波设备上下线 / 网段变更往往在几十毫秒内连续到达，若每条变化都重建一次 VPN 接口，
/// 会造成多次 establish 抖动；这里把窗口内的变化合并成一次重建。
#[cfg(all(feature = "integrated_tun", target_os = "android"))]
const ANDROID_ROUTE_REBUILD_THROTTLE_MS: u64 = 200;

/// 执行一次安卓 VPN 接口重建：stop -> generate_tun -> from_fd -> start。
/// 重建时会把 external_route 中“手动入站网段(-i) + 已下发子网路由”的完整集合通过
/// DeviceConfig 交给 App，由 VpnService.Builder.addRoute 重新声明进 VPN 路由表。
#[cfg(all(feature = "integrated_tun", target_os = "android"))]
fn rebuild_android_tun_device<Call: VntCallback>(
    mtu: u32,
    allow_wire_guard: bool,
    virtual_ip: Ipv4Addr,
    virtual_netmask: Ipv4Addr,
    virtual_gateway: Ipv4Addr,
    virtual_network: Ipv4Addr,
    external_route: &ExternalRoute,
    callback: &Call,
    tun_device_helper: &crate::tun_tap_device::tun_create_helper::TunDeviceHelper,
) {
    tun_device_helper.stop();
    let device_config = crate::handle::callback::DeviceConfig::new(
        mtu,
        virtual_ip,
        virtual_netmask,
        virtual_gateway,
        virtual_network,
        external_route.to_route(),
    );
    let device_fd = callback.generate_tun(device_config);
    if device_fd == 0 {
        callback.error(ErrorInfo::new_msg(
            ErrorType::FailedToCrateDevice,
            "device_fd == 0 (安卓 VPN 接口重建失败)".into(),
        ));
        return;
    }
    match unsafe { tun_rs::SyncDevice::from_fd(device_fd as _) } {
        Ok(device) => {
            if let Err(e) = tun_device_helper.start(Arc::new(device), allow_wire_guard) {
                callback.error(ErrorInfo::new_msg(
                    ErrorType::FailedToCrateDevice,
                    format!("{:?}", e),
                ));
            }
        }
        Err(e) => {
            callback.error(ErrorInfo::new_msg(
                ErrorType::FailedToCrateDevice,
                format!("{:?}", e),
            ));
        }
    }
}

/// 节流线程重建一次所需的依赖（全部可 Clone，便于移动到后台线程）
#[cfg(all(feature = "integrated_tun", target_os = "android"))]
#[derive(Clone)]
struct AndroidTunRebuildCtx<Call> {
    mtu: u32,
    allow_wire_guard: bool,
    current_device: Arc<AtomicCell<CurrentDeviceInfo>>,
    external_route: ExternalRoute,
    callback: Call,
    tun_device_helper: crate::tun_tap_device::tun_create_helper::TunDeviceHelper,
    // 与主流程“虚拟IP变化重建”共用，保证同一时刻只有一次 establish
    serial: Arc<Mutex<()>>,
}

#[cfg(all(feature = "integrated_tun", target_os = "android"))]
impl<Call: VntCallback> AndroidTunRebuildCtx<Call> {
    fn rebuild(&self) {
        let _serial = self.serial.lock();
        let current = self.current_device.load();
        if current.virtual_ip == Ipv4Addr::UNSPECIFIED || !current.status.online() {
            log::warn!("虚拟IP未就绪或连接已断开，跳过安卓 VPN 接口重建");
            return;
        }
        log::info!(
            "安卓子网路由已更新，重建 VPN 接口以应用最新路由（共 {} 条）",
            self.external_route.to_route().len()
        );
        rebuild_android_tun_device(
            self.mtu,
            self.allow_wire_guard,
            current.virtual_ip,
            current.virtual_netmask,
            current.virtual_gateway,
            current.virtual_network,
            &self.external_route,
            &self.callback,
            &self.tun_device_helper,
        );
    }
}

#[cfg(all(feature = "integrated_tun", target_os = "android"))]
struct RouteRebuildThrottleState {
    generation: u64,
}

#[cfg(all(feature = "integrated_tun", target_os = "android"))]
struct RouteRebuildInner<Call> {
    state: Mutex<RouteRebuildThrottleState>,
    cv: Condvar,
    ctx: AndroidTunRebuildCtx<Call>,
}

/// 安卓子网路由重建节流器（防抖）：合并窗口内不断有新变化时持续顺延，
/// 直到出现 200ms 安静期才真正重建一次；线程通过 Weak 感知宿主释放后自行退出。
#[cfg(all(feature = "integrated_tun", target_os = "android"))]
#[derive(Clone)]
struct RouteRebuildThrottle<Call> {
    inner: Arc<RouteRebuildInner<Call>>,
}

#[cfg(all(feature = "integrated_tun", target_os = "android"))]
impl<Call: VntCallback> RouteRebuildThrottle<Call> {
    fn new(ctx: AndroidTunRebuildCtx<Call>) -> Self {
        let inner = Arc::new(RouteRebuildInner {
            state: Mutex::new(RouteRebuildThrottleState { generation: 0 }),
            cv: Condvar::new(),
            ctx,
        });
        let weak = Arc::downgrade(&inner);
        let thread_ctx = inner.ctx.clone();
        let _ = std::thread::Builder::new()
            .name("vnt-android-route-rebuild".to_string())
            .spawn(move || {
                let mut seen: u64 = 0;
                'wait: loop {
                    let inner = match weak.upgrade() {
                        Some(inner) => inner,
                        None => return,
                    };
                    let mut guard = inner.state.lock();
                    while guard.generation == seen {
                        if inner
                            .cv
                            .wait_for(&mut guard, Duration::from_millis(200))
                            .timed_out()
                        {
                            // 周期性醒来，确认宿主是否已释放（避免线程长期驻留）
                            drop(guard);
                            drop(inner);
                            if weak.strong_count() == 0 {
                                return;
                            }
                            continue 'wait;
                        }
                    }
                    seen = guard.generation;
                    drop(guard);
                    drop(inner);

                    // 防抖窗口：窗口内若又有新的变化，则重新计时
                    loop {
                        std::thread::sleep(Duration::from_millis(
                            ANDROID_ROUTE_REBUILD_THROTTLE_MS,
                        ));
                        let inner = match weak.upgrade() {
                            Some(inner) => inner,
                            None => return,
                        };
                        let guard = inner.state.lock();
                        let changed = guard.generation != seen;
                        if changed {
                            seen = guard.generation;
                        }
                        drop(guard);
                        drop(inner);
                        if !changed {
                            break;
                        }
                    }
                    thread_ctx.rebuild();
                }
            });
        Self { inner }
    }

    /// 请求一次（可能被合并的）重建
    fn request(&self) {
        let mut guard = self.inner.state.lock();
        guard.generation = guard.generation.wrapping_add(1);
        self.inner.cv.notify_one();
    }
}
