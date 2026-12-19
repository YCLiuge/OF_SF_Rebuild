using System;
using System.IO;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using Ofsf.ManagedMod;
using mod.st;

string stage = "PC fixture";
try
{
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
    var token = timeout.Token;
    var data = CrossPeer.Input();
    var port = data.GetProperty("port").GetUInt16();
    var physical = data.GetProperty("physical").GetUInt32();
    if (port == 0 || physical == 0) throw new InvalidDataException();
    string module = data.GetProperty("module").GetString()!;
    RelayLink Link(JsonElement grant)
    {
        var broker = new OneUseGrant(module, Convert.FromHexString(grant.GetProperty("ticket").GetString()!));
        long epoch = grant.GetProperty("epoch").GetInt64();
        return new RelayLink(new Uri($"wss://localhost:{port}/mod/v1/session"), module,
            data.GetProperty("pin").GetString(), broker, () => epoch);
    }
    using var host = NetChater.Instance;
    using var runtime = new Logic.Network.BusinessNetworkRuntime(host);
    host.AttachBackend(runtime);
    async Task<CrossPeer> Connect(JsonElement grant)
    {
        var room = grant.GetProperty("physical").GetUInt32();
        var nick = data.GetProperty("names")[1].GetString()!;
        Il2CppInutan.IHomeSystem.sys._channelId_k__BackingField = room;
        ManagedHost.Link = Link(grant);
        host.Tick();
        await host.ConnectAsync("localhost", port, nick, token);
        while (!host.ChannelReady)
        {
            host.Tick();
            await Task.Delay(5, token);
        }
        return new CrossPeer(host.Client!, room, data, desktop: true);
    }
    async Task Pump(Task operation)
    {
        while (!operation.IsCompleted)
        {
            host.Tick();
            await Task.Delay(5, token);
        }
        await operation;
    }
    stage = "PC cross connect";
    var peer = await Connect(data);
    stage = "PC cross traffic";
    await Pump(peer.Exchange(token));
    stage = "PC native move";
    await Pump(peer.CheckMoved(token));
    ManagedHost.Link.Stop();
    CrossPeer.Signal("MOVED");
    stage = "PC cross rebind";
    var fresh = CrossPeer.Input();
    var away = await Connect(fresh);
    stage = "PC friend private";
    await Pump(away.Rebound(token));
    ManagedHost.Link.Stop();
    Console.WriteLine("PASS PC cross");
    return 0;
}
catch (Exception ex)
{
    Console.Error.WriteLine($"FAIL {CrossPeer.WaitingFor ?? stage} ({ex.GetType().Name})");
    return 1;
}

// The local fixture plays the Launcher's ACCOUNT role. Hand the grant to the
// real PC link once via stdin without a filesystem, command line or pipe secret.
internal sealed class OneUseGrant(string module, byte[] ticket) : IPlayerRoleControl
{
    private byte[]? available = ticket;
    public Task<byte[]> RequestTicketAsync(string requested, CancellationToken token)
    {
        token.ThrowIfCancellationRequested();
        if (requested != module) throw new InvalidDataException();
        return Task.FromResult(Interlocked.Exchange(ref available, null) ?? throw new InvalidDataException());
    }

    public Task RevokeAsync(string requested, CancellationToken token) => throw new NotSupportedException();
}
