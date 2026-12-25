# 游戏与启动器下载、更新和修复

[工程首页](README.md) · [内容服务](crates/mod-service/README.md) · [受管 Mod 发行](crates/mod-service/PUBLISHING.md)

安卓、PC TapTap 游戏和 Windows 启动器从同一玩家 HTTPS 入口获取更新。`of-mod-service content` 提供签名清单和只读对象。三个渠道共享 Manager 的下载策略，各自独立更新。受管 Mod 另用自己的签名、发布流程和带宽控制。

## 先看请求到了哪里

| 用途 | 请求路径 | 内容 |
| --- | --- | --- |
| 安卓 | `/mod/v1/realms/ofsf/channels/android/current` | `ofsf.android.v1`，本体、资源、登录组件和可选小启动器 |
| PC 游戏 | `/mod/v1/realms/ofsf/channels/windows-taptap/current` | `ofsf.windows.taptap.v1`，文件索引和数据包 |
| Windows 启动器 | `/mod/v1/realms/ofsf/channels/windows-launcher/current` | `ofsf.windows.launcher.v1`，可选的 x64 启动器更新 |
| 下载实际文件 | `/mod/v1/objects/<sha256>` | HEAD 核对长度，GET 使用 Range 请求分片。单片最多 8 MiB |

[网关分流](crates/gateway/README.md) 决定请求能否到达内容服务。[下载实现](crates/mod-service/src/content/delivery.rs) 验证清单和对象。429 先看并发占用，416 对照所选清单、对象长度和 Range。下载失败时先保留已校验分片。

## 配置和调速

内容进程从 `--release-root` 下读取 `delivery.json`。未启用游戏交付时可省略该文件。`store` 指向独立的绝对目录，服务身份只需读取权限。`public_key` 为对应的 RSA 公钥，编码为 PKCS#1 DER 的 Base64。配置的 `parallel` 和 `bytes_per_second` 是启动策略。

只提供游戏与启动器下载时，发布根可以只放 `delivery.json`。使用 `of-mod-service content --release-root <目录> --listen off --http-listen 127.0.0.1:<端口>`，让玩家网关的 `OFSF_MOD_PUBLIC_CONTENT_TARGET` 指向这个回环地址。有 `managed-live.json` 时优先校验受管 Mod 配置，否则校验已有的 `manifests/`。静态清单目录留空会导致检查失败。修改公共配置或公钥后需重启内容进程。

| 文件 | 谁维护 |
| --- | --- |
| `store/android.json`、`store/windows-taptap.json` | 各渠道已签名的游戏清单 |
| `store/windows-launcher.json` | 独立签名的 Windows 启动器清单 |
| `store/objects/<sha256>` | 按摘要存放的不可变游戏或启动器文件 |
| `policy/limits.json` | 主服在控制目录中写入带修订的下载策略 |
| `runtime/status.json` | 内容进程在相同控制目录中写入已生效状态 |

启用调速时，`delivery.json` 里的 `control` 和主服 `OFSF_DELIVERY_CONTROL` 指向同一个专用控制目录。它与 Sakura 插件目录各自独立。

在 Manager 的“公告与版本分发 → 下载限速”查看当前上限和占用。编辑需要 `delivery.manage`，不授予签发清单的权限。三个渠道共用下载并发和带宽。清单 GET 计入带宽，清单和 HEAD 均不占用对象下载名额。修改后核对已生效修订和实际发送量。降低并发时，已开始的分片会先传完。状态超过 15 秒未更新时先查内容服务。发生修订冲突时重读设置，再决定是否重新提交。

## Windows 启动器清单

`windows-launcher.json` 最多 16 KiB。外层 JSON 的 `payload` 是原始 UTF-8 清单的 Base64，`signature` 是对原始清单字节做 RSA PKCS#1 v1.5 / SHA-256 签名后的 Base64。沿用 `delivery.json` 的游戏交付公钥。私钥留在签发端。服务按原文返回通过验证的封装。

