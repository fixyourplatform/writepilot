using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace WritePilot.UI.Core;

// The state of the first run as the main process sends it (`get_state` and the event `state`: the serde form of
// writepilot_core::firstrun::State, crates/core/src/firstrun.rs) and what `get_wizard` answers (app/src/main.rs,
// `Wizard`). Only the fields the window reads; the others are ignored. Field names are the Rust ones.

public sealed record Cpu(string Name);
public sealed record Memory(long TotalBytes);
/// <param name="Kind"><c>Discrete</c>, <c>Integrated</c> or <c>Unknown</c>.</param>
public sealed record Gpu(string Name, string Kind, long DedicatedMemoryBytes);
/// <param name="Power"><c>Ac</c>, <c>Battery</c> or <c>Unknown</c>.</param>
public sealed record Hardware(Cpu Cpu, Memory Memory, IReadOnlyList<Gpu> Gpus, string Power);

public sealed record Progress(string Item, long ItemReceived, long ItemTotal, long AllReceived, long AllTotal,
    double? BytesPerS, double? EtaS, bool Unpacking);

public sealed record Retrying(string Item, string Reason);

public sealed record ModelRow(string Id, string Name, string Group, long SizeBytes, bool OnDisk, bool Downloading,
    bool Selected, bool InUse, bool? Fits, [property: JsonPropertyName("p95_ms")] double? P95Ms, bool? KeepsUp, bool InTable = false);

public sealed record DiskShort(string Model, long NeedBytes, long FreeBytes, string? Taken);

public sealed record OwnFileRow(string Id, string Path, string Name, long SizeBytes, bool InUse, bool? Fits,
    [property: JsonPropertyName("p95_ms")] double? P95Ms, bool? KeepsUp);

/// <param name="Stage"><c>hardware|libraries|choice|download|speed_probe|not_downloaded|ready|error|cancelled</c>.</param>
/// <param name="Accelerator"><c>Cuda|Vulkan|Cpu</c>.</param>
public sealed record FlowState(string Stage, Hardware? Hardware, Progress? Progress, Retrying? Retrying, string? Model,
    string? ModelName, string? Accelerator, string? DownloadNext, string? Recommended, DiskShort? Disk, string? Pending,
    string? SwitchOffer, string? Problem, string? UserChoiceProblem, IReadOnlyList<ModelRow>? Models, OwnFileRow? OwnFile,
    long? DiskFreeBytes = null)
{
    public IReadOnlyList<ModelRow> Rows => Models ?? [];

    public static FlowState Parse(JsonElement e) => e.Deserialize<FlowState>(Json.Options)!;
}

/// <summary>The answer of <c>get_wizard</c>.</summary>
public sealed record WizardInfo(bool ScreenContext, bool ClipboardContext, bool EngineReady, string? EngineProblem,
    bool? WindowsSuggestions)
{
    public static WizardInfo Parse(JsonElement e) => e.Deserialize<WizardInfo>(Json.Options)!;
}

public sealed record Mods(bool Ctrl, bool Alt, bool Shift, bool Win);

/// <summary>A physical key (scan code of set 1, extended keys with 0xE000 added) with exactly these modifiers.</summary>
public sealed record Chord(int Scan, Mods Mods);

/// <summary>What the wizard reads from <c>get_settings</c>: whether it was gone through and the three keys it shows.</summary>
public sealed record WizardSettings(bool WizardDone, Chord? AcceptWord, Chord? AcceptAll, Chord? Rewrite)
{
    public static WizardSettings Parse(JsonElement view)
    {
        var s = view.GetProperty("settings");
        var b = s.GetProperty("suggest").GetProperty("bindings");
        Chord? Key(string name) => b.TryGetProperty(name, out var c) && c.ValueKind == JsonValueKind.Object
            ? c.Deserialize<Chord>(Json.Options)
            : null;
        var done = s.TryGetProperty("wizard_done", out var d) && d.ValueKind == JsonValueKind.True;
        return new WizardSettings(done, Key("accept_word"), Key("accept_all"), Key("rewrite"));
    }
}

public static class Json
{
    public static readonly JsonSerializerOptions Options = new() { PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower };
}

/// <summary>
/// Numbers and sizes in the words of the window (app/ui/src/i18n.ts: <c>bytes</c>, <c>memory</c>, <c>receivedOf</c>,
/// <c>rate</c>, <c>millis</c>, <c>percentText</c>, <c>remaining</c>, <c>remainingSentence</c>); the words come from the
/// resources (<c>Fmt_*</c>, <c>perSecond</c>, <c>ms</c>) through <paramref name="t"/>.
/// </summary>
/// <param name="lang"><c>en</c>, <c>ru</c> or <c>zh</c>.</param>
public sealed class Fmt(Func<string, string> t, string lang)
{
    private const char Nbsp = ' ';
    private readonly CultureInfo _culture = CultureInfo.GetCultureInfo(lang switch { "ru" => "ru-RU", "zh" => "zh-Hans", _ => "en-US" });

    public string T(string key) => t(key);

    private string Dec(double v) => v.ToString("N1", _culture);

    private static double Round(double v) => Math.Round(v, MidpointRounding.AwayFromZero);

    /// <summary>Decimal GB or MB with one decimal: <c>4,6 ГБ</c>.</summary>
    public string Bytes(long n) => n / 1e9 >= 1 ? $"{Dec(n / 1e9)}{Nbsp}{t("Fmt_GB")}" : $"{Dec(n / 1e6)}{Nbsp}{t("Fmt_MB")}";

