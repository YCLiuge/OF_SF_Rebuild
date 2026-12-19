# 运行原生 Rust 主服

[故障与备份](OPERATIONS.md) · [运行架构](ARCHITECTURE.md) · [管理台](crates/game-server/MANAGEMENT.md) · [Mod 协议](MODS.md)

适用于已解压的 Windows x64 原生发行包。`of-game-server.exe` 是主程序。日常开服使用 PostgreSQL 和随包资源。第一次接手已有区服时，先确认实际部署使用的是前台程序、现有计划任务还是配套运维菜单。不要在同一数据库上另起一份测试服。

## 新开区服

1. **检查发行物。** 在独立目录解压，核对 `SHA256SUMS`、`NATIVE-COVERAGE.json`、主程序、`vcruntime140.dll`、`resources/data` 和配套资源。清单中 `status` 应与本次用途一致。旧版本清单只证明旧包。
2. **准备游戏库。** 为测试区服准备独立的空 PostgreSQL 数据库，使用能创建所需对象的身份，通过运行环境提供 `OFSF_DATABASE_URL`。区服所有权依赖会话级锁，使用直连或保持物理会话的连接方式。不要把连接串粘贴到工单。
3. **检查程序参数。** 在解压根目录用 PowerShell 执行下列只读命令。它们不连接数据库。`--list-routes` 列出这个程序编译时的游戏、管理和 HTTP 注册项。

```powershell
.\of-game-server.exe --help
.\of-game-server.exe --runtime-info
.\of-game-server.exe --list-routes
```

4. **启动隔离实例。** 只在新建测试库和未占用的本机端口上运行。首次启动会建表并初始化状态。下面只启用本机游戏和账号入口。

```powershell
.\of-game-server.exe --resources .\resources --workers auto
```

5. **观察启动和退出。** 检查启动摘要中的游戏地址、HTTP 地址、连接上限、工作线程来源和 PostgreSQL 池。默认本机 HTTP 地址下可查看 `/healthz`。另用测试角色验证登录、进入场景和一次重连。前台运行时按 Ctrl+C 请求正常退出，等待进程排空并结束。

## 玩家入口

`--game` 和 `--http` 绑定回环地址，默认值分别为 `127.0.0.1:11033` 和 `127.0.0.1:18881`。这是源码缺省值。已有部署可能另行指定。

- 由主服承载 TLS 时，`--tls-listen`、`--cert` 和 `--key` 三项一起提供。使用部署为玩家域名准备的证书与监听地址。原生账号与游戏由同一 TLS 入口分流。
- 已有独立玩家网关时，沿用该入口的转发关系。切换前确认内部端口、区服身份、目标证书和原生登录都匹配，避免两个进程争用同一监听。
- 下载和 Mod 实时入口分别配置 `OFSF_MOD_PUBLIC_CONTENT_TARGET` 与 `OFSF_MOD_PUBLIC_REALTIME_TARGET`。变量放在实际接收玩家 TLS 的进程。前者指向只读内容 HTTP，后者指向实时服务的 WebSocket 入口。

## 工作线程与数据库连接

| 配置 | 作用 |
| --- | --- |
| `--workers` | 游戏工作线程。优先于 `OFSF_WORKER_THREADS` 和 `TOKIO_WORKER_THREADS`，未指定时自动计算 |
| `--connections` | 游戏连接上限。省略时优先读取已保存的区服限制，若无设置则使用程序缺省值 |
| `--pg-connections` | 游戏数据库池，默认 32。另需区服控制连接和启用的管理、媒体等独立连接 |
| `--resources` | 游戏资源根。也可通过 `OFSF_RESOURCES` 指定。省略时取当前目录的 `resources` |
| `OFSF_ADMIN_WORKER_THREADS` | 管理端独立线程数，默认 1。管理入口配置见下节 |

`--runtime-info` 只计算工作线程设置。实际容量需结合场景密度、发送量、数据库和排队情况实测。主服丢失区服控制连接时会结束服务。先确认旧实例已退出并释放持有权，再恢复。

## 本机管理 API 配置

[管理台说明](crates/game-server/MANAGEMENT.md) 列出本机入口、独立 HTTPS、管理员身份库、查看与编辑权限。远程桌面入口见 [Windows Manager](desktop/manager/README.md)。不启用管理监听时，游戏仍可独立运行。

| 配套功能 | 运行方 | 配置检查 |
| --- | --- | --- |
| Sakura 线路工作台 | 独立 `OFSFSakura` Windows 服务与新版主服 | 主服的 `OFSF_SAKURA_CONTROL` 指向插件根目录。服务只对严格匹配的玩家线路提供状态，维护标记只在本机保存 |
| 游戏下载限速 | 内容进程和主服 | `OFSF_DELIVERY_CONTROL` 指向双方使用的交付控制目录。与线路插件分开 |
| 受管 Mod | 实时、内容和主服扩展 | 核对当前角色、物理频道、启用能力和选中的清单，见 [Mod 说明](MODS.md) |
| 原生特色资源 | 主服和支持的客户端 | 按 `feature-assets/catalog.json` 校验对应资源，可用 `OFSF_FEATURE_ASSETS` 覆盖目录 |

## 角色、个人档案与互联

- 新角色可使用目标区服允许的账号注册流程。离线工具 `create-player`、`issue-profile` 和 `export-player` 各自有用途和运行条件，先核对目标库、槽位、是否停服及新输出文件的位置。导出的私人档案按玩家数据保管。
- 个人存档导入按预览、确认和符合条件时撤回的顺序处理。保留旧档来源与目标角色对应关系。旧区整体迁移使用配套离线迁移工具的 `MIGRATION.md`，与单个玩家导入分开。
- 可选场景互联读取 `OF_FEDERATION_CONFIG`。`federation-check --config` 后接已审核的配置文件，检查本地配置。附加 `--peers` 会联系对端，仅在预定联调范围内使用。
- 区服日常升级、备份和恢复见 [运维流程](OPERATIONS.md)。重新构建或打包时，从源码工程的 `PACKAGING.md` 开始。
