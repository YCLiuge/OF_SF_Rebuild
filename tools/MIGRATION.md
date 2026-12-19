# 旧区服冷备迁移到原生主服

离线迁移工具用于把旧区停服备份导入独立 PostgreSQL 数据库。新建原生区服和日常运行无需安装这些工具。请在可信维护机上使用匹配版本的原版参考工程、原生主服和解压后的迁移包。临时数据与导入文件按私人存档保管。

## 准备和演练

1. 保留原区备份原件、程序、资源和时间。记录备份的 SHA-256。每次演练使用独立工作目录、全新数据库和测试端口。
2. 旧兼容环境若启用过外部 PostgreSQL 存档，先在隔离副本上按原版本的 `of_rebuild.py export-archive` 流程将相关数据导回 SQLite，再生成完整冷备。导入器需要自包含的源档。
3. 由运行环境设置 `OFSF_DATABASE_URL`，再次确认指向隔离的空目标库。不要把连接串和运行凭据写入命令示例或交接报告。
4. 核对受信的工具包和程序摘要。以下变量由操作人员指定，`$kit` 为工具目录，`$legacy` 为旧工程根，`$game` 为目标主程序，`$backup` 为本次旧区冷备。使用与参考工程兼容的本地 Python。

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath $backup
python -B (Join-Path $kit 'import_native_backup.py') --legacy $legacy --backup $backup --binary $game
if ($LASTEXITCODE -ne 0) { throw '旧区导入失败，请保留原件和错误记录' }
```

加载器检查来源摘要及 SQLite 完整性，在临时副本上投影角色。Rust 在事务中登记导入结果。核对 `Imported` 或同源重试的 `Already imported` 数量。来源指纹不同、导入未完成或目标正在运行时，应先查明目标库状态。禁止把失败的试验库直接切为运行库。

## 保留管理员账号与权限

旧管理库可能独立保存在区服目录旁。使用停服后完整的 SQLite 备份，分别保管游戏冷备与管理身份库。新管理端使用独立的 PostgreSQL 身份库。设置 `OFSF_OPERATOR_DATABASE_URL`，Windows 如需指定 PostgreSQL 工具位置，使用 `OFSF_PG_BIN`。

在第一次启用新管理端前，将 `$operatorBackup` 指向已核验的旧管理库备份。目标库须为空或与所导入的身份记录一致。

```powershell
python -B (Join-Path $kit 'import_operator_accounts.py') --source $operatorBackup
if ($LASTEXITCODE -ne 0) { throw '管理身份迁移失败' }
```

迁移后重新登录。分别核对普通管理员的可见操作与 root 权限，尤其注意新增加的直接授权项。旧管理会话不会作为新管理端的有效登录。不同身份记录发生冲突时，先确认源库和目标库归属。

## 客户端资源镜像

保留工具包的 `retail-compiler` 目录。`$client` 指向已有且授权使用的对应版本客户端，`$overlays` 是新输出目录。需要历史版本差分时按工具说明追加 `--delta RELEASE=ZIP`。

```powershell
python -B (Join-Path $kit 'prepare_retail_overlays.py') --legacy $legacy --client $client --output $overlays
```

动态资源模式由主服的 `OF_CLIENT_ROOT` 与 `OF_CLIENT_OVERLAYS` 选择安装目录和对应模板。切换客户端发行版本时重新核对模板及差分。

## 放行前与回退

- 使用隔离入口核对公开 UID、协议角色号、昵称、好友、家园、库存、任务、邮件与活动状态。公开 UID 与协议角色号可能不同。
- 再检查写入、断线恢复、重启、独立管理员登录和定制字段。旧插件私有表、未登记资源与外置系统需要单独确认。
- 执行原生停服备份并恢复到第二个空库，重新登录对账。保留旧区原件、首次原生快照与放行后新备份，记录各自时间点。
- 正式切换时先停止旧区写入，再以最终冷备重复已验证流程。新服尚未接收新写入时可以回到冻结的旧区。已有新进度时应从原生库或已验证的原生备份恢复。旧 SQLite 快照不包含切换后的新进度，现有流程不能反向合并全部新增数据。
