namespace WritePilot.UI.Core;

// What the six steps of the first-run wizard show, worked out from the state without a window: the logic of the former web
// window (app/ui/src/main.tsx, screens/Intro, Model, Download, Done) moved as it was. The pages only lay it out.

/// <summary>A line of keys with what it does; <see cref="Keys"/> empty: «Not assigned».</summary>
public sealed record KeyRow(IReadOnlyList<string> Keys, string Label);

public sealed record Fact(string Label, string Value);

/// <summary>A notice under a step: <paramref name="Problem"/> marks an error or a warning.</summary>
public sealed record Note(string Text, bool Problem);

/// <summary>A button and the command it calls (without arguments).</summary>
public sealed record Command(string Label, string Cmd);

/// <summary>A row of the model list. <paramref name="Command"/>: the row «Own .gguf file…».</summary>
public sealed record OptionRow(string Id, string Name, string? Detail, string? Size, string? Hint, bool Checked,
    string? State, string? Figure, bool Active, bool Command);

public sealed record OptionGroup(string Title, IReadOnlyList<OptionRow> Rows);

/// <summary>The recommended (or chosen) model at the top of the step «Model».</summary>
public sealed record RecommendedView(string Title, string Name, string Caption, Command? Button, string? Disk,
    IReadOnlyList<string> Captions);

public sealed record SwitchOfferView(string Text, string Name, string? Now, Command Take, Command Later);

/// <summary>Under the list: the chosen model that waits, the disk, a warning, the recommendation and its action.</summary>
public sealed record RecommendLineView(string? PickedWaits, Command? PickedButton, string? Disk, string? Warning,
    string RecName, Command? Take);

/// <summary>A model that downloads: its whole percent, null before its size is known.</summary>
public readonly record struct RowProgress(int? Percent);

public sealed record DownloadView(string Title, string? Caption, int? Percent, string? PercentLabel,
    IReadOnlyList<string> Stats, IReadOnlyList<Command> Commands, IReadOnlyList<Note> Notes, bool NextWhileDownloading);

public static class WizardModel
{
    public const string ChooseFileId = "choose-file";

    /// <summary>The steps (app/ui/src/main.tsx, <c>STEPS</c>).</summary>
    public static IReadOnlyList<string> Steps => UiStep.WizardSteps;

    /// <summary>
    /// Whether the window opens with the wizard: a wizard step of the test variable always, no step while the wizard was not
    /// gone through (main.tsx: <c>mode</c>), a settings section never.
    /// </summary>
    public static bool OpensWizard(UiStep? step, bool wizardDone) => step is null ? !wizardDone : !step.Settings;

    /// <summary>The step the wizard opens at: the test variable's step, the first one when opened again from the settings.</summary>
    public static int StartIndex(UiStep? step, bool fromSettings) =>
        fromSettings || step is not { Settings: false } ? 0 : Math.Max(0, UiStep.WizardSteps.IndexOf(step.Name));

    private static int IndexOf(this IReadOnlyList<string> list, string value)
    {
        for (var i = 0; i < list.Count; i++)
            if (list[i] == value)
                return i;
        return -1;
    }

    /// <summary>«Next» of the step «Model» waits until a model is there or coming.</summary>
    public static bool ModelStepDone(FlowState? s)
    {
        if (s is null)
            return false;
        var chosen = s.Rows.FirstOrDefault(m => m.Selected);
        if (chosen is not null)
            return chosen.OnDisk || chosen.Downloading;
        if (s.Stage is "download" or "speed_probe" or "ready")
            return true;
        return s.Rows.Any(m => m.OnDisk || m.Downloading) || s.OwnFile is not null;
    }

    /// <summary>Whole percent of the running download (<c>State::percent</c>).</summary>
    public static int? Percent(FlowState s) =>
        s.Progress is { AllTotal: > 0 } p ? (int)(Math.Min(p.AllReceived, p.AllTotal) * 100 / p.AllTotal) : null;

