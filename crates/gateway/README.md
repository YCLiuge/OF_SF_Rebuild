# 玩家 TLS 网关

[主服运行](../../RUST_SERVER.md) · [Mod 实时与内容](../mod-service/README.md) · [运维排查](../../OPERATIONS.md)

先确认哪个进程接收玩家 TLS。原生主服可以直接提供公网入口。独立网关保留兼容场景，`rebuild-mod-ingress` 只用于回环转发。管理 HTTPS 和线路插件分别运行，不经过玩家管理登录流程。

## 三种入口

| 程序 | 用途 | 参数与边界 |
| --- | --- | --- |
| `of-game-server` | 内置原生 TLS 网关 | `--tls-listen`、`--cert`、`--key` 成组设置。游戏会话可在本进程处理 |
| `rebuild-gateway` | 已有独立兼容部署 | `--state`、`--cert`、`--key` 配套，检查 `--listen`、`--game` 与 `--http` 所指向的实际实例。依赖兼容身份数据 |
| `rebuild-mod-ingress` | 独立 Mod 回环入口 | 支持 `--listen`，只绑定回环地址。对外仍需实际玩家 TLS 入口 |

源码对应 `src/lib.rs`、`src/main.rs`、`src/bin/rebuild-mod-ingress.rs`。独立网关与 Mod 回环入口是不同可执行文件。基础原生包无需单独运行它们。

## 分流和故障定位

| 客户端请求 | 网关转向 | 接下来查什么 |
| --- | --- | --- |
| `OF-SF/1 ACCOUNT` | 账号 HTTP 路径 | 启动器登录、槽位、启动授权、个人存档 |
| `OF-SF/1 GAME` | 原生游戏会话 | 验票、登录、主数据与 1016 入场 |
| HTTPS 清单与对象 | `OFSF_MOD_PUBLIC_CONTENT_TARGET` | 内容服务 `--http-listen` 的回环地址、相应清单与 Range |
| WSS `/mod/v1/session` | `OFSF_MOD_PUBLIC_REALTIME_TARGET` | 实时服务 `--ws-listen` 的回环地址、`ofsf.mod.player.v1` 与角色绑定 |

可选 Mod 路由在负责分流的进程配置。未配置时对应入口关闭。核对每个本机目标与实际监听一致，避免和公网、账号或另一服务共用端口。能下载文件不能证明 WSS 已绑定，角色在线也不能证明资源已可读。

## 隔离回归

在源码工程根目录使用已构建的测试程序。`$gateway` 指向独立 `rebuild-gateway`，`$modService` 指向 `of-mod-service`，`$openssl` 为隔离测试证书工具路径。

```powershell
python -B crates/gateway/tests/mod_public_tls.py --gateway $gateway --mod-service $modService --openssl $openssl
```

`tests/legacy_tls.py` 与 `tests/rebuilt_network.py` 位于本 crate 目录中。`tests/load_loopback.py` 使用合成回显后端。2026 年 12 月 7 日的本机记录中，10,240 个 TLS 隧道各做 20 次回显，完成 204,800 条，实际速率约 4,999 条每秒。该结果只描述当时的 TLS 传输。热点广播、数据库提交和真实客户端渲染应分别验收。
