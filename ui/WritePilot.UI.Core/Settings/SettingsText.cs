using System.Globalization;
using System.Text.Json.Nodes;

namespace WritePilot.UI.Core.Settings;

/// <summary>Numbers as app/ui/src/i18n.ts writes them (<c>bytes</c>, <c>memory</c>, <c>millis</c>, <c>percentText</c>),
/// in the window's language, not Windows'.</summary>
public static class Format
{
    private const string Nbsp = " ";

    public static CultureInfo Culture(bool ru) => CultureInfo.GetCultureInfo(ru ? "ru-RU" : UiLanguage.Current == "zh-Hans" ? "zh-Hans" : "en-US");

    /// <summary>Decimal GB or MB with one decimal: <c>4,6 ГБ</c>.</summary>
    public static string Bytes(double n, bool ru)
    {
        var gb = n / 1e9;
        return gb >= 1
            ? gb.ToString("N1", Culture(ru)) + Nbsp + (ru ? "ГБ" : "GB")
            : (n / 1e6).ToString("N1", Culture(ru)) + Nbsp + (ru ? "МБ" : "MB");
    }

    /// <summary>Binary GB as Windows shows memory: <c>32 ГБ</c>, under 2 GB with one decimal.</summary>
    public static string Memory(double n, bool ru)
    {
        var gib = n / (1L << 30);
        return (gib >= 2 ? Math.Round(gib, MidpointRounding.AwayFromZero).ToString("N0", Culture(ru)) : gib.ToString("N1", Culture(ru)))
               + Nbsp + (ru ? "ГБ" : "GB");
    }

    /// <summary><c>42 мс</c>; <paramref name="unit"/> is the resource <c>ms</c>.</summary>
    public static string Millis(double ms, bool ru, string unit) =>
        Math.Round(ms, MidpointRounding.AwayFromZero).ToString("N0", Culture(ru)) + Nbsp + unit;

    /// <summary><c>35 %</c> in Russian, <c>35%</c> in English.</summary>
    public static string Percent(double p, bool ru) => ru ? $"{p}{Nbsp}%" : $"{p}%";

    /// <summary>A count as <c>toLocaleString</c>: <c>1 234</c>.</summary>
    public static string Count(double n, bool ru) => n.ToString("N0", Culture(ru));

    /// <summary>A sentence-case text put after a comma inside another line («Qwen 3 8B (14.6 GB), does not fit the memory»):
    /// its first letter lower case, unless the first word is an abbreviation (two capitals, «CUDA0», «GPU»).</summary>
    public static string AfterComma(string text, bool ru) =>
        text.Length == 0 || !char.IsUpper(text[0]) || (text.Length > 1 && char.IsUpper(text[1]))
            ? text
            : char.ToLower(text[0], Culture(ru)) + text[1..];

    /// <summary>Parts joined with «, », each part after the first through <see cref="AfterComma"/>; empty parts are left out.</summary>
    public static string JoinAfterComma(IEnumerable<string?> parts, bool ru) =>
        string.Join(", ", parts.Where(x => !string.IsNullOrEmpty(x)).Select((x, i) => i == 0 ? x! : AfterComma(x!, ru)));
}

/// <summary>The pixels of <c>app_icon</c> (straight RGBA rows) as a WriteableBitmap takes them: BGRA, premultiplied.</summary>
public static class IconPixels
{
    public static byte[] ToBgraPremultiplied(byte[] rgba)
    {
        var bgra = new byte[rgba.Length];
        for (var i = 0; i + 3 < rgba.Length; i += 4)
        {
            var a = rgba[i + 3];
            bgra[i] = (byte)((rgba[i + 2] * a + 127) / 255);
            bgra[i + 1] = (byte)((rgba[i + 1] * a + 127) / 255);
            bgra[i + 2] = (byte)((rgba[i] * a + 127) / 255);
            bgra[i + 3] = a;
        }
        return bgra;
    }
}