    /// <summary>Null while the model does not download; inside, the percent or null before its size is known.</summary>
    public static RowProgress? RowPercent(FlowState s, ModelRow m)
    {
        if (!m.Downloading)
            return null;
        var p = s.Progress;
        if (p is null || p.Item != m.Id || p.ItemTotal == 0)
            return new RowProgress(null);
        return new RowProgress((int)(Math.Min(p.ItemReceived, p.ItemTotal) * 100 / p.ItemTotal));
    }

    /// <summary>The three keys of «What it is» and «Try it» as assigned now.</summary>
    public static IReadOnlyList<KeyRow> KeyRows(Fmt f, WizardSettings b)
    {
        KeyRow Row(Chord? c, string label) => new(c is null ? [] : Keys.Caps(c, f.T("keyAboveTab")), f.T(label));
        return [Row(b.AcceptWord, "key_word"), Row(b.AcceptAll, "key_whole"), Row(b.Rewrite, "key_rewrite")];
    }

    public static IReadOnlyList<Fact> ComputerFacts(Hardware hw, Fmt f)
    {
        var cards = hw.Gpus.Where(g => g.Kind != "Integrated").ToList();
        var facts = new List<Fact> { new(f.T("processor"), hw.Cpu.Name), new(f.T("memory"), f.Memory(hw.Memory.TotalBytes)) };
        if (cards.Count == 0)
            facts.Add(new(f.T("videoCard"), f.T("noCard")));
        for (var i = 0; i < cards.Count; i++)
            facts.Add(new(cards.Count > 1 ? $"{f.T("videoCard")} {i + 1}" : f.T("videoCard"),
                $"{cards[i].Name}, {f.Memory(cards[i].DedicatedMemoryBytes)} {f.T("videoMemory")}"));
        if (hw.Power == "Battery")
            facts.Add(new(f.T("power"), f.T("battery")));
        return facts;
    }

    private static readonly HashSet<string> BaseModels =
    [
        "qwen3-0.6b-base", "qwen3-1.7b-base", "qwen3-4b-base", "qwen3-8b-base", "qwen3-30b-a3b-base", "gemma-3-270m",
        "gemma-3-1b-pt", "gemma-3-4b-pt", "smollm3-3b-base", "ministral-3-3b-base", "gemma-4-e2b-base",
        "gemma-4-e4b-base", "gemma-4-26b-a4b-base",
    ];

    /// <summary>The hint of a catalog model (i18n.ts, <c>modelHint</c>); null for an id without one.</summary>
    public static string? ModelHint(string id, Fmt f)
    {
        var key = "ModelHint_" + id.Replace('.', '_');
        var text = f.T(key);
        return text == key ? null : $"{f.T(BaseModels.Contains(id) ? "hintBase" : "hintInstruct")} {text}";
    }

    private static (string? State, string? Figure, bool Active) RowState(bool? fits, double? p95, bool? keepsUp, bool inUse,
        bool onDisk, RowProgress? downloading, bool chosenByUser, Fmt f)
    {
        if (downloading is not null)
            return (f.T("st_downloading"), downloading.Value.Percent is { } d ? f.Percent(d) : null, true);
        if (fits == false)
            return (f.T("st_noFit"), null, false);
        if (chosenByUser && !onDisk)
            return (f.T("st_notOnDisk"), null, false);
        if (onDisk && p95 is { } ms && keepsUp is { } k)
            return (f.T(k ? "st_keepsUp" : "st_slow"), f.Millis(ms), false);
        if (onDisk)
            return (f.T("st_onDisk"), null, false);
        if (inUse)
            return (f.T("st_inUse"), null, false);
        return chosenByUser ? (f.T("st_chosen"), null, false) : (null, null, false);
    }

