using System;
using System.Collections.Generic;
using DrawGuessModule.Core;

// Headless scene surfaces only. Both drawing sessions use their real state machines.
namespace DrawGuessModule
{
    internal static class PaintingSystem
    {
        internal static SceneBoardPlacement GetSceneBoardPlacement() => new() { X = 1, Y = 2, Z = 3, Yaw = 31 };
        internal static void SetSceneBoardPlacement(SceneBoardPlacement placement) { }
        internal static void PlaceSceneBoard() { }
        internal static void RemoveSceneBoard() { }
        internal static void SetSceneBoardAutomaticPlacement(bool enabled) { }
        internal static void SetChannelBoard(string owner, SceneBoardPlacement placement, string title,
                                             List<DrawingOperation> operations, bool reset) { }
        internal static void ClearChannelBoards() { }
        internal static void RemoveChannelBoard(string owner) { }
        internal static void ApplyOperation(string tool, int x, int y, int x2, int y2, string color, int size, bool start) { }
        internal static void ResetCanvas() { }
        internal static void SetState(string room, string detail, bool draw) { }
        internal static void SetRoomState(string players, string drawer, string word) { }
        internal static void SetTopicState(string phase, bool drawer) { }
        internal static void SetMode(string mode) { }
        internal static void SetPlayerName(string name) { }
        internal static string DescribeSceneBoard() => "";
        internal static string SaveLocalPainting(string? name) => throw new NotSupportedException();
        internal static void Initialize(Action<string> command) { }
        internal static void Show() { }
        internal static void Hide() { }
        internal static void Tick() { }
        internal static void Dispose() { }
    }
}