    /// <summary>Binary GB as Windows shows the memory: <c>32 ГБ</c>.</summary>
    public string Memory(long n)
    {
        var gib = n / Math.Pow(2, 30);
        return $"{(gib >= 2 ? Round(gib).ToString("N0", _culture) : Dec(gib))}{Nbsp}{t("Fmt_GB")}";
    }

    public string ReceivedOf(long got, long total) => Text.Fill(t("Fmt_receivedOf"), ("got", Bytes(got)), ("total", Bytes(total)));

    public string Rate(double bytesPerS) => Bytes((long)bytesPerS) + t("perSecond");

    public string Millis(double ms) => $"{Round(ms).ToString("N0", _culture)}{Nbsp}{t("ms")}";

    public string Percent(int p) => Text.Fill(t("Fmt_percent"), ("p", p));

    private string Count(string key, string name, long n) =>
        Text.Fill(t(key + ((lang == "ru" ? n % 10 == 1 && n % 100 != 11 : n == 1) ? "_one" : "_many")), (name, n));

    /// <summary>Time left without the verb: <c>около 3 минут</c>, <c>less than a minute</c>.</summary>
    public string Remaining(double s)
    {
        var total = Math.Max(0, s);
        if (total < 60)
            return t("Fmt_lessThanMinute");
        if (total < 90 * 60)
            return Count("Fmt_aboutMinutes", "m", (long)Round(total / 60));
        return Count("Fmt_aboutHours", "h", (long)Round(total / 3600));
    }

    /// <summary><c>Осталось около 3 минут</c>, <c>About 3 minutes left</c>: capitalised when the sentence starts with it.</summary>
    public string RemainingSentence(double s)
    {
        var template = t("Fmt_remainingSentence");
        var r = Remaining(s);
        if (template.StartsWith("{r}", StringComparison.Ordinal) && r.Length > 0)
            r = char.ToUpper(r[0], _culture) + r[1..];
        return Text.Fill(template, ("r", r));
    }
}

/// <summary>The key caps of a chord as app/ui/src/keys.ts draws them (<c>chordCaps</c>).</summary>
public static class Keys
{
    private static readonly Dictionary<int, string> Label = new()
    {
        [0x01] = "Esc", [0x02] = "1", [0x03] = "2", [0x04] = "3", [0x05] = "4", [0x06] = "5", [0x07] = "6", [0x08] = "7",
        [0x09] = "8", [0x0a] = "9", [0x0b] = "0", [0x0c] = "-", [0x0d] = "=", [0x0e] = "Backspace", [0x0f] = "Tab",
        [0x10] = "Q", [0x11] = "W", [0x12] = "E", [0x13] = "R", [0x14] = "T", [0x15] = "Y", [0x16] = "U", [0x17] = "I",
        [0x18] = "O", [0x19] = "P", [0x1a] = "[", [0x1b] = "]", [0x1c] = "Enter", [0x1e] = "A", [0x1f] = "S", [0x20] = "D",
        [0x21] = "F", [0x22] = "G", [0x23] = "H", [0x24] = "J", [0x25] = "K", [0x26] = "L", [0x27] = ";", [0x28] = "'",
        [0x29] = "`", [0x2b] = "\\", [0x2c] = "Z", [0x2d] = "X", [0x2e] = "C", [0x2f] = "V", [0x30] = "B", [0x31] = "N",
        [0x32] = "M", [0x33] = ",", [0x34] = ".", [0x35] = "/", [0x37] = "Num *", [0x39] = "Space", [0x3b] = "F1",
        [0x3c] = "F2", [0x3d] = "F3", [0x3e] = "F4", [0x3f] = "F5", [0x40] = "F6", [0x41] = "F7", [0x42] = "F8",
        [0x43] = "F9", [0x44] = "F10", [0x47] = "Num 7", [0x48] = "Num 8", [0x49] = "Num 9", [0x4a] = "Num -",
        [0x4b] = "Num 4", [0x4c] = "Num 5", [0x4d] = "Num 6", [0x4e] = "Num +", [0x4f] = "Num 1", [0x50] = "Num 2",
        [0x51] = "Num 3", [0x52] = "Num 0", [0x53] = "Num .", [0x56] = "\\", [0x57] = "F11", [0x58] = "F12",
        [0xe01c] = "Num Enter", [0xe035] = "Num /", [0xe047] = "Home", [0xe048] = "↑", [0xe049] = "PgUp",
        [0xe04b] = "←", [0xe04d] = "→", [0xe04f] = "End", [0xe050] = "↓", [0xe051] = "PgDn", [0xe052] = "Ins",
        [0xe053] = "Del", [0xe05d] = "Menu",
    };

    /// <summary>Whether the keyboard hook takes this physical key (the keys of app/ui/src/keys.ts); a modifier alone and
    /// keys outside the list are not recorded.</summary>
    public static bool Known(int scan) => Label.ContainsKey(scan);

    /// <summary>Modifiers first: <c>["Ctrl", "Alt", "Ё"]</c>; <paramref name="aboveTab"/> is the cap of the key above Tab.</summary>
    public static IReadOnlyList<string> Caps(Chord c, string aboveTab)
    {
        var caps = new List<string>();
        if (c.Mods.Ctrl) caps.Add("Ctrl");
        if (c.Mods.Alt) caps.Add("Alt");
        if (c.Mods.Shift) caps.Add("Shift");
        if (c.Mods.Win) caps.Add("Win");
        caps.Add(c.Scan == 0x29 ? aboveTab : Label.GetValueOrDefault(c.Scan, $"0x{c.Scan:X}"));
        return caps;
    }
}
