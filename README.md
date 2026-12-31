# OF_SF_Rebuild

这里维护 OverField 的 Rust 主服、管理台、Mod 实时与内容服务，以及独立的线路插件。准备部署前，请先阅读 [验收清单](HANDOFF.md) 并核对目标区服版本。

`main` 维护生产使用的单服架构。集群故障切换在 [distributed 分支](https://github.com/YCLiuge/OF_SF_Rebuild/blob/distributed/CLUSTER_STATUS.md)独立演练。

## 从任务开始

| 要做什么 | 先读 | 实现与验收 |
| --- | --- | --- |
| 管理 PC 枪战好友赛 | [训练甲板](tests/manager-deck.md) | 广场信标、房间容量、停止招募、权限与回归 |
| 配置跨服互见和文字聊天 | [跨服互通](PARTNER_LINKS.md) | 核心管理员可直接登记公网入口或从已发现节点添加。按服配置地图线路、附近文字和世界频道，支持紧急断开 |
| 停服维护、重新开服 | [管理台操作](crates/game-server/MANAGER-LIFECYCLE.md) · [验收步骤](tests/manager-lifecycle-checks.md) | 用「安全停服」保留管理页，再点「开服」。宿主完整退出后需在主机启动 |
| 注册突增、未填资料新号反复启动 | [注册限额](REGISTRATION_LIMITS.md) · [新号启动限额](FRESH_LAUNCH_LIMIT.md) | 分开查看每分钟与每小时计数、拒绝数及重启时间 |
| 回收已删除账号的展示 UID | [人工复核与投放](tests/recovered-labels.md) · [分配代码](crates/game-server/src/accounts/recovered.rs) | 只给新号分配经审核的空号。旧号不变，存档和联机编号继续递增 |
| 背包较大的角色进场慢 | [映像批量同步](POSTER_BATCH.md) | 核对批量资格、单条回退和进场前后物品数量 |
| 多人同屏卡顿、家具、减速环 | [排查路径](crates/game-server/ROOM_SYNC.md) | [广播](crates/game-server/src/scene/movement/idle.rs) · [家园](crates/game-server/src/housing/layout.rs) |
| 查处刷屏、临时禁言、设置封禁时长 | [在线值班](crates/game-server/MODERATION.md) | [调整阈值](crates/game-server/MODERATION.md#调整阈值) · [权限](crates/game-server/MODERATION.md#授权) |
| 樱庭探索已达标、聊天插字报错 | [游戏回归](crates/game-server/GAME_RUNTIME_REVIEW.md#樱庭世界完成度) | [主线重启用例](tests/rust_story_exploration.py) · [光标用例](tests/rust_chat_expressions.py) |
| 已有原生发行包，准备开服 | [原生主服运行](RUST_SERVER.md) | [启动参数](crates/game-server/src/settings.rs) · [停服与恢复](OPERATIONS.md) |
| 排查掉线、进场看不见人、换频 | [故障分流](OPERATIONS.md) | [加载补发](crates/game-server/src/scene/loading.rs) · [可见性测试](tests/rust_scene_visibility.py) |
| 联合演算结算没分、接力后血量异常 | [计分和挑战记录](crates/game-server/GAME_RUNTIME_REVIEW.md#联合演算计分) | [隔离回归](tests/rust_native_arena.py) |
| 改玩法、经济或存档 | [架构和状态](ARCHITECTURE.md) · [经济](crates/game-server/ECONOMY.md) | [原生请求](crates/game-server/src/routes.rs) · [实际分派](crates/game-server/src/runtime/dispatch.rs) |
| 切换日常或万圣节布景 | [广场布景](crates/game-server/MANAGEMENT.md#广场布景) | [客户端对照](crates/game-server/GAME_RUNTIME_REVIEW.md#客户端协议) · [排期隔离测试](tests/rust_native_calendar.py) |
| 队员到达组队信标后一直未就位 | [信标与就位](crates/game-server/GAME_RUNTIME_REVIEW.md#信标与就位) | [处理入口](crates/game-server/src/multiplayer/readiness.rs) · [双人回归](tests/rust_native_courses.py) |
| 坐不了椅子、换家具后仍占座 | [座椅排查](crates/game-server/GAME_RUNTIME_REVIEW.md#座椅与家具) | [联机复验](tests/native_chair_lifecycle.py) |
| 生活任务不涨、铭文等级异常 | [普通档与全开档](crates/game-server/ECONOMY.md#生活任务与铭文) | [隔离回归](tests/rust_native_fullsave.py) |
| 排查织造、扣料或染色槽 | [织造结算](crates/game-server/ECONOMY.md#时装织造) | [制作入口](crates/game-server/src/economy/life/crafts.rs) · [全配方回归](tests/rust_native_sewing.py) |
| 接入 Manager 或分配权限 | [Windows 入口](desktop/manager/README.md) · [管理工作台](crates/game-server/MANAGEMENT.md) | [操作定义](crates/game-server/content/manager-schemas.json) · [权限回归](tests/rust_manager_delegation.py) |
| 核对玩家线路 | [Sakura 服务](crates/sakura-agent/README.md) | [管理适配器](crates/game-server/src/management/sakura.rs) · [快照与权限测试](tests/rust_manager_sakura.py) |
| 新增、更新或停用某个作者的 PC 扩展 | [独立包](MODS.md#独立扩展) · [SDK 示例](https://github.com/YCLiuge/OF_MOD_SDK/blob/v0.4.0/docs/Publishing.md) | [管理台操作](crates/game-server/MANAGEMENT.md#按模块发布) |
| 核查客户端协议覆盖 | [逐条验证说明](REVIEW.md) · [原始报告](tests/results/rust-game-surface-20261225.json) | [静态对照](https://github.com/YCLiuge/OF_Contracts/blob/main/docs/rust-routes-v1.md)核对 303 个请求中的 297 条默认路由 |
| 修改 Mod、自定义消息或表情 | [协议边界](MODS.md) · [实时与内容](crates/mod-service/README.md) | [作者兼容](tests/rust_realtime_author.py) · [受管发布](crates/mod-service/PUBLISHING.md) |
| 提供游戏下载与修复 | [游戏分发](GAME_DELIVERY.md) · [玩家网关](crates/gateway/README.md) | [内容控制](crates/mod-service/src/content/delivery.rs) · [限速回归](tests/rust_manager_delivery.py) |
| 准备发行、迁移或评估性能 | [构建和打包](PACKAGING.md) · [旧档迁移](tools/MIGRATION.md) | [验收与历史证据](REVIEW.md) · [回归选项](tests/NATIVE_SUITE.md) |

## 分清正在运行的组件

- `of-game-server` 处理原生账号、游戏会话、在线场景、PostgreSQL 事务和独立管理入口。玩家 TLS 可由主服内置网关承载。
- `of-mod-service realtime` 处理扩展联机，`of-mod-service content` 提供只读下载。两者可分别运行。游戏角色的可见性由原生场景决定。
- `of-sakura-agent` 作为独立 Windows 服务 `OFSFSakura` 运行。管理台通过本机文件读取快照和提交变更。维护标记只供值班人员查看。
- 旧 `OF_SF` 仅用于资源输入、迁移和行为对照。日常维护以本工程对应版本的 Rust 实现为准。

## 其他工程与资源

PC、安卓、共享 SDK、受管作者模块及实际游戏资源由使用者另行提供。可从[交付说明](GAME_DELIVERY.md)、[Mod 协议与组件](MODS.md)和[回归选项](tests/NATIVE_SUITE.md)了解各自所需的输入。

单独取得发行包时，请从随包的 `RUST_SERVER.md` 开始。工作区源码链接、历史结果与可选工具只在相应工程或配套包中提供。
