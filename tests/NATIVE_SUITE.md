# 选择 Rust 回归用例

[工程首页](../README.md) · [结果与边界](../REVIEW.md) · [主服运行](../RUST_SERVER.md)

运行 `rust_game_regression.py --observe --output report.json` 可统计临时主服的应答、状态和通知。按需加 `--groups scene game`。不保存消息正文。

## 从本次改动选测试

这些脚本可能新建数据库、启动主服、使用端口或打开测试浏览器。使用隔离环境与合成角色。已有结果见 [协议与广播](../crates/game-server/GAME_RUNTIME_REVIEW.md) 和 [长测与撤压](../crates/game-server/ENDURANCE_RECOVERY.md)。

| 改动 | 首先运行或阅读 | 追加对照 |
| --- | --- | --- |
| 樱庭探索条件 | [故事 9](rust_story_exploration.py) · `story` 组 | 提前采集、旧档缺标记、45/46 边界、重启和奖励回执 |
| 聊天、禁言与阈值 | [隔离区服](rust_moderation.py) · [插字与表情](rust_chat_expressions.py) · `scene` 组 | 用 `relay` 组核对受管中继，用 [值班界面](manager_duty_browser.mjs) 与 [检测阈值](manager_safety_browser.mjs) 检查权限和并发编辑 |
| 家园角色摆放 | `scene` 组或 `rust_native_home.py --residents` | [资格、访客争座、重启与收回](native_home_residents.py) |
| 同房卡顿、家具和手机 | `scene` 组自动运行[增量重放](native_garden_projection.py)、[大房间重复持有](native_furniture_replay.py)和[手机混合房](native_mobile_furniture.py) | 分开核对 1337 回放、1201 重进、库存与承载。另跑[动作和烟花](rust_action_loops.py) |
| 座椅与家具替换 | `scene` 组或 [家园](rust_native_home.py) 的 `--chairs-only` | [三人切图、换座、换家具、断线和旁观](native_chair_lifecycle.py) |
| 全开档与普通档 | `game` 组或 [全开档](rust_native_fullsave.py) 默认路径 | [生活任务](native_life_tasks.py) · [祈愿](native_prayer_progress.py) · [地图事件](native_story_runes.py) · [铭文与旧档](native_owned_runes.py) |
| 织造、生活技能和染色槽 | [全配方测试](rust_native_sewing.py) 所在的 `sewing` 组 | 开放与隐藏配方、加工、材料恰好够用、拒绝回滚、重发和重登 |
| 首屏、角色、同场投递 | [游戏回归入口](rust_game_regression.py) 的 `scene` 组 · [可见性](rust_scene_visibility.py) | 静止、换频、断线、重连和慢接收者 |
| 管理权限、线路 | [管理员委派](rust_manager_delegation.py) · [模拟线路](rust_manager_sakura.py) | [浏览器线路页](rust_manager_lines_browser.py) · [独立负载](rust_manager_isolation.py) |
| 游戏下载和受管发布 | [内容调速](rust_manager_delivery.py) · [发布](rust_mod_publish.py) | [发布工作台](rust_manager_mod_browser.py) · [下载对象](../tools/test_game_delivery.py) |
| 表情、画架与房间 | [作者命令对照](rust_realtime_author.py) · [角色绑定](rust_mod_bridge.py) | 双端原生表情栏、不同频道、第三人、离开与重新进入 |
| 容量和长期稳定性 | [容量脚本](rust_game_capacity.py) | 先核对负载工具、数据库与时钟。用专项报告记录失败、撤压和恢复 |

以下示例从工程根目录运行。`$game` 指向已编译的测试主程序，`$legacy` 指向授权的原版对照工程根，`$pgBin` 指向隔离 PostgreSQL 工具目录，`$report` 是本次新结果文件。

```powershell
python -B tests/rust_game_regression.py --binary $game --legacy $legacy --pg-bin $pgBin --groups scene --output $report
python -B tests/rust_game_regression.py --binary $game --legacy $legacy --pg-bin $pgBin --groups sewing --output $report
python -B tests/rust_manager_sakura.py --binary $game --pg-bin $pgBin --resources (Join-Path $legacy 'resources')
```

`sewing` 使用独立的 PostgreSQL 临时库，已纳入 `game`。对照修复前的程序时，单独运行 `rust_native_sewing.py` 并传入相同的 `--binary`、`--legacy`、`--pg-bin` 以及 `--reproduce`。该模式要求旧版在材料齐全时返回 13。

`--groups` 还支持 `load`、`story`、`federation` 和 `relay`。下文保留历史基线、脚本索引和旧服未通过断言。

## 多作者扩展

