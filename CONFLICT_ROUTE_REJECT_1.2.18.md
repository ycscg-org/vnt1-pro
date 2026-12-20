# 1.2.18 本机上报网段不被对端下发路由劫持（reject-conflict-route）

在 SUBNET_REPORT（本机 LAN 网段自动上报 + 系统路由）、conflict-info（`--info` 显示被忽略网段）、
conflict-notify（被忽略网段带上冲突对端虚拟 IP）三个补丁基础上，本补丁修正**服务端下发路由的接收策略**。

## 背景

服务端登记子网代理网段时遵循「同一网段全组只保留一台设备下发」：

- 本机上报的某条网段若已被同组其它设备占用，本条被停用、不下发，
  并由 `RegistrationResponse.ignored_out_ips` 回告本机（conflict-notify 已做成页面提示）；
- 反过来，**占用该网段的对端设备会把这条网段作为「已启用的对端子网」下发回本机**。

## 原版客户端的问题

原版（含前三个补丁）在组装服务端下发的对端路由 `peer_routes` 时，
只跳过了「本机自己」那一条（`info.virtual_ip == my_ip`），**没有与本机上报网段做任何比对**：

```rust
// 原逻辑：所有对端网段无差别接受
for (network, mask) in info.out_ips.iter() {
    if *mask == 0 { continue; }
    peer_routes.push((*network, *mask, info.virtual_ip));
}
```

后果是：本机某条上报网段被服务端停用时，占用同一网段的对端网段会被本机照单接受，
经 `set_peer_routes` 进入内部路由表，并经 `sync_system_route` 写入系统路由
（`ip route add <网段> via <对端虚拟IP> dev vnt-tun`）。
本机访问自身该网段的流量因此被绕行到对端，相当于本机网段被对端「劫持」。

## 本补丁做了什么

1. 组装 `peer_routes` 之前，先取出本机**全部上报网段**（`config_info.out_ips`）：
   既包含自动上报的本机 LAN，也包含手动上报的其它网段（如 WAN 口），一律按掩码归一化为 `(网络地址, 掩码)`。
2. 对服务端下发的**每一条**对端网段逐条比对：只要与本机任一上报网段存在地址重叠，即丢弃该条，
   并打一条 warn 日志；不冲突的条目照常进入路由表与系统路由。
   逐条独立判断，不会因为发现一条冲突就放弃全部下发路由。
3. 被丢弃的条目不会写入系统路由；若该条此前（旧版本运行时）已被写入系统路由，
   会随本次 `set_peer_routes` 的 `removed` 列表被自动删除。

判定口径：

```rust
// my_out_ips: 本机上报网段(已归一化)；(network, mask): 当前下发网段
let net = *mask & *network;
if my_out_ips.iter().any(|(dest, m)| (*m & *mask) & *dest == (*m & *mask) & net) {
    // 地址区间有重叠 -> 丢弃该条
}
```

- 完全相同（如本机 `192.168.3.0/24` 与对端 `192.168.3.0/24`）：丢弃；
- 包含关系（如本机 `192.168.0.0/16` 与对端 `192.168.3.0/24`，或相反）：丢弃；
- 互不相干（如本机 `192.168.3.0/24` 与对端 `10.0.0.0/24`）：保留。

比服务端「掩码相同且网络地址相同」的更严格，属于客户端侧对本机网段的兜底保护。

## 不影响的方面

- 没有改动协议：仍使用 `DeviceInfo.out_ips` 与服务端下发的设备列表，服务端（vnts1-pro 1.2.23）无需任何改动；
- 没有改动本机对外代理（`-o`）的上报与接收逻辑，其它节点访问本机网段不受影响；
- 本机未上报的网段仍可正常接收对端下发路由（客户端无法感知本机未上报的本地网段，这属于配置范围）。

## 改动文件

| 文件 | 说明 |
| --- | --- |
| `vnt/src/handle/recv_data/server.rs` | `set_device_info_list` 组装 `peer_routes` 时逐条剔除与本机上报网段重叠的条目 |

## 编译

```
cargo build --release -p vnt-cli --target mipsel-unknown-linux-musl -Z build-std=std,panic_abort --features ring-cipher,wss
cargo build --release -p vnt-cli --target aarch64-unknown-linux-musl --features ring-cipher,wss
```

`Cargo.lock` 与官方 1.2.16 完全一致，可用 `--locked`。

## 自查

- 客户端日志（`/tmp/vnt1-cli.log`）出现
  `服务端下发的子网路由 X.X.X.0/24 与本机上报网段重叠，已丢弃该条(目标节点 10.26.0.x)`
  即表示该条对端路由被正确丢弃；
- 设备端 `ip route` 里不应出现指向对端虚拟 IP 的、与本机 LAN 相同网段的路由。
