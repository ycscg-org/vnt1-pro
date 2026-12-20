use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::sync::Arc;

use parking_lot::RwLock;

/// 归一化路由表：网段与掩码按位与、去重、按网段降序
fn normalize(mut route_table: Vec<(u32, u32, Ipv4Addr)>) -> Vec<(u32, u32, Ipv4Addr)> {
    let mut seen = HashSet::new();
    route_table.retain_mut(|(dest, mask, _)| {
        *dest = *mask & *dest;
        seen.insert((*dest, *mask))
    });
    route_table.sort_by(|(dest1, _, _), (dest2, _, _)| dest2.cmp(dest1));
    route_table
}

// 目标网段，子网掩码，网关
#[derive(Clone)]
pub struct ExternalRoute {
    // 本机通过 -i 参数配置的路由
    manual: Arc<Vec<(u32, u32, Ipv4Addr)>>,
    // 服务端下发(其他客户端上报)的子网路由,目标网段->对端虚拟ip
    peer_routes: Arc<RwLock<Vec<(u32, u32, Ipv4Addr)>>>,
    // 手动 + 下发的合并路由表，转发时实际查询
    route_table: Arc<RwLock<Vec<(u32, u32, Ipv4Addr)>>>,
    // 服务端忽略的(与本机组网冲突的)本机上报网段: (网段, 掩码, 冲突对端虚拟IP)
    ignored_out_ips: Arc<RwLock<Vec<(u32, u32, Option<u32>)>>>,
}

impl ExternalRoute {
    pub fn new(route_table: Vec<(u32, u32, Ipv4Addr)>) -> Self {
        let manual = normalize(route_table);
        Self {
            route_table: Arc::new(RwLock::new(manual.clone())),
            manual: Arc::new(manual),
            peer_routes: Arc::new(RwLock::new(Vec::new())),
            ignored_out_ips: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// 更新服务端下发的其他客户端子网路由(目标网段,掩码,对端虚拟ip)
    /// 返回 (新增, 删除) 的 (网段,掩码) 列表，便于上层同步系统路由
    pub fn set_peer_routes(
        &self,
        routes: Vec<(u32, u32, Ipv4Addr)>,
    ) -> (Vec<(u32, u32)>, Vec<(u32, u32)>) {
        let routes = normalize(routes);
        let (added, removed) = {
            let mut guard = self.peer_routes.write();
            let old: HashSet<(u32, u32)> =
                guard.iter().map(|(dest, mask, _)| (*dest, *mask)).collect();
            let new: HashSet<(u32, u32)> =
                routes.iter().map(|(dest, mask, _)| (*dest, *mask)).collect();
            let added: Vec<(u32, u32)> = new.difference(&old).copied().collect();
            let removed: Vec<(u32, u32)> = old.difference(&new).copied().collect();
            *guard = routes;
            (added, removed)
        };
        // 重新合并手动与下发的路由
        let mut all = (*self.manual).clone();
        all.extend(self.peer_routes.read().iter().copied());
        *self.route_table.write() = normalize(all);
        (added, removed)
    }

    /// 记录服务端忽略的(与本机组网冲突的)上报网段: (网段, 掩码, 冲突对端虚拟IP)
    pub fn set_ignored_out_ips(&self, ips: Vec<(u32, u32, Option<u32>)>) {
        let mut norm: Vec<(u32, u32, Option<u32>)> = ips
            .into_iter()
            .map(|(dest, mask, owner)| (mask & dest, mask, owner))
            .collect();
        let mut seen = HashSet::new();
        norm.retain(|(dest, mask, _)| seen.insert((*dest, *mask)));
        norm.sort_by(|a, b| b.0.cmp(&a.0));
        *self.ignored_out_ips.write() = norm;
    }

    /// 服务端忽略的(与本机组网冲突的)上报网段: (网段, 掩码, 冲突对端虚拟IP)
    pub fn ignored_out_ips(&self) -> Vec<(u32, u32, Option<u32>)> {
        self.ignored_out_ips.read().clone()
    }

    pub fn route(&self, ip: &Ipv4Addr) -> Option<Ipv4Addr> {
        let table = self.route_table.read();
        if table.is_empty() {
            return None;
        }
        let ip = u32::from_be_bytes(ip.octets());
        for (dest, mask, gateway) in table.iter() {
            if *mask & ip == *dest {
                return Some(*gateway);
            }
        }
        None
    }

    pub fn to_route(&self) -> Vec<(Ipv4Addr, Ipv4Addr)> {
        self.route_table
            .read()
            .iter()
            .map(|(dest, mask, _)| (Ipv4Addr::from(*dest), Ipv4Addr::from(*mask)))
            .collect::<Vec<(Ipv4Addr, Ipv4Addr)>>()
    }
}

// 目标网段，子网掩码
#[derive(Clone)]
pub struct AllowExternalRoute {
    route_table: Arc<Vec<(u32, u32)>>,
}

impl AllowExternalRoute {
    pub fn new(mut route_table: Vec<(u32, u32)>) -> Self {
        for (dest, mask) in &mut route_table {
            *dest = *mask & *dest;
        }
        route_table.sort_by(|(dest1, _), (dest2, _)| dest2.cmp(dest1));
        Self {
            route_table: Arc::new(route_table),
        }
    }
    pub fn allow(&self, ip: &Ipv4Addr) -> bool {
        if self.route_table.is_empty() {
            return false;
        }
        let ip = u32::from_be_bytes(ip.octets());
        for (dest, mask) in self.route_table.iter() {
            if *mask & ip == *mask & *dest {
                return true;
            }
        }
        false
    }
}
