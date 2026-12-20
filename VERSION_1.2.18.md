# vnt-cli 1.2.18 版本说明

本包基于上游 **vnt 1.2.16** 客户端源码，打全了子网组网系列补丁，并把工作区各成员包的
版本号统一升级为 **1.2.18**（按约定跳过 1.2.17）。

## 一、版本号变更

| 位置 | 变更 |
| --- | --- |
| `common/Cargo.toml` | `version` 1.2.16 → 1.2.18 |
| `vn-link/Cargo.toml` | `version` 1.2.16 → 1.2.18 |
| `vn-link-cli/Cargo.toml` | `version` 1.2.16 → 1.2.18 |
| `vnt/Cargo.toml` | `version` 1.2.16 → 1.2.18 |
| `vnt-cli/Cargo.toml` | `version` 1.2.16 → 1.2.18 |
| `Cargo.lock` | 上述 5 个包的 `version` 同步为 1.2.18 |

版本号只影响 `vnt-cli -h` 等处的自报版本，不改变任何协议字段与运行逻辑。

## 二、本包包含的补丁

| 补丁 | 说明文档 |
| --- | --- |
| 子网上报与路由下发 | `SUBNET_REPORT_1.2.18.md` |
| 被忽略网段带冲突对端 | `CONFLICT_NOTIFY_1.2.18.md` |
| 逐条剔除与本机上报网段重叠的下发路由 | `CONFLICT_ROUTE_REJECT_1.2.18.md` |

三个补丁改动互不重叠，全部已包含在本包源码中；服务端 `vnts1-pro` 1.2.23 无需改动。

## 三、编译

与原有命令一致：

```bash
cd vnt-1.2.18
cargo +nightly build --release -p vnt-cli \
  --target mipsel-unknown-linux-musl \
  -Z build-std=std,panic_abort \
  --features ring-cipher,wss
```

```bash
cargo build --release -p vnt-cli --target aarch64-unknown-linux-musl --features ring-cipher,wss
```

目标架构为 x86_64 等平台时，去掉 `-Z build-std` 与交叉目标参数即可。

## 四、打包

用 `make-vnt-ipk.sh` 打包时，`-v` 默认已是 1.2.18，`-r` 用于区分同一版本的多次出包：

```bash
./make-vnt-ipk.sh ~/vnt1-pro/target/aarch64-unknown-linux-musl/release/vnt-cli \
  -a aarch64_cortex-a53 -r 3 -c
```

## 五、自查

```bash
vnt-cli -h | grep version        # 应显示 1.2.18
vnt-cli --info | grep -i "Ignored subnets"
```