/// <summary>The three-way switch of an app rule (Apps.tsx <c>switchValue</c>/<c>selectedSwitch</c>): default, on, off;
/// the legacy «disabled» flag reads as off.</summary>
public static class RuleSwitch
{
    public static string Value(bool? value, bool legacyDisabled) =>
        legacyDisabled ? "off" : value is null ? "default" : value.Value ? "on" : "off";

    public static bool? Selected(string value) => value == "default" ? null : value == "on";
}

/// <summary>The line of the update state (Updates.tsx <c>statusText</c>); <paramref name="s"/> reads a resource.</summary>
public static class UpdateText
{
    public static string Status(JsonNode? status, Func<string, string> s, bool ru)
    {
        string V(string key, string? v) => s(key).Replace("{v}", v ?? "");
        return J.Str(status?["state"]) switch
        {
            "checking" => s("upd_checking"),
            "up_to_date" => s("upd_latest"),
            "downloading" => V("upd_downloading", Format.Percent(J.Num(status?["percent"]) ?? 0, ru)),
            "ready" => V("upd_ready", J.Str(status?["version"])),
            "applying" => V("upd_applying", J.Str(status?["version"])),
            "error" => V("upd_error", J.Str(status?["message"])),
            _ => s("upd_idle"),
        };
    }

    /// <summary>Buttons wait while a check, a download or an apply runs (or before the first answer).</summary>
    public static bool Busy(JsonNode? view) =>
        view is null || J.Str(view["status"]?["state"]) is "checking" or "downloading" or "applying";

    /// <summary>The one button of the Updates card: «Update now» (<c>apply</c>) once the new version is
    /// downloaded and checked, for the portable and the installed copy alike; «Check now» (<c>check</c>) before that;
    /// none before the first answer and in a development build.</summary>
    public static string? Button(JsonNode? view)
    {
        var mode = J.Str(view?["mode"]);
        if (view is null || mode is not ("portable" or "installed"))
            return null;
        return J.Str(view["status"]?["state"]) == "ready" ? "apply" : "check";
    }

    /// <summary>The update did not go through (check, download, signature, unpacking): the card offers the download page as
    /// the fallback.</summary>
    public static bool Failed(JsonNode? view) =>
        J.Str(view?["mode"]) is "portable" or "installed" && J.Str(view?["status"]?["state"]) == "error";
}

/// <summary>One row of the model list (OptionList's <c>OptionRow</c>).</summary>
/// <param name="OnDisk">Downloaded: the item's mark «downloaded / not downloaded».</param>
public sealed record ModelRowView(string Id, string Name, string? Detail, string? Size, string? Hint, string? State, string? Figure,
    bool Checked, bool Active, bool Command, bool OnDisk = false);

public sealed record ModelGroupView(string Title, IReadOnlyList<ModelRowView> Rows);

/// <summary>
/// The model list of the settings:
/// sections «Recommended» (the models of the table the recommendation is taken from), «Other Models» (the rest of the
/// catalog) and «Custom Models» (the user's own file and the command to pick one); and the one warning about memory or
/// disk for the chosen model that is not downloaded yet, with its thresholds.
/// </summary>
public static class ModelSections
{
    public const string Recommended = "secRecommended", Other = "secOther", Custom = "secCustom";

    private const long Gib = 1L << 30;

    /// <summary>The catalog sections in their order; a row goes to one of them by <c>in_table</c>.</summary>
    public static readonly string[] Catalog = [Recommended, Other];

    public static string Of(bool inTable) => inTable ? Recommended : Other;

    /// <summary>The warning for a model: the memory text wins over the disk text; unknown size (0) gives none.
    /// Not enough memory: the size (the estimate of the model's memory) + 4 GiB above the physical memory. Otherwise
    /// from 25 % of the memory: the share, whole percent rounded down. Not enough disk: the size + 2 GiB above the free
    /// space. Returns the resource key and the percent (for <c>warnShare</c>).</summary>
    public static (string Key, int Percent)? Warning(long sizeBytes, long? physicalBytes, long? freeBytes)
    {
        if (sizeBytes <= 0)
            return null;
        if (physicalBytes is { } mem && mem > 0)
        {
            if (sizeBytes + 4 * Gib > mem)
                return ("warnMemory", 0);
            var share = (int)Math.Floor((double)sizeBytes / mem * 100);
            if (share >= 25)
                return ("warnShare", share);
        }
        if (freeBytes is { } free && sizeBytes + 2 * Gib > free)
            return ("warnDisk", 0);
        return null;
    }
}

