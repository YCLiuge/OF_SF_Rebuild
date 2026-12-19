# Rust 主服的运行边界

[开服](RUST_SERVER.md) · [故障分流](OPERATIONS.md) · [管理](crates/game-server/MANAGEMENT.md) · [Mod](MODS.md)

`of-game-server` 对账号、在线角色、原生场景和游戏事务负责。管理网页在同一进程内使用独立入口和调度线程。内容下载、Mod 协作与线路采样分别由配套进程运行。

## 谁连接谁

| 发起方 | 目标与协议 | 负责的状态 |
| --- | --- | --- |
| 启动器和游戏 | 玩家 TLS → ACCOUNT 与 GAME | 区服身份、角色槽位、原生登录和场景 |
| 启动器 | 玩家 HTTPS → `of-mod-service content` | 版本清单、游戏文件和已发布对象 |
| 双端受管模块 | 玩家 WSS → `of-mod-service realtime` | 协作消息、临时房间和家园订阅 |
| 实时服务 | 本机命名管道 → 主服扩展 | 核对在线角色、可见身份和当前频道 |
| 主服 | PostgreSQL | 角色、库存、玩法进度和运营状态 |
| Manager 与浏览器 | 独立管理 HTTPS 或本机管理入口 | 管理员身份、授权、操作与审计 |
| Rust 管理端与 `OFSFSakura` | 本机快照和单槽文件 | 玩家线路、维护标记、请求和回执。仅插件访问官方 HTTPS v4 |

以下源码位置均以本工程为根。使用发行包时，可按模块名对照。

## 一次原生请求

1. `crates/gateway/src/lib.rs` 对玩家入口分流。`crates/game-server/src/wire.rs` 读取游戏帧，`network.rs` 负责登录和连接生命周期。先区分包关联号与消息类型。
2. `routes.rs` 记录默认领域，`message_ids.rs` 记录请求与应答。`runtime/dispatch.rs` 根据本次角色状态处理特例。例如 1851、1745、1747 可改走副本逻辑，1201 可能先由家园转移处理。
3. 角色会话按序处理请求。领域持有自己的业务校验与事务，原生应答、同场通知和入库结果分开验证。`economy/schema.sql` 中的 `of_native_econ_inventory` 组合起始模板与玩家差量。
4. `scene/fanout.rs` 和 `scene/loading.rs` 计算收件人。`runtime/maintenance.rs` 与各领域维护任务处理周期性工作。断开、主动退出和更换角色的清理路径有差别。

## 为什么进游戏后会看不到静止玩家

首包 1016 到达时，客户端的角色系统可能还在初始化。先前已经在场的静止玩家没有新的进入记录，单靠差量无法补回。主服按 `PlayerLoginReq.os_name` 识别 Android 或未提供平台的会话，为这类加载者重投当前可见成员。

- 首次有效的角色上报和延迟检查共同决定何时补发。过早上报会保留一次延迟机会。加载期阈值为 3 秒、18 秒，保存窗口为 120 秒。
- 按当前场景和物理频道排除本人，先处理过期离场，再向加载者发送 1208 ENTER。日志已被覆盖时重新生成快照。明确的桌面平台保留增量路径。
- 角色显示由原生游戏连接处理。即使中继在线，也要分别核对首包、通知和客户端实体。操作步骤见 [运维](OPERATIONS.md)。

## 数据库所有权与并发

| 范围 | 源码入口 | 维护重点 |
| --- | --- | --- |
| 区服持有权 | `main.rs`、`realm_lease.rs` | 独立连接保持数据库所有权。退出撤销就绪状态，旧连接未释放时新实例不能接管 |
| 角色激活 | `runtime/activation.rs`、`identities.rs` | 内部主键、原生协议号与公开 UID 可不同。旧会话不能继续代表新会话写入 |
| 游戏事务 | `schema.sql`、`economy.rs`、`economy/settle.rs` | 复核条件、扣增、提交、重复请求和重登结果。不要用一次成功应答代替持久化验证 |
| 管理工作 | `management/listener.rs`、`management/identity.rs` | 独立调度和管理查询、写入池。管理员身份库与游戏库分别备份 |
| 观测 | `telemetry.rs`、`network/budget.rs` | 同时记录玩家数、同房分布、广播量、响应延迟、排队和失败分母 |

这里的源码文件名相对于 `crates/game-server/src`。旧兼容环境的线程、SQLite 行为或负载记录不能直接套用到 Rust 主服。测试需要区分原生游戏服务、网关传输、内容带宽和终端渲染。
