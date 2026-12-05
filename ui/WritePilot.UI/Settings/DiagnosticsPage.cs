using System.Text.Json;
using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// Diagnostics (Diagnostics.tsx): updates (as in General, without the automatic switch), the application log
/// (<c>get_log_path</c>, <c>read_app_log</c>, <c>open_log_folder</c>), sending diagnostics (<c>remote_diagnostics</c>,
/// two buttons while the choice is unconfirmed; <c>get_telemetry_status</c>), every link of the suggestion loop
/// (<c>get_diagnostics</c>, read again every second while the page is open), the first run and this computer (the
/// event <c>state</c>).
/// </summary>
internal sealed class DiagnosticsPage : SettingsPage
{
    private const int PollMs = 1000;

    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _poll;
    private JsonNode? _d, _telemetry, _state;
    private bool _reading;

    private readonly Facts _reportFacts = new(), _loopFacts = new(), _firstRunFacts = new(), _computerFacts = new();
    private readonly Notes _loopNotes = new(), _firstRunNotes = new();
    private readonly TextBlock _off = new() { TextWrapping = TextWrapping.Wrap };
    private StackPanel _firstRun = null!, _computer = null!;

    // the log
    private readonly TextBlock _path = new() { IsTextSelectionEnabled = true, TextWrapping = TextWrapping.Wrap, FontFamily = new FontFamily("Cascadia Mono, Consolas") };
    private readonly Button _openLog = new(), _refreshLog = new() { Content = S("dg_refresh_log") }, _openFolder = new() { Content = S("dg_open_log_folder") };
    private readonly TextBlock _truncated = new() { Text = S("dg_log_truncated") }, _empty = new() { Text = S("dg_log_empty") };
    private readonly TextBox _log = new() { IsReadOnly = true, AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, IsSpellCheckEnabled = false, Height = 260, FontFamily = new FontFamily("Cascadia Mono, Consolas") };
    private readonly InfoBar _logError = new() { Severity = InfoBarSeverity.Error, IsClosable = false };
    private string? _logPath;
    private JsonNode? _logShown;
    private bool _logPending;
    private SettingsCard _logCard = null!;
    private int _logRequest;

    protected override string TitleKey => "sec_diagnostics";

    protected override void Build()
    {
        BuildLog();
        BuildReporting();

        var pipeline = Group(S("dg_pipeline"));
        _off.Margin = new Thickness(16, 8, 16, 8);
        pipeline.Children.Add(_off);
        pipeline.Children.Add(_loopFacts.Panel);
        pipeline.Children.Add(_loopNotes.Panel);

        _firstRun = Group(S("dg_firstrun"));
        _firstRun.Children.Add(_firstRunFacts.Panel);
        _firstRun.Children.Add(_firstRunNotes.Panel);
        _computer = Group(S("computer"));
        _computer.Children.Add(_computerFacts.Panel);

        _poll = DispatcherQueue.CreateTimer();
        _poll.Interval = TimeSpan.FromMilliseconds(PollMs);
        _poll.Tick += (_, _) => _ = Read();
        // the first frame from what the window read on opening: no section grows when the first answers come
        _d = SettingsHost.LastNode("get_diagnostics");
        _telemetry = SettingsHost.LastNode("get_telemetry_status");
        _logPath = J.Str(SettingsHost.LastNode("get_log_path"));
        ShowPipeline();
        if (SettingsHost.State is { } state)
            OnState(state);
        else
        {
            ShowFirstRun();
            _ = LoadState();
        }
        ShowLog();
        _ = LoadLogPath();
    }

    protected override void OnAttach()
    {
        SettingsHost.StateChanged += OnState;
        _ = Read();
        _poll?.Start();
    }

    protected override void OnDetach()
    {
        SettingsHost.StateChanged -= OnState;
        _poll?.Stop();
        _logRequest++;
    }

    private static async Task<JsonNode?> Call(string cmd)
    {
        if (App.Pipe is not { } pipe)
            return null;
        return JsonNode.Parse((await pipe.CallAsync(cmd)).GetRawText());
    }

    /// <summary>A read of the page that the next opening starts from (kept in <see cref="SettingsHost"/>).</summary>
    private static async Task<JsonNode?> CallKept(string cmd)
    {
        if (App.Pipe is not { } pipe)
            return null;
        var v = await pipe.CallAsync(cmd);
        SettingsHost.Remember(cmd, v);
        return JsonNode.Parse(v.GetRawText());
    }

