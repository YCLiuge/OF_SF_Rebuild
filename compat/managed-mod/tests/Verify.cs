using Ofsf.ManagedMod;
using System;
using System.Buffers.Binary;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.IO.Pipes;
using System.Linq;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Net.WebSockets;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;

if (args[0] == "--tls-probe")
{
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(8));
    using var pinned = new WireConnection(PlayerTls.ReadPin(args[2]));
    await pinned.Open(new Uri(args[1]), timeout.Token);
    var result = await pinned.Request(id => PlayerWire.Bind(id, new byte[32]), timeout.Token);
    Check(result.Bound?.Length == 0);
    Console.WriteLine("binary bind over locally pinned WSS passed");
    return;
}

if (args[0] == "--launcher-role-probe")
{
    var role = LauncherRoleControl.FromEnvironment() ?? throw new Exception("Missing Launcher broker configuration.");
    var messages = new List<string>();
    string module = Environment.GetEnvironmentVariable("OFSF_MANAGED_MODULE")!;
    string endpoint = Environment.GetEnvironmentVariable("OFSF_MANAGED_WSS")!;
    string? pin = Environment.GetEnvironmentVariable("OFSF_MANAGED_WSS_CERT_SHA256");
    using var session = new PlayerSession(new Uri(endpoint), module, role, () => role.Generation, messages.Add, pin);
    await session.BindAsync();
    Check(messages.Any(line => line.StartsWith("已绑定角色。", StringComparison.Ordinal)));
    await session.SendAsync(PublicChatKind.Nearby, "隔离角色联动验收");
    Check(messages.Any(line => line.StartsWith("发言已提交", StringComparison.Ordinal)));
    await session.RevokeAsync();
    Check(messages.Contains("已撤销角色联动。"));
    Console.WriteLine("Launcher role broker to the bound realm WSS and revocation passed");
    return;
}

var root = args[0];
Directory.CreateDirectory(Path.Combine(root, "Mods"));
Directory.CreateDirectory(Path.Combine(root, "ManagedModules"));
var host = Path.Combine(root, "Mods", "mod.dll");
var logic = Path.Combine(root, "ManagedModules", "Logic.dll");
File.WriteAllBytes(host, new byte[] { 11, 22 });
File.WriteAllBytes(logic, new byte[] { 33, 44 });
var now = DateTimeOffset.UtcNow.ToUnixTimeSeconds();
var manifest = JsonSerializer.SerializeToUtf8Bytes(new
{
    schema = 1, realm = "realm-1", channel = "stable", sequence = 3, release_id = "fixture",
    host_abi = ManagedRelease.Abi, issued_at = now, expires_at = now + 900,
    objects = new[]
    {
        new { path = "Mods/mod.dll", type = "host", sha256 = Digest(File.ReadAllBytes(host)), size = 2, module_id = "", priority = 0 },
        new { path = "ManagedModules/Logic.dll", type = "module", sha256 = Digest(File.ReadAllBytes(logic)), size = 2, module_id = "logic_main", priority = 10 },
    },
});
File.WriteAllBytes(Path.Combine(root, "manifest.json"), manifest);
using var signer = ECDsa.Create(ECCurve.NamedCurves.nistP256);
var signed = signer.SignData(manifest, HashAlgorithmName.SHA256, DSASignatureFormat.IeeeP1363FixedFieldConcatenation);
var key = signer.ExportParameters(false).Q;
var trust = "04" + Hex(key.X!) + Hex(key.Y!);
var sigPath = Path.Combine(root, "manifest.sig");
File.WriteAllText(sigPath, Hex(signed));
Check(ManagedRelease.Read(root, "realm-1", "stable", Digest(manifest), trust, host).Modules.Single().Module == "logic_main");
Rejects(() => ManagedRelease.Read(root, "realm-2", "stable", Digest(manifest), trust, host));
Rejects(() => ManagedRelease.Read(root, "realm-1", "stable", new string('1', 64), trust, host));
File.WriteAllBytes(logic, new byte[] { 13, 24 });
Rejects(() => ManagedRelease.Read(root, "realm-1", "stable", Digest(manifest), trust, host));
File.WriteAllBytes(logic, new byte[] { 33, 44 });
signed[0] ^= 1;
File.WriteAllText(sigPath, Hex(signed));
Rejects(() => ManagedRelease.Read(root, "realm-1", "stable", Digest(manifest), trust, host));

var ticket = Enumerable.Repeat((byte)0x8e, 32).ToArray();
Check(Convert.ToHexString(PlayerRoleControlWire.TicketRequestBody("module")) == "0A066D6F64756C6512020104");
Check(Proto.Read(PlayerRoleControlWire.RevokeBody("module")).Bytes(1).Span.SequenceEqual("module"u8.ToArray()));
Check(PlayerRoleControlWire.ReadTicket(Proto.Build(p =>
    p.Bytes(1, Proto.Build(t => { t.Bytes(1, ticket); t.Number(2, 15000); })))).SequenceEqual(ticket));