- `node --test tests/manager_mod_files.mjs` 检查多目录导入、冲突和单包恢复的请求。
- `cargo test -p of-game-server management::mod_publish` 检查版本冲突、历史签名、损坏对象和跨 24 版恢复。
- `python tests/rust_manager_mod_browser.py --binary target/release/of-game-server.exe` 在独立数据库和 Edge 中验证授权、草稿、签名下载与两个作者的独立启停。可用 `--pg-bin` 指向本机 PostgreSQL 工具目录。只使用测试内容。

## 2026-12-12 万人本机回归

调试构建，主服内嵌 TLS，预置游戏票。8 个工作线程，32 条 PostgreSQL 连接，500 个房间各 20 人。测试覆盖单机协议与落库，不含公网、FRP、账号取票或万人同屏。

| 场景 | 结果 | 核账 |
|---|---|---|
| 设置读写与移动 | 约 20 秒完成 90,000 次请求，4,499 次/秒。发送后 P99 读 2.76 ms、写 14.91 ms、移动 2.71 ms | 10,000 份设置、10,000 个最终位置、600,000 次移动投递均匹配 |
| 同时兑换同一不限量礼包 | 首秒完成 2,228 笔，全部完成用时 3.41 秒。发送后 P99 为 3.33 秒 | 10,000 份回执和 10,000 份余额均匹配 |

优化前后各跑一次。混合测试中数据库回滚计数从 10,000 降至 1，兑奖测试从 10,000 降至 0。主要变化来自普通登录跳过空验证码事务。兑奖耗时从 3.43 秒变为 3.41 秒，两次结果接近，仍有集中排队。

在 Rust 项目根目录配置测试库和资源目录后运行。第二轮在相同命令末尾加 `--campaign-burst`。

```powershell
cargo build --locked -p of-game-server --bin of-game-server --example native_load
python tests/rust_native_load.py --build-dir target/debug --players 10000 --group 20 --rounds 3 --rate 4500 --workers 8 --tls
```

## 独立 Rust 进程

发行验收使用已冻结的 Windows x64 主程序、原客户端协议和每组独立创建的 PostgreSQL 数据库。玩法与管理路由清单来自一次真实启动的旧服。域回归另行核对回包内容、通知顺序、跨角色可见性、奖励、重连和重启后的持久化结果。多人及容量用例经网络连接到独立主进程。

| 要复查的行为 | 入口 |
| --- | --- |
| 注册、TLS 接管、原服 HTTP 和原始客户端资源 | [六组 HTTP 验收](../tools/verify_native_http.py)、[动态资源逐字节对照](rust_retail_overlays.py) |
| 双人动作的邀请、开始、双方停止、换搭档、晚加入、慢接收者与跨房广播 | [原协议多人动作与心跳回归](rust_paired_actions.py) |
| 普通动作连播、瞬时姿势、停止后重播、烟花排期与切频道 | [隔离数据库与原生客户端协议回归](rust_action_loops.py) |
| 网页管理台的工作台、GM 精确查找、重置密码、照片巡检和容量保存 | [Edge 操作回归](rust_manager_browser.py)、[原生管理接口与权限](rust_native_management.py) |
| 队伍、课程、竞技场、Boss Rush、野外与个人存档继承 | [多人和迁移场景](rust_native_teams.py) |
| 经济、礼包、抽卡、发奖和副本结算 | [经济](rust_native_economy.py)、[副本](rust_native_dungeon.py)、[永久兑换](rust_native_fullsave.py) |
| 剧情、家园、社交与真实 Mod 回包 | [剧情](rust_native_story.py)、[家园](rust_native_home.py)、[社交与 Mod](rust_native_social.py) |
| 全区旧档、事务恢复、拆分 UID、公用资源和运营回执 | [冷备与恢复](rust_backup.py) |
| 万人设置写入、20 人房移动、同时领取背包奖励 | [真实 TLS 负载及逐角色核账](rust_native_load.py) |
| 解压发行 ZIP 后独立开服、验证线程数、重连 | [便携发行包](portable_native.py) |
| 自定义版本、未知 Mod 帧、缺省版本与重连 | [开放客户端用例](rust_open_clients.py)，由 TLS 测试调用 |
| 不同线路的同一区服、旧启动器建角与目录热发布 | [启动器合约对照](rust_launcher_contracts.py) |
| 双节点混用旧服和 Rust、节点异常退出与玩家重新出现 | [跨服场景](rust_scene_federation.py) |
| 旧服首次进入、重新取票和显式恢复的落点 | [原版运维工具对照](legacy_operations.py) |
| 首次抛竿、换饵、同款双竿、换频和单次扣费 | [钓竿实例回归](rust_native_fishing.py)，运行 `python tests/rust_native_economy.py --fishing` |
| 历史钓获、修复前装备、封存标记与回滚 | [钓鱼差分](rust_fishing_recovery.py) |
| 恢复时失去数据库连接、写入尚未结束时控制连接断开 | [离线归档](rust_offline_lease.py) 和 [区服接管](rust_realm_ownership.py) |

