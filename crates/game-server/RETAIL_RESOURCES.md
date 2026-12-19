# 客户端资源镜像与广场日历

[工程首页](../../README.md) · [离线迁移工具](../../tools/MIGRATION.md) · [安卓与 PC 游戏交付](../../GAME_DELIVERY.md)

## 先分清资源来源

| 来源 | 用途 |
| --- | --- |
| `--resources` 或 `OFSF_RESOURCES` | 主服玩法数据。原生发行包随附相应表和文件 |
| `OF_CLIENT_ROOT` | 本机已有、授权使用且版本匹配的客户端安装。提供 `/Resources` 所需 YooAsset 清单与原始游戏文件 |
| `OF_CLIENT_OVERLAYS` | 与该安装和补丁匹配的离线模板。动态广场主题、活动窗口和日历使用 |
| `OF_RETAIL_STOCK_ONLY=1` | 只用原版静态镜像时启用。使用动态日历需移除此选项 |
| 游戏交付清单 | 独立内容进程提供安卓更新和 PC 修复，单独验证签名与下载 |

## 准备和核对

在离线环境按 [迁移工具说明](../../tools/MIGRATION.md) 使用 [模板提取器](../../tools/prepare_retail_overlays.py)。所选渠道、构建、安装补丁和资源摘要都需要对应。不同客户端发行版之间不要复用未经核实的模板。

动态模式由主服按活动配置生成对应资源块、清单、长度、CRC 和内容版本。确认新版本已可读后再看客户端版本选择。旧清单仍可能有正在进行的读取，因此复测时同时保留旧版和新版请求的结果。

## 验收

[动态日历测试](../../tests/rust_retail_overlays.py) 使用 `--client` 指定客户端、`--binary` 指定测试主服，必要时追加 `--delta`。核对版本发现、旧清单读取和新内容。纯静态镜像与本机启动交接另见 [原版 HTTP](../../tests/rust_retail_http.py)。涉及玩家安装包下载时改查 [游戏交付](../../GAME_DELIVERY.md)。
