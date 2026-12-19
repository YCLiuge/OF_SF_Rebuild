using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using ChineseChessModule;
using ChineseChessModule.Core;
using DrawGuessModule;
using DrawGuessModule.Core;

internal sealed partial class CrossPeer
{
    private async Task Games(CancellationToken token)
    {
        using (var chess = new ChessRuntime())
        {
            Task Wait(Func<bool> check, string stage) => Until(chess.Update, check, stage, token);
            chess.Start();
            chess.Place();
            await Wait(() => chess.Current?.Black == remoteId, "PC chess join");
            chess.Click(54); chess.Click(45);
            await Wait(() => chess.Current?.Game.Board[36]?.Side == Side.Black, "PC black move");
            await Wait(() => chess.Current?.Game.Winner == Side.Red, "PC resignation");
            chess.Leave();
            await Wait(() => chess.Tables.ContainsKey(remoteId), "PC mobile table");
            chess.OpenTable(remoteId);
            await Wait(() => chess.Current?.Black == client.SessionId &&
                chess.Current.Game.Board[45]?.Side == Side.Red, "PC red move");
            if (chess.Current?.Yaw != 32 || chess.Current.Name != other) throw new InvalidDataException();
            chess.Click(27); chess.Click(36);
            await Wait(() => chess.Current?.Game.Board[36]?.Side == Side.Black, "PC black acknowledgement");
            chess.Resign();
            await Wait(() => chess.Tables.Count == 0 && chess.Current == null, "PC removal");
        }
        Barrier("CHESS");
        using var art = new MainLogic();
        Task Poll(Func<bool> check, string stage) => Until(art.Update, check, stage, token);
        art.Start();
        art.Update();
        art.Command("dg board");
        for (int i = 0; i < 50; ++i) art.Command($"dg draw line {i} 5 {i+1} 5 FF0000 4 1");
        await Poll(() => art.ObservedCanvas(remoteId, other), "PC canvas");
        await client.BroadcastBoardAsync(channel, "canvas received", token);
        Barrier("CANVAS");
        art.Command("dg mode guess");
        art.Command("dg host gallery");
        await Poll(() => art.View?.Players.Count == 2, "PC game join");
        Barrier("ROOM");
        art.Command("dg start");
        art.Command("dg word 蓝莓");
        if (art.View?.Word != "蓝莓" || art.View.DrawerId != client.SessionId) throw new InvalidDataException();
        art.Command("dg draw line 1 2 99 75 0000FF 4 2");
        await Poll(() => art.View?.Phase == "reveal" && art.View.Word == "蓝莓", "PC reveal");
        art.Command("dg next");
        await Poll(() => art.View?.Phase == "playing" && art.View.DrawerId == remoteId &&
            art.ReceivedLine, "PC guest drawing");
        if (art.View?.Word != null) throw new InvalidDataException();
        art.Command("dg guess 水滴");
        await Poll(() => art.View?.Phase == "reveal" && art.View.Word == "水滴", "PC second reveal");
        Barrier("GUESS");
        art.Command("dg close");
        await Poll(() => art.Closed, "PC game close");
    }
}

namespace DrawGuessModule
{
    // Read the author's state after actual BOARD and GAME delivery.
    internal sealed partial class MainLogic
    {
        internal GameSnapshot? View => _view;
        internal bool Closed => _room == null && !_busy;
        internal bool ReceivedLine => _game?.Operations.SingleOrDefault() is { X2: 128, Color: "#00FF00" };
        internal bool ObservedCanvas(string owner, string name) =>
            _boards.TryGetValue(owner, out var board) && board.Name == name &&
            board.Placement.Yaw == 42 && board.Operations.Count == 50 &&
            board.Operations.Select((op, i) => op.Y1 == 18 && op.X1 == i && op.X2 == i + 1 &&
                op.Color == "#00FF00").All(ok => ok);
    }
}

namespace Ofsf.ManagedMod
{
    internal static class ManagedHost
    {
        internal static RelayLink Link = null!;
        internal static bool Requested => true;
        internal static Task<Stream> OpenRelayAsync(string channel, string nick, CancellationToken token) =>
            Link.OpenAsync(channel, token);
    }
}

namespace Il2CppInutan
{
    internal sealed class IHomeSystem
    {
        internal static readonly IHomeSystem sys = new();
        internal uint _channelId_k__BackingField;
    }
}

namespace UnityEngine
{
    internal sealed class GameObject
    {
        internal GameObject(string name) { }
        internal GameObject transform => this;
        internal void SetParent(GameObject parent) { }
    }
}

namespace mod.st
{
    internal sealed class NetPlayer
    {
        internal static readonly NetPlayer Instance = new();
        internal static UnityEngine.GameObject? root => null;
        internal readonly Dictionary<string, UnityEngine.GameObject> players = new();
        internal readonly Dictionary<string, List<UnityEngine.GameObject>> FollowplayersList = new();
        internal void reset() { players.Clear(); FollowplayersList.Clear(); }
    }
}

namespace mod
{
    internal readonly record struct Point(float x, float y, float z)
    {
        public static Point operator +(Point a, Point b) => new(a.x + b.x, a.y + b.y, a.z + b.z);
        public static Point operator *(Point a, float n) => new(a.x * n, a.y * n, a.z * n);
    }
    internal sealed class TipMsgCore
    {
        internal static readonly TipMsgCore i = new();
        internal static Action<string, string>? Tip_actions;
        internal string mainplayername => st.NetChater.Instance.Nick!;
        internal TipMsgCore mainplayer => this;
        internal TipMsgCore transform => this;
        internal Point position => new(10, 20, 30);
        internal Point forward => new(0, 0, 1);
        internal Point eulerAngles => new(0, 45, 0);
    }
}
