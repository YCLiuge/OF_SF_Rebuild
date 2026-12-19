# 历史适配器　Managed Unity Mod adapter

[受管协议](../../MODS.md) · [内容与中继](../../crates/mod-service/README.md)

以下保留早期 `1ff9d52` 的适配与复现说明。它与本期 `60484ca` 作者兼容候选使用不同输入。PC 当前宿主由启动器工程维护，安卓组件由安卓工程维护。请在对应工程核对实际编译和加载版本。

This is an isolated build overlay for author commit `1ff9d52079f7e4d09253357721612262a5aa1af9`. It uses the author's `mod`, `Logic`, `Chat.Client` and shared protocol source. Author source and game or loader binaries are supplied separately. The overlay keeps the author assembly names, the `ILogic` interface, and the project-specific transport compilation symbol.

The host ABI for this overlay is `overfield-melon-net6-1ff9d52-ofsf-v1`. Treat the compiled DLLs as local verification candidates. Check the upstream author's distribution terms before sharing any assembly built from their code.

## Local build and verification

Extract the official source archive for the pinned commit. Use generated Il2Cpp assemblies from the matching OverField build and the corresponding MelonLoader `net6` directory. Use a known local .NET 6 shared runtime and a Roslyn `csc.dll` from an installed SDK. The following values represent local paths.

```powershell
python compat/managed-mod/build.py --upstream-source $authorSource --work-directory $newBuildDir `
  --il2cpp-assemblies $gameInterop --melon-net6 $melonNet6 --net6-runtime $dotnet6Runtime --csc $csc
python compat/managed-mod/verify.py --work-directory $newCheckDir --net6-runtime $dotnet6Runtime --csc $csc
```

The build checks the source blob digests for every edited author file, stages the required source trees, mirrors the project references and compiler switches, and produces the host under `release/Mods` and Logic under `release/ManagedModules`. The local compiler reads game metadata. Verification uses synthetic fixtures in a separate process. The smoke test runs on .NET 6 and tests signature enforcement, content tampering, the two native control message shapes and the binary WebSocket client over localhost.

## Selected release layout

Launcher establishes the managed process environment only after it has verified and materialized a selected, complete release in that instance. An example release root contains these files.

```text
manifest.json
manifest.sig
Mods/mod.dll
ManagedModules/Logic.dll
UserLibs/Chat.Client.dll
```

`manifest.json` contains the exact signed UTF-8 publisher manifest. `manifest.sig` contains the lower-case hex P-256 IEEE P1363 signature. Object paths use literal slash-separated components. Logic entries use `type=module`, a `ManagedModules/` relative path, and a signed `module_id` with an optional signed integer `priority`. The base Logic object uses `module_id=logic_main`. The host object uses `type=host` and `path=Mods/mod.dll`. The host checks its own path and digest and verifies the whole object list before loading modules through `LogicLoader.LoadModuleFromBytes`.

| Process environment | Value |
|---|---|
| `OFSF_MANAGED_RELEASE_ROOT` | Absolute root of the selected instance |
| `OFSF_MANAGED_REALM`, `OFSF_MANAGED_CHANNEL` | Realm and channel from the trusted subscription |
| `OFSF_MANAGED_MANIFEST_SHA256` | Lower-case digest of the exact selected manifest |
| `OFSF_MANAGED_PUBLIC_KEY` | Lower-case hex of the subscription's trusted 65-byte uncompressed P-256 public point |
| `OFSF_MANAGED_WSS`, `OFSF_MANAGED_MODULE` | Optional trusted `wss://…/mod/v1/session` and registered game extension principal |
| `OFSF_MANAGED_WSS_CERT_SHA256` | Optional lower-case SHA-256 of the same-origin private TLS leaf already authenticated by Launcher |
| `OFSF_MANAGED_CONTROL_PIPE`, `OFSF_MANAGED_CONTROL_PID`, `OFSF_MANAGED_CONTROL_CREATED` | Local command pipe and the decimal Launcher process ID and creation FILETIME |

The process fixes managed mode at startup. The author updater's cache load, automatic refresh, full and single-module checks, remote reads and cache writes are disabled in this mode. The managed host reads its release files. Launcher owns installation and the instance's selected generation. The default unmanaged path continues to use the author loader.

## Player control

In managed mode Alt+9 opens the author text console. The author's common-command panel remains available through `command-panel-on` and `command-panel-off`. Managed commands run on explicit Enter and are dispatched ahead of the author's existing text handlers. The controls are `ofsf status`, `ofsf bind`, `ofsf say nearby|world <text>`, `ofsf retry` and `ofsf revoke`.

For a Launcher-owned process, `ofsf bind` and `ofsf revoke` request the associated Launcher's local broker. The game verifies the pipe's actual server process and creation time. The broker uses its own authenticated realm session and supplies a one-time Mod role ticket and authoritative game generation. The host uses platform TLS validation and opens a WSS session only after explicit player consent. A configured pin supplies missing private issuer trust for this socket while checking the exact leaf, platform hostname validation, validity dates and server authentication usage. A retry retains the original business ID and scope within the same game session.

The local protocol uses a four-byte big-endian length followed by two request bytes `01 01` to request or `01 02` to revoke. The reply starts with protocol version 1, status 0 for success, 1 for denied or 2 for unavailable, then a big-endian 64-bit game session generation. A successful ticket request adds exactly 32 ticket bytes. Launcher verifies the game peer's process identity and owns the realm credential. A zero game generation is reserved for replies without a successful binding ticket.

A trusted first-party native integration may also register `IPlayerRoleControl` with `ManagedHost.RegisterGameRoleControl`. The stock Unity networking metadata exposes a byte-send API and a typed receive pipeline. The custom game reply types have no confirmed registration path in this client build. The Launcher broker is the route for the stock Unity client. A launch without a role broker can load and use the managed local modules and continue using native game chat.

