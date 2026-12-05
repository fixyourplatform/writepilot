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
/// Home, the first settings section: a card on top saying whether WritePilot is set up
/// («All set!») or what is still needed, and under it one card per check (<see cref="HomeChecks"/>) with its name, the
/// explanation and, on the right, the state or the button that finishes it. The rows have no icons. Everything is shown from the answers <see cref="SettingsHost"/> keeps, so the
/// first frame has its final size; fresh answers replace the texts in place.
/// </summary>
internal sealed class HomePage : SettingsPage
{
    private readonly TextBlock _title = new() { Style = StyleOf("SubtitleTextBlockStyle"), TextWrapping = TextWrapping.Wrap };
    private readonly TextBlock _lead = new() { Style = StyleOf("BodyTextBlockStyle"), TextWrapping = TextWrapping.Wrap };
    private readonly FontIcon _mark = new() { FontSize = 20, VerticalAlignment = VerticalAlignment.Center };
    private readonly Dictionary<string, (SettingsCard Card, TextBlock Status, Button Action)> _rows = [];
    private bool _busy;

    protected override string TitleKey => "sec_home";

    protected override void Build()
    {
        BuildSummary();
        var g = Group();
        foreach (var c in Checks())
        {
            var status = (TextBlock)Microsoft.UI.Xaml.Markup.XamlReader.Load(
                "<TextBlock xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' TextWrapping='Wrap' TextAlignment='Right' " +
                "MaxWidth='280' VerticalAlignment='Center' Foreground='{ThemeResource TextFillColorSecondaryBrush}'/>");
            var action = new Button { VerticalAlignment = VerticalAlignment.Center };
            var id = c.Id;
            action.Click += (_, _) => _ = Act(id);
            // the state and the button share the content column; one of them is visible
            var content = new Grid { Children = { status, action } };
            var card = new SettingsCard { Header = c.Title, Content = content };
            AutomationProperties.SetName(status, c.Title);
            g.Children.Add(card);
            _rows[id] = (card, status, action);
        }
        Bind(Show); // a saved setting (clipboard, screen context) changes its row
        Show();
        _ = Refresh();
    }

