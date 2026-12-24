# 1.2.19 从上游 1.2.17 摘入的三处改动（依赖不动）

上游 1.2.17 的多数改动牵动依赖（`tun-rs` 由 "2"+experimental 升到 2.5.0+interruptible、新增 `http_req`、`tokio` 升到 1.46.1、Windows 专属 `winreg`/`thunk-rs`/build.rs 等），因此不整体升级，只摘入下面三处纯逻辑改动——收益拿到、依赖不动。

## 摘入的三处

1. `vnt/src/core/conn.rs`：连接延迟启动由 3 秒改为 1 秒，连上服务器的等待缩短 2 秒。
2. `vnt/src/handle/maintain/idle.rs`：网关空闲检测间隔由 5 秒改为 8 秒，减少空闲误判引起的反复重连。
3. `vnt/src/core/mod.rs`：DNS 解析失败不再直接以错误退出；改为打印日志后继续，由后续重连流程重试解析。

第 3 条的日志形如 `DNS解析失败: ...` 与 `选择服务器地址失败: ...`（同时输出到运行日志）。

## 未摘入（原因）

- `vnt/src/handle/tun_tap/platform.rs`、`vnt/src/tun_tap_device/create_device.rs`、`vnt/src/handle/recv_data/server.rs`：会用上 `tun-rs` 2.5 的 `InterruptEvent` / `SyncDevice`，牵动依赖。
- `vnt/src/util/dns_query.rs`：新增依赖 `http_req`。
- `vnt/src/channel/ws_channel.rs`（重定向地址 http→ws、https→wss 的修正）与 `vnt/src/port_mapping/mod.rs`（运行时创建移入线程）：同样不牵动依赖，但本次未摘，如需可单独补上。
