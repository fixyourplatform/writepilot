using System.Text.Json;
using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// General (General.tsx, SystemIntegration.tsx, Updates.tsx, the General part of screens/Model.tsx): the download
/// waiting and the offer of a new recommendation at the top, Windows integration, suggestions, autocorrect, battery,
/// the window (language, the first-run wizard again), updates, and the model: this computer, the catalog in its three
/// groups with the own .gguf file, and the recommendation line under the list. The first-run state comes with
/// <c>get_state</c> and the event <c>state</c>, the update view with <c>get_update</c> and the event <c>update</c>.
/// </summary>
internal sealed class GeneralPage : SettingsPage
{
    private ModelText _text = null!;
    private JsonNode? _state;
    private bool _stepAfterModels = true;

    // top of the page, rebuilt from the state
    private StackPanel _top = null!;

    // Windows integration
    private JsonNode? _system;
    private bool _systemChecked;
    private bool _systemBusy;
    private int _systemRevision;
    private readonly ContentControl _launch = new() { HorizontalContentAlignment = HorizontalAlignment.Right };
    private SettingsCard _launchCard = null!;
    private readonly InfoBar _launchError = new() { Severity = InfoBarSeverity.Error, IsClosable = false };
    private readonly InfoBar _typingError = new() { Severity = InfoBarSeverity.Error, IsClosable = false };
    private SettingsCard _typingCard = null!;
    private Button _typingOff = null!;
    private readonly List<Button> _systemButtons = [];

    private UpdatesBlock _updates = null!;

    // the model
    private StackPanel _modelBox = null!;
    private readonly StackPanel _choiceProblem = new();
    private readonly ComboBox _list = new() { MinWidth = 260 };
    private StackPanel _modelMore = null!;
    private string _listShape = "";
    private readonly Dictionary<string, (ComboBoxItem Item, ModelRowView Row)> _rows = [];

    protected override string TitleKey => "sec_general";

    protected override void Build()
    {
        _text = new ModelText(S, Ru);
        BuildProduct();
        _top = new StackPanel();
        Group().Children.Add(_top);
        // «Version & updates» first, under the product
        _updates = new UpdatesBlock(Group(S("gen_updates")), Card(null, S("upd_auto"), S("upd_auto_detail"),
            Toggle(() => J.Bool(Session.Settings["auto_update"], true), on => Session.Save("auto_update", on))));
        BuildSystem();
        BuildSettings();
        BuildModel();
        if (SettingsHost.State is { } state)
            OnState(state); // the state read while the window opened: the top and the model are there in the first frame
        _ = LoadState();
        _ = RefreshSystem();
    }

    /// <summary>The product as the header of General: its icon on a card tile, the name and what it does; the version is
    /// shown once, in the update card right under it.</summary>
    private void BuildProduct()
    {
        var icon = new Image { Source = new Microsoft.UI.Xaml.Media.Imaging.BitmapImage(new Uri("ms-appx:///Assets/writepilot-mark-256.png")), Width = 48, Height = 48 };
        var text = new StackPanel { VerticalAlignment = VerticalAlignment.Center, Spacing = 2 };
        text.Children.Add(new TextBlock { Text = "WritePilot", Style = StyleOf("SubtitleTextBlockStyle") });
        text.Children.Add(new TextBlock { Text = S("introLead"), TextWrapping = TextWrapping.Wrap });
        var row = new Grid { ColumnSpacing = 16, ColumnDefinitions = { new ColumnDefinition { Width = GridLength.Auto }, new ColumnDefinition() } };
        row.Children.Add(Tile(icon));
        Grid.SetColumn(text, 1);
        row.Children.Add(text);
        Group().Children.Add(row);
    }

    protected override void OnAttach()
    {
        SettingsHost.StateChanged += OnState;
        _updates.Attach();
        if (MainWindow.Instance is { } w)
            w.Activated += OnActivated;
    }

    protected override void OnDetach()
    {
        SettingsHost.StateChanged -= OnState;
        _updates.Detach();
        if (MainWindow.Instance is { } w)
            w.Activated -= OnActivated;
    }

    // ---- the first-run state: the top of the page and the model ----

    private async Task LoadState()
    {
        if (await SettingsHost.LoadStateAsync() is { } s)
            OnState(s);
    }

