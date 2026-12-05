using System.Text.Json;
using Microsoft.UI.Dispatching;
using Windows.Storage.Pickers;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// What every settings page shares, for the window's life in this process: one <see cref="SettingsSession"/> (read with
/// <c>get_settings</c> once, read again in order on each page opening), the events of the main process brought to the
/// window thread (<c>state</c> — the first-run state, <c>update</c> — the update view, <c>open_app</c> — a click on the
/// field icon opens Apps at that app), the file dialog parented to the window and the strings.
/// </summary>
internal static class SettingsHost
{
    private static SettingsSession? _session;
    private static Task<SettingsSession>? _loading;
    private static DispatcherQueue? _ui;

    /// <summary>The latest first-run state (<c>get_state</c> or the event <c>state</c>).</summary>
    public static JsonElement? State { get; private set; }

    public static event Action<JsonElement>? StateChanged;

    /// <summary>The update view of the event <c>update</c>.</summary>
    public static event Action<JsonElement>? UpdateChanged;

    /// <summary>The app or site <c>take_open_app</c> gave: Apps brings its entry into view (or fills the add field).</summary>
    public static string? FocusApp { get; set; }

    public static bool Ru => Strings.Language == "ru-RU";

    public static string S(string key) => Strings.Get(key);

    /// <summary>The session; a later call reads the settings again (in order after changes on their way).</summary>
    public static Task<SettingsSession> SessionAsync()
    {
        var pipe = App.Pipe ?? throw new ServerGoneException("not connected");
        if (_ui is null)
        {
            _ui = DispatcherQueue.GetForCurrentThread();
            pipe.Event += (name, payload) => _ui.TryEnqueue(() => OnEvent(name, payload));
        }
        _ = TakeOpenApp(pipe);
        if (_session is { } s)
        {
            _ = s.Reload();
            return Task.FromResult(s);
        }
        return _loading ??= Load(pipe);
    }

    /// <summary>The latest answers of the section data commands (<see cref="AskCached"/>): a section opens with them, so
    /// its first frame already has the size of the loaded state, and replaces them when the fresh answer comes.</summary>
    private static readonly Dictionary<string, JsonElement> _last = [];

    /// <summary>The cached answer of <paramref name="cmd"/> (null before the first one).</summary>
    public static JsonElement? Last(string cmd) => _last.TryGetValue(cmd, out var v) ? v : null;

    /// <summary>Asks <paramref name="cmd"/> (without arguments) and keeps the answer for the next opening.</summary>
    public static async Task<JsonElement?> AskCached(SettingsSession session, string cmd)
    {
        var v = await session.Ask(cmd);
        Remember(cmd, v);
        return v;
    }

    /// <summary>Keeps an answer that stands for <paramref name="cmd"/> (e.g. the saved texts after a deletion).</summary>
    public static void Remember(string cmd, JsonElement? value)
    {
        if (value is { } x)
            _last[cmd] = x.Clone();
    }

    /// <summary>A cached answer as a JSON node.</summary>
    public static System.Text.Json.Nodes.JsonNode? LastNode(string cmd) =>
        Last(cmd) is { } v ? System.Text.Json.Nodes.JsonNode.Parse(v.GetRawText()) : null;

    /// <summary>At the window process's start: the settings, then what the sections ask for when they open (the Windows
    /// status of General, the saved texts of Personalization and Apps, the first-run state, the font families of Apps).</summary>
    public static async Task PreloadAsync()
    {
        var session = await SessionAsync();
        await Task.WhenAll(AskCached(session, "system_status"), AskCached(session, "get_saved_data"), AskCached(session, "font_families"), LoadStateAsync(),
            KeepAsync(StatisticsKey(30), "get_statistics", CommandArgs.GetStatistics(30)),
            KeepAsync(StatisticsKey(7), "get_statistics", CommandArgs.GetStatistics(7)), KeepAsync("get_update"), KeepAsync("get_diagnostics"), KeepAsync("get_telemetry_status"), KeepAsync("get_log_path"));
    }

    /// <summary><see cref="PreloadAsync"/> at the process start; a failure is only logged (the section that opens asks
    /// again and shows the error itself).</summary>
    public static async Task PreloadQuietAsync()
    {
        try
        {
            await PreloadAsync();
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or InvalidDataException)
        {
            App.Log.Write("settings_preload_failed", App.Fields(("error", e.GetType().Name)));
        }
    }

