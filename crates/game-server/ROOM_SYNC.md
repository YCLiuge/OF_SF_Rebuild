# 同房卡顿与家具同步

[工程首页](../../README.md) · [测试结果](../../REVIEW.md)

## 代码入口

主服按业务请求处理，房间按数据类型读取。会话与交易负责一致性，移动、在线统计和位置保存只读取各自需要的字段。没有全服统一帧。

| 入口 | 职责和约束 |
|---|---|
| [登录与收包](src/network/session.rs) → [业务分发](src/runtime/dispatch.rs) | 同一 UID 串行。握手有截止时间。已发给数据库的身份切换须先确认结果，旧连接不能释放新会话 |
| [在线视图](src/scene/online.rs) → [位置](src/scene/pose.rs) → [定期保存](src/runtime/maintenance/checkpoints.rs) | 计数只读分片长度。按登录代次采样，每 128 人让出执行权，每批最多 256 个变更。只标记数据库实际写入的行 |
| [进出房](src/scene/membership.rs) → [场景快照](src/scene/snapshot.rs) → [回合](src/scene/round.rs) | 锁顺序为会话游标、房间。1016 本人居首。回合期间错过布局变化，返回时补完整快照 |
| [移动](src/scene/movement.rs) → [投递](src/scene/fanout.rs) → [入队](src/network/outbox.rs) → [写出](src/network/writer.rs) | 相同版本复用编码，各连接独立计费和保序，跨服访客仍走独立的背压检查 |

## 改代码时必须保留的顺序

- **重连**　[多人局恢复](src/multiplayer.rs)先从信标找候选，再持队伍锁核验本次登录、成员、在局状态及地图线路。确定受众后才发 1016，恢复通知 2462 使用同一把锁。普通登录无需这次额外查库。
- **存档**　位置按登录代次和采样序号比较。首进前兑换全解时，保留离开教学地图的标记，拒绝旧连接及同次登录的迟到教学位置。定期保存跳过锁定行，下一轮重试。数据库未确认会话激活结果时，该 UID 等待确认。
- **移动**　只复用已清空且容量有界的解码数组。64 字节以内的通知一次分配，长帧使用独立字节串。每个收件人独立预留字节和队列位置，成功即入队。退出、切房、旧客户端投影仍各自处理。

## 管理台读数

从运行总览的“网络与请求”展开“慢请求与未实现消息”，可切换房间锁、进场、发送、枪战、位置存档等分组。数据自本进程启动累计。[分布统计](src/network/perf.rs)的 P95、P99 是微秒桶上界。移动锁和普通帧排队约每 64 次抽 1 次，少于 100 个样本谨慎判断。检查某段时间时先确认没有重启，再对两次 `network.performance.timings` 的同名 `buckets` 逐桶相减。

[发送结果](src/network/delivery.rs)区分尝试、入队、跳过、拒绝和本机写出。未确认包含在途和断开时丢弃的帧。写出成功仅表示本机完成刷新。心跳至批次结束只统计成功批次，原有慢事件仍记录超时。计数器独立读取，瞬时可能不相等。

| 启动环境变量 | 默认 | 调整后 |
|---|---|---|
| `OFSF_GARDEN_CACHE` | 开 | 设为 `0` 每次编码完整布局，仍使用相同的 1016 外层编码。重启后生效，无需清库 |
| `OFSF_MOVEMENT_PROBE` | 关 | 设为 `1` 观察普通移动是否同时就绪、同一收件人成功写出的批次里有多少相邻帧。仍逐条投递 |

[家具预编码](src/scene/garden.rs)只在读取已提交布局后、取得成员锁前构建。至少 128 件，单份至多 1 MiB，全部保留的编码内容合计至多 32 MiB。改家具或家园名后失效，空房释放，超限自动用原路径。时间、成员、点赞、访客次数和个人额度按本次访问生成。管理台 `garden_cache.reused` 只计同一份编码第二次及以后的使用。

## 先确定卡在哪

记录时间、线路、地图和房主 UID。广场的频道号与家园的房主 UID 是两套编号。用同一台主服两次采样的差值判断。

| 现象 | 看什么 | 下一步 |
|---|---|---|
| 多人站着也卡 | `scene_fanout.idle_self_echoes`、其中的 `idle_timing_echoes`、同房 1206 收包和实际心跳 | 对照一个空房。计数每次加一表示一次仅回本人，不能当作省下的总包数 |
| 进门慢 | `network.slow_stages.dispatch` 内的 `transfer`、`scene_snapshot` | 分开检查目标房间、离场、快照及后续加载。1016 已入队仍可能有后续工作 |
| 摆放时卡 | `furniture_room_wait`、`furniture_begin`、`furniture_db_wait`、`furniture_commit` | 依次查同房等待、取连接及开启事务、数据库等待、提交 |
| 大家同时卡 | 心跳排队、`pong_queue.through_batch_flush`、套接字写出与线路耗时 | 该计数包含整批写出和失败路径，只是服务端耗时上界。另测客户端往返时间 |