PlayerRoleControlWire.ReadRevocation(Proto.Build(p => p.Bytes(1, Array.Empty<byte>())));
Rejects(() => PlayerRoleControlWire.ReadTicket(new byte[] { 10, 1, 3 }));
if (OperatingSystem.IsWindows())
    await ControlPipe(ticket);

using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(8));
using var serverCertificate = Cert("1.3.6.1.5.5.7.3.1", DateTimeOffset.UtcNow);
using var expired = Cert("1.3.6.1.5.5.7.3.1", DateTimeOffset.UtcNow.AddDays(-30));
using var forClientOnly = Cert("1.3.6.1.5.5.7.3.2", DateTimeOffset.UtcNow);
var tlsPin = PlayerTls.ReadPin(Digest(serverCertificate.RawData))!;
Check(PlayerTls.ReadPin(null) == null);
Rejects(() => PlayerTls.ReadPin("short"));
Check(!PlayerTls.AcceptPinned(serverCertificate, null, SslPolicyErrors.RemoteCertificateNameMismatch, tlsPin));
Check(!PlayerTls.AcceptPinned(serverCertificate, null, SslPolicyErrors.None, new byte[32]));
Check(!PlayerTls.AcceptPinned(expired, null, SslPolicyErrors.None, SHA256.HashData(expired.RawData)));
Check(!PlayerTls.AcceptPinned(forClientOnly, null, SslPolicyErrors.None, SHA256.HashData(forClientOnly.RawData)));
var listener = new TcpListener(IPAddress.Loopback, 0);
listener.Start();
int port = ((IPEndPoint)listener.LocalEndpoint).Port;
var fixture = Task.Run(async () =>
{
    using var peer = await listener.AcceptTcpClientAsync(deadline.Token);
    using var tcp = peer.GetStream();
    var bytes = new byte[8192];
    int offset = 0;
    while (offset < bytes.Length)
    {
        int count = await tcp.ReadAsync(bytes.AsMemory(offset, 1), deadline.Token);
        if (count == 0) throw new EndOfStreamException();
        offset += count;
        if (offset >= 4 && bytes.AsSpan(offset - 4, 4).SequenceEqual("\r\n\r\n"u8)) break;
    }
    var headers = Encoding.ASCII.GetString(bytes, 0, offset).Split("\r\n", StringSplitOptions.RemoveEmptyEntries);
    Check(headers[0] == "GET /mod/v1/session HTTP/1.1");
    Check(headers.Any(h => h.Equals("Sec-WebSocket-Protocol: " + PlayerWire.Subprotocol, StringComparison.OrdinalIgnoreCase)));
    Check(!headers.Any(h => h.StartsWith("Origin:", StringComparison.OrdinalIgnoreCase)));
    string key = headers.First(h => h.StartsWith("Sec-WebSocket-Key:", StringComparison.OrdinalIgnoreCase)).Split(':')[1].Trim();
    string accept = Convert.ToBase64String(SHA1.HashData(Encoding.ASCII.GetBytes(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")));
    await tcp.WriteAsync(Encoding.ASCII.GetBytes("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Protocol: " + PlayerWire.Subprotocol + "\r\nSec-WebSocket-Accept: " + accept + "\r\n\r\n"), deadline.Token);
    using var ws = WebSocket.CreateFromStream(tcp, true, PlayerWire.Subprotocol, TimeSpan.Zero);
    var frame = await ws.ReceiveAsync(new ArraySegment<byte>(bytes), deadline.Token);
    var bind = Proto.Read(bytes.AsMemory(0, frame.Count));
    Check(bind.Number(1) == 1 && Proto.Read(bind.Bytes(2)).Bytes(1).Span.SequenceEqual(ticket));
    var scope = Proto.Build(value => { value.Number(1, 2); value.Number(2, 70); value.Number(3, 44); });
    var bound = Proto.Build(value => { value.Number(1, 1); value.Bytes(2, Proto.Build(s => s.Bytes(1, scope))); });
    await Send(ws, Proto.Build(value => value.Bytes(1, bound)), deadline.Token);
    frame = await ws.ReceiveAsync(new ArraySegment<byte>(bytes), deadline.Token);
    var send = Proto.Read(bytes.AsMemory(0, frame.Count));
    Check(send.Number(1) == 2);
    var envelope = Proto.Read(send.Bytes(3));
    Check(Proto.Read(envelope.Bytes(1)).Number(3) == 44);
    Check(Encoding.UTF8.GetString(envelope.Bytes(3).Span) == "受管发言");
    var receipt = Proto.Build(value => { value.Bytes(1, envelope.Bytes(2).ToArray()); value.Number(2, 501); });
    await Send(ws, Proto.Build(value =>
        value.Bytes(1, Proto.Build(reply => { reply.Number(1, 2); reply.Bytes(3, receipt); }))), deadline.Token);
});
Rejects(() => new PlayerSession(new Uri($"ws://127.0.0.1:{port}/mod/v1/session"),
    "module", null!, () => 1, _ => { }));
using var client = new WireConnection();
await client.Open(new Uri($"ws://127.0.0.1:{port}/mod/v1/session"), deadline.Token);
var binding = await client.Request(id => PlayerWire.Bind(id, ticket), deadline.Token);
var allowed = binding.Bound!.Single();
Check(allowed.Kind == PublicChatKind.World && allowed.ChannelId == 70 && allowed.Generation == 44);
var token = PlayerWire.NewCommand();
Check(token.Length == 16 && token[6] >> 4 == 7 && token[8] >> 6 == 2);
var committed = await client.Request(id => PlayerWire.Send(id, allowed, token, "受管发言"), deadline.Token);
Check(committed.Receipt!.MessageId == 501 && committed.Receipt.CommandId.SequenceEqual(token));
await fixture;
listener.Stop();
Console.WriteLine("managed release, role control and binary player transport passed under .NET " + Environment.Version);

static void Check(bool success) { if (!success) throw new Exception("Managed adapter check failed."); }
static void Rejects(Action operation)
{
    try { operation(); }
    catch (Exception error) when (error is InvalidDataException or InvalidOperationException or ArgumentException) { return; }
    throw new Exception("An invalid managed adapter input was accepted.");
}
static string Hex(byte[] data) => Convert.ToHexString(data).ToLowerInvariant();
static string Digest(byte[] data) => Hex(SHA256.HashData(data));
static X509Certificate2 Cert(string purpose, DateTimeOffset starting)
{
    using var key = RSA.Create(2048);
    var request = new CertificateRequest("CN=localhost", key, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
    request.CertificateExtensions.Add(new X509BasicConstraintsExtension(false, false, 0, true));
    request.CertificateExtensions.Add(new X509KeyUsageExtension(X509KeyUsageFlags.DigitalSignature | X509KeyUsageFlags.KeyEncipherment, true));
    request.CertificateExtensions.Add(new X509EnhancedKeyUsageExtension(new OidCollection { new Oid(purpose) }, true));
    var names = new SubjectAlternativeNameBuilder();
    names.AddDnsName("localhost");
    names.AddIpAddress(IPAddress.Loopback);
    request.CertificateExtensions.Add(names.Build());
    return request.CreateSelfSigned(starting.AddHours(-1), starting.AddHours(1));
}
static Task Send(WebSocket ws, byte[] bytes, CancellationToken cancellation) =>
    ws.SendAsync(new ArraySegment<byte>(bytes), WebSocketMessageType.Binary, true, cancellation);

static async Task ControlPipe(byte[] expected)
{
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(8));
    using var process = Process.GetCurrentProcess();
    string name = "ofsf-mod-fixture-" + Guid.NewGuid().ToString("N");
    using var server = new NamedPipeServerStream(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte,
        PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);
    var pipe = new LauncherRoleControl(@"\\.\pipe\" + name, process.Id, process.StartTime.ToFileTimeUtc());
    var backend = Task.Run(async () =>
    {
        for (byte action = 1; action <= 2; action++)
        {
            await server.WaitForConnectionAsync(timeout.Token);
            var request = new byte[6];
            int used = 0;
            while (used < request.Length)
            {
                int count = await server.ReadAsync(request.AsMemory(used), timeout.Token);
                Check(count > 0);
                used += count;
            }
            Check(request.SequenceEqual(new byte[] { 0, 0, 0, 2, 1, action }));
            int size = action == 1 ? 42 : 10;
            var response = new byte[4 + size];
            BinaryPrimitives.WriteUInt32BigEndian(response, (uint)size);
            response[4] = 1;
            if (action == 1)
            {
                BinaryPrimitives.WriteInt64BigEndian(response.AsSpan(6), 71);
                expected.CopyTo(response.AsSpan(14));
            }
            await server.WriteAsync(response, timeout.Token);
            await server.FlushAsync(timeout.Token);
            server.Disconnect();
        }
    });
    Check((await pipe.RequestTicketAsync("module", timeout.Token)).SequenceEqual(expected));
    Check(pipe.Generation == 71);
    await pipe.RevokeAsync("module", timeout.Token);
    Check(pipe.Generation == 0);
    await backend;
}

