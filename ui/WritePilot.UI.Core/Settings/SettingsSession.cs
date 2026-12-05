using System.Text.Json;
using System.Text.Json.Nodes;

namespace WritePilot.UI.Core.Settings;

/// <summary>
/// The settings as the main process saved them (<c>get_settings</c>: <c>{settings, rules, rewrite, system_language}</c>)
/// and the one way to change them, ported from app/ui/src/settings/mutations.ts and SettingsWindow.tsx: every change is
/// projected on <see cref="View"/> at once (the control keeps its new value while the call runs) and saved in order;
/// each saved change is built from the preceding answer of the main process, never from a projection that holds an
/// unconfirmed or failed change. What the main process answers is what <see cref="View"/> shows. Used on one thread
/// (the window's); the caller is the pipe client.
/// </summary>
public sealed class SettingsSession
{
    public delegate Task<JsonElement> Caller(string cmd, object? args);

    private sealed record Pending(Func<JsonObject, JsonObject> Project, Func<JsonObject, Task<JsonObject?>> Run, TaskCompletionSource<bool> Done);

    private readonly Caller _call;
    private readonly List<Pending> _pending = [];
    private JsonObject _confirmed;
    private bool _running;

    public SettingsSession(Caller call, JsonObject initial)
    {
        _call = call;
        _confirmed = initial;
        View = initial;
    }

    public static async Task<SettingsSession> LoadAsync(Caller call) =>
        new(call, ToObject(await call("get_settings", null).ConfigureAwait(true)) ?? throw new InvalidDataException("get_settings: not an object"));

    /// <summary>The saved settings with the changes still on their way projected on them.</summary>
    public JsonObject View { get; private set; }

    public JsonObject Settings => (JsonObject)View["settings"]!;
    public JsonObject Suggest => (JsonObject)Settings["suggest"]!;

    /// <summary>A new <see cref="View"/> (after a projection or an answer).</summary>
    public event Action<JsonObject>? Changed;

    /// <summary>A change or a command failed: the text of the main process's error, for the window to show.</summary>
    public event Action<string>? Failed;

    /// <summary>A top-level setting (<c>language</c>, <c>screen_context</c>…): <c>update_settings { patch: { key: value } }</c>.</summary>
    public Task<bool> Save(string key, JsonNode? value) => Enqueue(
        v => Edit(v, s => s[key] = value?.DeepClone()),
        _ => Update(new JsonObject { [key] = value?.DeepClone() }));

    /// <summary>The suggestion settings: <paramref name="edit"/> changes a copy of <c>settings.suggest</c>, the whole
    /// object goes as <c>update_settings { patch: { suggest } }</c>, edited from the latest saved form.</summary>
    public Task<bool> SaveSuggest(Action<JsonObject> edit) => Enqueue(
        v => Edit(v, s => edit((JsonObject)s["suggest"]!)),
        confirmed =>
        {
            var suggest = (JsonObject)confirmed["settings"]!["suggest"]!.DeepClone();
            edit(suggest);
            return Update(new JsonObject { ["suggest"] = suggest });
        });

    /// <summary>A command that answers with the saved settings (<c>add_app_rule</c>…) or null (nothing changed).</summary>
    public Task<bool> Command(string cmd, object? args = null) =>
        Enqueue(v => v, async _ => ToObject(await _call(cmd, args).ConfigureAwait(true)));

    /// <summary>A command that answers with something else (<c>choose_model</c>): the settings are read again after it.</summary>
    public Task<bool> CallThenReload(string cmd, object? args = null) => Enqueue(v => v, async _ =>
    {
        await _call(cmd, args).ConfigureAwait(true);
        return ToObject(await _call("get_settings", null).ConfigureAwait(true));
    });

    /// <summary>Reads the settings again, in order after the changes on their way.</summary>
    public Task<bool> Reload() => Enqueue(v => v, async _ => ToObject(await _call("get_settings", null).ConfigureAwait(true)));

