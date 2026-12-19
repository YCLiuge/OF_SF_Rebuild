# 游戏下载、更新和修复

[工程首页](README.md) · [内容服务](crates/mod-service/README.md) · [受管 Mod 发行](crates/mod-service/PUBLISHING.md)

安卓安装与 PC TapTap 修复复用玩家 HTTPS 入口。两端由 `of-mod-service content` 提供只读对象和独立的游戏交付清单。Manager 可以在线调整两端共享的下载策略。受管 Mod 使用另一套发布代和带宽控制。

## 先看请求到了哪里

| 用途 | 请求路径 | 内容 |
| --- | --- | --- |
| 安卓 | `/mod/v1/realms/ofsf/channels/android/current` | `ofsf.android.v1`，本体、资源、登录组件和可选小启动器 |
| PC | `/mod/v1/realms/ofsf/channels/windows-taptap/current` | `ofsf.windows.taptap.v1`，文件索引和数据包 |
| 下载实际文件 | `/mod/v1/objects/<sha256>` | HEAD 核对长度，GET 使用 Range 请求分片。单片最多 8 MiB |

[网关分流](crates/gateway/README.md) 决定请求能否到达内容服务。[下载实现](crates/mod-service/src/content/delivery.rs) 验证清单和对象。429 先看并发占用，416 对照所选清单、对象长度和 Range。下载失败时先保留已校验分片。

## 配置和调速

内容进程从 `--release-root` 下读取 `delivery.json`。未启用游戏交付时可省略该文件。`store` 指向独立的绝对目录，服务身份只需读取权限。`public_key` 为对应的 RSA 公钥，编码为 PKCS#1 DER 的 Base64。配置的 `parallel` 和 `bytes_per_second` 是启动策略。

| 文件 | 谁维护 |
| --- | --- |
| `store/android.json`、`store/windows-taptap.json` | 各渠道已签名的游戏清单 |
| `store/objects/<sha256>` | 按摘要存放的不可变游戏文件 |
| `policy/limits.json` | 主服在控制目录中写入带修订的下载策略 |
| `runtime/status.json` | 内容进程在相同控制目录中写入已生效状态 |

启用调速时，`delivery.json` 里的 `control` 和主服 `OFSF_DELIVERY_CONTROL` 指向同一个专用控制目录。它与 Sakura 插件目录各自独立。

在 Manager 的“公告与版本分发 → 下载限速”查看当前上限和占用。编辑需要 `delivery.manage`。限速作用于安卓和 PC 游戏下载合计。修改后核对已生效修订和实际发送量。降低并发时，已开始的分片会先传完。状态超过 15 秒未更新时先查内容服务。发生修订冲突时重读设置，再决定是否重新提交。

## 发布顺序

1. 固定已有游戏本体、资源摘要和目标渠道。PC 侧核对渠道和版本标识并生成索引和包。安卓侧核对游戏本体、分包和资源清单。两端均需提供与目标客户端匹配的构建产物。
2. 兼容已有安卓本体时只更新缺少的组件。小 APK 版本号、发布清单序号、登录组件修订号分开递增。不要把可用的小包更新误做成全量游戏替换。
3. 发布前逐对象核对摘要、长度与服务读取条件。新对象先可读，再切换对应签名清单。保留仍被旧清单引用的对象。完成授权切换后通过玩家入口核对实际返回的清单和分片。
4. 对大对象抽查首尾和跨 4 GiB 范围。测试中断恢复、旧版本更新、已有文件修复与自定义内容保留。同步检查原生登录和受管 Mod 不受影响。
5. 恢复已知可用的内容时用更高的发布序号重新签发。安卓还需满足系统版本与签名规则。保留发布代、回读与安装记录。

## 验收入口

[Manager 调速测试](tests/rust_manager_delivery.py) 检查权限、冲突、策略恢复与双端共享限制。[游戏交付测试](tools/test_game_delivery.py) 需要明确的内容程序、安卓交付目录和 PC 交付目录。另见 [共享控制契约](crates/delivery-control/src/lib.rs)。目标区服版本以实际签名清单和各端已安装结果为准。
