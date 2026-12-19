using System;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading;
using System.Threading.Channels;
using System.Threading.Tasks;
using Chat.Protocol;
using Chat.Client;

// The identical assertions run in two processes with their own target framework,
// build symbols, Chat.Client implementation and authenticated WSS stream.
internal sealed partial class CrossPeer
{
    internal string Nick { get; }
    internal static string? WaitingFor { get; private set; }
    private const string Nearby = "[mod-emoji:v2:n:]";
    private const string World = "[mod-emoji:v2:w:]";
    private readonly string other;
    private readonly string channel;
    private readonly string wrong;
    private readonly ChatClient client;
    private readonly bool desktop;
    private readonly Channel<ScreenSnapshot> screens = Channel.CreateBounded<ScreenSnapshot>(32);
    private long? screenVersion;
    private string remoteId = "";
    private readonly TaskCompletionSource<BoardChannelMessage> board = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource<EmojiMessage> nearby = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource<EmojiMessage> world = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource<string> direct = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource<bool> closed = new(TaskCreationOptions.RunContinuationsAsynchronously);

    internal CrossPeer(ChatClient client, uint physical, JsonElement fixture, bool desktop)
    {
        this.client = client;
        this.desktop = desktop;
        var names = fixture.GetProperty("names");
        Nick = names[desktop ? 1 : 0].GetString()!;
        other = names[desktop ? 0 : 1].GetString()!;
        channel = physical.ToString(CultureInfo.InvariantCulture);
        wrong = physical == 1 ? "2" : "1";
        client.BoardMessageReceived += m => { if (m.Name == other) board.TrySetResult(m); };
        client.ScreenChanged += state => screens.Writer.TryWrite(state);
        client.EmojiReceived += m =>
        {
            if (m.From == other) (m.Name == World ? world : nearby).TrySetResult(m);
        };
#if LOGIC_NETWORK_TRANSPORT
        client.JsonNotification += ReceivePrivate;
#else
        client.RawNotification += ReceivePrivate;
#endif
        client.Disconnected += _ => closed.TrySetResult(true);
    }

    private void ReceivePrivate(string cmd, string json)
    {
        if (cmd == "EMOJIPRIVATEMSG") direct.TrySetResult(json);
    }

    private Task SendPrivate(CancellationToken token)
    {
        string payload = JsonSerializer.Serialize(new { to = other, hash = Digest(Nick) });
#if LOGIC_NETWORK_TRANSPORT
        return client.RequestJsonAsync("EMOJIPRIVATE", payload, token);
#else
        return client.RequestRawAsync("EMOJIPRIVATE", payload, token);
#endif
    }

