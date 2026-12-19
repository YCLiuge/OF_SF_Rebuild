using System;
using System.IO;
using System.Linq;
using System.Net.Security;
using System.Net.WebSockets;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

namespace Ofsf.ManagedMod
{
    internal sealed class PlayerSession : IDisposable
    {
        private const int SendLimit = 8192;
        private static readonly TimeSpan Timeout = TimeSpan.FromSeconds(12);
        private readonly Uri endpoint;
        private readonly string module;
        private readonly IPlayerRoleControl game;
        private readonly Func<long> sessionGeneration;
        private readonly Action<string> feedback;
        private readonly byte[]? certificatePin;
        private readonly SemaphoreSlim operation = new(1, 1);
        private WireConnection? connection;
        private PendingChat? pending;
        private long authorizedGeneration;
        private int disposed;

        private sealed record PendingChat(long GameGeneration, Scope Scope, byte[] Id, string Text);

        internal PlayerSession(Uri endpoint, string module, IPlayerRoleControl game, Func<long> sessionGeneration,
            Action<string> feedback, string? leafSha256 = null)
        {
            if (!endpoint.IsAbsoluteUri || endpoint.Scheme != "wss" || endpoint.AbsolutePath != PlayerWire.Path
                || endpoint.UserInfo.Length != 0 || endpoint.Query.Length != 0 || endpoint.Fragment.Length != 0)
                throw new ArgumentException("Expected the trusted realm WSS session URL.", nameof(endpoint));
            this.endpoint = endpoint;
            this.module = Proto.Id(module);
            this.game = game;
            this.sessionGeneration = sessionGeneration;
            this.feedback = feedback;
            certificatePin = PlayerTls.ReadPin(leafSha256);
        }

        internal async Task BindAsync()
        {
            await Act(async cancellation =>
            {
                await CloseCurrent().ConfigureAwait(false);
                var ticket = await game.RequestTicketAsync(module, cancellation).ConfigureAwait(false);
                try
                {
                    long generation = sessionGeneration();
                    if (generation <= 0) throw new InvalidOperationException("请先进入区服并选择角色。");
                    if (pending?.GameGeneration != generation) pending = null;
                    if (ticket.Length != 32) throw new InvalidDataException("Invalid native role ticket.");
                    if (generation != sessionGeneration()) throw new InvalidOperationException("游戏会话已切换。");
                    var candidate = new WireConnection(certificatePin);
                    try
                    {
                        await candidate.Open(endpoint, cancellation).ConfigureAwait(false);
                        var result = await candidate.Request(id => PlayerWire.Bind(id, ticket), cancellation).ConfigureAwait(false);
                        if (result.Failure != null) throw Failure(result.Failure);
                        if (result.Bound == null) throw new InvalidDataException("Missing WSS binding.");
                        if (Volatile.Read(ref disposed) != 0) throw new ObjectDisposedException(nameof(PlayerSession));
                        connection = candidate;
                        if (Volatile.Read(ref disposed) != 0)
                        {
                            Interlocked.Exchange(ref connection, null)?.Dispose();
                            throw new ObjectDisposedException(nameof(PlayerSession));
                        }
                        authorizedGeneration = generation;
                        feedback("已绑定角色。 " + Describe(candidate.Scopes));
                    }
                    catch
                    {
                        candidate.Dispose();
                        throw;
                    }
                }
                finally { CryptographicOperations.ZeroMemory(ticket); }
            }).ConfigureAwait(false);
        }

        internal Task SendAsync(PublicChatKind kind, string text) => Act(async cancellation =>
        {
            var socket = BoundConnection();
            if (pending != null)
                throw new InvalidOperationException("上一条发言结果待确认。请先使用 ofsf retry。");
            var scope = socket.Scopes.SingleOrDefault(value => value.Kind == kind);
            if (scope == null) throw new InvalidOperationException("当前角色没有该频道的发言权限。");
            if (string.IsNullOrWhiteSpace(text) || Encoding.UTF8.GetByteCount(text) > SendLimit)
                throw new InvalidOperationException("发言正文为空或超出限制。");
            pending = new(authorizedGeneration, scope, PlayerWire.NewCommand(), text);
            await Submit(socket, pending, cancellation).ConfigureAwait(false);
        });

        internal Task RetryAsync() => Act(async cancellation =>
        {
            var socket = BoundConnection();
            if (pending == null) throw new InvalidOperationException("没有待确认的发言。");
            await Submit(socket, pending, cancellation).ConfigureAwait(false);
        });

        internal Task RevokeAsync() => Act(async cancellation =>
        {
            // Abort the WSS path immediately, including when game control is down.
            await CloseCurrent().ConfigureAwait(false);
            await game.RevokeAsync(module, cancellation).ConfigureAwait(false);
            feedback("已撤销角色联动。");
        });

