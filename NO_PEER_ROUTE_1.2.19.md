# vnt-cli 1.2.19：自动应用其他节点上报的子网路由（--no-peer-route）

## 背景

客户端在收到服务端下发的设备列表（`DeviceInfo.out_ips`）后，会自动把其他节点上报的
LAN 网段加成系统路由：

```
ip route add <对端网段> via <对端虚拟IP> dev vnt-tun
```

这套「自动加路由」让各节点无需手工配置就能互访对端局域网。但有些场景（例如只希望
访问手动指定的几个对端网段、或本机已有同名路由策略）并不希望客户端自动改动系统路由表，
因此本版新增一个开关，由服务端或客户端自己决定是否自动应用这些路由。

## 新增参数

```
--no-peer-route     不自动应用其他节点上报的子网路由
```

- 不传该参数（默认）：保持原有行为，收到设备列表后自动把其他节点上报的网段加成系统路由；
- 传该参数：不再自动添加这些路由，本机只保留 `-i` 手动设置的入站网段所对应的转发，
  以及客户端已清空的路由条目（关闭后已之前自动加上的路由会随之移除）。

## 实现要点

1. `Config` 新增字段 `auto_peer_route: bool`，默认 `true`。
2. `BaseConfigInfo` 同步新增该字段，随 `Config` 传入运行期。
3. `common/src/cli.rs` 新增 `--no-peer-route` 开关，解析后
   `config.auto_peer_route = !no_peer_route`。
4. `vnt/src/handle/recv_data/server.rs` 的 `set_device_info_list()` 中，
   汇总对端网段的循环被 `if self.config_info.auto_peer_route { ... }` 包裹；
   关闭时 `peer_routes` 为空，`external_route.set_peer_routes()` 得到的
   `added`/`removed` 会顺势把此前自动添加的路由删除。

## 与插件的关系

LuCI 插件的「基本设置 → 自动应用其他节点上报的子网路由」勾选项（默认开启）决定启动脚本
是否向 vnt-cli 传 `--no-peer-route`：关闭该勾选项时传参，此时插件里手动设置的「本地网段/对端网段」
仍然生效，只是不再自动接收服务端下发的其他节点子网路由。

## 兼容性

- 该参数仅影响客户端本地系统路由行为，不改变组网协议，服务端与其余客户端无需升级；
- 未传参时行为与本版之前完全一致（自动应用）。