    public static string StatisticsKey(int days) => StatsView.Key(days);

    /// <summary>Asks <paramref name="cmd"/> straight over the pipe and keeps the answer under <paramref name="key"/>; a failure
    /// is only logged (the section asks again when it opens and shows its own error) — for the data of Statistics and
    /// Diagnostics, read before they open so their first frame has the loaded size.</summary>
    public static async Task<JsonElement?> KeepAsync(string key, string? cmd = null, object? args = null)
    {
        if (App.Pipe is not { } pipe)
            return Last(key);
        try
        {
            var v = await pipe.CallAsync(cmd ?? key, args);
            Remember(key, v);
            return v;
        }
        catch (Exception e) when (e is CommandException or ServerGoneException)
        {
            App.Log.Write("settings_call_failed", App.Fields(("cmd", cmd ?? key), ("error", e.GetType().Name)));
            return null;
        }
    }

    private static async Task<SettingsSession> Load(PipeClient pipe)
    {
        try
        {
            return _session = await SettingsSession.LoadAsync((cmd, args) => pipe.CallAsync(cmd, args));
        }
        finally
        {
            _loading = null;
        }
    }

    /// <summary>The first-run state now (<c>get_state</c>), kept for the event updates.</summary>
    public static async Task<JsonElement?> LoadStateAsync()
    {
        if (App.Pipe is not { } pipe)
            return State;
        try
        {
            State = await pipe.CallAsync("get_state");
        }
        catch (Exception e) when (e is CommandException or ServerGoneException)
        {
            App.Log.Write("settings_call_failed", App.Fields(("cmd", "get_state"), ("error", e.GetType().Name)));
        }
        return State;
    }

    private static void OnEvent(string name, JsonElement payload)
    {
        switch (name)
        {
            case "state":
                State = payload;
                StateChanged?.Invoke(payload);
                break;
            case "update":
                UpdateChanged?.Invoke(payload);
                break;
            case "open_app" when App.Pipe is { } pipe:
                _ = TakeOpenApp(pipe);
                break;
        }
    }

    /// <summary>As SettingsWindow.tsx: the app a click on the field icon asked for opens Apps.</summary>
    private static async Task TakeOpenApp(PipeClient pipe)
    {
        try
        {
            if (await pipe.CallAsync("take_open_app") is { ValueKind: JsonValueKind.String } v && v.GetString() is { Length: > 0 } app)
            {
                FocusApp = app;
                MainWindow.Instance?.Open(new UiStep(true, "apps", false, false));
            }
        }
        catch (Exception e) when (e is CommandException or ServerGoneException)
        {
            App.Log.Write("settings_call_failed", App.Fields(("cmd", "take_open_app"), ("error", e.GetType().Name)));
        }
    }

    /// <summary>General → language: saves it and, once saved, takes the main process's language (<c>get_language</c>,
    /// which follows the setting) at once — the navigation and the open page are built again in it, as the former web window
    /// switched without a restart.</summary>
    public static async Task SaveLanguage(string value)
    {
        if (_session is not { } session || App.Pipe is not { } pipe)
            return;
        var next = await UiLanguage.AfterSave(await session.Save("language", value), async () =>
        {
            try
            {
                return (await pipe.CallAsync("get_language")).GetString();
            }
            catch (Exception e) when (e is CommandException or ServerGoneException or InvalidOperationException)
            {
                App.Log.Write("settings_call_failed", App.Fields(("cmd", "get_language"), ("error", e.GetType().Name)));
                return null;
            }
        }, Strings.Language);
        if (next is null)
            return;
        Strings.Use(next);
        App.Log.Write("language_switched", App.Fields(("language", next)));
        MainWindow.Instance?.Relocalize();
    }

    /// <summary>The window picks the file (<c>.exe</c>, <c>.gguf</c>) with its own dialog, parented to the main window
    /// (an unpackaged app must give the dialog its window); null when cancelled.</summary>
    public static async Task<string?> PickFileAsync(string extension)
    {
        if (MainWindow.Instance is not { } main)
            return null;
        var picker = new FileOpenPicker();
        picker.FileTypeFilter.Add(extension);
        WinRT.Interop.InitializeWithWindow.Initialize(picker, WinRT.Interop.WindowNative.GetWindowHandle(main));
        var file = await picker.PickSingleFileAsync();
        return string.IsNullOrEmpty(file?.Path) ? null : file.Path;
    }
}