    private static string Picture(string name, string session) =>
        name + "画板" + session + new string('x', 18000) + "尾";
    private static string Digest(string name) =>
        Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(name))).ToLowerInvariant();

    internal static JsonElement Input() =>
        JsonSerializer.Deserialize<JsonElement>(Console.ReadLine() ?? throw new EndOfStreamException());

    internal static void Signal(string stage)
    {
        Console.WriteLine(stage);
        Console.Out.Flush();
    }

    private static async Task Denied(Func<Task> call, string code)
    {
        try { await call(); }
        catch (ChatException ex) when (ex.Code == code) { return; }
        throw new InvalidDataException();
    }

    private async Task WaitRoster(bool together, CancellationToken token)
    {
        while (true)
        {
            var room = (await client.ListAsync(token)).Single();
            if (room.Name != channel || !room.Members.Contains(client.Nick)) throw new InvalidDataException();
            if (room.Members.Contains(other) == together && room.Members.Count == (together ? 2 : 1)) return;
            await Task.Delay(350, token);
        }
    }

    internal async Task Exchange(CancellationToken token)
    {
        if (client.Nick != Nick || client.SessionId.Length == 0 ||
            client.Channels.Single() != channel) throw new InvalidDataException();
        await client.PingAsync(token);
        await Denied(() => client.JoinAsync(wrong, token), "not_in_channel");
        await Denied(() => client.BroadcastBoardAsync(wrong, "outside", token), "not_in_channel");
        await Denied(() => client.RequestScreenSnapshotAsync(wrong, token), "not_in_channel");
        if (desktop)
        {
            // The Android process does not exist yet. It must be able to join
            // an already-playing room without receiving its earlier events.
            await StartScreen(pcHost: true, token);
            Signal("PLAYING");
        }
        await WaitRoster(true, token);
        await client.BroadcastBoardAsync(channel, Picture(Nick, client.SessionId), token);
        var frame = await board.Task.WaitAsync(token);
        if (frame.Channel != channel || string.IsNullOrEmpty(frame.AuthenticatedId) ||
            frame.AuthenticatedId == client.SessionId || frame.Text != Picture(other, frame.AuthenticatedId))
            throw new InvalidDataException();
        remoteId = frame.AuthenticatedId;
        // Both v2 markers still travel only inside the physical room.
        foreach (var (marker, signal) in new[] { (Nearby, nearby), (World, world) })
        {
            await client.SendEmojiAsync(channel, Digest(Nick), marker, token);
            var post = await signal.Task.WaitAsync(token);
            if (post.Channel != channel || post.Name != marker || post.Hash != Digest(other))
                throw new InvalidDataException();
        }
        await SendAndReceive(token);
        await FinishScreen(pcHost: true, token);
        await StartScreen(pcHost: false, token);
        await FinishScreen(pcHost: false, token);
        await Games(token);
        // Reopening watch after playing board games requests a fresh snapshot.
        // Both peers must see the previous removal before the PC creates again.
        WaitingFor = "post game snapshot";
        var empty = await client.RequestScreenSnapshotAsync(channel, token);
        CheckScreen(empty, false, null, false);
        if (empty.Version != screenVersion) throw new InvalidDataException();
        Barrier("CLOSED");
        WaitingFor = null;
        // This screen is intentionally left active during the native PC move.
        await StartScreen(pcHost: true, token);
        Signal("READY");
    }

    private static ScreenPlacement Placement(bool pcHost) =>
        new(pcHost ? 1.5 : -4.75, 2.25, -3, pcHost ? 92.5 : -45, 4);

    private static string Video(bool pcHost) => pcHost ? "BV1ab23cd45E" : "BV9zy87xw65V";
    private static int Page(bool pcHost) => pcHost ? 2 : 7;

    private void CheckScreen(ScreenSnapshot state, bool pcHost, string? video, bool playing)
    {
        if (state.Channel != channel || state.ServerTimeMs <= 0 || state.Version < 0 ||
            state.IsPlaying != playing || state.LiveRoomId != 0 || state.Bvid != (video ?? "") ||
            state.Page != (string.IsNullOrEmpty(video) ? 1 : Page(pcHost)))
            throw new InvalidDataException();
        if (video == null)
        {
            if (state.Exists || state.Placement != null || state.OwnerId.Length != 0 ||
                state.OwnerName.Length != 0 || state.PositionMs != 0) throw new InvalidDataException();
            return;
        }
        bool host = desktop == pcHost;
        var p = Placement(pcHost);
        if (!state.Exists || state.OwnerId != (host ? client.SessionId : remoteId) ||
            state.OwnerName != (host ? Nick : other) || state.Placement is not { } actual ||
            (actual.X, actual.Y, actual.Z, actual.Yaw, actual.Width) != (p.X, p.Y, p.Z, p.Yaw, p.Width))
            throw new InvalidDataException();
    }

    // Both peers consume the real SCREENMSG stream, including the owner's echo.
    // A successful request alone is insufficient evidence of a broadcast.
    private async Task<long> Change(bool pcHost, Func<Task<ScreenSnapshot>>? action, string? video,
                                   bool playing, CancellationToken token, string phase)
    {
        WaitingFor = phase + " reply";
        var reply = desktop == pcHost && action != null ? await action() : null;
        WaitingFor = phase + " notification";
        var state = await screens.Reader.ReadAsync(token);
        CheckScreen(state, pcHost, video, playing);
        if (screenVersion.HasValue && state.Version != screenVersion + 1) throw new InvalidDataException();
        if (reply != null)
        {
            CheckScreen(reply, pcHost, video, playing);
            if ((reply.Version, reply.ServerTimeMs, reply.PositionMs) !=
                (state.Version, state.ServerTimeMs, state.PositionMs)) throw new InvalidDataException();
        }
        screenVersion = state.Version;
        WaitingFor = null;
        return state.PositionMs;
    }

    private async Task StartScreen(bool pcHost, CancellationToken token)
    {
        string video = Video(pcHost);
        if (await Change(pcHost, () => client.CreateScreenAsync(channel, Placement(pcHost), token), "", false, token, "create") != 0 ||
            await Change(pcHost, () => client.SetScreenVideoAsync(channel, video, Page(pcHost), token), video, false, token, "setVideo") != 0 ||
            await Change(pcHost, () => client.PlayScreenAsync(channel, token), video, true, token, "play") < 0)
            throw new InvalidDataException();
    }

    private async Task FinishScreen(bool pcHost, CancellationToken token)
    {
        string video = Video(pcHost);
        if (desktop != pcHost)
        {
            await Task.Delay(50, token);
            var snapshot = await client.RequestScreenSnapshotAsync(channel, token);
            CheckScreen(snapshot, pcHost, video, true);
            if (snapshot.PositionMs <= 0 || screenVersion.HasValue && snapshot.Version != screenVersion)
                throw new InvalidDataException();
            screenVersion = snapshot.Version;
            await Denied(() => client.PauseScreenAsync(channel, token), "not_screen_owner");
        }
        // Keep the host playing until the viewer has checked the late snapshot
        // and the server's authorization decision. No timing assumption here.
        Barrier(pcHost ? "PCSCREEN" : "MOBILESCREEN");
        long seek = pcHost ? 5125 : 24001;
        if (await Change(pcHost, () => client.PauseScreenAsync(channel, token), video, false, token, "pause") <= 0 ||
            await Change(pcHost, () => client.SeekScreenAsync(channel, seek, token), video, false, token, "seek") != seek ||
            await Change(pcHost, () => client.PlayScreenAsync(channel, token), video, true, token, "resume") < seek)
            throw new InvalidDataException();
        await Change(pcHost, () => client.RemoveScreenAsync(channel, token), null, false, token, "remove");
    }

    private async Task SendAndReceive(CancellationToken token)
    {
        await SendPrivate(token);
        using var delivery = JsonDocument.Parse(await direct.Task.WaitAsync(token));
        var message = delivery.RootElement;
        if (message.GetProperty("from").GetString() != other || message.GetProperty("to").GetString() != client.Nick ||
            message.GetProperty("hash").GetString() != Digest(other))
            throw new InvalidDataException();
    }

    internal async Task Rebound(CancellationToken token)
    {
        if (client.Nick != Nick || client.SessionId.Length == 0 || client.Channels.Single() != channel)
            throw new InvalidDataException();
        await WaitRoster(false, token);
        CheckScreen(await client.RequestScreenSnapshotAsync(channel, token), false, null, false);
        Signal("BOUND");
        // Both transports must already be subscribed before either sends.
        if (Input().GetString() != "GO") throw new InvalidDataException();
        await client.BroadcastBoardAsync(channel, "local-only", token);
        await client.SendEmojiAsync(channel, Digest(Nick), World, token);
        await SendAndReceive(token);
        await client.PingAsync(token);
        if (board.Task.IsCompleted || nearby.Task.IsCompleted || world.Task.IsCompleted)
            throw new InvalidDataException();
    }

    internal async Task CheckMoved(CancellationToken token)
    {
        await closed.Task.WaitAsync(token);
        if (client.IsConnected) throw new InvalidDataException();
    }

    internal async Task CheckRemaining(CancellationToken token)
    {
        await WaitRoster(false, token);
        await Change(true, null, null, false, token, "channel move");
        var cleared = await client.RequestScreenSnapshotAsync(channel, token);
        CheckScreen(cleared, true, null, false);
        if (cleared.Version != screenVersion) throw new InvalidDataException();
        await Denied(() => SendPrivate(token), "target_offline");
        await client.PingAsync(token);
    }

    private static void Barrier(string label)
    {
        Signal(label);
        if (Input().GetString() != "CONTINUE") throw new InvalidDataException();
    }

    private static async Task Until(Action tick, Func<bool> ready, string stage, CancellationToken token)
    {
        WaitingFor = stage;
        var start = System.Diagnostics.Stopwatch.StartNew();
        do
        {
            tick();
            if (ready()) { WaitingFor = null; return; }
            await Task.Delay(10, token);
        } while (start.Elapsed.TotalSeconds < 5);
        throw new TimeoutException(stage);
    }
}
