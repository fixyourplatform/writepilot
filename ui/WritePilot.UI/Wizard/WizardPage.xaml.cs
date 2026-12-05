using System.Text.Json;
using Microsoft.UI;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Navigation;
using Windows.Storage.Pickers;
using WritePilot.UI.Core;

namespace WritePilot.UI.Wizard;

/// <summary>How the wizard is opened: at the test variable's step, or again from the settings (then «Done» goes back to them).</summary>
public sealed record WizardStart(UiStep? Step, bool FromSettings);

/// <summary>
/// The first-run wizard (app/ui/src/main.tsx, <c>Wizard</c>): what it is, the model, its download, the
/// screen context, trying it, done. «Back» and «Next» move between the steps, the list on the left goes back only;
/// on «Model» «Next» waits until a model is there or coming. The state of the first run comes with <c>get_state</c>
/// and then the event <c>state</c>; every update sets the texts of the controls already there, so the download
/// moves without the page being rebuilt.
/// </summary>
public sealed partial class WizardPage : Page
{
    private static readonly (string Key, string Glyph)[] StepGlyphs =
        [("intro", ""), ("model", ""), ("download", ""), ("screen", ""), ("try", ""), ("done", "")];

    private readonly Fmt _f = new(Strings.Get, Strings.Language[..2]);
    private PipeClient? _pipe;
    private WizardStart _start = new(null, false);
    private int _step;
    private FlowState? _state;
    private bool _stateReceived;
    private WizardInfo? _wizard;
    private WizardSettings? _settings;
    private bool _screenAnswered;
    private bool _turnedOff;
    private bool _listOpen;
    private string? _error;
    private DispatcherQueueTimer? _doneTimer;
    private int _announcedTenth = -1;
    private int _scrolledRows;
    private string _keysShown = "";
    private string _factsShown = "";
    private bool _quietToggle;
    private string? _listLayout;
    private readonly List<RowView> _rows = [];

    public WizardPage()
    {
        InitializeComponent();
        StepPips.NumberOfPages = WizardModel.Steps.Count;
        // the entrance and reposition transitions of the settings sections, unless Windows turns animations off
        if (new Windows.UI.ViewManagement.UISettings().AnimationsEnabled)
            Column.ChildrenTransitions = new Microsoft.UI.Xaml.Media.Animation.TransitionCollection
            {
                new Microsoft.UI.Xaml.Media.Animation.EntranceThemeTransition { FromVerticalOffset = 50 },
                new Microsoft.UI.Xaml.Media.Animation.RepositionThemeTransition { IsStaggeringEnabled = false },
            };
        Unloaded += (_, _) => Stop();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e)
    {
        _start = e.Parameter as WizardStart ?? new WizardStart(e.Parameter as UiStep, false);
        _step = WizardModel.StartIndex(_start.Step, _start.FromSettings);
        _listOpen = _start.Step is { ToEnd: true } && !_start.FromSettings;
        foreach (var (key, glyph) in StepGlyphs)
            StepsNav.MenuItems.Add(new NavigationViewItem { Content = Strings.Get("step_" + key), Icon = new FontIcon { Glyph = glyph }, Tag = key });
        _pipe = App.Pipe;
        if (_pipe is not null)
            _pipe.Event += OnPipeEvent;
        Render();
        Announce(TitleText);
        _ = LoadAsync();
    }

    protected override void OnNavigatedFrom(NavigationEventArgs e) => Stop();

    private void Stop()
    {
        if (_pipe is not null)
            _pipe.Event -= OnPipeEvent;
        _pipe = null;
        _doneTimer?.Stop();
    }

    /// <summary>The pipe's reader thread: the state is read there and handed to the window thread.</summary>
    private void OnPipeEvent(string name, JsonElement payload)
    {
        if (name != "state")
            return;
        FlowState state;
        try
        {
            state = FlowState.Parse(payload);
        }
        catch (Exception e) when (e is JsonException or InvalidOperationException)
        {
            App.Log.Write("state_unreadable", App.Fields(("error", e.GetType().Name)));
            return; // a payload of another shape must not take the pipe's reader down
        }
        DispatcherQueue.TryEnqueue(() =>
        {
            _stateReceived = true;
            _state = state;
            Render();
        });
    }