    /// <summary>The loop and the reporting state, as the former web window read them every second (errors leave the last view).</summary>
    private async Task Read()
    {
        if (_reading)
            return;
        _reading = true;
        try
        {
            try { _d = await CallKept("get_diagnostics"); } catch (Exception e) when (e is CommandException or ServerGoneException or JsonException) { }
            try { _telemetry = await CallKept("get_telemetry_status"); } catch (Exception e) when (e is CommandException or ServerGoneException or JsonException) { }
        }
        finally
        {
            _reading = false;
        }
        ShowPipeline();
        RefreshNow();
    }

    // ---- reporting ----

    private void BuildReporting()
    {
        var g = Group(S("dg_reporting"));
        bool Unconfirmed() => J.Bool(Session.Settings["remote_diagnostics_unconfirmed"]);
        var toggle = Toggle(() => J.Bool(Session.Settings["remote_diagnostics"]) && !Unconfirmed(), on => Session.Save("remote_diagnostics", on));
        var choose = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        choose.Children.Add(Button(S("dg_send_choose_on"), () => Session.Save("remote_diagnostics", true)));
        choose.Children.Add(Button(S("dg_send_choose_off"), () => Session.Save("remote_diagnostics", false)));
        AutomationProperties.SetName(choose, S("dg_send_diagnostics"));
        var content = new Grid();
        content.Children.Add(toggle);
        content.Children.Add(choose);
        Card(g, S("dg_send_diagnostics"), S("dg_send_diagnostics_detail"), content);
        AutomationProperties.SetName(toggle, S("dg_send_diagnostics"));
        var unconfirmedNote = Note(g, S("dg_send_unconfirmed"), problem: true);
        g.Children.Add(_reportFacts.Panel);
        Bind(() =>
        {
            var u = Unconfirmed();
            toggle.Visibility = u ? Visibility.Collapsed : Visibility.Visible;
            choose.Visibility = unconfirmedNote.Visibility = u ? Visibility.Visible : Visibility.Collapsed;
            _reportFacts.Show([new(S("dg_report_status"), ReportStatus()), new(S("dg_report_last"), LastSent())]);
        });
    }

    private string ReportStatus()
    {
        if (_telemetry is not { } t)
            return S("dg_report_unknown");
        var state = J.Str(t["state"]);
        return state == "paused" ? S("dg_report_paused")
            : !J.Bool(t["enabled"]) ? S("dg_report_disabled")
            : state == "retry" ? S("dg_report_retry")
            : J.Bool(t["pending"]) ? S("dg_report_pending")
            : S($"dg_report_{state}");
    }

    private string LastSent()
    {
        if (J.Num(_telemetry?["last_sent_ms"]) is not { } ms)
            return S("dg_none_yet");
        var at = DateTimeOffset.FromUnixTimeMilliseconds((long)ms).LocalDateTime;
        var c = Format.Culture(Ru);
        return $"{at.ToString("d", c)} {at.ToString("T", c)}";
    }

    // ---- the suggestion loop ----

    private string Span(double ms) => SectionText.Span(ms, Ru, S);

    private string Millis(double ms) => Format.Millis(ms, Ru, S("ms"));

