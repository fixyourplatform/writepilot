using System.Text;
using System.Text.Json;

namespace WritePilot.UI.Core;

/// <summary>
/// Where the test variable <c>WRITEPILOT_UI_STEP</c> (or the <c>step</c> of <c>show</c>) opens the window, read as
/// the former web window read it (app/ui/src/main.tsx, <c>probeStep</c>; values in app/src/main.rs, <c>probe_step</c>):
/// <c>intro|model|model-end|download|screen|try|done</c> — a wizard step (<c>model-end</c>: the model list scrolled to
/// its end); <c>settings-&lt;section&gt;</c>, with <c>-end</c> scrolled to its end, with <c>-mid</c> its second block
/// at the top. An unknown section opens <c>general</c>, an unknown step the first one.
/// </summary>
public sealed record UiStep(bool Settings, string Name, bool ToEnd, bool Mid)
{
    public static readonly IReadOnlyList<string> WizardSteps = ["intro", "model", "download", "screen", "try", "done"];

    /// <summary>Null for an absent or blank value (the window opens as without the variable).</summary>
    public static UiStep? Parse(string? raw)
    {
        var given = raw?.Trim().ToLowerInvariant();
        if (string.IsNullOrEmpty(given))
            return null;
        if (given.StartsWith("settings-", StringComparison.Ordinal))
        {
            var rest = given["settings-".Length..];
            var toEnd = rest.EndsWith("-end", StringComparison.Ordinal);
            var mid = rest.EndsWith("-mid", StringComparison.Ordinal);
            var key = toEnd || mid ? rest[..^4] : rest;
            return new UiStep(true, PageRegistry.SectionOrder.Contains(key) ? key : "general", toEnd, mid);
        }
        var end = given == "model-end";
        var step = end ? "model" : given;
        return new UiStep(false, WizardSteps.Contains(step) ? step : WizardSteps[0], end, false);
    }
}

/// <summary>One settings section in the navigation: its key, the resource key of its title, a Segoe Fluent glyph
/// and the page type (a WinUI <c>Page</c>).</summary>
public sealed record PageEntry(string Key, string TitleKey, string Glyph, Type PageType);

/// <summary>
/// The settings sections of the main window. Packages add their pages to <c>SectionPages.All</c> in the app; the
/// navigation lists them in the order of the former web window whatever the order of registration.
/// </summary>
public sealed class PageRegistry
{
    /// <summary>The sections of app/ui/src/settings/SettingsWindow.tsx (<c>SECTIONS</c>), in that order, after the overview
    /// Home.</summary>
    public static readonly IReadOnlyList<string> SectionOrder =
        ["home", "general", "context", "personalization", "emoji", "apps", "shortcuts", "labs", "statistics", "rewrite", "diagnostics"];

    private readonly Dictionary<string, PageEntry> _entries = new(StringComparer.Ordinal);

    public PageRegistry(IEnumerable<PageEntry> entries)
    {
        foreach (var e in entries)
        {
            if (!SectionOrder.Contains(e.Key))
                throw new ArgumentException($"unknown section {e.Key}");
            if (!_entries.TryAdd(e.Key, e))
                throw new ArgumentException($"section {e.Key} registered twice");
        }
    }

    /// <summary>Registered sections in navigation order.</summary>
    public IReadOnlyList<PageEntry> Entries =>
        SectionOrder.Where(_entries.ContainsKey).Select(k => _entries[k]).ToList();

    public PageEntry? Find(string key) => _entries.GetValueOrDefault(key);
}

/// <summary>Placeholders of the resource strings: <c>{name}</c> (ASCII letters and <c>_</c>), replaced by name.</summary>
public static class Text
{
    public static string Fill(string template, params (string Name, object Value)[] values)
    {
        var sb = new StringBuilder(template);
        foreach (var (name, value) in values)
            sb.Replace("{" + name + "}", Convert.ToString(value, System.Globalization.CultureInfo.CurrentCulture));
        return sb.ToString();
    }
}

/// <summary>
/// JSON lines log like app.log: each line gets <c>unix_ms</c>; a full segment moves whole to
/// <c>&lt;name&gt;.previous.jsonl</c>, so the log keeps at most two segments. Events and codes only, never user text.
/// Write errors are swallowed: the log must not take the window down.
/// </summary>
public sealed class JsonLog(string path, long maxBytes = 4 * 1024 * 1024)
{
    private readonly object _lock = new();

    public string Path { get; } = path;

    public static string DefaultPath() => System.IO.Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "app.writepilot", "logs", "ui.log");

    public void Write(string evt, IReadOnlyDictionary<string, object?>? fields = null)
    {
        var line = new Dictionary<string, object?> { ["event"] = evt };
        if (fields is not null)
            foreach (var (k, v) in fields)
                line[k] = v;
        line["unix_ms"] = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        var bytes = Encoding.UTF8.GetBytes(JsonSerializer.Serialize(line) + "\n");
        lock (_lock)
        {
            try
            {
                Directory.CreateDirectory(System.IO.Path.GetDirectoryName(Path)!);
                var info = new FileInfo(Path);
                if (info.Exists && info.Length + bytes.Length > maxBytes)
                    File.Move(Path, System.IO.Path.ChangeExtension(Path, ".previous.jsonl"), overwrite: true);
                using var f = new FileStream(Path, FileMode.Append, FileAccess.Write, FileShare.ReadWrite);
                f.Write(bytes);
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
            }
        }
    }
}