    /// <summary>The sections of the model list (<see cref="Settings.ModelSections"/>): «Recommended»,
    /// «Other Models», then «Custom Models» with the own file and the command to pick one; filtered by
    /// <paramref name="query"/> as OptionList filters (the name contains it, the command row stays).</summary>
    public static IReadOnlyList<OptionGroup> Groups(FlowState s, Fmt f, string query)
    {
        var q = query.Trim().ToLowerInvariant();
        bool Match(string name) => name.ToLowerInvariant().Contains(q, StringComparison.Ordinal);
        var userChose = s.Rows.Any(m => m.Selected) || s.OwnFile is not null;
        var auto = s.Rows.FirstOrDefault(m => m.InUse) ?? s.Rows.FirstOrDefault(m => m.Downloading);
        var groups = new List<OptionGroup>();
        foreach (var key in Settings.ModelSections.Catalog)
        {
            var rows = s.Rows.Where(m => Settings.ModelSections.Of(m.InTable) == key && Match(m.Name)).Select(m =>
            {
                var (state, figure, active) = RowState(m.Fits, m.P95Ms, m.KeepsUp, m.InUse, m.OnDisk, RowPercent(s, m), m.Selected, f);
                return new OptionRow(m.Id, m.Name, null, f.Bytes(m.SizeBytes), ModelHint(m.Id, f),
                    m.Selected || (!userChose && m.Id == auto?.Id), state, figure, active, false);
            }).ToList();
            if (rows.Count > 0)
                groups.Add(new OptionGroup(f.T(key), rows));
        }
        var tail = new List<OptionRow>();
        if (s.OwnFile is { } own && Match(own.Name))
        {
            var (state, figure, active) = RowState(own.Fits, own.P95Ms, own.KeepsUp, own.InUse, true, null, true, f);
            tail.Add(new OptionRow(own.Id, own.Name, own.Path, own.SizeBytes > 0 ? f.Bytes(own.SizeBytes) : null, null, true,
                state, figure, active, false));
        }
        tail.Add(new OptionRow(ChooseFileId, f.T("ownFile"), null, null, null, false, null, null, false, true));
        groups.Add(new OptionGroup(f.T(Settings.ModelSections.Custom), tail));
        return groups;
    }

    private static string NameOf(FlowState s, string id) => s.Rows.FirstOrDefault(m => m.Id == id)?.Name ?? id;

    /// <summary>Why a model is not downloaded or a smaller one was taken.</summary>
    public static string? DiskNote(FlowState s, Fmt f)
    {
        if (s.Disk is not { } d)
            return null;
        var head = $"{f.T("diskShort")} {NameOf(s, d.Model)}: {f.T("diskNeed")} {f.Bytes(d.NeedBytes)}, {f.T("diskFree")} {f.Bytes(d.FreeBytes)}.";
        var userOwn = s.Rows.Any(m => m.Selected && m.Id == d.Model);
        var tail = d.Taken is not null ? $"{f.T("diskTaken")} {NameOf(s, d.Taken)}." : f.T(userOwn ? "diskUser" : "diskNone");
        return $"{head} {tail}";
    }

    public static SwitchOfferView? SwitchOffer(FlowState s, Fmt f)
    {
        if (s.Rows.FirstOrDefault(m => m.Id == s.SwitchOffer) is not { } rec)
            return null;
        var take = rec.OnDisk ? f.T("recTakeSelect") : $"{f.T("recTakeDownload")} ({f.Bytes(rec.SizeBytes)})";
        return new SwitchOfferView(f.T("offerText"), $"{rec.Name} · {f.Bytes(rec.SizeBytes)}",
            s.ModelName is null ? null : $"{f.T("offerNow")} {s.ModelName}",
            new Command(take, "choose_recommended"), new Command(f.T("offerLater"), "dismiss_recommended"));
    }

