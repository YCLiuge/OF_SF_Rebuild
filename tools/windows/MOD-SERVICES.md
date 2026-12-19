# Windows Mod 服务的预演与切换

[服务说明](../../crates/mod-service/README.md) · [发布与恢复](../../crates/mod-service/PUBLISHING.md) · [网关](../../crates/gateway/README.md)

[Manage-ModServices.ps1](Manage-ModServices.ps1) 管理 `content` 和 `realtime` 两个角色，处理旧监听与新 Windows 服务的交接。它不发布 PC 模块、不更新安卓包，也不管理 Sakura 插件。

## 检查准备

使用 Windows PowerShell 5.1 或更新环境。在获准维护的主机上，按 [示例结构](mod-services.example.json) 准备独立配置副本，核对发行物、程序摘要、目录、服务身份、旧任务、预演端口和切换后的端口。配置原件、真实 ID 和签发材料不要放进手册或工作区报告。

下面只执行计划检查。`$config` 指向本机已审核的配置副本。先在当前脚本所在目录运行。

```powershell
.\Manage-ModServices.ps1 -Config $config -Action Plan
```

检查输出的角色、服务、预演和正式绑定。启用受管实时模式时核对主服与中继使用的区服、模块、管道和实际部署身份。`Plan` 不意味着服务已安装或健康。主服变更后还需确认被核对的程序摘要和运行身份与新版本一致。

## 按阶段验证

| 操作 | 影响与完成判据 |
| --- | --- |
| `Prepare` | 准备独立的新目录并核对输入、索引及签名内容。保留原服务目录 |
| `Install` | 在预演配置中安装并启动配套服务，分别检查旧协议探测和受管路径 |
| `Probe` | 配合 `-Role content` 或 `-Role realtime` 检查目标角色。旧协议探测成功后还需实际 HTTPS 或 WSS 验证 |
| `Cutover` | 在授权窗口中按角色切换旧监听。先核对内容，再核对实时，保存各自切换记录 |
| `Rollback` | 按对应角色的原切换记录恢复旧任务状态。一般先恢复实时，再恢复内容。复核原有入口与玩家实际结果 |
| `RemovePreview` | 仅针对仍处于预演状态、没有切换记录的预演服务。单独确认清理范围 |

`GameIdentity` 和 `GameTaskXml` 属于主服运行身份核对与配置审阅。需要变更任务配置时按主机维护流程单独处理，不能用通用示例值代替本机实际身份。

## 交接记录

记录候选版本、已切换角色、上一个可用版本、当前监听状态和复核结果。内容服务检查签名清单及对象。实时服务检查一次登录、同频道双人消息、换频和断开清理。原生游戏和账号独立复测。只有实际确认新链路稳定后再评估旧目录与回退记录的保留期限。
