# 同房卡顿与家具同步

[工程首页](../../README.md) · [测试结果](../../REVIEW.md)

## 先确定卡在哪

记录时间、线路、地图和房主 UID。广场的频道号与家园的房主 UID 是两套编号。用同一台主服两次采样的差值判断。

| 现象 | 看什么 | 下一步 |
|---|---|---|
| 多人站着也卡 | `scene_fanout.idle_self_echoes`、同房 1206 收包和实际心跳 | 对照一个空房。计数每次加一表示一次仅回本人，不能当作省下的总包数 |
| 进门慢 | `network.slow_stages.dispatch` 内的 `transfer`、`scene_snapshot` | 分开检查目标房间、离场、快照及后续加载。1016 已入队仍可能有后续工作 |
| 摆放时卡 | `furniture_room_wait`、`furniture_begin`、`furniture_db_wait`、`furniture_commit` | 依次查同房等待、取连接及开启事务、数据库等待、提交 |
| 大家同时卡 | 心跳排队、`pong_queue.through_batch_flush`、套接字写出与线路耗时 | 该计数包含整批写出和失败路径，只是服务端耗时上界。另测客户端往返时间 |

## 同步边界

- [站立同步](src/scene/movement/idle.rs)只合并广场与家园中不超过 512 字节、内容完全相同的普通静止帧。保留本人应答。满一秒后下次合格上报向同房刷新，进出房或换队长会刷新。移动、转向、动作、宠物和未知扩展照常处理。
- [家具变更](src/housing/layout.rs)在事务成功后更新房间内存。普通编辑只改动相关条目。新进房读库，重放用房间副本。两条路径的内容必须一致。
- 手机与 PC 收到相同的减速环（5044006）数据，包括进房快照、手持预览、同房变更和[家具方案](src/housing/schemes.rs)。两端都可[取出、摆放和收回](src/housing/furniture.rs)，沿用原有的归属、库存和承载限制。路径环（5044001）是另一件家具。
- [烟花](src/management/fireworks.rs)限普通公共广场。进场快照带有场次时，同频道的心跳不再重复通知。换频道或调整时段后重新判断。自动放映还取决于樱花活动或广场主题。

## 隔离复测

[场景组](../../tests/rust_game_regression.py)自动创建临时数据库，使用 `--groups scene` 同时覆盖家具重放、大布局编辑和混合房。单独复跑可在一次性库运行[家园测试](../../tests/rust_native_home.py)，分别加 `--garden-projection`、`--furniture-replay` 和 `--mobile-furniture`。另用[动作与烟花测试](../../tests/rust_action_loops.py)检查同房收包和跨房隔离。

[混合房测试](../../tests/native_mobile_furniture.py)核对公共和私人房间的协议收包、方案与库存。安卓先更新至 [0.2.7 和 r35](https://github.com/YCLiuge/OF_SF_Launcher/blob/Android_Rebuild/INSTALL-LAUNCHER.md#摆放减速环)。普通模式即可从原生装饰页放下、搬起和回收。小米平板在隔离服访问 9 个环的家园，7 环重叠时移速仍为 4.5 → 2.25 → 4.5。其他机型如有闪退，记录发生在进房、手持还是触发时。
