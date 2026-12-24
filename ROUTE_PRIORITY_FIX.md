# 客户端「能直连却走客户端中继」修复说明

适用：vnt-cli 1.2.19（vnt1）与 vnt-core 2.0.13（vnt2）

## 一句话结论

这不是打洞失败，而是**通道择优口径**的问题：路由表按「时延/综合评分」排序，而刚建立、尚未测出往返时延的直连通道用的是占位值 9999（评分只有约 1），永远排在实测出时延的客户端中继之后；同时心跳/探测只覆盖排序靠前的少数通道，直连永远轮不到测时延，10 秒后又因没有收到包被当作空闲通道回收。vnt1 与 vnt2 是同一套设计，所以现象一致。

修复思路统一为：**先比跳数（直连优先），同一跳数档内再比时延/评分**。

## vnt1（vnt-cli 1.2.19）三处改动

### 1. `vnt/src/channel/context.rs`：`RouteTable::get_route_by_id`

原来只取列表第一条「时延不是占位值」的通道，而列表按时延排序，中继永远在前。改为先锁定**最小跳数档**，只在该档内选通道；该档时延尚未测出也仍然使用它，不改走其他跳数档。

```rust
let top_metric = v[0].0.metric;
let top_len = v
    .iter()
    .take_while(|(route, _)| route.metric == top_metric)
    .count();
let route = &v[index % top_len].0;
if route.rt != DEFAULT_RT {
    return Ok(*route);
}
for (route, _) in v.iter().take(top_len) {
    if route.rt != DEFAULT_RT {
        return Ok(*route);
    }
}
// 该档时延都还没测出来，仍然用最小跳数档的通道
return Ok(v[index % top_len].0);
```

`index` 仍是发送失败时的重试计数，现在只在最小跳数档内轮换。

### 2. `vnt/src/channel/context.rs`：`RouteTable::add_route_` 与新增 `sort_routes`

- 排序键由「仅时延」改为「(跳数, 时延)」，跳数少者在前。
- 新增中继通道时，若已有同跳数或更优的通道则拒绝新增，避免数据在多个客户端中继之间漂移。
- 直连入表清掉非直连的原有逻辑保持不变。

```rust
/// 按(跳数,时延)升序排列；优先延迟模式下仅按时延
fn sort_routes(&self, list: &mut Vec<(Route, AtomicCell<Instant>)>) {
    if self.first_latency {
        list.sort_by_key(|(k, _)| k.rt);
    } else {
        list.sort_by_key(|(k, _)| k.sort_key());
    }
}
```

```rust
if !self.first_latency {
    if route.is_p2p() {
        list.retain(|(k, _)| k.is_p2p());
    } else if list.iter().any(|(k, _)| k.metric <= route.metric) {
        // 已经有同跳数或更优的通道，不再保留多余的中继通道
        return false;
    }
}
```

### 3. `vnt/src/handle/maintain/heartbeat.rs`：`heartbeat0`

原来只给「按时延排序后的前 channel_num 条」发心跳，直连排在中继之后永远轮不到。改为**每个跳数档至少发一条**（跳数小的档优先），余下额度再按顺序分配。

```rust
let mut sent = 0;
let mut last_metric: Option<u8> = None;
for route in routes.iter() {
    let new_metric = last_metric != Some(route.metric);
    if !new_metric && sent >= limit {
        continue;
    }
    if let Err(e) = context.send_by_key(&net_packet, route.route_key()) {
        log::warn!("heartbeat err={:?}", e)
    }
    sent += 1;
    last_metric = Some(route.metric);
}
```

直连通道每 3 秒就能收到一条心跳并被对端回 Pong，时延随即测出、`update_read_time` 也被刷新，因此不会再被 10 秒空闲检查回收。

## vnt2（vnt-core 2.0.13）两处改动

### 1. `vnt-core/src/tunnel_core/p2p/route_table.rs`

