using System.Text.Json.Nodes;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Core;

/// <summary>
/// The <c>args</c> of every command the screens call with arguments, keys as <c>contract/README.md</c> names them. The
/// screens build their arguments only here, so the contract test (each <c>contract/samples/&lt;command&gt;*.json</c>
/// rebuilt from its values) catches a renamed key. A command without arguments is called with none (<c>{}</c>).
/// </summary>
public static class CommandArgs
{
    private static Dictionary<string, object?> Operation(long sessionId, long revision) =>
        new() { ["expectedSessionId"] = sessionId, ["expectedRevision"] = revision };

    private static Dictionary<string, object?> One(string key, object? value) => new() { [key] = value };

    // ---- the wizard and the settings ------------------------------------------------------------------------------

    public static Dictionary<string, object?> ChooseModel(string id) => One("id", id);
    public static Dictionary<string, object?> ChooseFile(string path) => One("path", path);
    public static Dictionary<string, object?> SetScreenContext(bool on) => One("on", on);
    public static Dictionary<string, object?> SetClipboardContext(bool on) => One("on", on);
    public static Dictionary<string, object?> SetLaunchAtLogin(bool enabled) => One("enabled", enabled);

    /// <summary>«Use this copy» on the card of another copy's launch entry: the main process points the entry at this
    /// copy; only this explicit press sends <c>replace_other</c>.</summary>
    public static Dictionary<string, object?> ReplaceLaunchAtLogin() => new() { ["enabled"] = true, ["replace_other"] = true };
    public static Dictionary<string, object?> AppIcon(string exe) => One("exe", exe);
    public static Dictionary<string, object?> UpdateSettings(JsonObject patch) => One("patch", patch);
    public static Dictionary<string, object?> AddAppRule(string input) => One("input", input);
    public static Dictionary<string, object?> PickAppRule(string path) => One("path", path);
    public static Dictionary<string, object?> RemoveAppRule(JsonNode? key) => One("key", key);
    public static Dictionary<string, object?> GetStatistics(int days) => One("days", days);

    public static Dictionary<string, object?> ChooseCloudRewrite(string provider, string address, string model, string keyFile) =>
        CloudRewrite.Args(provider, address, model, keyFile);

    /// <summary>The texts of one scope; all of them without <paramref name="scope"/>.</summary>
    public static Dictionary<string, object?> DeleteSaved(string? scope) => scope is null ? new() : One("scope", scope);

    // ---- the Rewrite window ---------------------------------------------------------------------------------------

    public static Dictionary<string, object?> RewriteReady(long hwnd) => One("hwnd", hwnd);

    public static Dictionary<string, object?> RewriteResize(double height, long seq) => new() { ["height"] = height, ["seq"] = seq };

    public static Dictionary<string, object?> RewriteAction(long sessionId, long revision, RewriteAction action)
    {
        var d = Operation(sessionId, revision);
        d["action"] = action.ToArg();
        return d;
    }

    public static Dictionary<string, object?> RewriteEdit(long sessionId, long revision, string instruction)
    {
        var d = Operation(sessionId, revision);
        d["instruction"] = instruction;
        return d;
    }

    public static Dictionary<string, object?> RewriteReturnFocus(long sessionId, long revision, bool toSource)
    {
        var d = Operation(sessionId, revision);
        d["toSource"] = toSource;
        return d;
    }

    /// <summary>Reads the word's state; with <paramref name="language"/> in that language, with <paramref name="included"/>
    /// saves or removes it.</summary>
    public static Dictionary<string, object?> RewriteSpellingWord(long sessionId, long revision, string? language = null, bool? included = null)
    {
        var d = Operation(sessionId, revision);
        if (language is not null)
            d["language"] = language;
        if (included is not null)
            d["included"] = included;
        return d;
    }

    /// <summary><c>rewrite_accept</c>, <c>rewrite_cancel</c>, <c>rewrite_copy</c>, <c>rewrite_take_focus</c>.</summary>
    public static Dictionary<string, object?> RewriteOperation(long sessionId, long revision) => Operation(sessionId, revision);
}