| 签名内容中的字段 | 约束 |
| --- | --- |
| `schema`、`channel`、`block` | 分别为 `1`、`ofsf.windows.launcher.v1`、`8388608` |
| `product` | 固定为 `OFLauncher-win-x64` |
| `sequence` | 本渠道独立递增的整数，范围为 1 到 9007199254740991 |
| `version` | 三或四段十进制数字，例如 `0.7.20` 或 `0.7.20.1`。每段 0 到 65535，除单个 0 外不可有前导零 |
| `launcher.sha256`、`launcher.size` | 整个文件的 SHA-256 和字节数，大小为 1 到 33554432 字节 |
| `launcher.chunks` | 从头按 8 MiB 分块，按顺序列出每块的 SHA-256，最后一块可不足 8 MiB。所有摘要均为 64 位小写十六进制字符串 |

签名内容只接受上表中的字段。对象地址由整个文件的摘要确定。服务在启用新清单前核对渠道、产品、版本格式、发布序号和实际文件的长度、分片及整文件摘要。客户端下载后仍需校验清单、文件和本机版本。

各渠道约每 15 秒检查一次清单。运行中只切换到更高序号。清单缺失、校验失败、序号倒退或同序号冲突时，继续提供已生效的版本。启动器没有可用清单时返回 404，即使存在同名 Mod 清单也不会返回它。安卓和 PC 游戏渠道独立可用。

每个进程为各渠道保留当前和上一代的对象索引。切换时保留两代引用的文件，已开始的传输可继续。重启后只加载盘上的当前清单，内存里的上一代和最高序号都会丢失。重启前核对当前清单和发布记录，避免恢复旧盘面。客户端遇到旧对象 404 时应重新读取清单。

## 发布顺序

1. 固定已有游戏本体、资源摘要和目标渠道。PC 侧核对渠道和版本标识并生成索引和包。安卓侧核对游戏本体、分包和资源清单。两端均需提供与目标客户端匹配的构建产物。
2. 兼容已有安卓本体时只更新缺少的组件。小 APK 版本号、发布清单序号、登录组件修订号分开递增。不要把可用的小包更新误做成全量游戏替换。
3. 发布前逐对象核对摘要、长度与服务读取条件。新对象先可读，再切换对应签名清单。保留仍被旧清单引用的对象。完成授权切换后通过玩家入口核对实际返回的清单和分片。
4. 对大对象抽查首尾和跨 4 GiB 范围。测试中断恢复、旧版本更新、已有文件修复与自定义内容保留。同步检查原生登录和受管 Mod 不受影响。
5. 恢复已知可用的内容时用更高的发布序号重新签发。安卓还需满足系统版本与签名规则。保留发布代、回读与安装记录。

## 验收入口

[启动器交付回归](tests/rust_launcher_delivery.py) 使用临时目录、一次性测试密钥和本机 TLS 网关，覆盖独立启动、Mod 共存、三渠道调速、错误清单、热更新、两代保留与重启。需要 Python 的 `cryptography` 包和 OpenSSL。下面的 PowerShell 命令仅运行本机测试。

```powershell
cargo test --offline --locked -p of-mod-service -p rebuild-gateway -p of-delivery-control
cargo build --offline --locked --release -p of-mod-service -p rebuild-gateway
python -B tests/rust_launcher_delivery.py --mod-service target/release/of-mod-service.exe --gateway target/release/rebuild-gateway.exe --openssl (Get-Command openssl).Source
```

[Manager 调速测试](tests/rust_manager_delivery.py) 检查权限、冲突、策略恢复与双端共享限制。[游戏交付测试](tools/test_game_delivery.py) 需要明确的内容程序、安卓交付目录和 PC 交付目录。另见 [共享控制契约](crates/delivery-control/src/lib.rs)。目标区服版本以实际签名清单和各端已安装结果为准。
