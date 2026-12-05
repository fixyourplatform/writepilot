using System.Globalization;
using System.Text.Json.Nodes;

namespace WritePilot.UI.Core.Settings;

/// <summary>
/// The rows of the section Shortcuts and what the recorder checks (app/ui/src/settings/Shortcuts.tsx, keys.ts): every
/// assignable key of <c>settings.suggest.bindings</c> and the keys of the two Labs lists.
/// </summary>
public static class Shortcuts
{
    public static readonly IReadOnlyList<string> Rows =
        ["accept_word", "accept_all", "dismiss", "force", "toggle_app", "toggle_global", "plain_tab", "rewrite", "labs_alternatives", "labs_synonyms"];

    /// <summary>The resource keys of a row's name and description (Shortcuts.tsx, <c>NAMES</c>).</summary>
    public static (string Label, string? Detail) Names(string row) => row switch
    {
        "accept_word" => ("act_accept_word", null),
        "accept_all" => ("act_accept_all", null),
        "dismiss" => ("act_dismiss", null),
        "force" => ("act_force", "act_force_detail"),
        "toggle_app" => ("act_toggle_app", "act_toggle_app_detail"),
        "toggle_global" => ("act_toggle_global", null),
        "plain_tab" => ("act_plain_tab", null),
        "rewrite" => ("act_rewrite", null),
        "labs_alternatives" => ("act_labs_alt", null),
        "labs_synonyms" => ("act_labs_syn", null),
        _ => throw new ArgumentOutOfRangeException(nameof(row), row, null),
    };

    public static Chord? ChordOf(JsonObject suggest, string row) => Parse(row switch
    {
        "labs_alternatives" => suggest["labs"]?["alternatives"]?["key"],
        "labs_synonyms" => suggest["labs"]?["synonyms"]?["key"],
        _ => suggest["bindings"]?[row],
    });

    /// <summary>Sets the row's key in a copy of <c>settings.suggest</c> that <see cref="SettingsSession.SaveSuggest"/> edits.</summary>
    public static void SetChord(JsonObject suggest, string row, Chord? chord)
    {
        var node = chord is null ? null : ToJson(chord);
        switch (row)
        {
            case "labs_alternatives":
                ((JsonObject)suggest["labs"]!["alternatives"]!)["key"] = node;
                break;
            case "labs_synonyms":
                ((JsonObject)suggest["labs"]!["synonyms"]!)["key"] = node;
                break;
            default:
                ((JsonObject)suggest["bindings"]!)[row] = node;
                break;
        }
    }

    /// <summary>Sets <c>labs.&lt;which&gt;.&lt;key&gt;</c> in a copy of <c>settings.suggest</c>. <see cref="SettingsSession.SaveSuggest"/>
    /// applies the edit twice (the projection, then the saved form), so the value goes in as a copy: one node cannot
    /// have two parents (otherwise every Labs toggle failed with «The node already has a parent»).</summary>
    public static void SetLab(JsonObject suggest, string which, string key, JsonNode? value) =>
        ((JsonObject)suggest["labs"]![which]!)[key] = value?.DeepClone();

    public static JsonObject ToJson(Chord c) => new()
    {
        ["scan"] = c.Scan,
        ["mods"] = new JsonObject { ["ctrl"] = c.Mods.Ctrl, ["alt"] = c.Mods.Alt, ["shift"] = c.Mods.Shift, ["win"] = c.Mods.Win },
    };

    // TryGetValue<int>: a scan set by SetChord is an int-backed node, where TryGetValue<double> (J.Num) fails
    public static Chord? Parse(JsonNode? n) =>
        n is JsonObject o && o["scan"] is JsonValue v && v.TryGetValue<int>(out var scan) && o["mods"] is JsonObject m
            ? new Chord(scan, new Mods(J.Bool(m["ctrl"]), J.Bool(m["alt"]), J.Bool(m["shift"]), J.Bool(m["win"])))
            : null;

    /// <summary>The physical key of a key press as the hook compares it (scan code of set 1, 0xE000 added for an
    /// extended key); null for a modifier alone or a key the hook does not take.</summary>
    public static int? ScanOf(uint scanCode, bool extended)
    {
        var scan = (int)scanCode | (extended ? 0xE000 : 0);
        return Keys.Known(scan) ? scan : null;
    }

    /// <summary>Why a chord cannot be the Rewrite key (keys.ts <c>rewriteKeyProblem</c>, crates/core/src/keys.rs):
    /// the resource key of the reason, null when it can.</summary>
    public static string? RewriteKeyProblem(Chord c)
    {
        var m = c.Mods;
        var fn = c.Scan is >= 0x3b and <= 0x44 or 0x57 or 0x58;
        if (m.Win)
            return "sc_rw_win";
        // Alt+Tab, Alt+Esc, Alt+F4, Ctrl+Alt+Del
        if ((m.Alt && !m.Ctrl && c.Scan is 0x0f or 0x01 or 0x3e) || (m.Ctrl && m.Alt && c.Scan == 0xe053))
            return "sc_rw_system";
        if (!m.Ctrl && !m.Alt && !fn)
            return "sc_rw_no_modifier";
        // Ctrl + A, C, X, V, Z, Y
        if (m.Ctrl && !m.Alt && !m.Shift && c.Scan is 0x1e or 0x2e or 0x2d or 0x2f or 0x2c or 0x15)
            return "sc_rw_editing";
        return null;
    }

