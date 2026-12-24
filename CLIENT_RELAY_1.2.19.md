# 1.2.19 客户端对等中继开关（--no-client-relay）

## 背景

1.2.18 及以前，客户端启动后始终参与“客户端对等中继”，且没有任何开关可以关闭：

- 每 30 秒探测一次可用的中继路径（`vnt/src/handle/maintain/heartbeat.rs` 的 `client_relay`，由 `vnt/src/core/conn.rs` 注册定时任务）；
- 收到“目的地不是本机”的转发包时，把数据转发给下一跳（`vnt/src/handle/recv_data/turn.rs` 的 `TurnPacketHandler`）。

在流量受限、或只想让本机只承载自己通信的节点上，无法关掉这部分开销。

## 本次改动

新增命令行开关 `--no-client-relay`；不传该参数时保持原有行为（开启对等中继）。

关闭后有两处行为变化：

1. 不再注册中继路径探测定时任务（`vnt/src/core/conn.rs` 中的 `maintain::client_relay` 跳过）。
2. 收到目的地不是本机的转发包时直接丢弃，不再为其他节点转发数据。

传参链路：`common/src/cli.rs` 解析 `--no-client-relay` → `Config.client_relay`（默认 `true`）→ `BaseConfigInfo.client_relay` → 数据处理层（`vnt/src/handle/recv_data/mod.rs` 构造 `TurnPacketHandler` 时读取）。

## 与既有参数的区别

- `--relay` / `--use-channel`：控制“本机自己的数据”走服务器中继还是 p2p 直连，与是否为别人转发无关。
- `--no-client-relay`：控制“本机是否为网络中其他节点转发数据”。

两者互不影响，可任意组合。

## 插件侧（luci-app-vnt1 1.2.16-18）

“隐私设置 → 传输模式”下方新增“客户端对等中继”勾选项（默认开启）。

关闭时启动脚本向 vnt-cli 传 `--no-client-relay`；若运行的程序不支持该参数（旧版客户端），自动回退为开启并写入 `/tmp/vnt1-cli.log`，不因未知参数导致启动失败。
