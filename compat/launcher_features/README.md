# 区服特色资源与玩家启动器

区服可独立发布隐藏角色立绘、手机壳预览与端午转盘三组美术。玩家选择对应区服后，启动器后台读取该区服的资源目录，游戏仍通过本机 YooAsset 网关加载。服主以后可以替换同一组的图片、撤下整组或恢复上一版。

## 玩家安装

- **WPF r36**　退出游戏和启动器，将 `OF_SF-Launcher-r36-feature-assets.zip` 解压到新目录，运行其中的 **OF_SF 登陆器.exe**，选择原来的游戏目录和区服。它是完整玩家 ZIP，可通过 r36 原有的 `player-files.json` 校验。这次升级仅需安装一次。保留旧目录即可随时重新使用原版 r36。
- **C++ 0.7.9 全量便携版**　退出游戏和启动器，把 `OFLauncher-0.7.9-feature-bridge.zip` 解压到 **OFLauncher.exe 所在的便携目录**，合并其 `OverField-Server` 子目录，再正常选择客户端和区服。若当前桥接程序有个人定制，可在另一份原版 0.7.9 便携目录上安装。用原版便携包恢复桥接程序即可回退。
- **继续使用原版 r36**　原版可以正常加入。它按内置立绘生成资源，不能接收这次新增的美术替换或撤回。已安装的新适配器可以识别三组约定资源；新增完全不同的游戏功能或可执行模块仍需要相应的客户端支持。

## 加载与恢复

启动器按所选区服的连接读取 `GET /private/resource-plan`，附带 `X-OF-Resource-Plan: plaza`。支持特色资源的区服在响应中提供 `feature_assets` 索引指针。索引与对象均通过 `/private/releases/<sha256>` 获取，使用原有玩家通道。启动器在 `%LOCALAPPDATA%\OF_SF\feature-assets-v1` 复用按内容摘要保存的美术文件，各区服的选择由各自运行的网关持有。

进入区服时，完整索引和该服声明的已知包全部就绪后，启动器发布一次新的原生清单。移除某一组会在下一次成功的启动预检撤下对应资源，公布空清单会撤下全部三组。没有提供资源指针的老服使用启动器原有资源。可选下载变慢、断开或遇到不支持的游戏资源时，本轮启动可继续使用上一个完整视图或本机原装资源；再次启动会重试。网络正常且内容已缓存时只需重新读取索引状态。

每个已知逻辑文件允许更新其 SHA-256、大小与 Unity CRC。客户端下载后校验版本索引、对象摘要、UnityFS 解压 CRC、原生图片路径和对象类型。当前适配器支持 Unity 2021.3.45f2c1 的 Sprite、Texture2D、AssetBundle，自包含贴图或同包 .resS 数据。角色配置、装备外观引用和资源地址由本地适配器生成。服主发布的资源不会写入玩家 Mods、Plugins 或原渠道客户端。

## 构建

使用 r36 Windows x64 正式玩家 ZIP 作为输入。构建工具验证其完整 SHA-256，并从这个版本的桥接源码派生两个兼容包。C++ 0.7.9 便携版使用同一版 r36 桥接运行时。

```powershell
python compat/launcher_features/package.py --r36 ./OF_SF-Launcher-1.1.12-Windows-x64.zip --out dist/OF_SF-Launcher-r36-feature-assets.zip --cpp-bridge dist/OFLauncher-0.7.9-feature-bridge.zip
```