数据库与证书准备方式见[主服运行说明](../RUST_SERVER.md)。需要检查某个客户端变体时，应保留原客户端的消息 ID、包号、事件顺序及角色初态。同包号重传与新发一次操作可有不同结果。

复跑容量曲线时，用同一次 release 构建生成 `of-game-server.exe` 和 `examples/native_load.exe`。驱动先在新数据库准备测试账号及票据，每个客户端实际完成 TLS 建连、游戏验票、进场并通过心跳屏障才开始计时。以下示例在 Windows 回环链路同时维持 10,240 名在线角色。

```powershell
cargo build --release --locked -p of-game-server --bin of-game-server --example native_load
python tests/rust_native_load.py --build-dir target/release --tls --workers 8 --pg-connections 32 --players 10240 --group 20 --source-ip 127.16.1.1 --first-port 30000 --rounds 45 --rate 10000 --writes-only
python tests/rust_native_load.py --build-dir target/release --tls --workers 8 --pg-connections 32 --players 10240 --group 20 --source-ip 127.16.1.2 --first-port 30000 --campaign-burst
```

第一组按单调时钟独立发包，从计划发包时刻统计 P99，并对全体最终存档逐行核对。第二组让全部在线角色同时领取同一活动的道具，核对每条原协议回包、每个角色的领取回执和最终背包数量。压测报告保存服务端与驱动程序的 SHA-256，以及数据库同步提交和磁盘刷写设置。

## Python 兼容服对照环境

在重构目录运行以下命令。测试直接发现当前原服 `tests/test_native_*.py`，每个用例保留原有的入口、资源目录、原生报文和断言。需要已经构建的 `rebuild_realm` 动态库。报告目录应提前创建。

```powershell
& '..\OverField-Server\runtime-win64\python.exe' -B tests/native_suite.py --build-dir target/release --report native-results.json
```

每个用例使用独立进程和用例自建的临时状态，默认并行度为 2，可指定 `--jobs 1`。`--filter test_native_chat` 可以单独重跑。`--resume --report native-results.json` 从同一份结果继续尚未记录的用例。源代码、资源目录和二进制版本变更后应使用新报告。

原服在进程内创建 `LocalGameService` 的用例安装 Rust 场景处理器，并使用与主管一致的共享输入适用条件。以子进程启动区服的网关和联邦用例改经 `of_rebuild.py` 启停。测试库使用原服协议夹具创建的 SQLite 临时存档。实际 PostgreSQL 单一写入、首次迁移、故障和回滚由 `archive_roundtrip.py`、`room_decor_roundtrip.py` 及 `archive_concurrency.py` 在配置测试 DSN 的环境中分别验证。

JSON 中 `runtime.shared`、`runtime.compat_input`、`runtime.supervisor` 分别统计成功执行测试时启动的共享输入服务、兼容输入服务和重构主管进程。`component_only` 表示正常入口完成、没有启动游戏运行时。`external` 或 `partial` 记录用例自身提示的跳过内容。默认执行原服自测参数，可选的商业客户端资源包校验仅在提供实际文件时才能另行验证。

出现失败时，运行器用相同解释器、原服代码、资源目录和默认参数再跑一遍原服。报告保留两边的异常及其原始用例行号，`stock_status` 给出原服结果，`same_failure_site` 标记是否在同一条用例断言失败。原服也失败的项目仍计入失败项。指定 `--compare-failures native-results.json` 可复核已有报告中的失败项。

## 2026-12-07 本机结果

对工作区原服的 120 个默认入口分别执行。本次使用内置 Windows Python、debug 版本 Rust 场景库和本地原服资源。113 个用例经过重构服务入口并通过，其中实际启动了 247 次共享输入服务、1 次兼容输入服务、3 个重构主管子进程。资源快照用例通过其独立组件校验。默认入口没有报告缺失外部依赖。另有 6 项在重构版与未修改的原服上均失败，两边落在同一条用例断言。可按上方命令在独立本机环境生成新报告。

| 原服用例 | 首个未通过的用例断言 |
|---|---|
| `test_native_archive_editions.py:84` | 2026-12-01 典藏转盘是否关闭 |
| `test_native_chat.py:212` | 重启后的附近聊天历史内容 |
| `test_native_collection_rewards.py:134` | 旧号文件收藏奖励状态 |
| `test_native_garden_likes.py:84` | 重登后点赞额度与累计点赞数 |
| `test_native_import_identity.py:176` | 导入角色的登录、主数据与家园频道 ID |
| `test_native_import_resume.py:84` | 无任务导入样本的主数据任务列表 |

网关用例包含在 113 项中。该夹具在构造区服后设置远端账号验证，运行器按最终启动配置选择兼容输入后重跑通过，覆盖真实 TLS 网关及原生凭证交接。上述六个失败用例中，排在失败断言以后的步骤没有得到该用例的覆盖。