    /// <summary>A command whose answer the section uses itself (saved texts, a status); null when it failed (shown).</summary>
    public async Task<JsonElement?> Ask(string cmd, object? args = null)
    {
        try
        {
            return await _call(cmd, args).ConfigureAwait(true);
        }
        catch (Exception e)
        {
            Failed?.Invoke(e.Message);
            return null;
        }
    }

    private Task<JsonObject?> Update(JsonObject patch) => Run(_call("update_settings", CommandArgs.UpdateSettings(patch)));

    private static async Task<JsonObject?> Run(Task<JsonElement> call) => ToObject(await call.ConfigureAwait(true));

    private Task<bool> Enqueue(Func<JsonObject, JsonObject> project, Func<JsonObject, Task<JsonObject?>> run)
    {
        var item = new Pending(project, run, new TaskCompletionSource<bool>());
        _pending.Add(item);
        Publish();
        _ = Drain();
        return item.Done.Task;
    }

    private void Publish()
    {
        View = _pending.Aggregate(_confirmed, (view, p) => p.Project(view));
        Changed?.Invoke(View);
    }

    private async Task Drain()
    {
        if (_running)
            return;
        _running = true;
        while (_pending.Count > 0)
        {
            var item = _pending[0];
            var saved = false;
            try
            {
                if (await item.Run(_confirmed).ConfigureAwait(true) is { } next)
                    _confirmed = next;
                saved = true;
            }
            catch (Exception e)
            {
                Failed?.Invoke(e.Message);
            }
            _pending.RemoveAt(0);
            Publish();
            item.Done.SetResult(saved);
        }
        _running = false;
    }

    private static JsonObject Edit(JsonObject view, Action<JsonObject> editSettings)
    {
        var copy = (JsonObject)view.DeepClone();
        editSettings((JsonObject)copy["settings"]!);
        return copy;
    }

    /// <summary>An answer as a JSON object; null for <c>null</c> or a value of another kind.</summary>
    public static JsonObject? ToObject(JsonElement e) =>
        e.ValueKind == JsonValueKind.Object ? JsonNode.Parse(e.GetRawText()) as JsonObject : null;
}

/// <summary>Reading values of the JSON the main process sends, with the defaults the former web window used.</summary>
public static class J
{
    public static bool Bool(JsonNode? n, bool fallback = false) =>
        n is JsonValue v && v.TryGetValue<bool>(out var b) ? b : fallback;

    public static bool? NBool(JsonNode? n) => n is JsonValue v && v.TryGetValue<bool>(out var b) ? b : null;

    public static string? Str(JsonNode? n) => n is JsonValue v && v.TryGetValue<string>(out var s) ? s : null;

    /// <summary>A number from the answer or from a projected change (an int-backed node, where only TryGetValue&lt;int&gt;
    /// or &lt;long&gt; succeed).</summary>
    public static double? Num(JsonNode? n) =>
        n is not JsonValue v ? null
        : v.TryGetValue<double>(out var d) ? d
        : v.TryGetValue<int>(out var i) ? i
        : v.TryGetValue<long>(out var l) ? l
        : null;

    public static IEnumerable<JsonObject> Objects(JsonNode? n) => n is JsonArray a ? a.OfType<JsonObject>() : [];

    /// <summary>The name a rule key stands for: <c>{App: "winword"}</c> → <c>winword</c>, <c>{Site: "x.com"}</c> → <c>x.com</c>.</summary>
    public static string KeyName(JsonNode? key) => Str(key?["App"]) ?? Str(key?["Site"]) ?? "";

    public static bool IsSite(JsonNode? key) => key?["Site"] is not null;

    /// <summary><c>ruleKeyEq</c> of settings.ts.</summary>
    public static bool SameKey(JsonNode? a, JsonNode? b) =>
        IsSite(a) == IsSite(b) && KeyName(a) == KeyName(b) && (a?["App"] is not null || a?["Site"] is not null);
}
