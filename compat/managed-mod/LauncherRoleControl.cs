using System;
using System.Buffers.Binary;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Principal;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.Win32.SafeHandles;

namespace Ofsf.ManagedMod
{
    // This pipe carries only actions selected by the player and one-use Mod
    // capability tickets. The launcher's web/account session stays in Launcher.
    internal sealed class LauncherRoleControl : IPlayerRoleControl
    {
        private const string PipePrefix = @"\\.\pipe\";
        private const byte Version = 1;
        private const byte Request = 1;
        private const byte Revoke = 2;
        private const int ReplyHeader = 10;
        private const int TicketLength = 32;
        private readonly string pipeName;
        private readonly int serverPid;
        private readonly long serverCreated;
        private long generation;

        internal LauncherRoleControl(string pipe, int processId, long created)
        {
            if (!pipe.StartsWith(PipePrefix, StringComparison.OrdinalIgnoreCase) ||
                pipe.Length <= PipePrefix.Length || processId <= 0 || created <= 0)
                throw new InvalidDataException("Invalid local Launcher role control.");
            pipeName = Proto.Id(pipe[PipePrefix.Length..]);
            serverPid = processId;
            serverCreated = created;
        }

        internal static LauncherRoleControl? FromEnvironment()
        {
            string? pipe = Environment.GetEnvironmentVariable("OFSF_MANAGED_CONTROL_PIPE");
            if (pipe == null) return null;
            if (!int.TryParse(Environment.GetEnvironmentVariable("OFSF_MANAGED_CONTROL_PID"),
                    NumberStyles.None, CultureInfo.InvariantCulture, out int pid) ||
                !long.TryParse(Environment.GetEnvironmentVariable("OFSF_MANAGED_CONTROL_CREATED"),
                    NumberStyles.None, CultureInfo.InvariantCulture, out long created))
                throw new InvalidDataException("Invalid Launcher role control identity.");
            return new LauncherRoleControl(pipe, pid, created);
        }

        internal long Generation => Interlocked.Read(ref generation);

        public async Task<byte[]> RequestTicketAsync(string module, CancellationToken cancellation)
        {
            _ = Proto.Id(module); // Launcher fixes and validates the realm module independently.
            byte[] reply = await Exchange(Request, cancellation).ConfigureAwait(false);
            try
            {
                long granted = BinaryPrimitives.ReadInt64BigEndian(reply.AsSpan(2, 8));
                if (granted <= 0)
                    throw new InvalidDataException("Missing live game session generation.");
                Interlocked.Exchange(ref generation, granted);
                return reply.AsSpan(ReplyHeader, TicketLength).ToArray();
            }
            finally { CryptographicOperations.ZeroMemory(reply); }
        }

        public async Task RevokeAsync(string module, CancellationToken cancellation)
        {
            _ = Proto.Id(module);
            var reply = await Exchange(Revoke, cancellation).ConfigureAwait(false);
            CryptographicOperations.ZeroMemory(reply);
            Interlocked.Exchange(ref generation, 0);
        }

        private async Task<byte[]> Exchange(byte action, CancellationToken cancellation)
        {
            if (!OperatingSystem.IsWindows())
                throw new PlatformNotSupportedException("Launcher role control requires Windows.");
            using var pipe = new NamedPipeClientStream(".", pipeName, PipeDirection.InOut,
                PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly, TokenImpersonationLevel.Identification);
            await pipe.ConnectAsync(cancellation).ConfigureAwait(false);
            using var owner = Process.GetProcessById(serverPid);
            _ = owner.SafeHandle;
            if (!GetNamedPipeServerProcessId(pipe.SafePipeHandle, out uint actual) || actual != (uint)serverPid ||
                owner.StartTime.ToFileTimeUtc() != serverCreated || owner.HasExited)
                throw new InvalidDataException("Local role control does not belong to this Launcher process.");

            await pipe.WriteAsync(new byte[] { 0, 0, 0, 2, Version, action }, cancellation).ConfigureAwait(false);
            var frameLength = new byte[4];
            await ReadAll(pipe, frameLength, cancellation).ConfigureAwait(false);
            int size = BinaryPrimitives.ReadInt32BigEndian(frameLength);
            if (size != ReplyHeader && size != ReplyHeader + TicketLength)
                throw new InvalidDataException("Invalid Launcher role control response length.");
            var reply = new byte[size];
            try
            {
                await ReadAll(pipe, reply, cancellation).ConfigureAwait(false);
                if (reply[0] != Version || reply[1] > 2 ||
                    size != (action == Request && reply[1] == 0 ? ReplyHeader + TicketLength : ReplyHeader))
                    throw new InvalidDataException("Invalid Launcher role control response.");
                if (reply[1] == 1)
                    throw new InvalidOperationException("区服没有授权此次角色联动。");
                if (reply[1] == 2)
                    throw new InvalidOperationException("请进入游戏并选择当前角色后重试。");
                return reply;
            }
            catch
            {
                CryptographicOperations.ZeroMemory(reply);
                throw;
            }
        }

        private static async Task ReadAll(Stream stream, Memory<byte> data, CancellationToken cancellation)
        {
            while (!data.IsEmpty)
            {
                int count = await stream.ReadAsync(data, cancellation).ConfigureAwait(false);
                if (count == 0) throw new EndOfStreamException();
                data = data[count..];
            }
        }

        [DllImport("kernel32.dll", ExactSpelling = true, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool GetNamedPipeServerProcessId(SafePipeHandle pipe, out uint processId);
    }
}
