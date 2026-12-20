# 1.2.18 子网冲突提示补丁（conflict-notify）

在 SUBNET_REPORT 补丁（本机 LAN 网段自动上报 + 系统路由）与 conflict-info 补丁（`--info` 显示被忽略网段）基础上，
本补丁进一步把「被服务端忽略的本机上报网段」与「占用同一网段的对端节点」对应起来。

## 背景

服务端在设备注册时比对同组各设备上报的子网代理网段（`-o`）：

- 若本机上报的网段已被同组其它设备占用，本条网段被停用、不下发；
- 结果通过 `RegistrationResponse.ignored_out_ips` 回给本机，客户端此前只是把网段本身记在内存里。

页面侧因此只知道「有网段被忽略」，不知道是跟谁冲突。

## 本补丁做了什么

1. 注册响应处理时，除了记录被忽略的网段，还在**同一次下发的设备列表**（`DeviceInfo.out_ips`）里
   查找占用同一网段、且处于在线状态的对端节点，把它的虚拟 IP 一并记下。
2. `vnt-cli --info` 的 `Ignored subnets` 行带上对端：

   ```
   Ignored subnets: 192.168.1.0/24 [10.26.0.5]
   ```

   方括号内是与本机冲突的对端节点虚拟 IP；若该网段是被管理员在服务端后台手动停用的，
   没有对端，则只输出 `192.168.1.0/24`。
3. 注册时的日志同样带上对端节点，便于排查。

## 不改协议

`RegistrationResponse.ignored_out_ips` 仍是 `repeated Subnet { fixed32 network = 1; fixed32 mask = 2; }`，
**没有新增任何字段**。对端虚拟 IP 是客户端从服务端下发的设备列表里自行推算的，因此：

- 服务端（vnts1-pro 1.2.23）无需任何改动；
- 与未打补丁的客户端混用也没有影响。

## 改动文件

| 文件 | 说明 |
| --- | --- |
| `vnt/src/external_route/mod.rs` | 被忽略网段记录为 `(网段, 掩码, 对端虚拟IP)` |
| `vnt/src/core/conn.rs` | `ignored_out_ips()` 返回类型随之调整 |
| `vnt/src/handle/recv_data/server.rs` | 注册响应处理：推算对端节点；日志带对端 |
| `common/src/command/entity.rs` | `Info.ignored_out_ips` 类型随之调整 |
| `common/src/command/mod.rs` | 组装 `Info`（沿用 `vnt.ignored_out_ips()`） |
| `common/src/console_out/mod.rs` | `Ignored subnets` 输出格式 |

## 编译

```
cargo build --release -p vnt-cli --target mipsel-unknown-linux-musl -Z build-std=std,panic_abort --features ring-cipher,wss
cargo build --release -p vnt-cli --target aarch64-unknown-linux-musl --features ring-cipher,wss
```

## 自查

```
vnt-cli --info | grep -i "Ignored subnets"
```

- 有输出：本机确有上报网段被服务端忽略，方括号内即冲突对端节点；
- 无输出：本机上报的网段都已生效（或本机未上报任何网段）。
