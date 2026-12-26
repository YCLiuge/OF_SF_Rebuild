# 原生扩展和受管 Mod

[主服运行](RUST_SERVER.md) · [管理权限](crates/game-server/MANAGEMENT.md) · [运行架构](ARCHITECTURE.md)

先确定正在改哪一种接入方式。原生玩家入场、公开自定义消息、受管联机和资源更新可以独立启用。安装了某个客户端模块，不代表服务端已经提供对应的协议。

## 选择接入方式

| 目标 | 路径 | 核对位置 |
| --- | --- | --- |
| 保持原生游戏 | 游戏 TLS 内的 `PacketHead` 和 Protobuf | `game-server/src/network.rs`、`wire.rs` |
| 双方约定的新游戏消息 | 原生连接中的自定义请求号，主服交给已配置的本机处理器 | `game-server/src/mods.rs`、`OFSF_MODS` |
| 复用在线角色与公开聊天 | 受约束的主服扩展会话 | `game-server/src/mod_extension.rs`、`mod-protocol/src/extension.rs` |
| 表情、邀请、画板、[共看](#共看屏幕)与街机 | 玩家 WSS → 实时服务 | `mod-service/src/player_ws.rs` 和 `realtime` |
| 下载受管文件 | 玩家 HTTPS → 只读内容服务 | `mod-service/src/content.rs`、`content/live.rs` |

表中源码相对于工程的 `crates` 目录。完整源码工程另有 `crates/mod-service/README.md` 和 `PUBLISHING.md`。基础主服包可以独立运行。

## 独立扩展

玩家界面、房间互动和本机资源可以用 [共享 SDK](https://github.com/YCLiuge/OF_MOD_SDK) 实现。每个作者选一个独立包名，包内模块使用自己的命令、存档和消息。沿用区服的下载和实时连接，无需为每个包开放端口。新建服务端玩法或结算规则再选下方主服接口。

1. 作者用 [SDK v0.4.0](https://github.com/YCLiuge/OF_MOD_SDK/tree/v0.4.0) 的 `Author.ps1` 新建、检查和模拟。包名用 2～16 个小写字母、数字和下划线，首位为字母。升级保留原名。提交[源码、变更说明和摘要](https://github.com/YCLiuge/OF_MOD_SDK/blob/v0.4.0/docs/Workflow.md)，维护者从同一提交复编。
2. 有发布权的管理员在[受管 Mod](crates/game-server/MANAGEMENT.md#按模块发布)导入单个 DLL 或 `spec.json` 所在目录。确认只改了目标模块，例如 `ofsdk_trail` 对应 `ManagedModules/OfSdk_trail.dll`。检查目标区服和当前发布代，再签发。发布后核验清单和目标文件摘要。
3. PC 玩家同步第九代或更新宿主后，用左 Alt+6 打开「扩展」。独立包默认关闭。玩家启用后会保留选择，DLL 有变化时需再次确认。
4. 安卓代码随游戏组件构建。与 PC 独立包互通时，给两端传同一个原始包名，例如 PC 的 `-PackId trail` 与安卓的 `OverFieldPackId=trail`。安卓继续由玩家手动开启 SDK 功能，原有 Community 省略包名沿用旧路由。见[双端联调](https://github.com/YCLiuge/OF_MOD_SDK/blob/v0.4.0/docs/Integration.md)。

`mod.publish` 能向全区服发布代码。提交源码不需要此权限。Git 合并和游戏内签发分开处理。若单包出错，停用该模块或只恢复它的上一版，保留其他作者的更新。

## 原生游戏包 Mod

正常登录、获取主数据和入场后，客户端可以使用双方约定的非零请求号。请求号和应答号不得与内置消息及已配置的扩展冲突。`packet_id` 关联请求和应答，原生消息体与压缩限制保持不变。原生账号和游戏登录无需提交客户端 Mod 清单。

`OFSF_MODS` 指向本机处理器登记表，每项包含 `request`、`response`、`listen`。处理器仅连接回环地址。超时或未配置的可选处理器可能没有应答。客户端应能继续原生流程。分派路径见 `runtime/dispatch.rs`，测试入口为 `tests/rust_open_clients.py`。

本机处理器收到的是主服整理后的请求，依次为内部角色号、消息号、包号、正文长度和正文。前四项是大端无符号 32 位整数。处理器返回相同编码的长度与结果正文。主服按登记的应答号和原包号回复。这里的内部角色号和客户端看到的协议角色号可能不同。

## 受管角色与实时服务

1. 原生游戏先确定角色、场景和物理频道。受管客户端按当前角色取得中继授权，通过 `/mod/v1/session` 和 `ofsf.mod.player.v1` 建立 WSS 连接。
2. 实时服务通过本机命名管道向主服核对本次绑定及范围。旧式 TCP 聊天昵称不提供原生角色权限。跨场景、换频或重登后应重新确认身份，退出时释放旧订阅。
3. 主服按配置开放能力。`OFSF_MOD_CAPABILITIES` 可用 `scene.members.watch`、`chat.public.watch` 和 `chat.public.send`，另有基础角色绑定。仅启用业务需要的能力。原生游戏状态仍由主服处理。
4. 玩家 TLS 所在进程分别设置 `OFSF_MOD_PUBLIC_REALTIME_TARGET` 和 `OFSF_MOD_PUBLIC_CONTENT_TARGET`。先在隔离实例验证两条连接，再核对桌面和安卓的实际加载版本。

## 共看屏幕

每个频道同时只有一块屏幕，媒体由各客户端本地播放。**收屏只释放共看控制权**，其他人可立即建屏，原主保留游戏房间、聊天和中继连接。

加入频道后发送 `SCREEN {"channel":"4","action":"snapshot"}`。除 `channel`、`action` 和可选请求编号 `id` 外，各动作使用以下参数。

| `action` | 参数 | 处理 |
| --- | --- | --- |
| `snapshot` | 可选的一组 `screenId`、`version`、`durationMs` | 刷新观看状态。点播播放时，服务端仅采信创建连接上报的当前版本时长（1 至 86,400,000 毫秒）。无效提示不影响取快照 |
| `finish` | `screenId`、`version` | 创建连接在点播结束且无需续播时发送。服务端核对屏幕、版本和播放状态后立即收屏。暂停或直播时拒绝 |
| `voteRelease` | `screenId`、`voteRound` | 观众按最新快照投票。收到 `screen_changed` 或 `vote_expired` 后重新取快照，避免重放旧请求 |

屏幕存在时，广播 `SCREENMSG` 和回执 `OK.screen` 都包含本次建屏的唯一标识 `screenId`、轮次 `voteRound`、票数 `releaseVotes`、门槛 `votesNeeded` 和截止时间 `voteEndsAtMs`（Unix 毫秒，无票时为 0）。票数和轮次变化不增加媒体 `version`，同版本也要更新投票界面。收到 `exists:false` 时清除本地屏幕和投票状态。

仅 `snapshot` 和 `voteRelease` 的回执额外返回本人的 `hasVoted`。广播不含投票人名单。`ownerId` 对应建屏连接的 `sessionId`。共看服务仅在内部使用绑定角色号去重和判断冷却，勿将角色号写入消息或日志。

- **单个观众不能独自收屏。** 首票开始 60 秒计时，按当时同频道有投票资格的观众数固定门槛。至少 3 名观众需 3 票，否则需 2 票。屏幕主人不能自投。重复投票不加票、不续期。
- 受管观众按角色去重。打开面板后每 5 秒取快照，45 秒未刷新即失去资格。投票连接离开、断线或失去资格时撤票。撤至零票、投票过期或切换视频、分集、直播间时换轮。
- 投票达标后立即收屏，原主在该频道 60 秒内不能重新建屏（`screen_cooldown`）。冷却随房间销毁而清除。主动移除、有效的 `finish`、创建连接离开频道或断线也会立即收屏，均不触发冷却。
- 空屏 120 秒、选片未播或暂停 300 秒后收屏。服务端收到有效时长后，按进度推算片尾，再等 90 秒兜底收屏。播放中的直播和未上报时长的点播没有片尾计时。

旧服快照缺少 `screenId` 时，客户端隐藏投票入口，片尾回退到暂停。旧端若不发 `finish` 也不上报时长，新服无法自动识别点播片尾，仍可由观众投票收屏。

旧 TCP 客户端入频道即接收广播。TCP 只按连接计票，与受管连接共享同名频道，但双方不能给对方创建的屏幕投票。旧 TCP 监听应限于可信环境。

## 发言与表情

绑定角色的公开文字、公共表情与好友私聊表情都要经过主服的[发言策略](crates/game-server/MODERATION.md#发言规则)。中继新协议与主服一起升级。旧主服不能确认权限时，受管中继会拒绝该次发送。核对同频道互发、跨频道好友私聊、禁言、解除，以及原生聊天回执重试。家园、船只等状态同步独立运行。

## 现场如何判定

- **原生角色不可见**　查 1016、1203、1208 和实际角色实体，见 [故障分流](OPERATIONS.md)。中继消息不能补建原生场景人物。
- **公共表情不显示**　确认两端处于相同中继范围。`EMOJIMSG` 的可选 `fromUid` 是服务端根据角色绑定填写的原生协议号。旧消息缺失时使用昵称兼容，无法定位时保留带昵称的提示。私聊仅面向指定接收方，不应出现在公共预览。
- **收到邀请**　只有接收者主动确认后才打开对应本机功能。换频、取消、超时或缺少模块时不要自动开始游戏。
- **启动器已同步但功能没变**　先核对 PC 选中的受管代次、安卓实际加载的登录组件、用户自行修改的文件和签名资源目录。受管更新与独立作者目录分开维护。