    /// <summary>The top card «All set!»: a mark, a title and a sentence on the card fill.</summary>
    private void BuildSummary()
    {
        var card = (Border)Microsoft.UI.Xaml.Markup.XamlReader.Load(
            "<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Padding='20,16,20,18' " +
            "CornerRadius='{ThemeResource OverlayCornerRadius}' Background='{ThemeResource CardBackgroundFillColorDefaultBrush}' " +
            "BorderThickness='1' BorderBrush='{ThemeResource CardStrokeColorDefaultBrush}'/>");
        AutomationProperties.SetHeadingLevel(_title, AutomationHeadingLevel.Level2);
        AutomationProperties.SetLiveSetting(_title, AutomationLiveSetting.Polite);
        var head = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12, Children = { _mark, _title } };
        card.Child = new StackPanel { Spacing = 10, Children = { head, _lead } };
        Group().Children.Add(card);
    }

    private IReadOnlyList<HomeCheck> Checks() => HomeChecks.Build(
        SettingsHost.State is { } st ? JsonNode.Parse(st.GetRawText()) : null,
        SettingsHost.LastNode("get_diagnostics"), SettingsHost.LastNode("system_status"), Session.Settings, SettingsHost.LastNode("get_update"), S, Ru,
        DateTime.Now - Started >= HomeChecks.Grace);

    /// <summary>When the window process started: the engine of a fresh start gets <see cref="HomeChecks.Grace"/> to come up.</summary>
    private static readonly DateTime Started = System.Diagnostics.Process.GetCurrentProcess().StartTime;

    private void Show()
    {
        var checks = Checks();
        var set = HomeChecks.AllSet(checks);
        var todo = checks.Any(c => c.Tone == CheckTone.Todo);
        _title.Text = S(set ? "home_all_set" : todo ? "home_todo" : "System_checking");
        _lead.Text = set ? S("home_all_set_detail") : todo ? S("home_todo_detail") : "";
        _lead.Visibility = _lead.Text.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        // a circled check in the success colour, a warning in the caution colour, a sync while waiting
        _mark.Glyph = set ? "" : todo ? "" : "";
        _mark.Foreground = (Microsoft.UI.Xaml.Media.Brush)Application.Current.Resources[set ? "SystemFillColorSuccessBrush" : todo ? "SystemFillColorCautionBrush" : "TextFillColorSecondaryBrush"];
        foreach (var c in checks)
        {
            var (card, status, action) = _rows[c.Id];
            card.Description = c.Detail;
            status.Text = c.Status ?? "";
            status.Visibility = c.Action is null ? Visibility.Visible : Visibility.Collapsed;
            action.Content = c.Action;
            action.Visibility = c.Action is null ? Visibility.Collapsed : Visibility.Visible;
            action.IsEnabled = !_busy;
            // the step that is still needed is the accent button, as the primary action of its row
            if (c.Tone == CheckTone.Todo)
                action.Style = StyleOf("AccentButtonStyle");
            else
                action.ClearValue(StyleProperty);
            AutomationProperties.SetName(action, $"{c.Title}: {c.Action}");
            AutomationProperties.SetHelpText(action, c.Detail);
            AutomationProperties.SetHelpText(status, c.Detail);
        }
    }

    /// <summary>The fresh engine and Windows status (the state and the update view come by events).</summary>
    private async Task Refresh()
    {
        await Task.WhenAll(SettingsHost.KeepAsync("get_diagnostics"), SettingsHost.AskCached(Session, "system_status"));
        Show();
    }

    private async Task Act(string id)
    {
        if (_busy || Checks().FirstOrDefault(c => c.Id == id)?.Act is not { } act)
            return;
        if (act.StartsWith("open:", StringComparison.Ordinal))
        {
            MainWindow.Instance?.Open(new UiStep(true, act[5..], false, false));
            return;
        }
        _busy = true;
        Show();
        try
        {
            if (act.StartsWith("save:", StringComparison.Ordinal))
                await Session.Save(act[5..], true);
            else
                await Session.Ask(act is "replace_launch_at_login" ? "set_launch_at_login" : act, act switch
                {
                    "set_launch_at_login" => CommandArgs.SetLaunchAtLogin(true),
                    "replace_launch_at_login" => CommandArgs.ReplaceLaunchAtLogin(),
                    _ => null,
                });
            await Refresh();
        }
        finally
        {
            _busy = false;
            Show();
        }
    }

    protected override void OnAttach()
    {
        SettingsHost.UpdateChanged += OnUpdate;
        SettingsHost.StateChanged += OnState;
        // the engine has no event to the window: read it every second while Home is open, as Diagnostics does
        if (_poll is null)
        {
            _poll = DispatcherQueue.CreateTimer();
            _poll.Interval = TimeSpan.FromMilliseconds(PollMs);
            _poll.Tick += (_, _) => _ = Poll();
        }
        _poll.Start();
    }

    protected override void OnDetach()
    {
        SettingsHost.UpdateChanged -= OnUpdate;
        SettingsHost.StateChanged -= OnState;
        _poll?.Stop();
    }

    private const int PollMs = 1000;
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _poll;
    private bool _polling;

    private async Task Poll()
    {
        if (_polling)
            return;
        _polling = true;
        try
        {
            await SettingsHost.KeepAsync("get_diagnostics");
        }
        finally
        {
            _polling = false;
        }
        Show();
    }

    private void OnUpdate(JsonElement payload)
    {
        SettingsHost.Remember("get_update", payload);
        DispatcherQueue.TryEnqueue(Show);
    }

    private void OnState(JsonElement payload) => DispatcherQueue.TryEnqueue(Show);
}
