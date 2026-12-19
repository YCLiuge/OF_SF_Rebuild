# Sakura 玩家线路服务

[工程首页](../../README.md) · [验收清单](../../HANDOFF.md) · [Manager 权限](../game-server/MANAGEMENT.md)

`of-sakura-agent.exe` 是独立的 Windows 服务，注册名为 `OFSFSakura`。它没有入站监听，不接收玩家流量，不需要游戏数据库。它主动通过 HTTPS 访问 Sakura 官方 v4 API，再把管理工作台所需的状态写入本机控制目录。

## 当前范围

按部署端配置匹配游戏玩家线路。数量限制和字段定义见[共享契约](../line-control/src/lib.rs)。服务已安装、管理端已接入、线路在线和玩家可以进入游戏需要分别验证。

[匹配规则](src/provider.rs) 同时核对唯一 ID、真实线路名称、TCP 类型、节点、回环目标、本机端口、外部端口和有效在线状态。显示标签只用于给人辨认。若缺项、重复或身份发生变化，先确认配置与服务商记录的对应关系。不要用模糊名称把其他线路补进列表。

## 管理台接入

主服环境中的 `OFSF_SAKURA_CONTROL` 指向与服务一致的插件根目录，不能指向单独的 `runtime` 子目录。两端通过 [本机文件](../line-control/src/mailbox.rs) 协作。

| 相对位置 | 写入方 | 用途 |
| --- | --- | --- |
| `routes.json` | 经授权的本机部署流程 | 声明允许管理的线路。真实配置与认证材料留在部署端 |
| `runtime/status.json` | 线路服务 | 线路、采样时间、流量和命令回执 |
| `inbox/command.json` | Rust 管理端 | 单槽命令。上一条仍待处理时拒绝覆盖 |
| `runtime/maintenance.json` | 线路服务 | 本机维护标记。线路身份变化后重新核对 |

服务进程以 `--service` 和插件根目录绝对路径运行，由 Windows 服务控制管理器管理。[程序入口](src/main.rs) 中的 `--check` 会联系官方接口并更新本机采样，跳过命令处理。它不是离线测试，避免在同一控制目录与运行服务并行使用。检查实现可用 [本地假接口测试](src/tests.rs)。

## 查看、编辑与回执

- **只查看**　root 直接授予 `sakura.lines`。读取本机快照，不触发前端直接访问官方接口。
- **提交编辑**　root 另行授予 `sakura.manage`，编辑同时需要查看。`action=note` 仅修改官方备注。`action=maintenance` 只保存本地管理标记，不切流、不停隧道、不踢玩家。
- **等待结果**　[管理端](../game-server/src/management/sakura.rs) 核对当前修订和快照后返回请求号。`queued=true` 是受理结果。按同一请求号查看 `stored`、`unchanged` 或相应失败结果。进程中断时的在途写入可标为 `unknown`，不会自动重复提交。
- **核对时间**　线路清单正常按约一分钟刷新。账号和单线流量轮流采样，各自有时间戳。当前契约要求清单采样有效、无供应商错误且时间差不超过 150 秒。命令有效窗口为 60 秒，另有未来时间检查。

## 异常处理

| 情况 | 应核实 |
| --- | --- |
| `enabled=false` | 正在运行的主服是否支持此功能，实际进程是否已取得插件根目录 |
| 403 `forbidden` | 当前管理会话、root 的两项直接授权和重新登录状态 |
| 409 `sakura_changed` | 读取最新修订，复核线路与变更内容后决定是否重提 |
| 409 `sakura_busy` | 确认上个请求与回执，等待单槽释放 |
| 503 `sakura_unavailable` | 服务状态、快照时间、供应商采样、时钟和本机目录访问 |
| 显示数少于预期 | 区分线路离线与不符合筛选条件。核对排除数，不扩大管理范围 |

## 隔离验证

在工程根目录使用 `cargo test --locked -p of-line-control -p of-sakura-agent` 运行共享契约与假接口测试。Manager 集成见 [快照与权限](../../tests/rust_manager_sakura.py) 和 [浏览器工作流](../../tests/rust_manager_lines_browser.py)。集成用例需要测试主程序、隔离 PostgreSQL 工具与资源目录。切换后另做只读现场复核。
