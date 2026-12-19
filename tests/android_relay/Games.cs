using System.Diagnostics;
using Chat.Client;
using ChineseChessModule.Core;
using DrawGuessModule.Core;
using OFAndroidRealm.ModEdition;

internal sealed partial class CrossPeer
{
    private async Task Games(CancellationToken token)
    {
        var shared = new MobileBoardConnection(client, channel, token);
        using (var chess = new MobileChessRoom(shared))
        {
            var clock = Stopwatch.StartNew();
            Task Wait(Func<bool> check, string stage) =>
                Until(() => chess.Tick(clock.Elapsed.TotalSeconds), check, stage, token);
            await Wait(() => chess.Tables.Count == 1, "Android table");
            chess.Select(chess.Tables.Single());
            if (chess.Current.Owner != remoteId || chess.Current.Yaw != 45 ||
                chess.Current.Name != other || chess.Guest || chess.CanMove) throw new InvalidDataException();
            chess.Join();
            await Wait(() => chess.Guest && chess.CanMove && chess.Current.Game.Board[45]?.Side == Side.Red,
                "Android red move");
            chess.Move(27, 36);
            await Wait(() => chess.Current.Game.Board[36]?.Side == Side.Black && !chess.Waiting,
                "Android black acknowledgement");
            chess.Resign();
            await Wait(() => chess.Tables.Count == 0 && chess.Current == null, "Android removal");
            if (!chess.HostTable(10, 20, 30, 32)) throw new InvalidDataException();
            await Wait(() => chess.Current.Black == remoteId && chess.CanMove, "Android guest");
            chess.Move(54, 45);
            await Wait(() => chess.Current.Game.Board[36]?.Side == Side.Black, "Android black move");
            await Wait(() => chess.Current.Game.Winner == Side.Red, "Android resignation");
            chess.Leave();
        }
        Barrier("CHESS");
        using var art = new PaintingSession(shared);
        Task Poll(Func<bool> check, string stage) => Until(art.Tick, check, stage, token);
        await Poll(() => art.Picture?.Count == 50, "Android canvas");
        if (art.CanDraw || art.Artist != other || art.Placement.Yaw != 31 ||
            !art.Picture.Select((op, i) => op.Y1 == 5 && op.X1 == i && op.X2 == i + 1 &&
                op.Color == "#FF0000").All(ok => ok)) throw new InvalidDataException();
        art.Place(new SceneBoardPlacement { X = 1, Y = 2, Z = 3, Yaw = 42 });
        for (int i = 0; i < 50; i++)
            art.Paint(new DrawingOperation { X1 = i, X2 = i + 1, Y1 = 18, Y2 = 18,
                NewStroke = i == 0, Color = "#00FF00" });
        // Continue pumping until the desktop has received both fragments.
        var sent = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        void Receipt(BoardChannelMessage frame)
        {
            if (frame.AuthenticatedId == remoteId && frame.Text == "canvas received") sent.TrySetResult(true);
        }
        client.BoardMessageReceived += Receipt;
        try { await Poll(() => sent.Task.IsCompleted, "Android return canvas"); }
        finally { client.BoardMessageReceived -= Receipt; }
        Barrier("CANVAS");
        art.Cycle(1);
        await Poll(() => art.AdvertisedRoom == "gallery" && !art.Mine, "Android binding");
        art.Enter(false, "");
        await Poll(() => art.View?.Players.Count == 2, "Android game join");
        if (art.IsHost || art.Room.HostId != remoteId) throw new InvalidDataException();
        Barrier("ROOM");
        await Poll(() => art.View?.Phase == "playing" && art.Picture?.Count == 1, "Android first drawing");
        if (art.View.Word != null || art.CanDraw || art.Picture[0] is not { X2: 99, Y2: 75, Color: "#0000FF" })
            throw new InvalidDataException();
        art.Submit("guess", "蓝莓");
        await Poll(() => art.View?.Phase == "choosing" && art.Drawer, "Android rotation");
        art.Submit("word", "水滴");
        await Poll(() => art.CanDraw && art.View.Word == "水滴", "Android private word");
        art.Paint(new DrawingOperation { X2 = 128, Y2 = 20, NewStroke = true, Color = "#00FF00" });
        await Poll(() => art.View?.Phase == "reveal" && art.View.Word == "水滴", "Android reveal");
        Barrier("GUESS");
        await Poll(() => art.Room == null, "Android game close");
        shared.NotifyClosing();
        if (art.Count != 0 || art.Picture != null || !shared.Ready) throw new InvalidDataException();
    }
}
