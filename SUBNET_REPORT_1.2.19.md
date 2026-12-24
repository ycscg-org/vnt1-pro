# vnt 1.2.19 客户端子网上报与路由下发补丁

本补丁在官方 vnt **1.2.16**（tag `v1.2.16`）客户端源码基础上实现「点对网」自动化：
客户端把自己代理的局域网网段上报给服务端，并把服务端下发的其他客户端网段自动变成
本机可访问的路由，无需再手工为每台客户端配置 `-i` 参数。

## 一、实现的功能

1. **上报本机子网**：注册请求中携带本机 `-o/--out-ips` 配置的网段（`本地局域网网段,掩码`）。
2. **接收并下发他人子网**：解析服务端下发的各设备网段，自动为每个网段添加系统路由，
   并写入转发路由表，使本机可经 VNT 访问其他客户端后面的局域网。
   映射关系为：`目标网段 -> 该网段所属设备的虚拟IP`。
3. **冲突提示**：服务端返回被忽略的网段（与其他客户端冲突）时，客户端打印告警。

## 二、改动文件清单（共 8 个）

| 文件 | 改动 |
| --- | --- |
| `vnt/proto/message.proto` | 新增 `Subnet` 消息；`RegistrationRequest` 加 `out_ips=10`；`RegistrationResponse` 加 `ignored_out_ips=9`；`DeviceInfo` 加 `out_ips=7` |
| `vnt/src/external_route/mod.rs` | `ExternalRoute` 改为“手动(-i) + 服务端下发”的合并动态表，新增 `set_peer_routes` |
| `vnt/src/handle/registrar.rs` | `registration_request_packet` 增加 `out_ips` 参数并填充上报 |
| `vnt/src/handle/mod.rs` | `BaseConfigInfo` 增加 `out_ips` 字段；`PeerDeviceInfo` 增加 `out_ips` 字段 |
| `vnt/src/core/conn.rs` | 构造 `BaseConfigInfo` 时传入 `config.out_ips` |
| `vnt/src/handle/recv_data/server.rs` | 注册时上报 `out_ips`；设备列表更新时解析 `out_ips`、更新转发表、同步系统路由；打印被忽略网段 |
| `vnt/src/tun_tap_device/create_device.rs` | Linux 下新增 `delete_route`（下线时清理系统路由） |
| `vnt/src/tun_tap_device/mod.rs` | 导出 `add_route` / `delete_route`（仅 Linux） |

## 三、协议字段（与服务端 vnts1 完全一致）

```proto
message Subnet {
    fixed32 network = 1;
    fixed32 mask = 2;
}
message RegistrationRequest { ... repeated Subnet out_ips = 10; }
message RegistrationResponse { ... repeated Subnet ignored_out_ips = 9; }
message DeviceInfo { ... repeated Subnet out_ips = 7; }
```

字段号与 `vnts1-pro` 服务端一致，因此新旧客户端都能与服务端互通：未打补丁的客户端
不上报、也不处理下发的网段，行为与原来完全相同。

## 四、转发原理

- 客户端转发目标不在虚拟网段（如 `10.26.0.0/24`）时，会查询外部路由表，
  命中后把目标改写为该网段所属设备的虚拟IP，再按通道转发；否则丢弃。
- `-i` 手工配置的路由与本补丁动态下发的路由合并进同一张表，冲突时按归一化后的
  网段匹配，行为一致。
- 系统路由同步：设备列表变化时，对新增网段执行 `route add -net X/prefix dev <tun>`，
  对消失的网段执行 `route del`，使内核把发往这些网段的包送入 VNT 虚拟网卡。

## 五、编译

```bash
cd vnt-1.2.16
# 与原版一致，默认特性即可
cargo build --release -p vnt-cli
```

交叉编译到路由器时按你原有工具链进行，例如：

```bash
cargo build --release -p vnt-cli --target mipsel-unknown-linux-musl
```

## 六、使用

- 在客户端配置里填好本机局域网网段即可，例如 `-o 192.168.2.0,255.255.255.0`
  （OpenWrt 插件中即 `out_ips` 选项）。
- 其他客户端的网段由服务端自动下发，**无需再手工配置 `-i`**。
- `-i` 仍可用于手工指定固定路由，与本功能并存。

## 七、注意事项

- 系统路由同步目前只在 **Linux** 下实现（路由器场景）；其他平台仅维护内存路由表，
  不会改动系统路由。
- 系统路由使用 BusyBox 的 `route` 命令添加（OpenWrt 自带）。
- 需要服务端 `vnts1-pro` 1.2.19 及以上配合（已实现网段登记与下发）。
- 若某网段与本机已有系统路由冲突，添加失败会打印告警，不影响其他网段。
- 本补丁不改动 `-o` 原有的本地代理行为（`ip_proxy`），只是把网段上报并接收对端网段。