/// <summary>A line with an optional button: the text, the button label and the command it calls.</summary>
public sealed record ActionLine(string Text, string? Button, string? Command);

/// <summary>What the line under the model list shows (Model.tsx <c>RecommendLine</c>).</summary>
public sealed record RecommendView(ActionLine? PickedWaits, string? Disk, string? Warning, string RecName, string? StartDownload, string? TakeRecommended,
    string? Memory = null);

/// <summary>
/// The model list of General as app/ui/src/screens/Model.tsx builds it from the first-run state (<c>get_state</c>,
/// event <c>state</c>): the three groups of the catalog, the own file and the command row, the line under the list,
/// the download waiting at the top of the page and the offer of a new recommendation.
/// </summary>
public sealed class ModelText(Func<string, string> s, bool ru)
{
    public const string ChooseFile = "choose-file";


    private string Size(JsonNode? row) => Format.Bytes(J.Num(row?["size_bytes"]) ?? 0, ru);

    private static IEnumerable<JsonObject> Models(JsonNode state) => J.Objects(state["models"]);

    private static JsonObject? Model(JsonNode state, string? id) => id is null ? null : Models(state).FirstOrDefault(m => J.Str(m["id"]) == id);

    /// <summary>Whole percent of a downloading row (null before its size is known); <c>downloading</c> false otherwise.</summary>
    public static (bool Downloading, int? Percent) RowPercent(JsonNode state, JsonNode m)
    {
        if (!J.Bool(m["downloading"]))
            return (false, null);
        var p = state["progress"];
        var total = J.Num(p?["item_total"]) ?? 0;
        if (p is null || J.Str(p["item"]) != J.Str(m["id"]) || total == 0)
            return (true, null);
        return (true, (int)Math.Floor(Math.Min(J.Num(p["item_received"]) ?? 0, total) * 100 / total));
    }

    /// <summary>The state of a row only when it tells something (<c>modelState</c>).</summary>
    public (string? State, string? Figure, bool Active) RowState(JsonNode row, bool onDisk, (bool Downloading, int? Percent) dl, bool chosenByUser)
    {
        if (dl.Downloading)
            return (s("st_downloading"), dl.Percent is { } p ? Format.Percent(p, ru) : null, true);
        if (J.NBool(row["fits"]) == false)
            return (s("st_noFit"), null, false);
        if (chosenByUser && !onDisk)
            return (s("st_notOnDisk"), null, false);
        if (onDisk && J.Num(row["p95_ms"]) is { } p95 && J.NBool(row["keeps_up"]) is { } keeps)
            return (s(keeps ? "st_keepsUp" : "st_slow"), Format.Millis(p95, ru, s("ms")), false);
        if (onDisk)
            return (s("st_onDisk"), null, false);
        if (J.Bool(row["in_use"]))
            return (s("st_inUse"), null, false);
        return chosenByUser ? (s("st_chosen"), null, false) : (null, null, false);
    }

    /// <summary>The kind of a catalog model as MODEL_HINTS of i18n.ts gives it: base models end in <c>-base</c> or
    /// <c>-pt</c>, plus <c>gemma-3-270m</c>; the others are instruct models.</summary>
    public static bool IsBase(string id) => id.EndsWith("-base", StringComparison.Ordinal) || id.EndsWith("-pt", StringComparison.Ordinal) || id == "gemma-3-270m";

    /// <summary><c>modelHint</c>: the kind line and the model's own line; null for an id without a hint (an own file).</summary>
    public string? Hint(string id)
    {
        var key = "ModelHint_" + id;
        var hint = s(key);
        return hint == key ? null : $"{s(IsBase(id) ? "hintBase" : "hintInstruct")} {hint}";
    }