    private static string ChosenWaitsText(FlowState s, ModelRow chosen, Fmt f) =>
        s.Model is not null && s.Model != chosen.Id && s.ModelName is not null
            ? $"{f.T("chosenWaits")} {s.ModelName}."
            : f.T("chosenWaitsNone");

    /// <summary>The recommended model of the wizard, or the one chosen in the list, with the one button that
    /// downloads it when it is neither here nor coming. Null without a recommendation.</summary>
    public static RecommendedView? Recommended(FlowState s, Fmt f)
    {
        if (s.Rows.FirstOrDefault(m => m.Id == s.Recommended) is not { } rec)
            return null;
        var chosen = s.Rows.FirstOrDefault(m => m.Selected);
        var waiting = s.Stage == "not_downloaded";
        var shown = chosen ?? (waiting ? s.Rows.FirstOrDefault(m => m.Id == s.Pending) : null) ?? rec;
        var pct = RowPercent(s, shown);
        var chosenWaits = chosen is not null && !chosen.OnDisk && pct is null;
        string? status = null;
        if (pct is not null)
            status = pct.Value.Percent is { } p ? $"{f.T("st_downloading")} {f.Percent(p)}" : f.T("st_downloading");
        else if (shown.OnDisk)
            status = shown.P95Ms is { } ms && shown.KeepsUp is { } k ? $"{f.T(k ? "st_keepsUp" : "st_slow")}, {f.Millis(ms)}" : f.T("st_onDisk");
        else if (chosenWaits)
            status = f.T("st_notOnDisk");
        string? cmd = null;
        if (chosen is not null)
            cmd = chosenWaits ? "download_chosen" : null;
        else if (waiting)
            cmd = "start_download";
        else if (pct is null && !shown.OnDisk)
            cmd = "resume_download";
        var title = chosen is not null && chosen.Id != rec.Id ? "yourChoiceTitle" : shown.Id == rec.Id ? "recTitle" : "diskTitle";
        var captions = new List<string>();
        if (s.OwnFile is { } own)
            captions.Add($"{f.T("yourChoice")}: {own.Name}");
        if (chosenWaits)
            captions.Add(ChosenWaitsText(s, chosen!, f));
        if (pct is not null)
            captions.Add(f.T("nextWhileDownloading"));
        if (waiting && chosen is null)
            captions.Add(f.T("notDownloadedLead"));
        return new RecommendedView(f.T(title), shown.Name,
            string.Join(" · ", new[] { f.Bytes(shown.SizeBytes), status }.Where(x => x is not null)),
            cmd is null ? null : new Command($"{f.T("recDownload")} ({f.Bytes(shown.SizeBytes)})", cmd), DiskNote(s, f), captions);
    }

    /// <summary>Under the open list in the wizard (where the button «Download the model» is not offered).</summary>
    public static RecommendLineView? RecommendLine(FlowState s, Fmt f)
    {
        if (s.Rows.FirstOrDefault(m => m.Id == s.Recommended) is not { } rec)
            return null;
        var picked = s.Rows.FirstOrDefault(m => m.Selected);
        var pickedWaits = picked is { OnDisk: false, Downloading: false } ? picked : null;
        (string Id, bool? Fits, bool? KeepsUp)? chosen = picked is not null ? (picked.Id, picked.Fits, picked.KeepsUp)
            : s.OwnFile is { } o ? (o.Id, o.Fits, o.KeepsUp) : null;
        var inUse = s.Rows.FirstOrDefault(m => m.InUse);
        var current = chosen ?? (inUse is null ? null : (inUse.Id, inUse.Fits, inUse.KeepsUp));
        string? warning = null;
        if (current is { } c && c.Id != rec.Id)
            warning = c.Fits == false ? f.T("recWarnFit") : c.KeepsUp == false ? f.T("recWarnSlow") : null;
        Command? take = chosen is { } ch && ch.Id != rec.Id
            ? new Command(rec.OnDisk || rec.Downloading ? f.T("recTakeSelect") : $"{f.T("recTakeDownload")} ({f.Bytes(rec.SizeBytes)})", "choose_recommended")
            : null;
        return new RecommendLineView(
            pickedWaits is null ? null : ChosenWaitsText(s, pickedWaits, f),
            pickedWaits is null ? null : new Command($"{f.T("recDownload")} ({f.Bytes(pickedWaits.SizeBytes)})", "download_chosen"),
            DiskNote(s, f), warning, rec.Name, take);
    }