        internal void Status()
        {
            var socket = connection;
            feedback(socket == null || !socket.Ready || authorizedGeneration != sessionGeneration()
                ? "角色尚未绑定。请使用 ofsf bind。"
                : Describe(socket.Scopes));
            if (pending != null) feedback("有一条发言等待确认。请使用 ofsf retry。");
        }

        private static string Describe(Scope[] scopes) => scopes.Length == 0
            ? "当前没有可发言的公共频道。"
            : string.Join("，", scopes.Select(scope => (scope.Kind == PublicChatKind.Nearby ? "附近" : "世界") + " " + scope.ChannelId));

        private WireConnection BoundConnection()
        {
            var socket = connection;
            if (socket == null || !socket.Ready || authorizedGeneration != sessionGeneration())
                throw new InvalidOperationException("请使用 ofsf bind 重新绑定当前角色。");
            return socket;
        }

        private async Task Submit(WireConnection socket, PendingChat chat, CancellationToken cancellation)
        {
            if (chat.GameGeneration != authorizedGeneration)
                throw new InvalidOperationException("游戏会话已切换。");
            try
            {
                var result = await socket.Request(id => PlayerWire.Send(id, chat.Scope, chat.Id, chat.Text), cancellation).ConfigureAwait(false);
                if (result.Failure is { } failure)
                {
                    if (failure.Code is not (5 or 6 or 10)) pending = null;
                    throw Failure(failure);
                }
                if (result.Receipt is not { } receipt || !CryptographicOperations.FixedTimeEquals(receipt.CommandId, chat.Id))
                    throw new InvalidDataException("未收到有效发言回执。");
                pending = null;
                feedback($"发言已提交（消息 {receipt.MessageId}）。");
            }
            catch (Exception error) when (error is OperationCanceledException or WebSocketException or IOException)
            {
                await CloseCurrent().ConfigureAwait(false);
                feedback("发言结果待确认。请重新绑定后使用 ofsf retry。");
            }
        }

        private async Task Act(Func<CancellationToken, Task> work)
        {
            if (Volatile.Read(ref disposed) != 0) return;
            if (!await operation.WaitAsync(0).ConfigureAwait(false))
            {
                feedback("上一项联动操作正在进行。");
                return;
            }
            try
            {
                using var deadline = new CancellationTokenSource(Timeout);
                await work(deadline.Token).ConfigureAwait(false);
            }
            catch (Exception error) when (error is OperationCanceledException or WebSocketException or IOException)
            {
                feedback("角色联动暂不可用。请检查区服连接后再试。");
            }
            catch (Exception error)
            {
                feedback(error is InvalidOperationException ? error.Message : "角色联动未完成。");
            }
            finally { operation.Release(); }
        }

        private static InvalidOperationException Failure(Failure failure)
        {
            string message = failure.Code switch
            {
                1 => "发言请求无效。",
                2 => "游戏连接未授权此操作。",
                3 => "角色绑定已结束。请重新绑定。",
                4 => "公共频道已变化。请查看 ofsf status。",
                5 => "扩展服务繁忙。请稍后重试。",
                7 => "原发言的确认期限已过。",
                8 => "发言标识与原请求冲突。",
                9 => failure.NativeStatus.HasValue ? $"游戏拒绝发言（{failure.NativeStatus}）。" : "游戏拒绝发言。",
                10 => "扩展服务正在停止。请稍后重试。",
                _ => "扩展服务暂不可用。",
            };
            return new InvalidOperationException(message);
        }

        private Task CloseCurrent()
        {
            Interlocked.Exchange(ref connection, null)?.Dispose();
            return Task.CompletedTask;
        }

        public void Dispose()
        {
            Interlocked.Exchange(ref disposed, 1);
            Interlocked.Exchange(ref connection, null)?.Dispose();
        }
    }

    internal sealed class WireConnection : IDisposable
    {
        private readonly ClientWebSocket socket = new();
        private readonly object state = new();
        private Scope[] scopes = Array.Empty<Scope>();
        private TaskCompletionSource<Reply>? waiting;
        private ulong request;
        private bool closed;

        internal WireConnection(byte[]? certificatePin = null)
        {
            if (certificatePin != null)
                socket.Options.RemoteCertificateValidationCallback = (_, certificate, chain, errors) =>
                    PlayerTls.AcceptPinned(certificate, chain, errors, certificatePin);
        }

        internal bool Ready { get { lock (state) return !closed && socket.State == WebSocketState.Open; } }
        internal Scope[] Scopes { get { lock (state) return scopes; } }