    private void ShowPipeline()
    {
        var d = _d;
        var running = J.Str(d?["loop_state"]) == "running";
        _off.Visibility = d is not null && !running ? Visibility.Visible : Visibility.Collapsed;
        _loopFacts.Panel.Visibility = running ? Visibility.Visible : Visibility.Collapsed;
        if (d is null)
        {
            _loopNotes.Show([]);
            return;
        }
        if (!running)
        {
            var reason = J.Str(d["loop_state"]) switch { "no_model" => "dg_no_model", "not_started" => "dg_not_started", _ => "dg_config" };
            _off.Inlines.Clear();
            _off.Inlines.Add(new Microsoft.UI.Xaml.Documents.Run { Text = S("dg_off"), FontWeight = Microsoft.UI.Text.FontWeights.SemiBold });
            _off.Inlines.Add(new Microsoft.UI.Xaml.Documents.Run { Text = $": {S(reason)}" });
            _loopNotes.Show(J.Str(d["loop_problem"]) is { } p ? [(p, true)] : []);
            return;
        }
        var facts = new List<Fact>();
        if (d["engine"] is JsonObject engine)
        {
            var device = J.Str(engine["device"]) ?? (J.Str(engine["accelerator"]) is { } a ? S($"accelerator_{a}") : null);
            facts.Add(new(S("dg_engine"), Format.JoinAfterComma([S($"eng_{J.Str(engine["state"])}"), device], Ru)));
        }
        if (d["hook"] is JsonObject hook)
            facts.Add(new(S("dg_hook"), S($"hook_{J.Str(hook["state"])}")));
        if (d["field"] is JsonObject field)
        {
            facts.Add(new(S("dg_app"), J.Str(field["app"]) ?? ""));
            if (J.Str(field["domain"]) is { } domain)
                facts.Add(new(S("dg_site"), domain));
            facts.Add(new(S("dg_level"), S($"level_{J.Str(field["level"])}")));
            facts.Add(new(S("dg_caret"), J.Bool(field["caret_known"]) ? S("caret_known") : S("caret_unknown")));
        }
        facts.Add(new(S("dg_last"), d["last_suggestion"] is JsonObject last
            ? $"{Span(J.Num(last["age_ms"]) ?? 0)} {S("dg_ago")}, {S("dg_in")} {Millis(J.Num(last["latency_ms"]) ?? 0)}"
            : S("dg_none_yet")));
        facts.Add(new(S("dg_silence"), !J.Bool(d["silence_known"]) ? S("dg_silence_unknown") : J.Str(d["silence"]) ?? S("dg_silence_on")));
        var access = d["accessibility"] as JsonObject;
        if (J.Bool(access?["accessibility_off"]))
            facts.Add(new(S("dg_access"), $"{S("dg_access_off")} {J.Str(access!["app"])}"));
        if (J.Bool(access?["setup_needed"]))
            facts.Add(new(S("dg_access"), $"{S("dg_access_editor")} {J.Str(access!["app"])}"));
        var store = d["store"] as JsonObject;
        if (store is not null)
            facts.Add(new(S("dg_store"), S($"store_{J.Str(store["state"])}")));
        _loopFacts.Show(facts);

        var notes = new List<(string, bool)>();
        if (J.Str(d["engine"]?["reason"]) is { } er)
            notes.Add(($"{S("dg_reason")}: {er}", J.Str(d["engine"]?["state"]) != "ready"));
        if (J.Str(d["hook"]?["reason"]) is { } hr)
            notes.Add(($"{S("dg_hook")}: {hr}", J.Str(d["hook"]?["state"]) == "unavailable"));
        if (J.Bool(d["input_withheld"]))
            notes.Add((S("dg_input_withheld"), true));
        if (d["input_failed"] is JsonObject failed)
            notes.Add(($"{S("dg_input_failed")}, {Span(J.Num(failed["age_ms"]) ?? 0)} {S("dg_ago")}: {J.Str(failed["error"])}", true));
        if (access is not null)
            notes.Add((J.Bool(access["setup_needed"]) ? S("dg_access_how_editor") : S("dg_access_how_chromium"), true));
        if (store is not null && J.Str(store["state"]) != "ready")
            notes.Add(($"{S("dg_store")}: {J.Str(store["reason"]) ?? S($"store_{J.Str(store["state"])}")}. {S("pers_store_fix")}", true));
        if (d["screen_problem"] is JsonObject screen)
            notes.Add(($"{S("dg_screen_problem")}, {Span(J.Num(screen["age_ms"]) ?? 0)} {S("dg_ago")}: {J.Str(screen["reason"])}", true));
        _loopNotes.Show(notes);
    }

    // ---- the first run and this computer ----

    private async Task LoadState()
    {
        if (await SettingsHost.LoadStateAsync() is { } s)
            OnState(s);
    }

    private void OnState(JsonElement payload)
    {
        _state = JsonNode.Parse(payload.GetRawText());
        ShowFirstRun();
        var hardware = _state?["hardware"] is JsonObject ? FlowState.Parse(payload).Hardware : null;
        _computer.Visibility = hardware is null ? Visibility.Collapsed : Visibility.Visible;
        if (hardware is not null)
            _computerFacts.Show(WizardModel.ComputerFacts(hardware, new Fmt(S, Strings.Language[..2])));
    }

