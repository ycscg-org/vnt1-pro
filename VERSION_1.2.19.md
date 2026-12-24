# 版本号 1.2.19：客户端对等中继开关 + 上游 1.2.17 摘入

## 本版包含什么

1. 新增客户端对等中继开关 `--no-client-relay`（详见 `CLIENT_RELAY_1.2.19.md`）。
2. 摘入上游 1.2.17 的三处不牵动依赖的改动（详见 `UPSTREAM_1.2.17_PICK_1.2.19.md`）：
   连接延迟启动 3 秒→1 秒、网关空闲检测 5 秒→8 秒、DNS 解析失败不再直接退出。
3. 保留 1.2.18 已有的全部能力：本机子网上报、冲突提示（`Ignored subnets`）、
   逐条剔除冲突路由、`--no-peer-route`。
4. 5 个 `Cargo.toml`（`vnt`、`vnt-cli`、`common`、`vn-link`、`vn-link-cli`）与 `Cargo.lock`
   中对应包版本号统一为 `1.2.19`；二进制自报版本取自 `CARGO_PKG_VERSION`，
   编译后 `vnt-cli -h` 显示 `version:1.2.19`。

## 与上一份 1.2.19 源码包的区别（重要）

上一份 `vnt-1.2.19-src.tar.gz` 的基线退回到了只含「子网上报 + 冲突提示」的快照，
丢掉了下面两项已交付过的客户端能力（代码与说明文档同时缺失）：

- 冲突网段回显：`common/src/console_out/mod.rs` 的 `Ignored subnets:` 输出、
  `vnt/src/external_route/mod.rs` 的 `ignored_out_ips` 记录、
  `common/src/command/entity.rs` 与 `common/src/command/mod.rs` 的对应字段。
- 逐条剔除冲突路由：`vnt/src/handle/recv_data/server.rs` 中
  「服务端下发的子网路由 X 与本机上报网段重叠，已丢弃该条」的判断。

本版把这两项补回，并且把「逐条剔除」放进「自动应用对端子网路由」总开关之内：
关掉 `--no-peer-route` 时本就不添加任何对端网段路由，剔除逻辑随之不执行。

## 编译与打包

```
cargo +nightly build --release -p vnt-cli \
  --target mipsel-unknown-linux-musl \
  -Z build-std=std,panic_abort \
  --features ring-cipher,wss

# 不传 -v，包名自动取用程序内嵌版本（打包脚本会先校验内嵌版本）
./make-vnt-ipk.sh target/mipsel-unknown-linux-musl/release/vnt-cli \
  -a mipsel_24kc -r 1 -c
```

## 服务端

未改动任何协议字段，服务端无需升级，1.2.23 可继续使用。
