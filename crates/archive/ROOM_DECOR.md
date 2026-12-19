# 历史兼容环境　家园装饰

以下说明适用于旧版 `of_rebuild.py` 对照环境。当前 Rust 主服的原生家园由 `crates/game-server/src/housing.rs` 处理。迁移时分别核对两边的家具与访客状态。

设置 `OFSF_DATABASE_URL` 并经 `of_rebuild.py start` 启动时，服务在接收玩家前导入原服 `player_kv` 的 `room_decor` 命名空间。表中的每个值是客户端定义的 `RoomDecorData`。迁移保留完整 Protobuf，通过 `private_slots` 将内部角色号转换为认证身份槽位。孤立角色、非法位置键及不一致的模板 ID 会中止启动。数据库提交后的完成标记允许中断后续传。成功激活后，同一 SQLite 事务清理旧值并阻挡旧写入。

房主通过原生 `SetRoomDecorReq` 一次修改多个锚点。服务沿用原资源表、当前房间和已持有或已放置家具的校验。Rust 在同一个 PostgreSQL 事务应用本次全部替换与清空；同房间串行，不同房间可并行。素材归属、家具实例、背包扣发保留原服逻辑，设置装饰本身只更新锚点。事务遵守区服会话租约和代次检查。角色删除时，同一个 PG 外键会级联清理该角色的锚点。

启动时服务按每页 256 行读取已有布局。每个房间有五个原生锚点，内存占用随已设置的锚点数增加。普通进房从本区服已提交的布局生成 `SceneDataNotice`。编辑期间服务不持有全服场景锁等待 PG。提交成功后发送 `RoomDecorNotice` 和原生回包；相同会话中的重复包使用原协议的回执缓存。发生不确定提交时返回失败，暂停该房间后续修改及进房快照，后台按房间从权威库重新读取，向在线访客补发有差异的位置。

停服后用同一 DSN 执行 `of_rebuild.py --state <目录> export-archive`。命令在已有归档的 SQLite 导出事务中重建当前所有锚点，清理本地绑定，再允许原服写入。可使用以下 PowerShell 命令验证，测试会创建临时玩家、临时存档和独立区服 ID，数据库应为测试库。

```powershell
& '..\OverField-Server\runtime-win64\python.exe' -B tests/room_decor_roundtrip.py --build-dir target/release
```

测试同时检查原生访客只读、非法批次、广播对象、重放、清空和跨房间隔离、旧 SQLite 写保护、重启恢复和离线导出，并注入真实 PG 提交后的回包丢失来验证访客通知补偿。

账号删除在 PG 事务中取得该区服和槽位的锁，写入永久删除记录，然后清除偏好和装饰。已排队的旧连接无法借迟到的写入重新创建角色。首次部署此结构时使用数据库对象所有者连接，或由 DBA 在事务中执行同目录的 `src/schema.sql`。之后在线角色只需使用该 schema、执行 `put` 函数及所需的数据读写权限。已有区服再次绑定时自动识别结构版本。

`tests/archive_retirement.py --build-dir target/release` 会创建并清理随机命名的独立数据库及测试登录角色，因此该测试使用具有 CREATEDB 和 CREATEROLE 权限的测试 DSN。覆盖已启用的旧 schema 升级、最低权限重启、同槽位两个写入在删除后到达及其他玩家同时写入。正常服务不需要创建数据库或登录角色的权限。
