# Windows Manager

[管理工作台](../../crates/game-server/MANAGEMENT.md) · [主服运行](../../RUST_SERVER.md)

在 Windows 10 / 11 x64 或有桌面的 Windows Server 打开 `OF_SF_Manager.exe`。管理器连接指定的管理入口，在系统浏览器中打开 Rust 主服提供的网页。使用本区服的管理员身份登录。玩家账号、玩家登录地址和线路服务均不能代替管理端。

## 选择连接方式

| 方式 | 适用情况 | 需要核对 |
| --- | --- | --- |
| 远程 HTTPS | 已有独立管理地址 | 填写管理员提供的域名或 IP 与端口。Windows 必须信任对应证书，名称应匹配 |
| 本机或已有转发 | 管理端在本机，或已有可用的本机转发 | 填写实际回环地址和端口。界面默认端口不一定等于当前服务配置 |
| SSH 安全连接 | 运维人员已有获准使用的远程维护入口 | 按界面填写连接参数，使用系统 OpenSSH 的验证流程。保持转发窗口开启，退出会终止本次转发 |

## 页面打开后

- 先核对区服和当前管理员。工作台按授权显示。切换授权后重新登录确认。
- 查看 Sakura 线路需要 root 直接授予 `sakura.lines`。编辑还需 `sakura.manage`。标记维护只供管理端记录，玩家连接保持原状。
- 若能打开网页但数据不更新，请核对目标主服版本、操作权限、页面时间和服务回执。账号或资源问题见 [管理工作台](../../crates/game-server/MANAGEMENT.md)。

## 从源码构建

安装 MSVC x64 工具链与 Windows 10 或 11 SDK。在工程根目录执行 `.\desktop\manager\build.ps1`，默认输出到工程的 `dist` 目录。可用 `-OutputDirectory` 指定输出目录。验收入口为工程根目录的 `tests/windows_manager_client.py` 与 `tests/rust_manager_browser.py`，分别验证桌面连接和网页业务。