新增排序比较函数，插入位置与更新后的前后冒泡都改用它。列表仍按优劣排序，但优劣定义变为「跳数少者优先，同跳数评分高者优先」。

```rust
/// 路由排序比较：跳数少者优先（直连永远排在客户端中继之前），
/// 同跳数再按评分高低比较。
fn route_order_better(left: Route, right: Route) -> bool {
    left.metric() < right.metric()
        || (left.metric() == right.metric() && left.score() > right.score())
}
```

三处调用替换了原来的 `score()` 直接比较：更新分支的向前冒泡、向后冒泡，以及新通道插入位置查找。

### 2. `vnt-core/src/tunnel_core/p2p/transport/task.rs`：`ping_targets`

原来只探测列表前 `MAX_PINGED_ROUTES_PER_NODE`（3）条，直连评分只有 1 排最后、永远不被探测。改为**每个跳数档至少一条**，总数仍不超过 3。

```rust
fn ping_targets(list: &[Route]) -> Vec<Route> {
    let mut out: Vec<Route> = Vec::with_capacity(MAX_PINGED_ROUTES_PER_NODE);
    let mut last_metric: Option<u8> = None;
    for route in list {
        let new_metric = last_metric != Some(route.metric());
        if !new_metric && out.len() >= MAX_PINGED_ROUTES_PER_NODE {
            continue;
        }
        out.push(*route);
        last_metric = Some(route.metric());
    }
    out
}
```

原有的 `pings_only_the_best_routes_per_node` 测试用例使用同跳数通道，断言仍成立。

## 为什么这样能修好

修复前是一个自锁闭环：直连时延未测出 → 排序靠后 → 不被选来发数据、也不被发心跳 → 收不到包 → 10 秒后被删；中继时延是实测值 → 长期优先。修复后打断其中两环：排序让直连始终靠前（有直连就一定被选中），心跳让直连的时延每 3 秒刷新一次（不会被回收）。中继能力本身完整保留，只在没有直连时才启用。

## 编译与验证

vnt1 本机编译：

```bash
tar xzf vnt-1.2.19-src.tar.gz
cd vnt-1.2.19/vnt && cargo build --release   # 交叉编译按各平台原有参数
```

vnt2 本机编译（在你自己 clone 的仓库里）：

```bash
git apply route_table.patch
git apply task.patch
cargo build --release -p vnt-core   # 或按仓库原有构建方式
```

验证方法：

1. 三节点 A、B、C 全部开启客户端对等中继，B、C 互 ping。
2. 观察 B、C 之间通道的跳数应为 1（直连），且不再出现经由 A 的通道被数据面选中。
3. 客户端日志中原本反复出现的「打洞成功 → 通道被删」循环应消失。
4. 断开 A（或关掉 A 的转发）后，B、C 直连应不受影响。

## 注意与可选项

- 若在 vnt1 上勾选「优先低延迟」（`--first-latency`），跳数保护会被关闭，仍可能随机走中继。建议在需要稳定走直连时不勾选该项。
- vnt2 未做「同一对端只保留一条中继通道」的裁剪，因为其既有测试明确要求保留不同直连来源的多条同跳数备用通道；选路取的是排序第一条，备用的多条不会被选中。
- 若还要更彻底，可再做「同一对端多条同跳数中继只保留评分最优一条」（vnt1 已做），vnt2 需同步调整 `learned_route_count_is_bounded`、`gossip_hint_keeps_alternatives_from_distinct_direct_routes` 两个测试。
- 回退：vnt1 从源码包内的原始文件恢复或 `git checkout`；vnt2 用 `git apply -R <patch>`。

## 附带说明

`vnt/src/protocol/mod.rs` 的 `incr_ttl` 在 `ttl() == 0` 时会下溢（debug 下 panic、release 下回绕成 255 继续转发），链式多跳时会触发。本次未改动，如需加固可改为饱和递减并在调用处先判断 `ttl > 0`。
