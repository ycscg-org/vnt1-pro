# vnt 1.2.20 客户端断线重连修复说明

本次改动**只涉及客户端 `vnt` 库**，协议与服务端代码零改动，自建 vnts 无需升级即可配套使用。

## 一、本次修复的编译错误

上一版在 `context.rs::replace_main_udp_socket` 中对 `mio::net::UdpSocket` 调用了 `set_nonblocking`，
而 mio 的 UdpSocket 没有该方法（`E0599`）。

修正方式：与仓库原有的 `main_udp_listen0` 写法保持一致——先把 `std::net::UdpSocket`
（`udp.try_clone()` 的返回值）置为非阻塞，再交给 `mio::net::UdpSocket::from_std`。

```rust
let udp_socket = udp.try_clone()?;
udp_socket.set_nonblocking(true)?;
let mio_udp = mio::net::UdpSocket::from_std(udp_socket);
mio_sockets.push(mio_udp);
```

`vnt/src/channel/context.rs` 顶部导入为 `use std::net::{Ipv4Addr, SocketAddr, UdpSocket};`，
`udp_channel.rs` 中 `UdpSocket` 才是 `mio::net::UdpSocket`，两者不可混用。

## 二、问题根因

客户端断开（服务端重启、长时间拔网线等）后无法自动重连，根因是**重连时复用了旧的本地源端口**：
握手复用同一个 `ChannelContext` 与同一组 socket，NAT 映射老化后，从旧源端口发出的握手包
被网关直接丢弃，客户端会一直停在离线状态。

实测规律（六次对照）：

- 端口被动换掉的场景（切蜂窝、休眠唤醒）—— 全部自恢复成功；
- 端口保持不变的场景（服务端重启、长时间拔网线）—— 全部失败；
- 杀掉进程 —— 不会自恢复，属外壳层缺口，与本修复相互独立。

## 三、改动清单（仅客户端三个文件）

### 1. `vnt/src/channel/context.rs`

- `main_udp_socket` 由 `Vec<UdpSocket>` 改为 `RwLock<Vec<UdpSocket>>`；
- 新增 `main_socket_sender: Mutex<Option<AcceptSocketSender<Option<Vec<mio::net::UdpSocket>>>>>`、
  `main_rebuild_at: AtomicCell<Option<Instant>>`；
- 新增 `set_main_socket_sender(...)`（接收线程启动时写入重建通道）；
- 新增 `replace_main_udp_socket(&LocalInterface)`：
  - 重新绑定一组随机本地源端口（v4 用 `0.0.0.0:0`，v6 沿用原 v4 端口）；
  - `15 秒` 节流（`MIN_REBUILD_INTERVAL`），避免重连风暴下反复换端口；
  - 顺序关键：**先**把新 socket 交给接收线程重注册（旧 socket 由接收线程注销），**再**替换发送侧持有的 socket，
    保证随后的握手包从新源端口发出。

### 2. `vnt/src/channel/udp_channel.rs`

- `main_udp_listen` 启动时建立 `sync_channel(8)` 与 `AcceptNotify`，写入 `context.set_main_socket_sender(...)`；
- `main_udp_listen0` 增加 `accept_notify` / `accept_receiver` 参数，`NOTIFY` 分支处理
  `is_stop` / `is_add_socket`：收到新 socket 时先 `deregister` 旧 socket，再以 `Token(idx+1)` 注册新 socket。

### 3. `vnt/src/handle/maintain/idle.rs`

- `check_gateway_channel` 的重连分支（`//需要重连` 之前）插入
  `context.replace_main_udp_socket(context.default_interface())` 调用，
  使握手发送前先换出新源端口。

### 4. 版本号

`vnt`、`vnt-cli`、`common`、`vn-link`、`vn-link-cli` 五个 `Cargo.toml` 与 `Cargo.lock` 统一为 `1.2.20`。

## 四、未触及项

- 选路逻辑（`use_channel_type`、路由排序、优化传输 `--rtx` 行为）一律未动；
  客户端间有 IPv6 直连却走中继，关闭优化传输即可保证直连优先，无需改代码。
- `NatTest` 缓存的本地监听端口未同步刷新，属已知残留项，不影响本次重连修复。

## 五、编译与验证

```bash
# 路由器（mipsel）
cargo +nightly build --release -p vnt-cli \
  --target mipsel-unknown-linux-musl \
  -Z build-std=std,panic_abort \
  --features ring-cipher,wss

./make-vnt-ipk.sh target/mipsel-unknown-linux-musl/release/vnt-cli \
  -a mipsel_24kc -r 1 -c
```

1. **服务端重启场景**：原先必失败的 win/linux 客户端应能自行连回，
   日志出现 `主通道 socket 已重建,新监听端口:[...]`。
2. **长时间拔网线再插回**：应能自恢复，无需重启进程；
   `ss -unp | grep vnt` 可见重连后源端口已变化。
3. **服务端侧核对**：同一 `device_id` 只应有一条记录、虚拟 IP 不漂移
   （服务端按 device_id 认设备并复用其原虚拟 IP）。
4. **杀进程仍不会自恢复**：属外壳层缺口，需由守护进程解决，与本版修复相互独立。
