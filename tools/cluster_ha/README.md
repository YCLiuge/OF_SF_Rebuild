# 单区服离线拓扑检查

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

默认检查无故障状态，以及每次失去一个完整故障域。示例失去 `az-a` 时保留两个投票者，原同步副本 `data-b` 有资格成为主库。模型按文件顺序显示首个备用区服 `game-b`。`rebuild_sync=true` 表示还需让候补追平，恢复同步保护后才能写入。

## 反例

```powershell
& $check $plan --lose az-a --no-fence
& $check $plan --lose az-b --no-sync
& $check $plan --lose az-a --lose az-b
& $check $plan --lose az-c --lose az-d
```

前三项依次因无法证明隔离、缺少同步保护、失去多数而输出 `BLOCK`。最后一项显示游戏仍有候选路径，治理变更冻结。四项退出码均为 1。退出码 0 表示所选场景在假设下具有候选路径且治理可用，2 表示输入无效。指定故障时只检查指定组合，检查整个拓扑请另跑无参数场景。

## 编辑示例

一行一台主机，空白分隔 `主机名 故障域 控制实体 信任类别 角色...`，`#` 起为注释。标识符限英文字母、数字、点、短横线和下划线。使用虚构标签，无需主机地址、凭据或证书。

| 信任类别 | 可声明的角色 | 约束 |
| --- | --- | --- |
| `core` | `pg-primary`、`pg-sync`、`pg-spare`、`voter`、`realm-active`、`realm-spare`、`content` | 三种数据库角色各一台，三票，一台活动主服。备用主服和只读内容副本需跨域 |
| `edge` | `relay`、`mirror` | 中继和公开目录镜像均需跨域 |
| `trustee` | `signer` | 四个独立实体，每个最多一票，至少三票可用 |

模型禁止同一控制实体跨信任类别。`CONDITIONAL` 依赖人工声明真实、剩余机器健康、隔离成功、候补可追平及其余外部依赖可用。程序不检查实际网络、证书、宿主归属、复制位置、容量、RTO 或 RPO，也不实现选主、签名、授权和重连。
