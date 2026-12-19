using System;
using System.Buffers.Binary;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;

namespace Ofsf.ManagedMod
{
    public enum PublicChatKind { Nearby = 1, World = 2 }

    internal sealed record Scope(PublicChatKind Kind, uint ChannelId, ulong Generation);
    internal sealed record Failure(uint Code, uint RetryAfterMs, int? NativeStatus);
    internal sealed record Receipt(byte[] CommandId, ulong MessageId);
    internal sealed record Reply(ulong RequestId, Scope[]? Bound, Receipt? Receipt, Failure? Failure);
    internal sealed record WireMessage(Reply? Reply, Scope[]? Scopes, Failure? Ended);

    // The only native control requests sent by this adapter are the realm's
    // explicitly authorized ticket request and consent revocation.
    public interface IPlayerRoleControl
    {
        System.Threading.Tasks.Task<byte[]> RequestTicketAsync(string module,
            System.Threading.CancellationToken cancellation);
        System.Threading.Tasks.Task RevokeAsync(string module,
            System.Threading.CancellationToken cancellation);
    }

    public static class PlayerRoleControlWire
    {
        public const uint RequestTicket = 61510;
        public const uint ReplyTicket = 61511;
        public const uint RevokeConsent = 61512;
        public const uint ReplyRevoke = 61513;

        public static byte[] TicketRequestBody(string module) =>
            Proto.Build(p => { p.String(1, Proto.Id(module)); p.Bytes(2, new byte[] { 1, 4 }); });

        public static byte[] RevokeBody(string module) =>
            Proto.Build(p => p.String(1, Proto.Id(module)));

        public static byte[] ReadTicket(byte[] body)
        {
            var response = Proto.Read(body);
            if (response[1] is ReadOnlyMemory<byte> ticket)
            {
                var value = Proto.Read(ticket);
                var bytes = value.Bytes(1).ToArray();
                if (bytes.Length != 32 || value.Number(2) == 0)
                    throw new InvalidDataException("Invalid player role ticket.");
                return bytes;
            }
            throw Rejection(response);
        }

        public static void ReadRevocation(byte[] body)
        {
            var response = Proto.Read(body);
            if (response[1] is ReadOnlyMemory<byte>) return;
            throw Rejection(response);
        }

        private static InvalidOperationException Rejection(Proto.Fields response)
        {
            if (response[2] is ReadOnlyMemory<byte> encoded)
                return new InvalidOperationException($"Game role control denied ({Proto.Read(encoded).Number(1)}).");
            return new InvalidOperationException("Game role control did not return a result.");
        }
    }

    internal static class PlayerWire
    {
        internal const int Limit = 16 * 1024;
        internal const string Subprotocol = "ofsf.mod.player.v1";
        internal const string Path = "/mod/v1/session";

        internal static byte[] Bind(ulong request, byte[] ticket) =>
            Proto.Build(p => { p.Number(1, request); p.Bytes(2, Proto.Build(b => b.Bytes(1, ticket))); });

        internal static byte[] Send(ulong request, Scope scope, byte[] command, string text) =>
            Proto.Build(p =>
            {
                p.Number(1, request);
                p.Bytes(3, Proto.Build(s =>
                {
                    s.Bytes(1, Proto.Build(m =>
                    {
                        m.Number(1, (uint)scope.Kind);
                        m.Number(2, scope.ChannelId);
                        m.Number(3, scope.Generation);
                    }));
                    s.Bytes(2, command);
                    s.String(3, text);
                }));
            });

        internal static byte[] NewCommand()
        {
            long time = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
            var id = RandomNumberGenerator.GetBytes(16);
            BinaryPrimitives.WriteUInt32BigEndian(id.AsSpan(0, 4), (uint)(time >> 16));
            BinaryPrimitives.WriteUInt16BigEndian(id.AsSpan(4, 2), (ushort)time);
            id[6] = (byte)((id[6] & 0x0f) | 0x70);
            id[8] = (byte)((id[8] & 0x3f) | 0x80);
            return id;
        }

        internal static WireMessage Read(ReadOnlyMemory<byte> data)
        {
            var frame = Proto.Read(data);
            if (frame[1] is ReadOnlyMemory<byte> response)
            {
                var reply = Proto.Read(response);
                ulong id = reply.Number(1);
                if (id == 0) throw new InvalidDataException("Invalid WSS reply ID.");
                if (reply[2] is ReadOnlyMemory<byte> bound)
                    return new(new(id, ReadScopes(bound), null, null), null, null);
                if (reply[3] is ReadOnlyMemory<byte> receipt)
                {
                    var value = Proto.Read(receipt);
                    var commandId = value.Bytes(1).ToArray();
                    ulong messageId = value.Number(2);
                    if (commandId.Length != 16 || messageId == 0) throw new InvalidDataException("Invalid chat receipt.");
                    return new(new(id, null, new(commandId, messageId), null), null, null);
                }
                return new(new(id, null, null, ReadFailure(reply.Bytes(4))), null, null);
            }
            if (frame[2] is ReadOnlyMemory<byte> scopes)
                return new(null, ReadScopes(scopes), null);
            if (frame[3] is ReadOnlyMemory<byte> ended)
                return new(null, null, ReadFailure(Proto.Read(ended).Bytes(1)));
            throw new InvalidDataException("Invalid WSS message.");
        }

