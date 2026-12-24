# 从管理台安全停服和开服

站长在「区服参数与维护」点击「安全停服」。其他管理员可从「管理操作目录」进入。若有人在线，游戏内会提前约两分钟通知玩家，刚发出的更新倒计时可以复用。等到页面显示「已停服，等待开服」后，在原管理地址点击「开服」。刷新、重新登录或换一台设备都可操作。

站长可分别授予 `realm.standby`（安全停服）和 `realm.start`（开服）。只有开服权限也能从待命页操作。升级前授出的 `realm.stop` 仍可通过 API 完整退出，建议检查并撤销不再需要的旧授权。

## 运行与维护

- 配置原有管理监听后，前台任务自动托管同一程序。运行时所有游戏、账号和管理监听属于同一个工作进程。停服排空连接、保存数据并退出工作进程后，前台任务只监听原管理地址，不持有游戏数据库租约。交接期间网页会自动重连。
- 开服沿用宿主机的程序、启动参数及环境，重新读取区服配置。维护或另一个实例占用数据库时会拒绝开服。启动失败时检查任务日志、端口和证书，排障后在待命页重试。不会自动循环拉起。
- 更新程序、备份或恢复前，仍用宿主机维护流程。原 `POST /admin/v1/operations/realm.stop` 空对象请求和进程退出信号会关闭游戏和管理服务。确认任务已退出、相关端口已释放再维护。完整退出后须从宿主机启动。
- 停服、开服请求记入区服操作审计。待命时完整退出优先记入独立管理员库的身份审计。没有配置管理监听时沿用单进程运行。

## 本机复验

在 Windows 的源码根目录运行。测试使用全新的系统临时目录、回环端口和随机凭据，退出后清理测试库。

```powershell
cargo test --offline --locked -p of-game-server management::
cargo build --offline --locked -p of-game-server
python -I -B tests/realm_lifecycle.py --pg-bin $pgBin --psql $psql --resources $resources --server "$env:CARGO_TARGET_DIR/debug/of-game-server.exe"
```

将 `$pgBin` 指向含 initdb、pg_ctl 的 PostgreSQL 17 目录，`$psql` 指向 psql.exe，`$resources` 指向游戏资源目录。未设置 `CARGO_TARGET_DIR` 时程序位于 `target/debug`。附加 `--browser` 可用 Node、Playwright 和 `MANAGER_BROWSER` 指定的 Edge 验证真实网页。附加 `--https` 可用 Python cryptography 和 psutil 验证临时证书、端口归属与证书损坏后的重试。