    /// <summary>What the wizard opens with; a refusal shows «The window could not get its data» with «Try again».</summary>
    private async Task LoadAsync()
    {
        if (_pipe is not { } pipe)
            return;
        LoadBar.IsOpen = false;
        try
        {
            var settings = pipe.CallAsync("get_settings");
            var wizard = pipe.CallAsync("get_wizard");
            var state = await pipe.CallAsync("get_state");
            if (!_stateReceived) // a state that came as an event is as good as the answer, and newer
                _state = FlowState.Parse(state);
            _settings = WizardSettings.Parse(await settings);
            _wizard = WizardInfo.Parse(await wizard);
        }
        catch (Exception ex) when (ex is CommandException or JsonException or KeyNotFoundException or InvalidOperationException)
        {
            LoadBar.Message = $"{Strings.Get("loadFailed")} {ex.Message}";
            LoadBar.IsOpen = true;
        }
        catch (ServerGoneException)
        {
            return; // the app closes the window with its own message
        }
        Render();
    }

    private void Retry_Click(object sender, RoutedEventArgs e) => _ = LoadAsync();

    /// <summary>A command of the step; its error goes under the step as in the former web window. Null when it failed.</summary>
    private async Task<JsonElement?> Call(string cmd, object? args = null)
    {
        _error = null;
        if (_pipe is not { } pipe)
            return null;
        try
        {
            return await pipe.CallAsync(cmd, args);
        }
        catch (CommandException ex)
        {
            _error = ex.Message;
            Render();
            return null;
        }
        catch (ServerGoneException)
        {
            return null;
        }
    }

    private string Key => WizardModel.Steps[_step];

    private void Go(int to)
    {
        _error = null;
        _step = Math.Clamp(to, 0, WizardModel.Steps.Count - 1);
        Scroller.ChangeView(null, 0, null, true);
        Render();
        Announce(TitleText);
    }

