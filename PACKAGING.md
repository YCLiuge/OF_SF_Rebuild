# 原生发行、迁移工具与旧兼容包

[工程首页](README.md) · [运行说明](RUST_SERVER.md) · [验收索引](REVIEW.md)

先确定交付对象。日常开服使用独立的 Rust 原生发行包。旧版兼容部署、离线迁移、桌面管理器、线路服务和客户端资源有不同的构建与验收流程。

| 对象 | 生成入口 | 交付边界 |
| --- | --- | --- |
| Windows x64 主服 | [package_native.py](tools/package_native.py) | 主程序、运行资源、特色素材、运维脚本、说明、许可和覆盖记录 |
| 配套 Mod 服务 | 同一脚本的 `--with-mod-service` | 加入 `of-mod-service.exe`、`rebuild-mod-ingress.exe`、Windows 服务脚本和配套说明 |
| 离线迁移工具 | [package_migration.py](tools/package_migration.py) | 旧区备份、账号和资源准备工具，使用 [迁移说明](tools/MIGRATION.md) |
| Windows Manager | [桌面构建脚本](desktop/manager/build.ps1) | 独立桌面程序，管理网页由 Rust 主服提供 |
| Sakura 线路插件 | [独立 crate](crates/sakura-agent/Cargo.toml) | Windows 服务单独部署。现有原生打包脚本不会把其配置和程序并入主服 |
| 旧便携兼容包 | [package_server.py](tools/package_server.py) | 只供原行为对照与迁移回归。保留旧运行结构，不用于新的原生开服流程 |

## 构建及核验

在源码工程根目录准备 Windows x64 Rust 工具链、锁定依赖、Python 3.11 及以上、授权的原版资源、独立测试数据库和对应 PostgreSQL 工具。离线依赖许可提取需要已有 Cargo 缓存。以下命令只负责构建。

```powershell
cargo build --release --locked -p of-game-server
cargo build --release --locked -p of-mod-service -p rebuild-gateway --bins
cargo build --release --locked -p of-sakura-agent
```

按需要选择行。构建主服后记录同一个 `of-game-server.exe` 的摘要。采用 [游戏回归](tests/rust_game_regression.py)、[管理台回归](tests/rust_native_management.py) 和 [HTTP 行为验证](tools/verify_native_http.py) 建立隔离证据。重新编译后须对应新程序重新验收。

## 原生包示例

以下变量必须来自本次隔离测试。`$buildDir` 为已验证程序目录，`$legacy` 为原版对照工程根，`$client` 为受支持的本机客户端资源根。`$httpProof`、`$candidateZip` 和 `$packageReport` 为本次选定的新输出位置。HTTP 验证需要的其他原版资源目录可以追加 `--resource-root`。

```powershell
$game = Join-Path $buildDir 'of-game-server.exe'
$digest = (Get-FileHash -LiteralPath $game -Algorithm SHA256).Hash.ToLowerInvariant()
python -B tools/verify_native_http.py --binary $game --legacy $legacy --resource-root $client --output $httpProof
if ($LASTEXITCODE -ne 0) { throw 'HTTP verification failed' }
python -B tools/package_native.py --build-dir $buildDir --legacy $legacy --expect-exe-sha256 $digest --http-evidence $httpProof --output $candidateZip
if ($LASTEXITCODE -ne 0) { throw 'Packaging failed' }
python -B tests/portable_native.py $candidateZip --legacy $legacy --report $packageReport
```

- 需要配套 Mod 时，在打包行追加 `--with-mod-service`。确认两份配套程序的构建和独立验收。工件摘要并不能替代联机测试。
- 打包脚本对照旧服业务、管理和 HTTP 注册，核验同一主程序的 HTTP 证据与原始资源。`NATIVE-COVERAGE.json` 中应明确本次状态和程序摘要。内部候选不能作为正式发行证据。
- [解压包测试](tests/portable_native.py) 会启动隔离环境验证，需预留工作目录、测试工具和端口。完成后核对 `SHA256SUMS`、运行说明、实际加载服务和测试报告。
- 完成本地打包不等于玩家清单已更新。公开切换前需单独确认目标、发布范围、备份和回退条件。

## 迁移和旧版对照

`package_migration.py` 接受 `--compiler` 指定原资源参考工程，`--output` 指定新工具包。完整流程见 [迁移说明](tools/MIGRATION.md) 和 [旧区回归](tests/rust_backup.py)。原生主服、迁移工具与旧兼容包应分别解压和标识。旧包收录的通用文档需按其实际程序版本理解。

若文件来自带 `OF-Server.cmd` 的旧兼容包，其中保留旧工程和兼容运行库。上面的源码链接和原生程序命令需要另备对应源码或原生发行物。该兼容包仅用于受控的旧版对照和迁移，不按原生主服说明直接接管数据库。