    /// <summary>What refuses a recorded key for <paramref name="row"/>: the text to show, or null when it is taken.
    /// <paramref name="s"/> gives the strings.</summary>
    public static string? Refusal(JsonObject suggest, string row, Chord chord, Func<string, string> s)
    {
        if (row == "rewrite" && RewriteKeyProblem(chord) is { } problem)
            return s(problem);
        var other = Rows.FirstOrDefault(r => r != row && ChordOf(suggest, r) == chord);
        return other is null ? null : $"{s("sc_taken")}: {s(Names(other).Label)}";
    }
}

/// <summary>
/// The recorder of a key (Shortcuts.tsx): every key press goes to it, Tab and Esc included; a modifier alone waits for
/// its key; a held key repeats nothing. <c>Esc</c> twice in a row cancels the recording: a single
/// <c>Esc</c> is still recorded, after <see cref="EscTwiceMs"/> without a second one (the window runs the timer and
/// calls <see cref="EscTimeout"/>).
/// </summary>
public sealed class ChordRecorder
{
    public const int Esc = 0x01;
    public const int EscTwiceMs = 600;

    public enum Kind { Ignore, WaitForSecondEsc, Cancel, Take }

    public readonly record struct Step(Kind Kind, Chord? Chord = null);

    private bool _escWaiting;

    public Step Press(int? scan, Mods mods, bool repeat)
    {
        if (scan is not { } sc)
            return new(Kind.Ignore);
        var chord = new Chord(sc, mods);
        var lone = !mods.Ctrl && !mods.Alt && !mods.Shift && !mods.Win;
        if (_escWaiting)
        {
            _escWaiting = false;
            if (sc == Esc && lone)
                return new(Kind.Cancel);
        }
        else if (sc == Esc && lone && !repeat)
        {
            _escWaiting = true;
            return new(Kind.WaitForSecondEsc);
        }
        return repeat ? new(Kind.Ignore) : new(Kind.Take, chord);
    }

    /// <summary>No second <c>Esc</c> came: the first one is the key.</summary>
    public Step EscTimeout()
    {
        if (!_escWaiting)
            return new(Kind.Ignore);
        _escWaiting = false;
        return new(Kind.Take, new Chord(Esc, new Mods(false, false, false, false)));
    }

    public void Reset() => _escWaiting = false;
}

/// <summary>The cloud model of Rewrite (Rewrite.tsx): what <c>choose_cloud_rewrite</c> gets and when «Use» has
/// nothing new to save.</summary>
public static class CloudRewrite
{
    public static readonly IReadOnlyList<(string Value, string Label)> Providers =
        [("openai", "OpenAI"), ("anthropic", "Anthropic"), ("deepseek", "DeepSeek")];

    /// <summary><c>{choice: {provider, address, model, key_file}}</c> — the fields as typed, as the former web window sent them.</summary>
    public static Dictionary<string, object?> Args(string provider, string address, string model, string keyFile) => new()
    {
        ["choice"] = new Dictionary<string, object?> { ["provider"] = provider, ["address"] = address, ["model"] = model, ["key_file"] = keyFile },
    };

    /// <summary>The provider's own address (<c>rewrite.default_addresses</c>).</summary>
    public static string DefaultAddress(JsonNode? rewrite, string provider) =>
        (rewrite?["default_addresses"] as JsonArray)?.OfType<JsonArray>().Where(p => J.Str(p[0]) == provider).Select(p => J.Str(p[1])).FirstOrDefault() ?? "";

    /// <summary>The fields say what is saved already: «Use» stays off.</summary>
    public static bool SameAsSaved(JsonNode? r, string provider, string model, string keyFile, string address)
    {
        var own = DefaultAddress(r, provider);
        var a = address.Trim();
        return J.Bool(r?["cloud_chosen"]) && provider == J.Str(r?["provider"]) && model.Trim() == (J.Str(r?["model"]) ?? "")
            && keyFile.Trim() == (J.Str(r?["key_file"]) ?? "") && (a.Length > 0 ? a : own) == (J.Str(r?["address"]) ?? "");
    }

    public static bool CanUse(JsonNode? r, string provider, string model, string keyFile, string address) =>
        !SameAsSaved(r, provider, model, keyFile, address) && model.Trim().Length > 0 && keyFile.Trim().Length > 0;

