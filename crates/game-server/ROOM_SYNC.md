# 同房卡顿与家具同步

[工程首页](../../README.md) · [测试结果](../../REVIEW.md)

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

用[原生站立回归](../../tests/rust_idle_fanout.py)比较两个版本。入口 [rust_action_loops.py](../../tests/rust_action_loops.py) 只在本机启动临时 PostgreSQL 和回环区服。用 `--legacy` 指向本机原始工程，`--pg-bin` 指向 PostgreSQL 工具目录。

1. 在原有整包比较版本上指定 `--idle-fanout --observers 29 --before --binary <旧程序> --output old.json`。
2. 换成 `--idle-fanout --observers 29 --binary <新程序> --output new.json`。两次都用相同的原始资源和工具。
3. 对照 `standing` 与 `moving` 的实收条数、遥测计数及心跳分位数。每轮 30 人同房，另 1 人在异房。首帧和周期刷新均保留，实际刷新次数随调度变化。移动、转向必须逐份收齐，异房必须始终为零。

[场景组](../../tests/rust_game_regression.py)自动创建临时数据库，使用 `--groups scene` 同时覆盖家具重放、大布局编辑和混合房。单独复跑可在一次性库运行[家园测试](../../tests/rust_native_home.py)，分别加 `--garden-projection`、`--furniture-replay` 和 `--mobile-furniture`。另用[动作与烟花测试](../../tests/rust_action_loops.py)检查同房收包和跨房隔离。

[混合房测试](../../tests/native_mobile_furniture.py)核对公共和私人房间的协议收包、方案与库存。安卓先更新至 [0.2.7 和 r35](https://github.com/YCLiuge/OF_SF_Launcher/blob/Android_Rebuild/INSTALL-LAUNCHER.md#摆放减速环)。普通模式即可从原生装饰页放下、搬起和回收。小米平板在隔离服访问 9 个环的家园，7 环重叠时移速仍为 4.5 → 2.25 → 4.5。其他机型如有闪退，记录发生在进房、手持还是触发时。