    private void ShowFirstRun()
    {
        var s = _state;
        _firstRun.Visibility = s is null ? Visibility.Collapsed : Visibility.Visible;
        if (s is null)
        {
            _computer.Visibility = Visibility.Collapsed;
            return;
        }
        var facts = new List<Fact> { new(S("dg_stage"), S($"stage_{J.Str(s["stage"])}")) };
        if (J.Str(s["model_name"]) is { Length: > 0 } name)
            facts.Add(new(S("dg_model"), name));
        if (J.Str(s["accelerator"]) is { Length: > 0 } accel)
            facts.Add(new(S("dg_accel"), S($"accelerator_{accel}")));
        if (J.Str(s["model"]) is { Length: > 0 })
        {
            var row = J.Objects(s["models"]).FirstOrDefault(m => J.Bool(m["in_use"]))
                ?? (J.Bool(s["own_file"]?["in_use"]) ? s["own_file"] as JsonObject : null);
            var keeps = J.NBool(s["keeps_up"]);
            facts.Add(new(S("dg_keeps"), keeps is null ? S("dg_not_measured") : keeps.Value ? S("yes") : S("no")));
            facts.Add(new(S("dg_measure"), J.Num(row?["p95_ms"]) is { } p95 ? Millis(p95) : S("dg_not_measured")));
            facts.Add(new(S("dg_target"), Millis(J.Num(s["target_p95_ms"]) ?? 0)));
        }
        _firstRunFacts.Show(facts);
        var notes = new List<(string, bool)>();
        if (J.Str(s["problem"]) is { Length: > 0 } problem && J.Str(s["stage"]) == "error")
            notes.Add(($"{S("problem")}: {problem}", true));
        if (J.Str(s["user_choice_problem"]) is { Length: > 0 } choice)
            notes.Add(($"{S("userChoiceProblem")}: {choice}", true));
        _firstRunNotes.Show(notes);
    }

    // ---- the log (LogAccess) ----

    private void BuildLog()
    {
        // a card with the name, the description and the actions; under it a card with the path and the log
        // in a monospace box of a fixed height that scrolls inside, so a new read never moves the page
        var g = Group(S("dg_log"));
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        Card(g, S("dg_log"), S("dg_log_detail"), buttons);
        var box = new StackPanel { Spacing = 8 };
        AutomationProperties.SetName(_path, S("dg_log"));
        _path.Style = StyleOf("CaptionTextBlockStyle");
        box.Children.Add(_path);
        _openLog.Click += (_, _) =>
        {
            if (_logShown is null)
                _ = OpenLog(false);
            else
                CloseLog();
        };
        _refreshLog.Click += (_, _) => _ = OpenLog(false);
        _openFolder.Click += (_, _) => _ = OpenLog(true);
        buttons.Children.Add(_openLog);
        buttons.Children.Add(_refreshLog);
        buttons.Children.Add(_openFolder);
        _truncated.Style = _empty.Style = StyleOf("CaptionTextBlockStyle");
        AutomationProperties.SetLiveSetting(_truncated, AutomationLiveSetting.Polite);
        AutomationProperties.SetLiveSetting(_empty, AutomationLiveSetting.Polite);
        box.Children.Add(_truncated);
        box.Children.Add(_empty);
        AutomationProperties.SetName(_log, S("dg_log_contents"));
        ScrollViewer.SetVerticalScrollBarVisibility(_log, ScrollBarVisibility.Auto);
        box.Children.Add(_log);
        box.Children.Add(_logError);
        _logCard = new SettingsCard { Content = box, ContentAlignment = ContentAlignment.Left, HorizontalContentAlignment = HorizontalAlignment.Stretch };
        g.Children.Add(_logCard);
    }

    private async Task LoadLogPath()
    {
        try
        {
            _logPath = J.Str(await CallKept("get_log_path"));
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or JsonException)
        {
            _logError.Message = e.Message;
            _logError.IsOpen = true;
        }
        ShowLog();
    }

    private async Task OpenLog(bool folder)
    {
        var id = ++_logRequest;
        _logPending = true;
        _logError.IsOpen = false;
        ShowLog();
        try
        {
            if (folder)
                await Call("open_log_folder");
            else if (await Call("read_app_log") is { } value && id == _logRequest)
                _logShown = value;
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or JsonException)
        {
            if (id == _logRequest)
            {
                _logError.Message = e.Message;
                _logError.IsOpen = true;
            }
        }
        finally
        {
            if (id == _logRequest)
                _logPending = false;
            ShowLog();
        }
    }

    private void CloseLog()
    {
        _logRequest++;
        _logShown = null;
        _logError.IsOpen = false;
        _logPending = false;
        ShowLog();
    }

