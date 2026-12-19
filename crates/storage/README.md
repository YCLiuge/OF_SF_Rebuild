# 历史兼容环境　PostgreSQL 堆叠资产

以下是旧兼容存储库的对照说明。独立 Rust 主服使用 `crates/game-server/src/economy` 中的事务与表。迁移时要单独核实旧版外置存储已完整导出。

`rebuild-storage` 保存已分配 UID 的原生 `BaseItem` 数量。它提供玩家级写入排序、批量增减、按活动领取、持久回执和所有权代次。调用方负责验证登录身份、将道具模板解析为堆叠物并决定发奖内容。原服招募还涉及轮换卡池、保底、重复转化、实例物品和抽卡历史，这些操作仍由兼容玩法处理。上线时应按角色和资产域指定唯一的写入方。

## 管理入口

在工作区根目录构建 `cargo build --locked --release -p rebuild-storage`。将 `DATABASE_URL` 注入管理进程的环境，再运行 `target/release/ofsf-assets`。以下参数演示了新角色先领 12 张券、消费 2 张、换负责人后重试同一笔消费的过程。

```text
init
create 1000001
publish opening-1 104:12
claim 1000001 1 opening-1
adjust 1000001 1 purchase-001 104:-2
transfer 1000001 1
adjust 1000001 2 purchase-001 104:-2
show 1000001
```

最后余额为 10。相同操作号和内容返回首次提交的回执，操作号复用于不同内容时返回冲突。一次 `adjust` 可同时修改 1 至 128 个堆叠，余额不足、整数溢出或事务提交失败时整笔回滚。已发布活动的奖励内容固定，玩家申领时只提交活动标识。上述管理命令需连接受信任的内部数据库。

## 并发与接管

每个进程按 UID 排队再获取连接。等待同一玩家时，其他 UID 仍可使用连接池。每个 UID 最多允许 128 个在途操作，本机等待超过 2 秒返回繁忙，跨进程依靠 PostgreSQL 玩家行锁与代次检查。连接池大小由服务构造时设置。过载时，上游按该命令原有操作号限次退避重试。未知提交结果也使用同一操作号重试。

活动申领和批量资产写各用一条 SQL 调用完成所有权校验、余额与回执落盘。SQLx 读取到 PostgreSQL 确认语句结束才返回结果。接管方在旧会话失效后用预期代次做比较并更新，过期的旧节点收到 `StaleEpoch`。管理程序应单独保存操作号以便重试，原生客户端断线重连的抽卡语义仍需协议层恢复。

## 验证

将 `OF_REBUILD_TEST_DATABASE_URL` 指向允许创建临时数据库的测试集群。每个集成测试创建自己的数据库并在成功后删除。

```sh
cargo test --locked -p rebuild-storage --lib
cargo test --locked --release -p rebuild-storage --test postgres -- --ignored --test-threads=1 --nocapture
```

Windows x64 同机 PostgreSQL 17.10，32 条池连接、8 个 Tokio 工作线程，`fsync=on`、`synchronous_commit=on`。预先创建 10,000 个不同 UID，统一放行 10,000 个申领任务，每次事务更新一个堆叠和一个回执。P99 从统一放行至业务调用返回，包含任务调度和连接池等待。墙钟计到压测端收集完所有任务结果。每轮验证 10,000 笔回执及每个角色的最终余额。

| 轮次 | 墙钟时间 | 已确认笔数/秒 | 申领 P99 | 错误 |
|---|---:|---:|---:|---:|
| 1 | 1.162 s | 8,606 | 762 ms | 0 |
| 2 | 1.241 s | 8,056 | 777 ms | 0 |
| 3 | 1.236 s | 8,093 | 785 ms | 0 |

前三轮为连续的独立压测。加入停服迁移测试后，全套回归中的一次复测为 1.327 秒、7,538 笔/秒、P99 848 ms，10,000 个角色和回执全部对账成功。该测试测量单主库、单次活动突发。真实玩家接入、异地同步复制、持续混合负载和故障切换需分别验证。

## 从停服备份迁入堆叠资产

在旧服正常停服后执行其 `backup` 命令，取得同时包含 `game.sqlite` 和 `identity.sqlite3` 的备份 ZIP。以下 PowerShell 示例从新工作区根目录执行，`DATABASE_URL` 应指向新资产域的独立 PostgreSQL 数据库。

```powershell
$legacy = (Resolve-Path '../OverField-Server').Path
$runner = Join-Path $legacy 'runtime-win64/python.exe'
$tool = 'crates/storage/import_snapshot.py'
$assetBin = (Resolve-Path 'target/release/ofsf-assets.exe').Path
& $runner -B $tool scan --server $legacy --backup 'opening.zip'
& $runner -B $tool import --server $legacy --backup 'opening.zip' --assets-bin $assetBin
& $runner -B $tool verify --server $legacy --backup 'opening.zip' --assets-bin $assetBin
```

`scan` 可离线执行，输出两个数据库的 SHA-256、投影摘要、角色数、库存行数，以及按原因汇总的排除数。工具按备份清单校验两个文件的大小和哈希，再用 SQLite 完整性检查和旧服的 Protobuf 描述解析库存。身份库仅用于快照校验和读取 UID 起始规则；账号、密码、登录票据和昵称均留在原账号系统。导入时写入旧内部角色编号、公开 UID、原生线上 UID 的映射。缺少旧角色别名或遇到 UID 冲突时整个投影失败。

| 旧服数据 | 导入行为 |
|---|---|
| `items` 中常规背包的 `BaseItem` | 核对行键、物品 ID、嵌套模板 ID、资源目录类别和非负数量。当前余额进入 `stack`，原始 Protobuf 包含的品质、NEW 标志等开服元数据进入 `legacy_stack`。 |
| `items_s` | 这是按 `instance_id` 寻址的实例表。逐行单独计数，实例和同模板堆叠物各自核验。 |
| 临时背包、临时仓库、其他载荷、附带转化物或扩展字段 | 按原因排除，防止改变可用背包余额。 |
| 家具 | 原服在仓库展示中合并了持有和已摆放的家具，单独排除，留给家园域整体迁移。 |

`import` 要求目标资产域为空。通过 COPY 将投影装入事务临时表，检查唯一键、外键和摘要，所有角色、映射、期初余额、源记录及指纹在同一事务提交。重复提交同一快照返回 `already_imported`，后续玩家消费或奖励得到保留。其他源快照或已有业务数据会得到拒绝。`verify` 在一致性读快照中逐行核对 UID、原始物品数据和当前余额，适用于开放写入前验收。开放写入后出现差异时应查看新库业务回执。

验证覆盖真实原生账号首次登录、进图、停服备份、导入、改币后重跑、差异报告和拒绝换源，以及临时仓库、额外物品和歧义 UID。原生新号样本共有 3,302 行物品，包含 1,350 个可迁入堆叠、732 个家具行、678 个实例行和 542 个其他载荷。数据库迁移完成后，旧服经济玩法仍使用本服权威数据库，正式切换应以整条扣款及发奖路径通过协议回归为条件。
