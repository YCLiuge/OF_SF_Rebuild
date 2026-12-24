# 单区服离线拓扑检查

本页检查节点分布和可用人数。用[接管顺序演练](REHEARSAL.md)验证切换与重试顺序。要运行原生登录、领奖、物理复制、切主和旧机重建，请读[三库演练与只读探针](LIVE.md)。[PostgreSQL 与 SQLx 实测](POSTGRES.md)解释了取消同步等待后，提交可能返回成功，指定备库却还没有收到变更的原因。

[双入口撤流](LIVE.md#双入口撤流)可单独测试两个网关的回环 TCP 路由、续期与旧连接隔离，也可接到三库原生演练。

配合[分布式区服提案](../../CLUSTER_HA.md)检查声明的节点分布及故障假设。独立 Rust 程序只读取传入的文本，无第三方依赖，不连接服务，不执行切换。无需 Cargo 工作区或真实账号。

## 在仓库根运行

以下为 PowerShell 示例。其他平台把可执行文件名换成本地形式即可。

```powershell
New-Item -ItemType Directory -Force -Path target/cluster-ha | Out-Null
rustc --edition=2021 -D warnings --test tools/cluster_ha/check.rs -o target/cluster-ha/tests.exe
./target/cluster-ha/tests.exe
rustc --edition=2021 -D warnings tools/cluster_ha/check.rs -o target/cluster-ha/check.exe
$check = './target/cluster-ha/check.exe'
$plan = 'tools/cluster_ha/topology.txt'
& $check $plan
& $check $plan --lose az-a
```

默认分别检查正常状态、逐一失去整个故障域、逐一退出整家中继或镜像提供方。示例有 4 个域和 3 个提供方，共 8 组。失去 `az-a` 时保留两个投票者，原同步副本 `data-b` 是候选主库。模型按文件顺序显示首个备用区服 `game-b`。`rebuild_sync=true` 表示还需让候补追平，恢复同步保护后才能写入。

## 整家提供方退出

```powershell
& $check $plan --controlled transit-a --controlled transit-c
& $check $plan --lose-provider transit-a --controlled transit-c
& $check $plan --lose-provider transit-a --controlled transit-a
```

第一条为全部 8 组场景增加一项要求，至少保留一台由指定实体控制的中继。第二条移除 `transit-a` 在各域的全部中继与镜像，仍有 `controlled_relay=front-c`。第三条仅指定退出方为受控入口，虽有其他线路也会报 `BLOCK no surviving controlled relay`。

`--controlled` 接受有中继的 `edge` 实体名。受控关系由检查者声明，未声明时显示 `undeclared`，只检查中继剩余数量。可重复指定 `--lose-provider`、`--controlled` 和 `--lose`。中继没有核心权限，目录镜像另行检查。即使有受控中继存活，[入口验收](../../CLUSTER_HA.md#1玩家从哪里进入)仍须检查网关能否独立核对路由、拒绝旧代并断开旧会话。

## 申请人回避

```powershell
& $check $plan --applicant council-1
& $check $plan --lose az-c --applicant council-1
& $check $plan --lose az-a --applicant council-1
```

**申请人回避后，仍须三名独立治理人批准同一提案。** `signers` 是在线人数，`eligible` 排除在线申请人。三例的在线和可批准人数分别为 4/3、3/2、3/3。第二例虽显示 `governance=online_quorum`，但只有两人可批准，`proposal=frozen`，退出码为 1。已授权的游戏接管仍可继续。第三例申请人已离线，无需再扣一票。

`proposal=quorum_possible` 只说明人数足够，程序不收集或验证签名。未指定申请人时显示 `proposal=unassessed`。

## 反例

```powershell
& $check $plan --lose az-a --no-fence
& $check $plan --lose az-b --no-sync
& $check $plan --lose az-a --lose az-b
& $check $plan --lose az-c --lose az-d
```

前三项依次因无法证明隔离、缺少同步保护、失去多数而输出 `BLOCK`。最后一项显示游戏仍有候选路径，治理变更冻结。四项退出码均为 1。退出码 0 表示所选场景均有候选路径且人数达标，2 表示输入无效。指定故障或申请人时只检查指定组合。单独指定受控入口仍会跑全部场景。

## 编辑示例

一行一台主机，空白分隔 `主机名 故障域 控制实体 信任类别 角色...`，`#` 起为注释。标识符限英文字母、数字、点、短横线和下划线。使用虚构标签，无需主机地址、凭据或证书。

| 信任类别 | 可声明的角色 | 约束 |
| --- | --- | --- |
| `core` | `pg-primary`、`pg-sync`、`pg-spare`、`voter`、`realm-active`、`realm-spare`、`content` | 三种数据库角色各一台，三票，一台活动主服。备用主服和只读内容副本需跨域 |
| `edge` | `relay`、`mirror` | 中继和公开目录镜像均需跨域 |
| `trustee` | `signer` | 四个独立实体，每个最多一票，至少三票可用 |

模型禁止同一控制实体跨信任类别。`CONDITIONAL` 依赖人工声明真实、剩余机器健康、隔离成功、候补可追平及其余外部依赖可用。程序不检查实际网络、证书、宿主归属、复制位置、容量、RTO 或 RPO，也不实现选主、签名、授权和重连。