    public IReadOnlyList<ModelGroupView> List(JsonNode state)
    {
        var userChose = Models(state).Any(m => J.Bool(m["selected"])) || state["own_file"] is JsonObject;
        var auto = Models(state).FirstOrDefault(m => J.Bool(m["in_use"])) ?? Models(state).FirstOrDefault(m => J.Bool(m["downloading"]));
        var groups = ModelSections.Catalog.Select(g => new ModelGroupView(s(g), Models(state).Where(m => ModelSections.Of(J.Bool(m["in_table"])) == g).Select(m =>
        {
            var id = J.Str(m["id"]) ?? "";
            var selected = J.Bool(m["selected"]);
            var (st, fig, active) = RowState(m, J.Bool(m["on_disk"]), RowPercent(state, m), selected);
            return new ModelRowView(id, J.Str(m["name"]) ?? id, null, Size(m), Hint(id), st, fig,
                selected || (!userChose && auto is not null && id == J.Str(auto["id"])), active, false, J.Bool(m["on_disk"]));
        }).ToList())).Where(g => g.Rows.Count > 0).ToList();
        var tail = new List<ModelRowView>();
        if (state["own_file"] is JsonObject own)
        {
            var (st, fig, active) = RowState(own, true, (false, null), true);
            var size = J.Num(own["size_bytes"]) ?? 0;
            tail.Add(new ModelRowView(J.Str(own["id"]) ?? "", J.Str(own["name"]) ?? "", J.Str(own["path"]), size > 0 ? Size(own) : null, null, st, fig, true, active, false, true));
        }
        tail.Add(new ModelRowView(ChooseFile, s("ownFile"), null, null, null, null, null, false, false, true));
        groups.Add(new ModelGroupView(s(ModelSections.Custom), tail));
        return groups;
    }

    /// <summary>Why a model is not downloaded or a smaller one was taken (<c>DiskNote</c>); null without a shortage.</summary>
    public string? Disk(JsonNode state)
    {
        if (state["disk"] is not JsonObject d)
            return null;
        string Name(string? id) => J.Str(Model(state, id)?["name"]) ?? id ?? "";
        var model = J.Str(d["model"]);
        var head = $"{s("diskShort")} {Name(model)}: {s("diskNeed")} {Format.Bytes(J.Num(d["need_bytes"]) ?? 0, ru)}, {s("diskFree")} {Format.Bytes(J.Num(d["free_bytes"]) ?? 0, ru)}.";
        var taken = J.Str(d["taken"]);
        var userOwn = Models(state).Any(m => J.Bool(m["selected"]) && J.Str(m["id"]) == model);
        return $"{head} {(taken is not null ? $"{s("diskTaken")} {Name(taken)}." : userOwn ? s("diskUser") : s("diskNone"))}";
    }

    private string ChosenWaits(JsonNode state, JsonNode chosen)
    {
        var inUse = J.Str(state["model"]);
        var name = J.Str(state["model_name"]);
        return inUse is not null && inUse != J.Str(chosen["id"]) && name is not null ? $"{s("chosenWaits")} {name}." : s("chosenWaitsNone");
    }