        internal async Task Open(Uri url, CancellationToken cancellation)
        {
            socket.Options.AddSubProtocol(PlayerWire.Subprotocol);
            socket.Options.KeepAliveInterval = TimeSpan.FromSeconds(20);
            await socket.ConnectAsync(url, cancellation).ConfigureAwait(false);
            if (socket.SubProtocol != PlayerWire.Subprotocol)
                throw new WebSocketException("Managed WebSocket subprotocol was not negotiated.");
            _ = Receive();
        }

        internal async Task<Reply> Request(Func<ulong, byte[]> encode, CancellationToken cancellation)
        {
            TaskCompletionSource<Reply> reply;
            ulong id;
            lock (state)
            {
                if (closed || waiting != null) throw new IOException("Managed WSS session is unavailable.");
                id = ++request;
                waiting = reply = new(TaskCreationOptions.RunContinuationsAsynchronously);
            }
            byte[] bytes = encode(id);
            try
            {
                if (bytes.Length > PlayerWire.Limit) throw new InvalidDataException("Managed WSS frame too large.");
                await socket.SendAsync(new ArraySegment<byte>(bytes), WebSocketMessageType.Binary, true, cancellation).ConfigureAwait(false);
                return await reply.Task.WaitAsync(cancellation).ConfigureAwait(false);
            }
            finally
            {
                CryptographicOperations.ZeroMemory(bytes);
                lock (state) if (waiting == reply) waiting = null;
            }
        }

        private async Task Receive()
        {
            try
            {
                var buffer = new byte[PlayerWire.Limit];
                while (true)
                {
                    int offset = 0;
                    WebSocketReceiveResult piece;
                    do
                    {
                        if (offset == buffer.Length) throw new InvalidDataException("Managed WSS frame too large.");
                        piece = await socket.ReceiveAsync(new ArraySegment<byte>(buffer, offset, buffer.Length - offset), CancellationToken.None).ConfigureAwait(false);
                        if (piece.MessageType != WebSocketMessageType.Binary) throw new IOException("Managed WSS session ended.");
                        offset += piece.Count;
                    } while (!piece.EndOfMessage);
                    var message = PlayerWire.Read(buffer.AsMemory(0, offset));
                    lock (state)
                    {
                        if (message.Ended != null) throw new IOException("Managed WSS binding ended.");
                        if (message.Scopes != null) scopes = message.Scopes;
                        if (message.Reply is { } reply && reply.RequestId == request && waiting != null)
                        {
                            if (reply.Bound != null) scopes = reply.Bound;
                            waiting.TrySetResult(reply);
                        }
                    }
                }
            }
            catch (Exception)
            {
                Dispose();
            }
        }

        public void Dispose()
        {
            lock (state)
            {
                if (closed) return;
                closed = true;
                scopes = Array.Empty<Scope>();
                waiting?.TrySetException(new IOException("Managed WSS session ended."));
            }
            socket.Abort();
            socket.Dispose();
        }
    }

    internal static class PlayerTls
    {
        private const string ServerAuth = "1.3.6.1.5.5.7.3.1";

        internal static byte[]? ReadPin(string? value)
        {
            if (value == null) return null;
            if (value.Length != 64 || !value.All(ch => ch is >= '0' and <= '9' or >= 'a' and <= 'f'))
                throw new ArgumentException("Invalid managed WebSocket certificate pin.", nameof(value));
            return Convert.FromHexString(value);
        }

        internal static bool AcceptPinned(X509Certificate? certificate, X509Chain? chain,
            SslPolicyErrors errors, byte[] digest)
        {
            // Name validation is performed by the TLS stack against the
            // WebSocket endpoint. A pin only supplies the missing trust anchor.
            if (certificate == null || (errors & ~SslPolicyErrors.RemoteCertificateChainErrors) != 0)
                return false;
            try
            {
                using var leaf = new X509Certificate2(certificate);
                if (!CryptographicOperations.FixedTimeEquals(digest, leaf.GetCertHash(HashAlgorithmName.SHA256)))
                    return false;
                var now = DateTime.UtcNow;
                if (now < leaf.NotBefore.ToUniversalTime() || now > leaf.NotAfter.ToUniversalTime())
                    return false;
                var purposes = leaf.Extensions.OfType<X509EnhancedKeyUsageExtension>().ToArray();
                if (purposes.Length != 1 || !purposes[0].EnhancedKeyUsages.Cast<Oid>().Any(oid => oid.Value == ServerAuth))
                    return false;
                if (errors == SslPolicyErrors.None)
                    return true;
                const X509ChainStatusFlags unknownAnchor = X509ChainStatusFlags.UntrustedRoot | X509ChainStatusFlags.PartialChain;
                return chain != null && chain.ChainStatus.Length != 0 &&
                    chain.ChainStatus.All(status => (status.Status & ~unknownAnchor) == 0);
            }
            catch (CryptographicException)
            {
                return false;
            }
        }
    }
}