    private void OnState(JsonElement payload)
    {
        _state = JsonNode.Parse(payload.GetRawText());
        ShowTop();
        ShowModel();
        if (_stepAfterModels && J.Objects(_state?["models"]).Any())
        {
            _stepAfterModels = false;
            ApplyStep(); // -end: the list and the line under it are there now
        }
    }

    private void Call(string cmd, object? args = null)
    {
        ClearError();
        _ = Session.CallThenReload(cmd, args);
    }

    private void ShowTop()
    {
        _top.Children.Clear();
        if (_state is null)
            return;
        // the download waiting and the offer of a new recommendation are notices of the page: an InfoBar with its title, text and buttons, not a settings card
        if (_text.DownloadPending(_state) is { } pending)
            _top.Children.Add(new InfoBar
            {
                Severity = InfoBarSeverity.Informational, IsOpen = true, IsClosable = false,
                Title = S("setupDownloadTitle"), Message = pending.Text,
                ActionButton = Button(pending.Button!, () => Call(pending.Command!), accent: true),
            });
        if (_text.Offer(_state) is { } offer)
        {
            var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, Margin = new Thickness(0, 0, 0, 12) };
            buttons.Children.Add(Button(offer.Take, () => Call("choose_recommended"), accent: true));
            buttons.Children.Add(Button(S("offerLater"), () => Call("dismiss_recommended")));
            AutomationProperties.SetName(buttons, S("offerTitle"));
            _top.Children.Add(new InfoBar
            {
                Severity = InfoBarSeverity.Informational, IsOpen = true, IsClosable = false,
                Margin = new Thickness(0, _top.Children.Count > 0 ? 8 : 0, 0, 0),
                Title = S("offerTitle"),
                Message = $"{S("offerText")} {offer.Name} ({offer.Size})" + (string.IsNullOrEmpty(offer.Now) ? "" : $"\n{offer.Now}"),
                Content = buttons,
            });
        }
    }

    /// <summary>The model in General: one card with a
    /// drop-down of all models (name and size, the chosen one selected), the recommendation line under it and the model
    /// folder beside the models; no computer facts above the list.</summary>
    private void BuildModel()
    {
        // the heading as every group's (an untitled group around it added the 19-epx gap of untitled groups on top of
        // the heading's own, 2026-12-02); the cards in a box of their own right under it: its first child, the empty
        // problem panel, already puts one card gap before the card
        Group(S("modelTitle"));
        _modelBox = Group();
        _modelBox.Margin = new Thickness(0);
        _list.SelectionChanged += OnModelChosen;
        var card = Card(null, S("modelTitle"), S("modelPick"), _list);
        _modelMore = new StackPanel { Spacing = CardGap, Margin = new Thickness(0, CardGap, 0, 0) };
        // fixed children: a state event updates them in place, the drop-down keeps the keyboard focus
        foreach (var child in new FrameworkElement[] { _choiceProblem, card, _modelMore })
            _modelBox.Children.Add(child);
        // the folder of the downloaded models is opened beside the models, not in «Windows integration»
        var folder = Button(S("System_openFolder"), () => _ = RunSystem("open_model_folder"));
        _systemButtons.Add(folder);
        var folderCard = Card(_modelBox, S("System_folder"), S("System_folderDetail"), folder);
        folderCard.Margin = new Thickness(0, 2, 0, 0);
        folderCard.HeaderIcon = Icon("\uE838");
        _modelBox.Visibility = Visibility.Collapsed;
    }

    private void ShowModel()
    {
        if (_state is null)
            return;
        _modelBox.Visibility = Visibility.Visible;
        _choiceProblem.Children.Clear();
        if (J.Str(_state["user_choice_problem"]) is { } problem)
            Note(_choiceProblem, $"{S("userChoiceProblem")}: {problem}", problem: true);
        ShowRows();
        ShowRecommend();
    }

    /// <summary>The rows of the list: rebuilt when the shown rows change (the search, a new model), otherwise updated
    /// in place, so the keyboard focus stays on its row while a download reports its progress.</summary>
    private void ShowRows()
    {
        // all rows, without a search field; groups and order as before
        var groups = _text.List(_state!).Where(g => g.Rows.Count > 0).ToList();
        var shape = string.Join("|", groups.Select(g => g.Title + ":" + string.Join(",", g.Rows.Select(r => r.Id))));
        Refreshing2 = true;
        try
        {
            if (shape != _listShape)
            {
                _listShape = shape;
                _list.Items.Clear();
                _rows.Clear();
                foreach (var g in groups)
                {
                    if (g.Title.Length > 0)
                    {
                        // the section titles of the list: not options, the arrow keys pass over them
                        var title = new TextBlock { Text = g.Title, Style = StyleOf("CaptionTextBlockStyle"), Margin = new Thickness(0, 4, 0, 0) };
                        AutomationProperties.SetHeadingLevel(title, AutomationHeadingLevel.Level3);
                        _list.Items.Add(new ComboBoxItem { Content = title, IsEnabled = false, IsTabStop = false });
                    }
                    foreach (var r in g.Rows)
                    {
                        // one content panel per item, updated in place: the selected item's content sits in the closed box
                        var panel = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
                        panel.Children.Add(new FontIcon { FontSize = 16 });
                        panel.Children.Add(new TextBlock { VerticalAlignment = VerticalAlignment.Center });
                        var item = new ComboBoxItem { Tag = r.Id, Content = panel };
                        _rows[r.Id] = (item, r);
                        _list.Items.Add(item);
                    }
                }
            }
            foreach (var g in groups)
                foreach (var r in g.Rows)
                    Fill(_rows[r.Id].Item, r);
            FitWidth(_list);
            _list.SelectedItem = _rows.Values.FirstOrDefault(x => x.Row.Checked).Item;
        }
        finally
        {
            Refreshing2 = false;
        }
    }

    private bool Refreshing2 { get; set; }

    /// <summary>A model in the drop-down: the mark «downloaded / not downloaded» (a Segoe Fluent glyph) and «Name (size)»;
    /// a state worth telling (downloading, does not
    /// fit, not on disk, speed) follows after a dot; the hint is the tooltip.</summary>
    private void Fill(ComboBoxItem item, ModelRowView r)
    {
        _rows[r.Id] = (item, r);
        var state = string.Join(" ", new[] { r.State, r.Figure }.Where(x => x is not null));
        var text = r.Size is null ? r.Name : $"{r.Name} ({r.Size})";
        if (state.Length > 0)
            text += $", {Format.AfterComma(state, Ru)}"; // «(14.6 GB), does not fit the memory»
        var panel = (StackPanel)item.Content;
        panel.Tag = text;
        ((TextBlock)panel.Children[1]).Text = text;
        var icon = (FontIcon)panel.Children[0];
        // CheckMark in the success colour = downloaded, Download = not yet, OpenFile = the command to pick a file
        icon.Glyph = r.Command ? "\uE8E5" : r.OnDisk ? "\uE73E" : "\uE896";
        if (r.OnDisk && !r.Command)
            icon.Foreground = (Microsoft.UI.Xaml.Media.Brush)Application.Current.Resources["SystemFillColorSuccessBrush"];
        else
            icon.ClearValue(FontIcon.ForegroundProperty);
        AutomationProperties.SetName(item, r.Name);
        AutomationProperties.SetItemStatus(item, Format.JoinAfterComma(new[] { r.Command ? null : S(r.OnDisk ? "st_onDisk" : "st_notOnDisk"), r.Size, state }
            .Distinct(), Ru));
        AutomationProperties.SetHelpText(item, r.Hint ?? r.Detail ?? "");
        ToolTipService.SetToolTip(item, r.Hint ?? r.Detail);
    }

    private async void OnModelChosen(object sender, SelectionChangedEventArgs e)
    {
        if (Refreshing2 || _list.SelectedItem is not ComboBoxItem { Tag: string id })
            return;
        var row = _rows[id].Row;
        if (row.Checked && !row.Command)
            return;
        if (row.Command)
        {
            ShowRows(); // the command row is not an option: the selection goes back to the chosen model
            if (await SettingsHost.PickFileAsync(".gguf") is { } path)
                Call("choose_file", CommandArgs.ChooseFile(path));
            return;
        }
        if (_state?["own_file"] is JsonObject own && J.Str(own["id"]) == id)
            return;
        Call("choose_model", CommandArgs.ChooseModel(id));
    }

    private void ShowRecommend()
    {
        _modelMore.Children.Clear();
        if (_text.Recommend(_state!) is not { } rec)
            return;
        var cards = new StackPanel { Spacing = CardGap };
        if (rec.PickedWaits is { } waits)
            Card(cards, waits.Text, null, Button(waits.Button!, () => Call(waits.Command!), accent: true));
        // the memory or disk warning only for the chosen model that is not downloaded
        if (rec.Memory is { } memory)
            _modelMore.Children.Add(new InfoBar { Message = memory, IsOpen = true, IsClosable = false, Severity = InfoBarSeverity.Warning });
        if (rec.Disk is { } disk)
            Note(_modelMore, disk, problem: true);
        if (rec.Warning is { } warning)
            Note(_modelMore, warning, problem: true);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        if (rec.StartDownload is { } start)
            buttons.Children.Add(Button(start, () => Call("start_download"), accent: true));
        if (rec.TakeRecommended is { } take)
            buttons.Children.Add(Button(take, () => Call("choose_recommended")));
        var line = Card(cards, $"{S("recLine")} {rec.RecName}", null, buttons.Children.Count > 0 ? buttons : null, S("recLine"));
        // a star before «Recommended for your system», the Fluent Color star; the
        // one colour icon on a card, the monochrome pair in a contrast theme
        line.HeaderIcon = SectionIcons.Make("star", 20);
        _modelMore.Children.Add(cards);
    }

    // ---- Windows integration (SystemIntegration.tsx) ----

    private void BuildSystem()
    {
        var g = Group(S("System_title"));
        _system = SettingsHost.LastNode("system_status");
        _systemChecked = _system is not null;
        var launch = new StackPanel();
        _launchCard = Card(launch, S("System_launch"), S("System_launchDetail"), _launch);
        launch.Children.Add(_launchError);
        g.Children.Add(launch);
        Card(g, S("System_tray"), S("System_trayDetail"),
            Toggle(() => J.Bool(Session.Settings["show_status_item"], true), on => Session.Save("show_status_item", on)));
        _typingOff = Button(S("System_typingTurnOff"), () => _ = RunSystem("turn_off_windows_suggestions"));
        var open = Button(S("System_typingOpen"), () => _ = RunSystem("open_typing_settings"));
        var refresh = Button(S("System_refresh"), () => _ = RefreshSystem());
        _systemButtons.AddRange([_typingOff, open, refresh]);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        buttons.Children.Add(_typingOff);
        buttons.Children.Add(open);
        buttons.Children.Add(refresh);
        var typing = new StackPanel();
        _typingCard = Card(typing, S("System_typing"), null, buttons, S("System_typing"));
        _typingCard.ContentAlignment = ContentAlignment.Vertical;
        typing.Children.Add(_typingError);
        g.Children.Add(typing);
        ShowSystem();
    }

    private void OnActivated(object sender, WindowActivatedEventArgs e)
    {
        if (e.WindowActivationState != WindowActivationState.Deactivated && !_systemBusy)
            _ = RefreshSystem();
    }

    private async Task RefreshSystem()
    {
        var token = ++_systemRevision;
        var next = await SettingsHost.AskCached(Session, "system_status");
        if (token != _systemRevision)
            return;
        _system = next is { } n ? JsonNode.Parse(n.GetRawText()) : null;
        _systemChecked = true;
        ShowSystem();
    }

    /// <summary>A Windows action, then the status read again: errors and policies must not leave the asked state.</summary>
    private async Task RunSystem(string cmd, object? args = null)
    {
        if (_systemBusy)
            return;
        _systemBusy = true;
        ++_systemRevision;
        ShowSystem();
        try
        {
            await Session.Ask(cmd, args);
            await RefreshSystem();
        }
        finally
        {
            _systemBusy = false;
            ShowSystem();
        }
    }

    private void ShowSystem()
    {
        if (J.NBool(_system?["launch_at_login"]) is { } launch)
        {
            if (_launch.Content is not ToggleSwitch t)
            {
                t = new ToggleSwitch { OnContent = S("System_on"), OffContent = S("System_off"), MinWidth = 0 };
                AutomationProperties.SetName(t, S("System_launch"));
                t.Toggled += (_, _) =>
                {
                    if (!Refreshing2)
                        _ = RunSystem("set_launch_at_login", CommandArgs.SetLaunchAtLogin(t.IsOn));
                };
                _launch.Content = t;
            }
            Refreshing2 = true;
            t.IsOn = launch;
            Refreshing2 = false;
            t.IsEnabled = !_systemBusy;
        }
        else if (J.Str(_system?["launch_at_login_other"]) is { } other)
        {
            // Another copy's entry stays as it is until the user presses «Use this copy»: the path in the
            // description, the button on the right.
            if (_launch.Content is not Button replace)
            {
                replace = Button(S("System_launchReplace"), () => _ = RunSystem("set_launch_at_login", CommandArgs.ReplaceLaunchAtLogin()));
                _launch.Content = replace;
            }
            replace.IsEnabled = !_systemBusy;
            _launchCard.Description = $"{S("System_launchOther")} {other}";
            AutomationProperties.SetHelpText(replace, _launchCard.Description as string);
        }
        else
            _launch.Content = Caption(S(_systemChecked ? "System_unknown" : "System_checking"));
        if (J.Str(_system?["launch_at_login_other"]) is null)
            _launchCard.Description = S("System_launchDetail");
        Problem(_launchError, J.Str(_system?["launch_at_login_error"]));
        var typing = J.NBool(_system?["windows_suggestions"]);
        _typingCard.Description = $"{S(typing == true ? "System_typingOn" : typing == false ? "System_typingOff" : _systemChecked ? "System_typingUnknown" : "System_checking")} {S("System_typingDetail")}";
        _typingOff.Visibility = typing == true ? Visibility.Visible : Visibility.Collapsed;
        foreach (var b in _systemButtons)
            b.IsEnabled = !_systemBusy;
        Problem(_typingError, J.Str(_system?["windows_suggestions_error"]));
    }

    private static void Problem(InfoBar bar, string? text)
    {
        bar.Message = text ?? "";
        bar.IsOpen = text is not null;
    }

    // ---- suggestions, autocorrect, battery, the window ----

    private ToggleSwitch SuggestToggle(params string[] path) => Toggle(
        () => J.Bool(path.Aggregate((JsonNode?)Session.Suggest, (n, k) => n?[k])),
        on => Session.SaveSuggest(s =>
        {
            JsonNode n = s;
            foreach (var k in path[..^1])
                n = n[k]!;
            n[path[^1]] = on;
        }));

    private void BuildSettings()
    {
        var g = Group(S("gen_suggestions"));
        Card(g, S("General_enabledByDefault"), S("General_enabledByDefaultDetail"), SuggestToggle("enabled_by_default"));
        Card(g, S("gen_length"), null, Combo([("short", S("len_short")), ("medium", S("len_medium")), ("long", S("len_long"))],
            () => J.Str(Session.Suggest["length"]) ?? "medium", v => Session.SaveSuggest(s => s["length"] = v)));
        Card(g, S("gen_inside"), S("gen_inside_detail"), SuggestToggle("complete_inside"));
        Card(g, S("gen_capture"), S("gen_capture_detail"), SuggestToggle("hide_from_capture"));
        Card(g, S("gen_icon"), S("gen_icon_detail"), SuggestToggle("show_field_icon"));

        g = Group(S("gen_autocorrect"));
        Card(g, S("ac_fixes"), S("ac_fixes_detail"), SuggestToggle("autocorrect", "show_fixes"));
        Card(g, S("ac_hold"), S("ac_hold_detail"), SuggestToggle("autocorrect", "hold_back"));
        Card(g, S("ac_period"), S("ac_period_detail"), SuggestToggle("double_space_period"));

        g = Group(S("gen_battery"));
        Card(g, S("bat_on_demand"), S("bat_on_demand_detail"), SuggestToggle("battery", "on_demand_only"));
        Card(g, S("bat_lighter"), S("bat_lighter_detail"), SuggestToggle("battery", "lighter_model"));
        Card(g, S("bat_shorter"), S("bat_shorter_detail"), SuggestToggle("battery", "shorter"));

        g = Group(S("gen_window"));
        Card(g, S("gen_language"), null, Combo([("system", S("lang_system")), ("ru", S("lang_ru")), ("en", S("lang_en")), ("zh", S("lang_zh"))],
            () => J.Str(Session.Settings["language"]) ?? "system", v => _ = SettingsHost.SaveLanguage(v)));
        Card(g, S("gen_wizard"), S("gen_wizard_detail"), Button(S("open"), () => MainWindow.Instance?.OpenWizard()), S("gen_wizard"));
    }
}