    /// <summary>The line under the list of General; null without a recommendation.</summary>
    public RecommendView? Recommend(JsonNode state)
    {
        var rec = Model(state, J.Str(state["recommended"]));
        if (rec is null)
            return null;
        var pending = J.Str(state["stage"]) == "not_downloaded" ? Model(state, J.Str(state["pending"])) : null;
        var picked = Models(state).FirstOrDefault(m => J.Bool(m["selected"]));
        var pickedWaits = picked is not null && !J.Bool(picked["on_disk"]) && !J.Bool(picked["downloading"]) ? picked : null;
        JsonNode? chosen = (JsonNode?)picked ?? state["own_file"] as JsonObject;
        var current = chosen ?? Models(state).FirstOrDefault(m => J.Bool(m["in_use"]));
        var other = current is not null && J.Str(current["id"]) != J.Str(rec["id"]);
        var warning = !other ? null : J.NBool(current!["fits"]) == false ? s("recWarnFit") : J.NBool(current["keeps_up"]) == false ? s("recWarnSlow") : null;
        return new RecommendView(
            pickedWaits is null ? null : new ActionLine(ChosenWaits(state, pickedWaits), $"{s("recDownload")} ({Size(pickedWaits)})", "download_chosen"),
            Disk(state),
            warning,
            J.Str(rec["name"]) ?? "",
            pending is not null && picked is null ? $"{s("recDownload")} ({Size(pending)})" : null,
            chosen is not null && J.Str(chosen["id"]) != J.Str(rec["id"])
                ? J.Bool(rec["on_disk"]) || J.Bool(rec["downloading"]) ? s("recTakeSelect") : $"{s("recTakeDownload")} ({Size(rec)})"
                : null,
            pickedWaits is null ? null : MemoryWarning(state, pickedWaits));
    }

    /// <summary>The memory or disk warning of the chosen model that is not downloaded (<see cref="ModelSections.Warning"/>).</summary>
    public string? MemoryWarning(JsonNode state, JsonNode chosen)
    {
        var w = ModelSections.Warning((long)(J.Num(chosen["size_bytes"]) ?? 0), (long?)J.Num(state["hardware"]?["memory"]?["total_bytes"]),
            (long?)J.Num(state["disk_free_bytes"]));
        return w is not { } v ? null : s(v.Key).Replace("{0}", Format.Percent(v.Percent, ru));
    }

    /// <summary>The download waiting at the top of General (<c>DownloadPending</c>): the button and its command.</summary>
    public ActionLine? DownloadPending(JsonNode state)
    {
        var pending = J.Str(state["stage"]) == "not_downloaded" ? Model(state, J.Str(state["pending"])) : null;
        if (pending is null)
            return null;
        var command = Models(state).Any(m => J.Bool(m["selected"])) ? "download_chosen" : "start_download";
        return new ActionLine(s("setupDownloadText"), $"{s("recDownload")} ({Size(pending)})", command);
    }

    /// <summary>The offer of a new recommendation (<c>SwitchOffer</c>): its model's name and size, «now» line, button.</summary>
    public (string Name, string Size, string? Now, string Take)? Offer(JsonNode state)
    {
        var rec = Model(state, J.Str(state["switch_offer"]));
        if (rec is null)
            return null;
        var now = J.Str(state["model_name"]) is { } n ? $"{s("offerNow")} {n}" : null;
        return (J.Str(rec["name"]) ?? "", Size(rec), now, J.Bool(rec["on_disk"]) ? s("recTakeSelect") : $"{s("recTakeDownload")} ({Size(rec)})");
    }

    /// <summary>This computer (<c>computerFacts</c>): label and value pairs.</summary>
    public IReadOnlyList<(string Label, string Value)> Computer(JsonNode hw)
    {
        var cards = J.Objects(hw["gpus"]).Where(g => J.Str(g["kind"]) != "Integrated").ToList();
        var facts = new List<(string, string)>
        {
            (s("processor"), J.Str(hw["cpu"]?["name"]) ?? ""),
            (s("memory"), Format.Memory(J.Num(hw["memory"]?["total_bytes"]) ?? 0, ru)),
        };
        if (cards.Count == 0)
            facts.Add((s("videoCard"), s("noCard")));
        for (var i = 0; i < cards.Count; i++)
            facts.Add((cards.Count > 1 ? $"{s("videoCard")} {i + 1}" : s("videoCard"),
                $"{J.Str(cards[i]["name"])}, {Format.Memory(J.Num(cards[i]["dedicated_memory_bytes"]) ?? 0, ru)} {s("videoMemory")}"));
        if (J.Str(hw["power"]) == "Battery")
            facts.Add((s("power"), s("battery")));
        return facts;
    }
}
