// The production host facade forwards traffic through NetChater. Silence game
// logs in the headless executable so no player metadata reaches test output.
namespace MelonLoader;

public static class MelonLogger
{
    public static void Msg(string _) { }
}
