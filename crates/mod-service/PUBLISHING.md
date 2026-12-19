# 发布受管 Mod 与恢复版本

[内容进程](README.md) · [管理权限](../game-server/MANAGEMENT.md) · [Windows 服务](../../tools/windows/MOD-SERVICES.md)

PC 受管模块和跨端表情目录使用区服签名发布代。安卓宿主代码随安装组件更新。游戏下载清单使用独立的配置和签名约定。

## 先核对四个位置

| 位置 | 负责什么 |
| --- | --- |
| 主服 `OFSF_MOD_CONTENT_CONFIG` | 选择区服的内容发现文件。核对区服、频道与受信任公钥 |
| 发现文件同目录的 `mod-publishing.json` | 主服发布端配置，指定发布库及匹配的签发信息 |
| 内容服务 `--release-root` 下的 `managed-live.json` | 内容进程连接同一发布库的配置，配置文件本身不选择某个发布代 |
| 发布库里的 `active.json` 与 `generations` | 指向当前代并保存各代的清单与对象。内容服务核验后切换 |

服务身份各自只访问必要目录。内容服务只读已签内容，签名材料由授权的发布流程独立保管。跨主机迁移时分别核对内容与受保护材料，不要把它们一起放进游戏发行物。

## 日常更新

1. 由 root 直接授予 `mod.publish`，授权后重新登录。进入“公告与版本分发 → 受管 Mod”。普通管理员不能把此权限再转授给其他人。
2. 核对目标区服、频道、当前代和新序号。依次检查拟增删的文件、用途、相对路径与摘要。导入目录时核对 `spec.json` 和 `source/`。原有文件默认保留，移除项单独复查。
3. 确认已完成审核并获准发布后再选择“签名并发布”。浏览器传输变化的对象，主服串行生成完整清单并切换发布指针。内容进程会独立核验。
4. 按玩家入口回读生效的签名清单及对象。重启客户端确认实际加载代。对照已有自定义文件、旧端启动、表情和多人互动。记录发布代、时间、摘要和复核结果。

## 单独启停模块

[工作台](../game-server/MANAGEMENT.md#按模块发布)和自动化都使用 `mod.publish`。先用 `status` 取得当前 `sequence`、`files` 和 `inactive_modules`。有 `set_modules: true` 时，纯开关请求只传变化的模块。下面的摘要需换成查询所得完整值。

```json
{"action":"set_modules","base_sequence":9,"modules":[
  {"module_id":"ofsdk_trail","sha256":"<64 位小写摘要>","enabled":false}
]}
```

启用时取 `inactive_modules[].file` 的编号和摘要，改为 `enabled: true`。主服按当前代重建文件表，核对已签内容与对象摘要，再以新序号发布。新增或替换文件仍走 `chunk` 与 `publish`。发布前后均可查 `mod.publish` 审计，`modules` 列出启用、停用和更新的编号。

## 结果不确定时

| 现象 | 处理 |
| --- | --- |
| 管理端显示完成，客户端下载旧代 | 核对主服和内容服务的区服、频道、发布库是否一致，检查新清单和所有对象是否可读 |
| 提示 `mod_generation_exists` | 暂停同一频道的发布，核对审计、发布指针和实际对外清单。保留有争议的目录，确认该序号是否已被使用 |
| 发布后需要恢复上一版 | 使用已验证的旧内容，以更高的序号重新发布。不得直接倒退序号或指针 |
| 客户端文件不一致 | 核对本次受管安装范围和实际加载的文件。保留其他作者模块，分别验证原版与受管模式 |

## 离线发行工具

源码工程的 `tools/publish_mod_content.py` 使用 Python 与 `cryptography`，支持 `publish` 和 `verify` 等子命令。离线签名输出是一份完整发布目录，与 Manager 的实时发布库分开管理。下面只展示已有发行物的校验。`$release` 和 `$publicKey` 分别为要核验的目录及本地可信公钥文件。

```powershell
python -B tools/publish_mod_content.py verify --release-root $release --public-key $publicKey
```

离线审核清单中的 `source`、`path`、`type` 和 `sha256` 时，区分宿主、模块、媒体和数据文件，检查目标平台和有效期。源码入口为 `src/content/live.rs` 与主服 `management/mod_publish/store.rs`。回归入口为 `tests/rust_mod_publish.py` 和 `tests/rust_manager_mod_browser.py`。