        private static Scope[] ReadScopes(ReadOnlyMemory<byte> data)
        {
            var scopes = Proto.Read(data).Repeated(1)
                .Select(item =>
                {
                    var scope = Proto.Read(item);
                    var kind = (PublicChatKind)checked((uint)scope.Number(1));
                    var channel = checked((uint)scope.Number(2));
                    var generation = scope.Number(3);
                    if (kind is not PublicChatKind.Nearby and not PublicChatKind.World || generation == 0)
                        throw new InvalidDataException("Invalid public chat scope.");
                    return new Scope(kind, channel, generation);
                }).ToArray();
            if (scopes.Length > 2 || scopes.Select(value => value.Kind).Distinct().Count() != scopes.Length)
                throw new InvalidDataException("Repeated public chat scope.");
            return scopes;
        }

        private static Failure ReadFailure(ReadOnlyMemory<byte> data)
        {
            var failure = Proto.Read(data);
            var code = checked((uint)failure.Number(1));
            if (code == 0) throw new InvalidDataException("Invalid WSS error code.");
            return new(code, checked((uint)failure.Number(2)),
                failure[3] is ulong status ? unchecked((int)status) : null);
        }
    }

    internal static class Proto
    {
        internal static string Id(string id)
        {
            if (id.Length is < 1 or > 96 || !id.All(c => c is >= 'a' and <= 'z'
                or >= 'A' and <= 'Z' or >= '0' and <= '9' or '-' or '_' or '.'))
                throw new InvalidDataException("Invalid managed identifier.");
            if (id is "." or "..") throw new InvalidDataException("Invalid managed identifier.");
            return id;
        }

        internal sealed class Fields
        {
            private readonly Dictionary<int, List<object>> values = new();
            internal object? this[int tag] => values.TryGetValue(tag, out var items)
                ? items.Count == 1 ? items[0] : throw new InvalidDataException("Duplicate Protobuf field.")
                : null;
            internal ulong Number(int tag) => this[tag] is ulong number ? number
                : this[tag] == null ? 0UL : throw new InvalidDataException("Invalid integer field.");
            internal ReadOnlyMemory<byte> Bytes(int tag) => this[tag] is ReadOnlyMemory<byte> bytes ? bytes
                : throw new InvalidDataException("Missing Protobuf bytes.");
            internal IEnumerable<ReadOnlyMemory<byte>> Repeated(int tag) =>
                values.TryGetValue(tag, out var items) ? items.Cast<ReadOnlyMemory<byte>>() : Array.Empty<ReadOnlyMemory<byte>>();
            internal void Add(int tag, object value)
            {
                if (!values.TryGetValue(tag, out var items)) values[tag] = items = new();
                items.Add(value);
            }
        }

        internal static Fields Read(ReadOnlyMemory<byte> data)
        {
            if (data.Length > PlayerWire.Limit) throw new InvalidDataException("Protobuf message too large.");
            var fields = new Fields();
            int at = 0, count = 0;
            while (at < data.Length)
            {
                if (++count > 128) throw new InvalidDataException("Too many Protobuf fields.");
                ulong key = Varint(data.Span, ref at);
                int tag = checked((int)(key >> 3));
                if (tag is <= 0 or > 536870911) throw new InvalidDataException("Invalid Protobuf tag.");
                switch (key & 7)
                {
                    case 0:
                        fields.Add(tag, Varint(data.Span, ref at));
                        break;
                    case 2:
                        int size = checked((int)Varint(data.Span, ref at));
                        fields.Add(tag, data.Slice(at, size));
                        at += size;
                        break;
                    case 1:
                        at += 8;
                        break;
                    case 5:
                        at += 4;
                        break;
                    default:
                        throw new InvalidDataException("Unsupported Protobuf wire type.");
                }
                if (at > data.Length) throw new InvalidDataException("Truncated Protobuf message.");
            }
            return fields;
        }

        private static ulong Varint(ReadOnlySpan<byte> data, ref int at)
        {
            ulong value = 0;
            for (int shift = 0; shift < 64; shift += 7)
            {
                if (at == data.Length) break;
                byte next = data[at++];
                if (shift == 63 && next > 1) break;
                value |= ((ulong)(next & 0x7f)) << shift;
                if (next < 128) return value;
            }
            throw new InvalidDataException("Invalid Protobuf varint.");
        }

        internal static byte[] Build(Action<Writer> build)
        {
            var writer = new Writer();
            build(writer);
            return writer.Buffer.ToArray();
        }

        internal sealed class Writer
        {
            internal readonly MemoryStream Buffer = new();
            internal void Number(int tag, ulong value) { Varint((ulong)tag << 3); Varint(value); }
            internal void String(int tag, string value) => Bytes(tag, Encoding.UTF8.GetBytes(value));
            internal void Bytes(int tag, byte[] value)
            {
                Varint(((ulong)tag << 3) | 2);
                Varint((ulong)value.Length);
                Buffer.Write(value);
            }
            private void Varint(ulong value)
            {
                while (value >= 128)
                {
                    Buffer.WriteByte((byte)((value & 127) | 128));
                    value >>= 7;
                }
                Buffer.WriteByte((byte)value);
            }
        }
    }
}