    /// <summary>The step «Download» (screens/Download.tsx).</summary>
    public static DownloadView Download(FlowState s, Fmt f, string? error)
    {
        var p = s.Progress;
        var pct = Percent(s);
        var model = p is null ? null : s.Rows.FirstOrDefault(m => m.Id == p.Item);
        var running = p is not null && s.Stage is "download" or "libraries";
        string title;
        string? caption = null;
        if (running)
        {
            title = model?.Name ?? (s.Stage == "libraries" ? f.T("librariesDownload") : p!.Item);
            caption = p!.Unpacking ? f.T("unpacking") : model is not null ? f.T("downloading") : p.Item;
        }
        else
        {
            title = f.T("stage_" + s.Stage);
            if (s.Stage == "ready" && s.ModelName is not null)
            {
                title = s.ModelName;
                caption = string.Join(", ", new[] { f.T("stage_ready"), s.Accelerator is null ? null : f.T("accelerator_" + s.Accelerator) }
                    .Where(x => x is not null));
            }
        }
        var stats = new List<string>();
        if (running)
        {
            stats.Add(f.ReceivedOf(p!.AllReceived, p.AllTotal));
            if (!p.Unpacking && p.BytesPerS is { } r)
                stats.Add(f.Rate(r));
            if (!p.Unpacking && p.EtaS is { } eta)
                stats.Add(f.RemainingSentence(eta));
        }
        var commands = new List<Command>();
        if (running)
            commands.Add(new(f.T("stop"), "cancel_download"));
        if (s.Stage == "cancelled")
            commands.Add(new(f.T("resume"), "resume_download"));
        var pending = s.Stage == "not_downloaded" ? s.Rows.FirstOrDefault(m => m.Id == s.Pending) : null;
        if (pending is not null)
        {
            title = pending.Name;
            caption = f.T("stage_not_downloaded");
            commands.Add(new($"{f.T("recDownload")} ({f.Bytes(pending.SizeBytes)})", "start_download"));
        }
        if (s.Stage == "error")
            commands.Add(new(f.T("retry"), "resume_download"));
        var notes = new List<Note>();
        if (s.Retrying is { } retry)
            notes.Add(new($"{f.T("retrying")}: {retry.Reason}", true));
        if (s.DownloadNext is not null && s.Stage == "download")
            notes.Add(new(f.T("nextLighter"), false));
        if (s.Problem is not null && s.Stage == "error")
            notes.Add(new($"{f.T("problem")}: {s.Problem}", true));
        if (DiskNote(s, f) is { } disk)
            notes.Add(new(disk, true));
        if (s.UserChoiceProblem is not null)
            notes.Add(new($"{f.T("userChoiceProblem")}: {s.UserChoiceProblem}", true));
        if (error is not null)
            notes.Add(new(error, true));
        return new DownloadView(title, caption, running ? pct : null, pct is { } x ? f.Percent(x) : null, stats, commands, notes,
            s.Stage != "ready");
    }

    /// <summary>The step «Done» (screens/Done.tsx).</summary>
    public static IReadOnlyList<string> DoneLines(FlowState? s, Fmt f)
    {
        var lines = new List<string> { f.T("done_icon"), f.T("done_settings") };
        if (s?.Stage == "not_downloaded")
            lines.Add(f.T("done_notDownloaded"));
        else if (s?.Stage != "ready")
            lines.Add(f.T("done_download"));
        return lines;
    }
}