### 怎么区分心跳间隔和主服排队

在同一进程内对照两次 `network.slow_stages.pong_queue`。用 `request_intervals` 的 `samples`、`at_least_10s` 和 `at_least_30s` 看相邻两次心跳到达主服的间隔。只在同一条已登录连接内计时，超过 30 秒的样本也计入 10 秒档。`last_long_utc_ms` 记录最近一次至少 10 秒的时刻。静默、上行停顿或读包受阻都可能造成空档，不能将其当作往返延迟或处罚依据。

再看成功写出的 `flushed` 和进程内峰值 `peak_successful_flush_us`。若两端均正常，继续排查线路、网关和客户端处理。对照同一时段的枪战房间数、参赛人数、慢帧与同房 1206 的 `recipient_offers`，避免把地图或玩家同时变化误当作枪战开销。

## 同步边界

- [站立同步](src/scene/movement/idle.rs)只合并 9999 场景非副本、非队伍分组、至多 512 字节的标准单主控静止包。仅帧号或延迟变化也可合并。本人照收原包。满一秒后下一次合格上报向同房刷新，有新观众或换队长时也会刷新。旁人离开不触发全房重发。移动、转向、动作、宠物、未知扩展和混合采样照常处理。
- [跨服访客](src/scene/partners/projection.rs)需要成组投递时整组预留队列空间。拥塞时保留上次成功的可见状态，下轮重试，避免重复投递一半的消息。
- [家具变更](src/housing/layout.rs)在事务成功后更新房间内存。普通编辑只改动相关条目。新进房读库，重放用房间副本。两条路径的内容必须一致。
- 手机与 PC 收到相同的减速环（5044006）数据，包括进房快照、手持预览、同房变更和[家具方案](src/housing/schemes.rs)。两端都可[取出、摆放和收回](src/housing/furniture.rs)，沿用原有的归属、库存和承载限制。路径环（5044001）是另一件家具。
- [烟花](src/management/fireworks.rs)限普通公共广场。进场快照带有场次时，同频道的心跳不再重复通知。换频道或调整时段后重新判断。自动放映还取决于樱花活动或广场主题。

## 隔离复测

[原生回归入口](../../tests/rust_game_regression.py)支持 `--groups scene game federation management load movement-probe --observe`。使用编译目录旁的 `examples/native_load`、一次性 PostgreSQL 和本机回环。检查移动入队、写出、实收、掉线后位置四项，另测慢读端。模拟多房投递不能代替真机公网往返。

用[原生站立回归](../../tests/rust_idle_fanout.py)比较两个版本。入口 [rust_action_loops.py](../../tests/rust_action_loops.py) 只在本机启动临时 PostgreSQL 和回环区服。用 `--legacy` 指向本机原始工程，`--pg-bin` 指向 PostgreSQL 工具目录。

1. 在原有整包比较版本上指定 `--idle-fanout --observers 29 --before --binary <旧程序> --output old.json`。
2. 换成 `--idle-fanout --observers 29 --binary <新程序> --output new.json`。两次都用相同的原始资源和工具。
3. 对照 `standing` 与 `moving` 的实收条数、遥测计数及心跳分位数。每轮 30 人同房，另 1 人在异房。首帧和周期刷新均保留，实际刷新次数随调度变化。移动、转向必须逐份收齐，异房必须始终为零。

[场景组](../../tests/rust_game_regression.py)自动创建临时数据库，使用 `--groups scene` 同时覆盖家具重放、大布局编辑和混合房。单独复跑可在一次性库运行[家园测试](../../tests/rust_native_home.py)，分别加 `--garden-projection`、`--furniture-replay` 和 `--mobile-furniture`。另用[动作与烟花测试](../../tests/rust_action_loops.py)检查同房收包和跨房隔离。

[混合房测试](../../tests/native_mobile_furniture.py)核对公共和私人房间的协议收包、方案与库存。安卓先更新至 [0.2.7 和 r35](https://github.com/YCLiuge/OF_SF_Launcher/blob/Android_Rebuild/INSTALL-LAUNCHER.md#摆放减速环)。普通模式即可从原生装饰页放下、搬起和回收。小米平板在隔离服访问 9 个环的家园，7 环重叠时移速仍为 4.5 → 2.25 → 4.5。其他机型如有闪退，记录发生在进房、手持还是触发时。
