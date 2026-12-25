# Mod 实时与内容服务

[原生扩展边界](../../MODS.md) · [玩家网关](../gateway/README.md) · [发布代与恢复](PUBLISHING.md) · [Windows 服务](../../tools/windows/MOD-SERVICES.md)

`of-mod-service.exe` 通过不同子命令启动两个独立进程。`realtime` 管理扩展消息和房间，`content` 提供文件下载。故障时先确定受影响的进程和协议，再检查主服的角色绑定或内容清单。

## 哪个入口做什么

| 子命令和参数 | 上游 | 验证重点 |
| --- | --- | --- |
| `realtime --listen` | 旧版 TCP 聊天客户端 | 兼容命令、昵称和频道，独立于受管角色权限 |
| `realtime --ws-listen` | 玩家网关转发的本机 WebSocket | 受管角色绑定、场景变化、断开清理与重新申请 |
| `content --listen` | 旧版 TCP 文件客户端 | `legacy` 文件名、索引、长度和摘要。仅使用 HTTP 时可设为 `off` |
| `content --http-listen` | 玩家 HTTPS 网关转发的本机 HTTP | 当前签名清单、对象与分段下载 |
| `index-legacy --release-root` | 离线准备工具 | 为已审核的旧版文件生成索引，属于写入操作 |

`--ws-listen` 和 `--http-listen` 绑定回环地址。内容至少启用一个监听。查询实际二进制参数可用 `.\of-mod-service.exe --help`。实时选项与内容选项分别配置，`--max-connections`、`--workers` 和停止排空时间应按实际负载验证。

## 受管实时服务

玩家入口为 WSS `/mod/v1/session`，子协议 `ofsf.mod.player.v1`。网关的 `OFSF_MOD_PUBLIC_REALTIME_TARGET` 指向 `--ws-listen`。主服和中继共同核对 `OFSF_MOD_PIPE`、`OFSF_MOD_REALM`、`OFSF_MOD_MODULE`、进程身份和对应程序版本。发行物更新时同步检查双方的版本约束。

原生进场完成后，按当前角色和范围绑定。角色、场景或物理频道变化时重新确认。允许的命令和兼容分支见源码 `src/realtime/mod.rs`。

| 功能 | 协议 | 验收条件 |
| --- | --- | --- |
| 频道与心跳 | `HELLO`、`JOIN`、`LEAVE`、`LIST`、`PING`、`PONG`、`QUIT` | 旧式昵称不授予原生角色能力，重连后检查当前成员 |
| 文字和家园 | `MSG` | `LHP1:on` 订阅后再发 `LH2:`、`LHM1:`、`LHMH1:` 等家园帧。只投给当前频道的其他订阅者。退出、离开或断开时清理 |
| 公共表情 | `EMOJI` → `EMOJIMSG` | 发送方也可能收到回显。`fromUid` 由服务端按角色绑定提供，可缺省。接收端核对实体和昵称 |
| 私聊表情 | `EMOJIPRIVATE` → `EMOJIPRIVATEMSG` | 受管路径复核在线身份与好友关系，第三方及公共预览不得收到 |
| 公共画架 | `BOARD` → `BOARDMSG` | 同频道展示，不承载私有的猜画密词 |
| 玩法房间 | `GAME_CREATE`、`GAME_JOIN`、`GAME_SEND`、`GAME_LEAVE` | 按房间与参与者核对各自收到的视图 |
| 街机与同看 | `ARCADE`、`SCREEN` | 检查席位、退出和迟到消息。媒体由各客户端本地播放 |

## 内容服务

`OFSF_MOD_PUBLIC_CONTENT_TARGET` 指向 `--http-listen`。内容服务对发行目录保持只读，签发和切换由授权发布方负责。配置文件所在目录由 `--release-root` 指定。

- `managed-live.json` 配置受管发布库。实际发布指针是库内的 `active.json`。新代通过校验后才切换。没有实时发布配置时，按对应发布目录加载静态签名清单。
- `delivery.json` 配置安卓、PC 游戏与启动器交付，下载带宽和并发控制与受管 Mod 分开。仅提供下载时可单独使用该配置。
- 可选的 `store/entry.json` 只包含字符串字段 `directory` 和 `entry`，文件为无 BOM 的 UTF-8，最多 8192 字节。目录编号是每批新生成的 32 位小写十六进制字符串。邀请是最多 4096 字节的 ASCII OFE1 字符串。服务只核对封装格式，不保存解密密钥。客户端须验签并核对区服、同一目录及发布代次。
- 通过 `GET /mod/v1/realms/ofsf/channels/entry-<directory>/current` 读取唯一生效的邀请。发布方先核验内容和服务读取权限，再在同目录原子替换文件。移走文件即可撤销。下一次查询立即生效，旧编号、无效内容或缺失文件均返回 404，不回退到历史邀请或同名 Mod。响应禁止缓存，日志和诊断记录中不要写入实际路径、编号或邀请。
- 旧版文件按 `legacy` 索引验证。相同路径需要保留不同内容时分开准备发布目录，保留仍被使用的上一版。

## 源码复测

工程根目录下可运行 `cargo test --locked -p of-mod-service`。旧协议回环见 `crates/mod-service/tests/loopback.py`，作者实现对照见 `tests/rust_realtime_author.py`，主服桥接与双端 WSS 见 `tests/rust_mod_bridge.py`。这些用例各有独立输入，协议回环无法证明客户端已显示正确画面。