    private void ShowLog()
    {
        var shown = _logShown is not null;
        _path.Text = _logPath ?? "";
        _path.Visibility = _logPath is null ? Visibility.Collapsed : Visibility.Visible;
        _logCard.Visibility = _logPath is null && !shown && !_logError.IsOpen ? Visibility.Collapsed : Visibility.Visible;
        _openLog.Content = shown ? S("dg_close_log") : S("dg_open_log");
        _openLog.IsEnabled = _logPath is not null && !(_logPending && !shown);
        _refreshLog.Visibility = shown ? Visibility.Visible : Visibility.Collapsed;
        _refreshLog.IsEnabled = !_logPending;
        _openFolder.IsEnabled = _logPath is not null && !_logPending;
        var text = J.Str(_logShown?["text"]) ?? "";
        _truncated.Visibility = shown && J.Bool(_logShown?["truncated"]) ? Visibility.Visible : Visibility.Collapsed;
        _empty.Visibility = shown && text.Length == 0 ? Visibility.Visible : Visibility.Collapsed;
        _log.Visibility = shown ? Visibility.Visible : Visibility.Collapsed;
        if (_log.Text != text)
            _log.Text = text;
    }

    /// <summary>Label–value rows (Facts.tsx) as settings cards, kept and updated in place so a reader keeps its place
    /// when the values change every second.</summary>
    private sealed class Facts
    {
        // One card of «name — value» rows instead of a card per fact.
        private readonly StackPanel _rows = new() { Spacing = 8 };

        public Border Panel { get; }

        private bool _hidden;

        /// <summary>A plain card (the fill, stroke and padding of a settings card) holding the rows on its
        /// whole width. Inside a <see cref="SettingsCard"/> the content took only its desired width, the star columns
        /// collapsed to it and the rows stood in a narrow strip on the left, a long value cut («WritePilot.UI.e…»).</summary>
        public Facts()
        {
            Panel = (Border)Microsoft.UI.Xaml.Markup.XamlReader.Load(
                "<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Padding='16,12,16,12' " +
                "CornerRadius='{ThemeResource ControlCornerRadius}' Background='{ThemeResource CardBackgroundFillColorDefaultBrush}' " +
                "BorderThickness='1' BorderBrush='{ThemeResource CardStrokeColorDefaultBrush}'/>");
            Panel.Child = _rows;
        }

        public void Show(IReadOnlyList<Fact> facts)
        {
            // no facts: no empty card (the loop's own visibility, set by the page, is left alone otherwise)
            if (facts.Count == 0 || _hidden)
            {
                _hidden = facts.Count == 0;
                Panel.Visibility = _hidden ? Visibility.Collapsed : Visibility.Visible;
            }
            while (_rows.Children.Count > facts.Count)
                _rows.Children.RemoveAt(_rows.Children.Count - 1);
            while (_rows.Children.Count < facts.Count)
            {
                // the name on the left (at most 2/5 of the card, wraps), the value fills the rest, wrapped and flush right
                var row = new Grid { ColumnSpacing = 24, ColumnDefinitions = { new ColumnDefinition { Width = new GridLength(2, GridUnitType.Star), MaxWidth = 320 }, new ColumnDefinition { Width = new GridLength(3, GridUnitType.Star) } } };
                row.Children.Add(new TextBlock { TextWrapping = TextWrapping.Wrap });
                var v = new TextBlock { IsTextSelectionEnabled = true, TextWrapping = TextWrapping.Wrap, TextAlignment = TextAlignment.Right, HorizontalAlignment = HorizontalAlignment.Stretch };
                Grid.SetColumn(v, 1);
                row.Children.Add(v);
                _rows.Children.Add(row);
            }
            for (var i = 0; i < facts.Count; i++)
            {
                var row = (Grid)_rows.Children[i];
                var label = (TextBlock)row.Children[0];
                var value = (TextBlock)row.Children[1];
                if (label.Text != facts[i].Label)
                    label.Text = facts[i].Label;
                if (value.Text != facts[i].Value)
                    value.Text = facts[i].Value;
                AutomationProperties.SetName(value, facts[i].Label);
            }
        }
    }

    /// <summary>Notices (Notice.tsx) rebuilt only when their texts change.</summary>
    private sealed class Notes
    {
        private List<(string, bool)> _shown = [];

        public StackPanel Panel { get; } = new() { Spacing = 4, Margin = new Thickness(0, 4, 0, 0) };

        public void Show(List<(string Text, bool Problem)> notes)
        {
            if (notes.SequenceEqual(_shown))
                return;
            _shown = notes;
            Panel.Children.Clear();
            foreach (var (text, problem) in notes)
                Note(Panel, text, problem);
        }
    }
}
