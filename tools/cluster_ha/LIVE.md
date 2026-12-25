# 原生游戏服与三库接管演练

[部署只读探针](#单独部署只读探针) · [原生演练入口](failover.py) · [数据库夹具](pg_lab.py) · [客户协议](fixture_player.py) · [现场验收](../../CLUSTER_HA.md)

这组工具验证一个区服的登录、领奖和接管。**只读探针**可以独立装到测试区服。**故障注入**仅支持在 Windows 本机新建三个 PostgreSQL 17 实例。没有生产切换接口，不读取现有 DSN，不修改主服默认启动方式。

## 已核对的记录

[2026-12-24 的脱敏样本](example_evidence.json)来自同一台 Windows 测试机上的 PostgreSQL 17.10 和本分支调试构建。先失去同步副本 B，真实游戏事务等待 C 接替。接着只重启游戏进程，原数据库启动标识未变，15.235 秒后完成重登和首次广场奖励核验。广场新增 16 种新手物品，领取的道具 108 仍为 1,000,120 个。此后的切换和重试逐次核对完整背包。

| 主库变化 | 确认点 / 分叉点 | 到原生角色进场 | 商店回执 | 道具 108 |
| --- | --- | --- | --- | --- |
| A → B | `0/1B42110` / `0/1B42188` | 31.421 秒 | 2 | 1,000,180 |
| B → C | `0/3005290` / `0/30052C8` | 19.000 秒 | 3 | 1,000,240 |
| C → A | `0/50061A0` / `0/5006250` | 40.110 秒 | 4 | 1,000,300 |

初始 1,000,000，首笔增加 120，此后每笔增加 60。并发与跨切换重试未增加领取次数。第二轮的本地分叉标记写到 `0/3005400`，超出新时间线分叉点，未进入新主。三轮均从关闭旧写入通道的故障步骤计时到新进程返回场景通知，包含身份核查、角色轮换和测试客户端重登，不含后续在线重建。第二轮额外注入副本离线和取消等待，不能直接与其余两轮比较。没有据此计算线上恢复分位数。

无需启动游戏或数据库即可复核样本，另有测试覆盖位置倒退、错误成员、重复入账和新旧时间线混用。

```powershell
python -I -B tools/cluster_ha/verify_failover.py tools/cluster_ha/example_evidence.json
python -I -B tools/cluster_ha/test_failover.py -v
```

## 复跑

需要 Python 3.12、Rust、项目资源目录、同一小版本的 PostgreSQL 17 服务端和 psql。使用本机可信的二进制、私有工作目录和新的空闲端口。示例从分支根目录执行，按本机布局设置路径变量。不要把凭据或带连接参数的地址放在命令行上。

```powershell
$work = Join-Path $HOME 'of-cluster-ha'
New-Item -ItemType Directory -Force -Path $work | Out-Null
$pg = '../pg/bin'
$psql = '../pg-offline-tools/psql.exe'
$resources = '../../../OF_SF/OverField-Server/resources'
cargo build --locked -p of-game-server --bin of-game-server
if ($LASTEXITCODE) { throw 'game build failed' }
python -I -B tools/cluster_ha/failover.py --pg-bin $pg --psql $psql `
  --work $work --resources $resources --server target/debug/of-game-server.exe --rounds 3
if ($LASTEXITCODE) { throw 'rehearsal failed' }
$report = Get-ChildItem -LiteralPath $work -Filter 'evidence-*.json' |
  Sort-Object LastWriteTime -Descending | Select-Object -First 1
python -I -B tools/cluster_ha/verify_failover.py $report.FullName
```

每次执行在工作目录创建随机子目录。监听地址固定为 `127.0.0.1`。子进程使用隔离的环境和临时 SCRAM 角色，不继承账号库、代理或管理监听设置。只向自己创建的库和游戏进程发请求。正常结束或普通异常时，按本轮进程句柄、数据目录、启动标识关闭服务并清理。未确认停机或发现路径重定向时保留现场并报错。若运行器被外部强制中断，应先核实残留进程与工作目录归属，避免把日志和凭据文件当作证据发布。

`--rounds` 取 1、2 或 3。默认依次由 A、B、C 交出写入权。按以下顺序演练。

1. A 完成初始化后停库，冷复制到 B、C。三库开启 fsync、完整页写入和同步提交。A 指定 `FIRST 1 (ha_b)`。核验主库发送端、备库接收端、系统标识、时间线、刷盘和回放。业务账号只在指定主库按代放行，管理网页关闭。
2. 实际启动 `of-game-server`，尝试再启动一份，核对第二个进程被区服锁拒绝。通过 HTTP 注册合成账号、取得游戏票，发原生消息 1001、1003、1005，读取角色、主数据和 1016 场景通知。此后沿用相同账号重登，校验 UID、槽位、昵称与等级。
3. 只停 B。即使 `/healthz` 仍正常，探针也应拒绝。测试器直连注入一次合成领奖，观察游戏 SQLx 后端在 COMMIT 等待 SyncRep，确认此时 HTTP 未返回。候补 C 追平后切到 `FIRST 1 (ha_c)`，确认原请求完成。重启 B 并追平再恢复原配置，全程使用原游戏控制连接。
4. 只终止游戏进程，停用旧游戏登录角色。确认数据库启动标识未变，以独立账号重新启动游戏。首次进入广场时，检查 `of_native_intro.awarded` 和[新手奖励清单](../../crates/game-server/src/story.rs)里的物品变化。领奖回执、商店计数和道具 108 必须保持原样。此后接管前后与重试前后按完整库存视图逐次比对。
5. 每轮用同一票据与请求号并发领取同一份奖励。以新 WAL 上界核对指定副本，比较真实商店次数、原始回执、库存和奖励数量。第 1、3 轮停原主库并等待游戏因失去租约自行退出。第 2 轮先停候补制造落后，再停同步副本，关闭游戏进程，封闭旧角色，取消专用测试标记的同步等待。标记只在旧主可见，绝不作为玩家交易确认。
6. 验证旧库停机、旧游戏已退出，旧数据目录加拒绝规则和 `standby.signal`。两台副本在恢复模式下断开旧上游，只有故障前已登记、覆盖确认点的同步成员可以晋升。核对 `.history` 分支点。候补跟随新主并验证同步写入后才放行新账号。旧账号仍然被拒绝。
7. 新游戏控制连接的代号必须变更。重新登录并进入场景。用旧票据和原请求号重试，继任票与之前一致。改动商品编号应返回 409。复核背包与商店计数没有重复增加。游戏的真实回包由测试器保留用于比对，客户端丢包通过再次提交原请求来模拟。
8. 新主和同步副本保持在线，在同一备份会话内用 `pg_backup_start` 和 `pg_backup_stop` 建新副本，保留新主 WAL 并从流复制追平。旧机只能用新目录作为异步候补返回，拒绝两代业务角色。仅适用于本工具创建的无表空间、无外部链接的小型合成库。真实部署应使用受管物理备份和专门的恢复流程。

报告只在正常清理后、内存中的证据通过复算且轮数与请求一致时写出。保留原始 JSON，再用独立进程执行上方复算命令。复算器核对交接顺序、WAL 水位、回执与备份记录间的一致性。计数、时间线、耗时必须是正整数，登记与覆盖结论必须是 JSON 布尔值。每轮均新增一笔奖励，所以库存与回执的摘要都不能回到任何先前一轮的值。复算器不认证报告签发者。真实客户端、跨机分区、多数仲裁、独立断电设施、外部投递与下游去重均需另测。

## 双入口撤流

可选模式使用 Python 3.12 与支持 Ed25519 的 `cryptography`。先在仓库根执行下列回环 TCP 回归。两个独立网关进程分别核验路由。三个回显目标持续在线，用来确认旧连接断开确实由撤流或过期触发。

```powershell
python -I -B tools/cluster_ha/test_gateway.py -v
python -I -B tools/cluster_ha/verify_failover.py tools/cluster_ha/example_gateway_evidence.json
python -I -B tools/cluster_ha/verify_failover.py tools/cluster_ha/example_dual_evidence.json
```

[双入口实测记录](example_gateway_evidence.json)来自 2026-12-24 的本机 PostgreSQL 17.10 与调试构建。两入口交替进场 5 次，每次撤流均断开 1 条原生玩家连接。A → B → C → A 三轮分别用时 24.187、13.500、14.969 秒，最终 4 份回执、道具 108 共 1,000,300 个。

若独立网关测试出现 `timed out during startup`，先确认本机测试环境允许新建 Python 子进程并通过私有管道完成握手，检查异常附注中的清理结果。握手发生在接入游戏前。保持 READY 的时限、授权和撤流条件不变，单独复跑 `test_gateway.py` 后再跑完整演练。

在三库命令末尾加 `--gateways`。[联调脚本](gateway_exercise.py)通过同一入口完成 HTTP 注册或登录、领票和 GAME 原生进场。两个入口各有独立进程，各自的两个端口共用一份授权、到期计时和 64 条连接额度。

1. **停止续期。** 首次进场后，保留一条 GAME 和另一入口的一条空闲 HTTP 连接。控制器不续期也不发撤销，观察两条连接断开和四个端口拒绝新会话。测试窗口为签发后 4 至 6 秒。读取超时算失败。验证主服仍健康，晋升前的旧主隔离条件仍不满足。
2. **重新进场。** 接下来四次原生登录交替使用两个入口。每次核对两个端口目标，再主动撤销当前代。切库后从另一网关重试原订单，核对回执并拒绝改参数重试。初次下单和同步副本失联时的事务等待由夹具直连注入。
3. **复核报告。** [本轮样本](example_dual_evidence.json)用 `schema=3`。首轮到期已断开连接，后续主动撤销计数为零。其余各轮记录一个被撤销的 GAME 会话。旧的单服和 GAME 单端口实验仍可用原命令复算。

| 12 月 25 日同机复测 | GAME / HTTP 断开 | A → B | B → C | C → A | 终态 |
| --- | --- | ---: | ---: | ---: | --- |
| 第一轮 | 4.000 / 4.000 秒 | 24.641 秒 | 10.157 秒 | 23.063 秒 | 4 次购买、4 份回执 |
| 第二轮 | 4.000 / 4.016 秒 | 13.172 秒 | 10.250 秒 | 19.610 秒 | 4 次购买、4 份回执 |

两轮使用下方同一 SHA-256 的程序。切库计时截止收到场景通知，后续订单重试与旧库重建另行核对。旧版报告包含了撤流检查，两种计时不宜直接比较。

[网关夹具](gateway_lab.py)只连接本轮预留的三组回环端口。控制消息走私有管道，不能携带地址。授权绑定区服、入口及本次启动随机数、目标、调度代、数据库控制连接代、递增修订与不超过 4 秒的本机单调时限。放行须有三个固定投票者中至少两个签名和目标的独立 READY 签名。拒绝或超时立即断流。撤销后须换新调度代和控制连接代。测试控制器保管所有临时签名密钥，网关只持公钥。本演练不实现跨机选举、独立保管、游戏 TLS 或硬件隔离。

## Windows 候选程序回环复测

2026-12-24 UTC 使用 PostgreSQL 17.10、Python 3.12.13、同一个 Windows 候选程序和两台独立网关进程复跑两次。程序 SHA-256 为 `8962441bb858541d0346fcbca6d29a8f18e28881cc3d3531e4b0fec63561cf72`。复跑时把上方示例的 `--server` 指向待测程序，加上 `--rounds 3 --gateways`。两次均通过原生重登、首次广场奖励、并发重试、三次在线重建和五次双入口撤流。最终时间线为 4，回执与购买计数均为 4，道具 108 共 1,000,300 个。

| 本机运行 | 仅游戏重启 | A → B | B → C | C → A |
| --- | ---: | ---: | ---: | ---: |
| 首次 | 6.250 秒 | 23.063 秒 | 10.500 秒 | 22.140 秒 |
| 增加报告复算与启动诊断后 | 6.562 秒 | 23.484 秒 | 11.781 秒 | 20.547 秒 |

计时包括本机进程启动、数据库核验、合成角色重登和撤流，未包含后续旧节点重建。第二轮额外模拟候补掉队和取消等待。单机复跑时长不足以推算跨机恢复分位数。

## 单独部署只读探针

在 PostgreSQL 17 测试区服，由 DBA 为专用观察账号配置独立认证和只读网络访问。将新建的无登录函数属主名传给 `reader`，已有的观察登录名传给 `observer`。同一集群有多个库时，每个库使用不同属主名。用已经配置的测试连接运行一次。

```powershell
psql -X -w -v reader=ofsf_probe_reader -v observer=ofsf_probe_client `
  -f tools/cluster_ha/install_probe.sql
```

[安装脚本](install_probe.sql)使用独立模式。仅无登录函数属主持有 `pg_read_all_stats` 和读取系统标识所需的授权。观察者只有新增函数的执行权和模式使用权。不要把函数属主赋给观察者或业务账号。原有 PUBLIC 授权和账号已有权限仍然有效，部署前应单独核查。跨机使用受控私网、双向认证及完整证书验证。

受信任的调度方先独立确认多数租约、目标进程、隔离证明和资源版本，调用 `ofsf_ha.observe` 取得本次数据库控制连接的 `generation`。把它与调度代和目标绑定，不能在探测失败后自行接受新的代号。函数参数次序见 [probe.sql](probe.sql)。下例变量均来自已经批准的调度记录。生产连接资料由受控运行环境提供。

```powershell
psql -X -w -qAt -v system_id=$systemId -v realm_db=$database -v db_ip=$dbIp `
  -v db_port=$dbPort -v timeline=$timeline -v writer=$gameLogin -v game_ip=$gameIp `
  -v peer=$syncName -v replicator=$replicationLogin -v peer_ip=$syncIp `
  -v lsn=$confirmedLsn -v generation=$generation -f tools/cluster_ha/probe.sql
```

**必须同时得到退出码 0 和唯一一行 `READY`。** 连接失败、超时、输出不完整或任何非零退出都应关闭对应路由。调用方还需设置连接与进程总超时，持续复查租约并撤掉旧连接。该脚本自身不操作路由。

| 拒绝原因 | 核对内容 |
| --- | --- |
| `database`、`timeline` | 系统标识、库名、数据库 IP、端口、主备身份、当前 WAL 时间线 |
| `sync_policy` | 严格匹配 `FIRST 1 (小写成员名)`、fsync、完整页写入和观察会话的同步提交设置 |
| `realm_owner`、`generation` | 指定登录角色和游戏 IP、[控制连接](../../crates/game-server/src/realm_lease.rs)上的 PRIMARY 共享锁、READY 独占锁、同一 PID 上的随机代锁和预期代号 |
| `sync_peer`、`watermark` | 唯一指定成员名、复制账号、来源地址、流复制状态、15 秒内的反馈、主库和备库刷盘、备库回放 |

该探针检查一次采样。主备需有可靠时钟，备库的反馈间隔应小于 15 秒。它不能证明每条业务连接的会话设置、保护每笔业务提交或独立确认远端物理归属。调用方必须提供当前时间线上的可信确认点，变更复制成员时重新建立同步屏障。交易回包的限制见 [SQLx 实测](POSTGRES.md)。
