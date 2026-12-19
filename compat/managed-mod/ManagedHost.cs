using System;
using System.Collections.Concurrent;
using System.Linq;
using System.Reflection;
using System.Threading;
using MelonLoader;
using ModLoader;

namespace Ofsf.ManagedMod
{
    public static class ManagedHost
    {
        private const string ActiveRoot = "OFSF_MANAGED_RELEASE_ROOT";
        private static readonly ConcurrentQueue<string> Output = new();
        private static ManagedRelease? release;
        private static PlayerSession? player;
        private static IPlayerRoleControl? roleControl;
        private static Func<long>? currentGeneration;
        private static int lines;
        private static bool attempted;
        public static bool Requested { get; } = Environment.GetEnvironmentVariable(ActiveRoot) != null;

        internal static void Initialize()
        {
            if (!Requested || attempted) return;
            attempted = true;
            try
            {
                var verified = ManagedRelease.Read(Setting(ActiveRoot), Setting("OFSF_MANAGED_REALM"),
                    Setting("OFSF_MANAGED_CHANNEL"), Setting("OFSF_MANAGED_MANIFEST_SHA256"),
                    Setting("OFSF_MANAGED_PUBLIC_KEY"), Assembly.GetExecutingAssembly().Location);
                foreach (var module in verified.Modules)
                {
                    byte[] image = module.VerifyAndRead();
                    if (!LogicLoader.Instance.LoadModuleFromBytes(module.Module!, image, module.Priority, module.Path))
                        throw new InvalidOperationException("Managed logic could not start.");
                }
                release = verified;
                MelonLogger.Msg($"[OFSF Mod] Managed release {verified.Id} loaded {verified.Modules.Length} module(s).");
                StartPlayer();
                Message("已启动受管 Mod 发布代 " + verified.Id + "。");
            }
            catch (Exception error)
            {
                LogicLoader.Instance.UnloadAll();
                MelonLogger.Error("[OFSF Mod] " + error.Message);
                Message("受管 Mod 发布代无法加载。请从启动器重新选择已校验的一代。");
            }
        }

        // A trusted local game integration supplies its existing authenticated
        // GAME connection and stable role/session generation. No ticket or
        // player credentials are read from the launch environment.
        public static void RegisterGameRoleControl(IPlayerRoleControl game, Func<long> sessionGeneration)
        {
            if (!Requested || roleControl != null) return;
            roleControl = game ?? throw new ArgumentNullException(nameof(game));
            currentGeneration = sessionGeneration ?? throw new ArgumentNullException(nameof(sessionGeneration));
            StartPlayer();
        }

        private static void StartPlayer()
        {
            if (release == null || player != null) return;
            var endpoint = Environment.GetEnvironmentVariable("OFSF_MANAGED_WSS");
            var module = Environment.GetEnvironmentVariable("OFSF_MANAGED_MODULE");
            if (!Uri.TryCreate(endpoint, UriKind.Absolute, out var url) || string.IsNullOrEmpty(module))
                return;
            try
            {
                if (roleControl == null && LauncherRoleControl.FromEnvironment() is { } broker)
                {
                    roleControl = broker;
                    currentGeneration = () => broker.Generation;
                }
                if (roleControl == null || currentGeneration == null) return;
                player = new PlayerSession(url, module, roleControl, currentGeneration, Message,
                    Environment.GetEnvironmentVariable("OFSF_MANAGED_WSS_CERT_SHA256"));
            }
            catch (ArgumentException) { Message("区服未提供有效的受管联动地址。"); }
            catch (System.IO.InvalidDataException) { Message("区服未提供有效的受管扩展标识。"); }
        }

        internal static void Tick(Action<string> write)
        {
            while (Output.TryDequeue(out var line))
            {
                Interlocked.Decrement(ref lines);
                write(line);
            }
        }

        internal static void Close()
        {
            Interlocked.Exchange(ref player, null)?.Dispose();
            roleControl = null;
            currentGeneration = null;
        }

        internal static bool TryCommand(string input)
        {
            var parts = input.TrimStart().Split(' ', 4, StringSplitOptions.RemoveEmptyEntries);
            if (parts.Length == 0 || !parts[0].Equals("ofsf", StringComparison.OrdinalIgnoreCase)) return false;
            string action = parts.Length > 1 ? parts[1].ToLowerInvariant() : "";
            if (action == "status")
            {
                Message(release != null ? "受管发布代 " + release.Id + "。" : "没有可用的受管发布代。");
                if (player != null) player.Status();
                else if (release != null) Message("启动器未启用本次运行的角色联动。");
                return true;
            }
            if (action is not ("bind" or "say" or "retry" or "revoke"))
            {
                Message("ofsf status · ofsf bind · ofsf say nearby|world 正文 · ofsf retry · ofsf revoke");
                return true;
            }
            var session = player;
            if (session == null)
            {
                Message("当前游戏连接未提供受管角色接口。原生聊天可继续使用。");
                return true;
            }
            switch (action)
            {
                case "bind" when parts.Length == 2:
                    _ = session.BindAsync();
                    break;
                case "say" when parts.Length == 4 && parts[2] is ("nearby" or "world"):
                    _ = session.SendAsync(parts[2] == "nearby" ? PublicChatKind.Nearby : PublicChatKind.World, parts[3]);
                    break;
                case "retry" when parts.Length == 2:
                    _ = session.RetryAsync();
                    break;
                case "revoke" when parts.Length == 2:
                    _ = session.RevokeAsync();
                    break;
                default:
                    Message("指令格式无效。输入 ofsf 查看用法。");
                    break;
            }
            return true;
        }

        internal static void UpdateUnavailable()
        {
            Message("受管模式由启动器同步发布。");
        }

        private static void Message(string line)
        {
            if (Interlocked.Increment(ref lines) <= 32)
                Output.Enqueue(line);
            else
                Interlocked.Decrement(ref lines);
        }

        private static string Setting(string key) =>
            Environment.GetEnvironmentVariable(key) ?? throw new InvalidOperationException("Missing launch setting " + key);
    }
}