    /// <summary>Tells the screen reader that a live region changed (the step title, the percent).</summary>
    private static void Announce(UIElement element) =>
        (FrameworkElementAutomationPeer.FromElement(element) ?? FrameworkElementAutomationPeer.CreatePeerForElement(element))
            ?.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);

    private void Render()
    {
        var key = Key;
        var last = _step == WizardModel.Steps.Count - 1;
        var ready = _state?.Stage == "ready";
        (string title, string? lead) = key switch
        {
            "intro" => ("introTitle", "introLead"),
            "model" => ("modelTitle", "modelLead"),
            "download" => ("downloadTitle", ready ? null : "noModelYet"),
            "screen" => ("screenTitle", "screenLead"),
            "try" => ("tryTitle", "tryLead"),
            _ => ("doneTitle", "doneLead"),
        };
        TitleText.Text = Strings.Get(title);
        LeadText.Text = lead is null ? "" : Strings.Get(lead);
        LeadText.Visibility = Show(lead is not null);
        IntroPanel.Visibility = Show(key == "intro");
        ModelPanel.Visibility = Show(key == "model" && _state is not null);
        DownloadPanel.Visibility = Show(key == "download" && _state is not null);
        ScreenPanel.Visibility = Show(key == "screen");
        TryPanel.Visibility = Show(key == "try");
        DonePanel.Visibility = Show(key == "done");

        BackButton.IsEnabled = _step > 0;
        StepPips.SelectedPageIndex = _step;
        NextButton.Content = Strings.Get(last ? "finish" : "next");
        NextButton.IsEnabled = key != "model" || WizardModel.ModelStepDone(_state);
        for (var i = 0; i < StepsNav.MenuItems.Count; i++)
            ((NavigationViewItem)StepsNav.MenuItems[i]).IsEnabled = i <= _step;
        if (StepsNav.MenuItems.Count > _step && !ReferenceEquals(StepsNav.SelectedItem, StepsNav.MenuItems[_step]))
            StepsNav.SelectedItem = StepsNav.MenuItems[_step];

        if (_settings is { } b)
            RenderKeys(WizardModel.KeyRows(_f, b));
        if (key == "model" && _state is { } s)
            RenderModel(s);
        else if (key == "download" && _state is { } d)
            RenderDownload(d);
        else if (key == "screen")
            RenderScreen();
        else if (key == "try")
            RenderTry(ready);
        else if (key == "done")
            RenderDone(ready);
        if (key == "done")
            StartDoneTimer();
        else
            _doneTimer?.Stop();
    }

    private static Visibility Show(bool on) => on ? Visibility.Visible : Visibility.Collapsed;

    private static void SetBar(InfoBar bar, string? text)
    {
        bar.Message = text ?? "";
        bar.IsOpen = text is not null;
    }

    /// <summary>Text lines in a panel, reusing the blocks already there.</summary>
    private void SetLines(StackPanel panel, IReadOnlyList<string> lines, string style)
    {
        while (panel.Children.Count > lines.Count)
            panel.Children.RemoveAt(panel.Children.Count - 1);
        while (panel.Children.Count < lines.Count)
            panel.Children.Add(new TextBlock { Style = (Style)Resources[style] });
        for (var i = 0; i < lines.Count; i++)
            ((TextBlock)panel.Children[i]).Text = lines[i];
    }

    private static void SetNotes(StackPanel panel, IReadOnlyList<Note> notes)
    {
        while (panel.Children.Count > notes.Count)
            panel.Children.RemoveAt(panel.Children.Count - 1);
        while (panel.Children.Count < notes.Count)
            panel.Children.Add(new InfoBar { IsClosable = false, IsOpen = true });
        for (var i = 0; i < notes.Count; i++)
        {
            var bar = (InfoBar)panel.Children[i];
            bar.Message = notes[i].Text;
            bar.Severity = notes[i].Problem ? InfoBarSeverity.Error : InfoBarSeverity.Informational;
        }
    }

    private void SetCommands(StackPanel panel, IReadOnlyList<Command> commands)
    {
        while (panel.Children.Count > commands.Count)
            panel.Children.RemoveAt(panel.Children.Count - 1);
        while (panel.Children.Count < commands.Count)
        {
            var button = new Button();
            button.Click += Command_Click;
            panel.Children.Add(button);
        }
        for (var i = 0; i < commands.Count; i++)
            SetButton((Button)panel.Children[i], commands[i]);
        panel.Visibility = Show(commands.Count > 0);
    }

    private static void SetButton(Button button, Command? command)
    {
        button.Visibility = Show(command is not null);
        if (command is null)
            return;
        button.Content = command.Label;
        button.Tag = command.Cmd;
    }

    private async void Command_Click(object sender, RoutedEventArgs e)
    {
        if (((Button)sender).Tag is string cmd)
            await Call(cmd);
    }

    /// <summary>The keys of «What it is» and «Try it», drawn as key caps; rebuilt only when the keys change.</summary>
    private void RenderKeys(IReadOnlyList<KeyRow> rows)
    {
        var sig = string.Join("|", rows.Select(r => string.Join("+", r.Keys) + "=" + r.Label));
        if (sig == _keysShown)
            return;
        _keysShown = sig;
        foreach (var panel in new[] { IntroKeys, TryKeys })
        {
            panel.Children.Clear();
            foreach (var r in rows)
                panel.Children.Add(KeyLine(r));
        }
    }

    private UIElement KeyLine(KeyRow row)
    {
        var line = new Grid { ColumnSpacing = 16 };
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(140) });
        line.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        var caps = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, VerticalAlignment = VerticalAlignment.Center };
        if (row.Keys.Count == 0)
            caps.Children.Add(new TextBlock { Text = Strings.Get("sc_unassigned"), Style = (Style)Resources["Muted"] });
        foreach (var k in row.Keys)
            caps.Children.Add(Settings.ShortcutsPage.Plate(k)); // the same key plate as Shortcuts and Home
        var keysSpoken = row.Keys.Count == 0 ? Strings.Get("sc_unassigned") : string.Join(" + ", row.Keys);
        AutomationProperties.SetName(line, $"{keysSpoken}: {row.Label}");
        var label = new TextBlock { Text = row.Label, Style = (Style)Resources["Line"], VerticalAlignment = VerticalAlignment.Center };
        Grid.SetColumn(label, 1);
        line.Children.Add(caps);
        line.Children.Add(label);
        return line;
    }

    private void RenderModel(FlowState s)
    {
        if (s.Hardware is { } hw)
        {
            var facts = WizardModel.ComputerFacts(hw, _f);
            var sig = string.Join("|", facts);
            if (sig != _factsShown)
            {
                _factsShown = sig;
                ComputerFacts.Children.Clear();
                foreach (var fact in facts)
                {
                    var cell = new StackPanel { Margin = new Thickness(0, 0, 24, 8) };
                    cell.Children.Add(new TextBlock { Text = fact.Label, Style = (Style)Resources["Caption"] });
                    cell.Children.Add(new TextBlock { Text = fact.Value, Style = (Style)Resources["Line"] });
                    ComputerFacts.Children.Add(cell);
                }
            }
        }
        ComputerCard.Visibility = Show(s.Hardware is not null);
        var notes = new List<Note>();
        if (s.UserChoiceProblem is not null)
            notes.Add(new($"{_f.T("userChoiceProblem")}: {s.UserChoiceProblem}", true));
        if (_error is not null)
            notes.Add(new(_error, true));
        SetNotes(ModelNotes, notes);

        var offer = WizardModel.SwitchOffer(s, _f);
        OfferCard.Visibility = Show(offer is not null);
        if (offer is not null)
        {
            OfferText.Text = offer.Text + " ";
            OfferName.Text = offer.Name;
            OfferNow.Text = offer.Now ?? "";
            OfferNow.Visibility = Show(offer.Now is not null);
            SetButton(OfferTake, offer.Take);
            SetButton(OfferLater, offer.Later);
        }

        var rec = WizardModel.Recommended(s, _f);
        RecCard.Visibility = Show(rec is not null);
        ListToggle.Visibility = Show(rec is not null);
        if (rec is not null)
        {
            RecTitle.Text = rec.Title;
            RecName.Text = rec.Name;
            RecCaption.Text = rec.Caption;
            SetButton(RecButton, rec.Button);
            SetBar(RecDisk, rec.Disk);
            SetLines(RecCaptions, rec.Captions, "Caption");
            ListToggle.Content = Strings.Get(_listOpen ? "hideModels" : "allModels");
        }
        var showList = _listOpen || rec is null;
        ListPanel.Visibility = Show(showList);
        if (!showList)
            return;
        RenderList(s);
        var line = WizardModel.RecommendLine(s, _f);
        RecLine.Visibility = Show(line is not null);
        if (line is not null)
        {
            PickedRow.Visibility = Show(line.PickedWaits is not null);
            PickedText.Text = line.PickedWaits ?? "";
            SetButton(PickedButton, line.PickedButton);
            SetBar(LineDisk, line.Disk);
            SetBar(LineWarning, line.Warning);
            LineRecName.Text = line.RecName;
            SetButton(LineTake, line.Take);
        }
        // The test step model-end: the list scrolled to its end once it is there, again when more rows come.
        var rows = s.Rows.Count + (s.Recommended is null ? 0 : 1);
        if (_start.Step is { ToEnd: true } && !_start.FromSettings && rows > 0 && rows != _scrolledRows)
        {
            _scrolledRows = rows;
            Scroller.UpdateLayout();
            Scroller.ChangeView(null, Scroller.ScrollableHeight, null, true);
        }
    }

    /// <summary>The list in place: the rows of the same models update their texts, another set of rows is laid anew.</summary>
    private void RenderList(FlowState s)
    {
        var groups = WizardModel.Groups(s, _f, SearchBox.Text);
        // Group titles are items of their own that cannot be focused or clicked; the arrow keys pass over them.
        var layout = string.Join("|", groups.Select(g => g.Title + ":" + string.Join(",", g.Rows.Select(r => r.Id))));
        if (layout != _listLayout)
        {
            _listLayout = layout;
            _rows.Clear();
            ModelList.Items.Clear();
            foreach (var g in groups)
            {
                if (g.Title.Length > 0)
                {
                    var header = new TextBlock { Text = g.Title, Style = (Style)Application.Current.Resources["BodyStrongTextBlockStyle"], Margin = new Thickness(0, 12, 0, 4) };
                    AutomationProperties.SetHeadingLevel(header, AutomationHeadingLevel.Level3);
                    ModelList.Items.Add(new ListViewItem { Content = header, IsEnabled = false, IsTabStop = false });
                }
                foreach (var r in g.Rows)
                {
                    var view = new RowView(Resources);
                    _rows.Add(view);
                    ModelList.Items.Add(view.Root);
                }
            }
        }
        var flat = groups.SelectMany(g => g.Rows).ToList();
        for (var i = 0; i < flat.Count; i++)
            _rows[i].Set(flat[i]);
        NothingFound.Visibility = Show(!flat.Any(r => !r.Command));
    }

    private void SearchBox_TextChanged(object sender, TextChangedEventArgs e)
    {
        if (_state is { } s)
            RenderList(s);
    }

    private void ListToggle_Click(object sender, RoutedEventArgs e)
    {
        _listOpen = !_listOpen;
        Render();
    }

    private async void ModelList_ItemClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is not FrameworkElement { Tag: string id })
            return;
        if (id == WizardModel.ChooseFileId)
            await ChooseFile();
        else if (id != _state?.OwnFile?.Id)
            await Call("choose_model", CommandArgs.ChooseModel(id));
    }

    /// <summary>The own .gguf file in this window's dialog; a closed dialog calls nothing.</summary>
    private async Task ChooseFile()
    {
        var picker = new FileOpenPicker();
        picker.FileTypeFilter.Add(".gguf");
        // Unpackaged: the picker needs its owner window.
        WinRT.Interop.InitializeWithWindow.Initialize(picker, Win32Interop.GetWindowFromWindowId(XamlRoot.ContentIslandEnvironment.AppWindowId));
        Windows.Storage.StorageFile? file;
        try
        {
            file = await picker.PickSingleFileAsync();
        }
        catch (Exception ex) when (ex is System.Runtime.InteropServices.COMException or UnauthorizedAccessException)
        {
            _error = ex.Message;
            Render();
            return;
        }
        if (file is not null)
            await Call("choose_file", CommandArgs.ChooseFile(file.Path));
    }

    private void RenderDownload(FlowState s)
    {
        var v = WizardModel.Download(s, _f, _error);
        TransferTitle.Text = v.Title;
        TransferCaption.Text = v.Caption ?? "";
        TransferCaption.Visibility = Show(v.Caption is not null);
        TransferBar.Visibility = Show(v.Percent is not null);
        TransferPercent.Visibility = Show(v.Percent is not null);
        if (v.Percent is { } pct)
        {
            TransferBar.Value = pct;
            TransferPercent.Text = v.PercentLabel ?? "";
            AutomationProperties.SetName(TransferBar, v.Title);
            // The screen reader hears the percent every tenth, not every tick.
            if (pct / 10 != _announcedTenth)
            {
                _announcedTenth = pct / 10;
                Announce(TransferPercent);
            }
        }
        else
        {
            _announcedTenth = -1;
        }
        SetLines(TransferStats, v.Stats, "Muted");
        SetCommands(TransferCommands, v.Commands);
        SetNotes(TransferNotes, v.Notes);
        NextWhileText.Visibility = Show(v.NextWhileDownloading);
    }

    private void ChangeModel_Click(object sender, RoutedEventArgs e) => Go(1);

    private void RenderScreen()
    {
        var on = _wizard?.ScreenContext;
        SetBar(ScreenNotice, _screenAnswered || on == true ? Strings.Get(on == true ? "screenIsOn" : "screenIsOff") : null);
        SetBar(ScreenError, _error);
    }

    private async void Screen_Click(object sender, RoutedEventArgs e)
    {
        var on = (string)((Button)sender).Tag == "on";
        if (await Call("set_screen_context", CommandArgs.SetScreenContext(on)) is null)
            return;
        if (_wizard is not null)
            _wizard = _wizard with { ScreenContext = on };
        _screenAnswered = true;
        Go(_step + 1);
    }

    private void RenderTry(bool ready)
    {
        TryWaiting.IsOpen = !ready;
        var ws = _wizard?.WindowsSuggestions;
        WinCard.Visibility = Show(ws == true || _turnedOff);
        var off = _turnedOff && ws == false;
        WinText.Text = Strings.Get(off ? "winIsOff" : "winOn");
        WinTurnOff.Visibility = Show(!off);
        SetBar(TryError, _error);
    }

    /// <summary>Esc belongs to the suggestion while typing here, not to the step buttons.</summary>
    private void TryBox_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Escape)
            e.Handled = true;
    }

    private async void TurnOff_Click(object sender, RoutedEventArgs e)
    {
        if (await Call("turn_off_windows_suggestions") is not { } on)
            return;
        if (_wizard is not null)
            _wizard = _wizard with { WindowsSuggestions = on.ValueKind == JsonValueKind.True };
        if (Key == "try")
            _turnedOff = true;
        Render();
    }

    private void RenderDone(bool ready)
    {
        SetLines(DoneLines, WizardModel.DoneLines(_state, _f), "Line");
        var engineReady = _wizard?.EngineReady ?? false;
        SetupModelDetail.Text = _wizard?.EngineProblem is { Length: > 0 } problem ? problem
            : engineReady ? _state?.ModelName ?? "" : Strings.Get("System_modelWaitingDetail");
        SetupModelState.Text = Strings.Get(engineReady ? "System_modelReady" : "System_modelWaiting");
        _quietToggle = true;
        ClipboardToggle.IsOn = _wizard?.ClipboardContext ?? false;
        _quietToggle = false;
        var ws = _wizard?.WindowsSuggestions;
        TypingDetail.Text = Strings.Get(ws == true ? "System_typingOn" : ws == false ? "System_typingOff" : "System_typingUnknown");
        TypingTurnOff.Visibility = Show(ws == true);
    }

    private async void Clipboard_Toggled(object sender, RoutedEventArgs e)
    {
        if (_quietToggle)
            return;
        var on = ClipboardToggle.IsOn;
        if (await Call("set_clipboard_context", CommandArgs.SetClipboardContext(on)) is not null && _wizard is not null)
            _wizard = _wizard with { ClipboardContext = on };
        Render();
    }

    /// <summary>On «Done» the readiness of the model is asked again every second, as the former web window did.</summary>
    private void StartDoneTimer()
    {
        if (_doneTimer is { IsRunning: true })
            return;
        _doneTimer ??= DispatcherQueue.CreateTimer();
        _doneTimer.Interval = TimeSpan.FromSeconds(1);
        _doneTimer.IsRepeating = true;
        _doneTimer.Tick -= DoneTick;
        _doneTimer.Tick += DoneTick;
        _doneTimer.Start();
        DoneTick(_doneTimer, null);
    }

    private async void DoneTick(DispatcherQueueTimer sender, object? args)
    {
        if (_pipe is not { } pipe)
            return;
        try
        {
            _wizard = WizardInfo.Parse(await pipe.CallAsync("get_wizard"));
        }
        catch (Exception ex) when (ex is CommandException or ServerGoneException or JsonException)
        {
            if (_wizard is not null)
                _wizard = _wizard with { EngineReady = false };
        }
        if (Key == "done")
            Render();
    }

    private void Back_Click(object sender, RoutedEventArgs e) => Go(_step - 1);

    private async void Next_Click(object sender, RoutedEventArgs e)
    {
        if (_step < WizardModel.Steps.Count - 1)
        {
            Go(_step + 1);
            return;
        }
        // finish_wizard no longer closes the window itself: the window closes, or goes back to the settings.
        if (await Call("finish_wizard") is not null)
            MainWindow.Instance?.WizardFinished(_start.FromSettings);
    }

    private void StepsNav_ItemInvoked(NavigationView sender, NavigationViewItemInvokedEventArgs args)
    {
        if (args.InvokedItemContainer?.Tag is string key && UiStep.WizardSteps.ToList().IndexOf(key) is var i && i >= 0 && i < _step)
            Go(i);
    }

    /// <summary>Esc goes one step back.</summary>
    private void Page_KeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == Windows.System.VirtualKey.Escape && _step > 0)
        {
            Go(_step - 1);
            e.Handled = true;
        }
    }
}

