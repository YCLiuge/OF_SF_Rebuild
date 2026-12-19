using System.Globalization;
using System.Text.Json;
using Chat.Client;
using Chat.Protocol;
using OFAndroidRealm;
using OFAndroidRealm.ModEdition;

// No service credentials or role grants in command lines, logs, or exception messages.
string stage = "fixture";
try
{
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
    var token = timeout.Token;
    var fixture = CrossPeer.Input();
    var room = fixture.GetProperty("physical").GetUInt32();
    var channel = room.ToString(CultureInfo.InvariantCulture);
    string pin = fixture.GetProperty("pin").GetString();
    RealmRelayEndpoint Endpoint(string name)
    {
        var data = fixture.GetProperty(name);
        var port = data.GetProperty("port").GetUInt16();
        if (port == 0 || room == 0) throw new InvalidDataException();
        return new RealmRelayEndpoint(new RealmLaunch
        {
            Origin = $"https://localhost:{port}",
            CertificateSha256 = pin,
            Slot = data.GetProperty("slot").GetString(),
            ResumeTicket = data.GetProperty("resume").GetString(),
            ModMode = true
        }, data.GetProperty("module_id").GetString());
    }
    using var left = new ChatClient();
    if (fixture.TryGetProperty("cross", out var cross) && cross.GetBoolean())
    {
        var peer = new CrossPeer(left, room, fixture, desktop: false);
        stage = "Android cross connect";
        var endpoint = Endpoint("rust");
        using var stream = await endpoint.ConnectAsync(left, peer.Nick, channel, token);
        stage = "Android cross traffic";
        await peer.Exchange(token);
        stage = "Android remaining roster";
        await peer.CheckRemaining(token);
        CrossPeer.Signal("ALONE");
        stage = "Android native move";
        await peer.CheckMoved(token);
        CrossPeer.Signal("MOVED");
        stage = "Android cross rebind";
        var physical = CrossPeer.Input().GetProperty("physical").GetUInt32();
        using var rebound = new ChatClient();
        var away = new CrossPeer(rebound, physical, fixture, desktop: false);
        using var next = await endpoint.ConnectAsync(rebound, away.Nick,
            physical.ToString(CultureInfo.InvariantCulture), token);
        stage = "Android friend private";
        await away.Rebound(token);
        await next.CloseOutputAsync();
        Console.WriteLine("PASS Android cross");
        return 0;
    }
    using var right = new ChatClient();
    stage = "Rust ACCOUNT and WSS";
    using var a = await Endpoint("rust").ConnectAsync(left, fixture.GetProperty("names")[0].GetString(), channel, token);
    stage = "compatibility ACCOUNT and WSS";
    using var b = await Endpoint("compat").ConnectAsync(right, fixture.GetProperty("names")[1].GetString(), channel, token);
    stage = "room and ping";
    if (left.SessionId == right.SessionId || !left.IsConnected || !right.IsConnected)
        throw new InvalidDataException();
    await Task.WhenAll(left.PingAsync(token), right.PingAsync(token));
    stage = "large BOARD";
    var received = new TaskCompletionSource<BoardChannelMessage>(TaskCreationOptions.RunContinuationsAsynchronously);
    right.BoardMessageReceived += message => received.TrySetResult(message);
    string board = "画板" + new string('x', 18000) + "尾";
    await left.BroadcastBoardAsync(channel, board, token);
    var frame = await received.Task.WaitAsync(token);
    if (frame.Channel != channel || frame.AuthenticatedId != left.SessionId ||
        frame.Name != left.Nick || frame.Text != board) throw new InvalidDataException();
    stage = "emoji";
    var emoji = new TaskCompletionSource<EmojiMessage>(TaskCreationOptions.RunContinuationsAsynchronously);
    left.EmojiReceived += message => emoji.TrySetResult(message);
    string digest = new string('b', 64);
    await right.SendEmojiAsync(channel, digest, "[mod-emoji:v2:n:]", token);
    var post = await emoji.Task.WaitAsync(token);
    if (post.Channel != channel || post.From != right.Nick || post.Hash != digest)
        throw new InvalidDataException();
    stage = "cross-channel denial";
    try
    {
        await right.JoinAsync(room == 1 ? "2" : "1", token);
        throw new InvalidDataException();
    }
    catch (ChatException ex) when (ex.Code == "not_in_channel") { }
    stage = "close";
    await Task.WhenAll(a.CloseOutputAsync(), b.CloseOutputAsync());
    Console.WriteLine("PASS Android relay");
    return 0;
}
catch (Exception ex)
{
    string code = ex is RealmRelayEndpoint.BindingFailure failure
        ? failure.Status.ToString(CultureInfo.InvariantCulture) : ex.GetType().Name;
    Console.Error.WriteLine($"FAIL {CrossPeer.WaitingFor ?? stage} ({code})");
    return 1;
}