    /// <summary>The line under the key file: its problem, the tail of the saved key, or the plain description — the first
    /// two only while the field holds the saved file. The window never reads the key; the main process sends its tail.</summary>
    public static (string Text, bool Problem) KeyLine(JsonNode? r, string keyFile, Func<string, string> s)
    {
        var saved = keyFile.Trim() == J.Str(r?["key_file"]);
        if (saved && J.Str(r?["key_problem"]) is { Length: > 0 } problem)
            return (problem, true);
        if (saved && J.Str(r?["key_tail"]) is { Length: > 0 } tail)
            return ($"{s("rw_key_ends")} {tail}", false);
        return (s("rw_key_detail"), false);
    }
}

/// <summary>The texts of Statistics, Labs and Diagnostics that depend on the language.</summary>
public static class SectionText
{
    private const char Nbsp = '\u00A0';

    /// <summary>A day of Statistics as <c>toLocaleDateString(lang, {weekday: short, day: numeric, month: long})</c>:
    /// <c>Mon, November 3</c>, <c>пн, 3 ноября</c>.</summary>
    public static string Day(string iso, bool ru, string? language = null)
    {
        var zh = (language ?? UiLanguage.Current) == "zh-Hans";
        if (!DateTime.TryParseExact(iso, "yyyy-MM-dd", CultureInfo.InvariantCulture, DateTimeStyles.None, out var d))
            return iso;
        return zh ? d.ToString("M月d日 ddd", CultureInfo.GetCultureInfo("zh-Hans")) : d.ToString(ru ? "ddd, d MMMM" : "ddd, MMMM d", Format.Culture(ru));
    }

    /// <summary>The delay of Labs: <c>0,6 с</c> (one decimal).</summary>
    public static string Seconds(double ms, bool ru, string unit) => (ms / 1000).ToString("N1", Format.Culture(ru)) + " " + unit;

    /// <summary>i18n.ts <c>span</c>: seconds under two minutes, else minutes.</summary>
    public static string Span(double ms, bool ru, Func<string, string> s)
    {
        var sec = Math.Max(0, Math.Round(ms / 1000, MidpointRounding.AwayFromZero));
        return sec < 120 ? Format.Count(sec, ru) + Nbsp + s("seconds") : Format.Count(Math.Round(sec / 60, MidpointRounding.AwayFromZero), ru) + Nbsp + s("minutes");
    }
}

/// <summary>One row of a Statistics table: the day or the app, the words completed and rewritten (as the former web
/// table, not grouped).</summary>
public sealed record StatRow(string Name, string Completed, string Rewritten);

/// <summary>The answer of <c>get_statistics</c> as Statistics shows it: the two totals and the two tables; null when
/// there is no answer (not loaded, or not an object).</summary>
public sealed record StatsView(double Completed, double Rewritten, IReadOnlyList<StatRow> Days, IReadOnlyList<StatRow> Places)
{
    public bool Empty => Days.Count == 0;

    /// <summary>The cache key of the answer for a period: each period keeps its own.</summary>
    public static string Key(int days) => $"get_statistics:{days}";

    public static StatsView? Read(JsonNode? stats, bool ru)
    {
        if (stats is not JsonObject)
            return null;
        static List<StatRow> Rows(JsonNode? rows, Func<string, string> name) =>
            ((rows as JsonArray)?.OfType<JsonArray>() ?? []).Select(r => new StatRow(name(J.Str(r[0]) ?? ""), Words(r[1]?["completed"]), Words(r[1]?["rewritten"]))).ToList();
        return new StatsView(J.Num(stats["total"]?["completed"]) ?? 0, J.Num(stats["total"]?["rewritten"]) ?? 0,
            Rows(stats["by_day"], d => SectionText.Day(d, ru)), Rows(stats["by_place"], p => p));
    }

    private static string Words(JsonNode? n) => (J.Num(n) ?? 0).ToString(CultureInfo.InvariantCulture);
}

/// <summary>The window's language from the main process's <c>get_language</c> (<c>"ru"</c> | <c>"en"</c> | <c>"zh"</c>).</summary>
public static class UiLanguage
{
    public static string FromMain(string? answer) => answer switch { "ru" => "ru-RU", "zh" => "zh-Hans", _ => "en-US" };

    /// <summary>The language in use (<c>Strings.Use</c> sets it): numbers and dates of a non-Russian window follow it.</summary>
    public static string Current { get; set; } = "en-US";

    /// <summary>After a saved change of <c>language</c>: the language the window must switch to, null when the save
    /// failed, <c>get_language</c> gave nothing (null) or the language is the one in use (General.tsx: the former web window took the new language at once).</summary>
    public static async Task<string?> AfterSave(bool saved, Func<Task<string?>> getLanguage, string current)
    {
        if (!saved)
            return null;
        if (await getLanguage().ConfigureAwait(true) is not { } answer)
            return null; // not read: keep the language in use
        var next = FromMain(answer);
        return next == current ? null : next;
    }
}
