using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Windows.System;
using Windows.UI.Core;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// Shortcuts (Shortcuts.tsx): every assignable key and the keys of the two Labs lists, recorded by the
/// physical key (the scan code of the key press, so the key above Tab is the same key in every layout) or not assigned.
/// Each row shows its keys as plates on a button with a pencil, or «+ Assign shortcut»;
/// the button opens a dialog that records, as the former web window did: every key press goes to <see cref="ChordRecorder"/>
/// (Tab and Esc included, a modifier alone waits for its key); <c>Esc</c> twice cancels. A taken chord shows as plates and
/// «Save» stores it; after it Enter saves, Esc closes and any other key records anew. «Unassign» clears the row. The Rewrite key needs Ctrl or
/// Alt (or F1–F12) and no system or editing combination; a key taken by another row is refused. Then
/// <c>Tab</c> on or off, «trailing space», and the three modes of <c>Esc</c>.
/// </summary>
internal sealed class ShortcutsPage : SettingsPage
{
    private sealed class RowView
    {
        public required Button Edit;
        public required StackPanel Keys;
        public required string Name;
    }

    private readonly Dictionary<string, RowView> _rows = [];
    private readonly ChordRecorder _recorder = new();
    private string? _recording;
    private Chord? _pending;
    private bool _paused;
    private ContentDialog? _dialog;
    private StackPanel _dialogKeys = null!;
    private InfoBar _dialogTaken = null!;
    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _escTimer;

    protected override string TitleKey => "sec_shortcuts";

    protected override void Build()
    {
        var g = Group();
        foreach (var row in Shortcuts.Rows)
            _rows[row] = BuildRow(g, row);
        Bind(ShowRows);
        Note(Group(), S("sc_physical"));

        g = Group(S("sc_tab"));
        Card(g, S("tab_enabled"), S("tab_enabled_detail"),
            Toggle(() => J.Bool(Session.Suggest["tab_enabled"], true), on => Session.SaveSuggest(s => s["tab_enabled"] = on)));
        Card(g, S("sc_space"), null,
            Toggle(() => J.Bool(Session.Suggest["trailing_space"]), on => Session.SaveSuggest(s => s["trailing_space"] = on)));

        g = Group(S("sc_esc"));
        Card(g, S("act_dismiss"), null,
            Combo([("pause", S("esc_pause")), ("off_in_app", S("esc_off_in_app")), ("ignore", S("esc_ignore"))],
                () => J.Str(Session.Suggest["esc_mode"]) ?? "pause", v => Session.SaveSuggest(s => s["esc_mode"] = v)), S("sc_esc"));

        _escTimer = DispatcherQueue.CreateTimer();
        _escTimer.Interval = TimeSpan.FromMilliseconds(ChordRecorder.EscTwiceMs);
        _escTimer.IsRepeating = false;
        _escTimer.Tick += (_, _) => Apply(_recorder.EscTimeout());
    }

    protected override void OnDetach() => _dialog?.Hide();

    /// <summary>A key plate (accent fill, text on accent): theme resources from markup, so a
    /// live theme or contrast change recolours it.</summary>
    internal static Border Plate(string text)
    {
        var b = (Border)Microsoft.UI.Xaml.Markup.XamlReader.Load(
            "<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' MinWidth='36' Padding='8,5,8,6' " +
            "CornerRadius='{ThemeResource ControlCornerRadius}' Background='{ThemeResource AccentFillColorDefaultBrush}'>" +
            "<TextBlock HorizontalAlignment='Center' FontWeight='SemiBold' Foreground='{ThemeResource TextOnAccentFillColorPrimaryBrush}'/></Border>");
        var t = (TextBlock)b.Child;
        t.Text = text;
        // a cap that is one punctuation mark (the key above Tab is «`») is a 2-px tick in the UI font and the plate looked
        // empty; such marks are drawn larger in a monospaced face, whose marks are full-size, centred in the same plate height
        if (text.Length == 1 && !char.IsLetterOrDigit(text[0]))
        {
            t.FontFamily = new Microsoft.UI.Xaml.Media.FontFamily("Consolas");
            t.FontSize = 32;
            t.LineHeight = 19;
            t.LineStackingStrategy = LineStackingStrategy.BlockLineHeight;
            // a mark that sits at the top of the letter box (` ' " ^) is moved down to the plate's middle, as a key cap shows it;
            // a shift of 9 left «`» 6 px above the middle of the 30-px plate (measured on a 3x crop), so 15
            if ("`'\"^´".Contains(text[0]))
                t.RenderTransform = new Microsoft.UI.Xaml.Media.TranslateTransform { Y = 15 };
        }
        return b;
    }

    /// <summary>«+ Assign shortcut» in a thin outline, from markup for the theme brushes.</summary>
    private static StackPanel AssignPlaceholder()
    {
        var p = (StackPanel)Microsoft.UI.Xaml.Markup.XamlReader.Load(
            "<StackPanel xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Orientation='Horizontal' Spacing='8' Padding='8,4' " +
            "BorderThickness='1' CornerRadius='{ThemeResource ControlCornerRadius}' BorderBrush='{ThemeResource ControlStrokeColorDefaultBrush}'>" +
            "<FontIcon Glyph='&#xE710;' FontSize='12'/><TextBlock VerticalAlignment='Center' Margin='0,-1,0,0' " +
            "Foreground='{ThemeResource TextFillColorSecondaryBrush}'/></StackPanel>");
        ((TextBlock)p.Children[1]).Text = S("sc_assign");
        return p;
    }

    private static FontIcon Pencil() => (FontIcon)Microsoft.UI.Xaml.Markup.XamlReader.Load(
        "<FontIcon xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Glyph='&#xE70F;' FontSize='12' Margin='4,0,4,0' " +
        "Foreground='{ThemeResource TextFillColorSecondaryBrush}'/>");

    private static void ShowKeys(StackPanel panel, Chord? chord, bool pencil)
    {
        panel.Children.Clear();
        if (chord is null)
        {
            panel.Children.Add(AssignPlaceholder());
            return;
        }
        foreach (var cap in Keys.Caps(chord, S("keyAboveTab")))
            panel.Children.Add(Plate(cap));
        if (pencil)
            panel.Children.Add(Pencil());
    }

    private RowView BuildRow(Panel group, string row)
    {
        var (label, detail) = Shortcuts.Names(row);
        var name = S(label);
        var keys = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, VerticalAlignment = VerticalAlignment.Center };
        var edit = new Button { Content = keys, Padding = new Thickness(0), Style = StyleOf("SubtleButtonStyle"), HorizontalAlignment = HorizontalAlignment.Right };
        edit.Click += (_, _) => _ = Record(row);
        group.Children.Add(new SettingsCard { Header = name, Description = detail is null ? null : S(detail), Content = edit });
        return new RowView { Edit = edit, Keys = keys, Name = name };
    }

    private void ShowRows()
    {
        foreach (var (row, v) in _rows)
        {
            var chord = Shortcuts.ChordOf(Session.Suggest, row);
            ShowKeys(v.Keys, chord, true);
            var caps = chord is null ? S("sc_unassigned") : string.Join(" + ", Keys.Caps(chord, S("keyAboveTab")));
            AutomationProperties.SetName(v.Edit, $"{v.Name}: {caps}. {S(chord is null ? "sc_assign" : "sc_change")}");
        }
    }

    /// <summary>The recording dialog of a row (title, the keys, a warning, «Save», «Cancel» and
    /// «Unassign»); the focus goes back to the row's button when it closes.</summary>
    private async Task Record(string row)
    {
        if (_dialog is not null)
            return;
        var v = _rows[row];
        _recorder.Reset();
        _escTimer?.Stop();
        _recording = row;
        _pending = null;
        _paused = false;
        _dialogKeys = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, MinHeight = 36, HorizontalAlignment = HorizontalAlignment.Center };
        var press = new TextBlock { Text = S("sc_press"), Style = StyleOf("BodyStrongTextBlockStyle"), HorizontalAlignment = HorizontalAlignment.Center };
        AutomationProperties.SetLiveSetting(press, AutomationLiveSetting.Assertive);
        _dialogTaken = new InfoBar { Severity = InfoBarSeverity.Warning, IsClosable = false, IsOpen = false };
        var body = new StackPanel { Spacing = 12, MinWidth = 360 };
        body.Children.Add(press);
        body.Children.Add(_dialogKeys);
        body.Children.Add(Caption(S("sc_esc_twice")));
        body.Children.Add(_dialogTaken);
        var dialog = _dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            Style = StyleOf("DefaultContentDialogStyle"),
            Title = v.Name,
            Content = body,
            PrimaryButtonText = S("sc_save"),
            SecondaryButtonText = S("sc_clear"),
            CloseButtonText = S("sc_cancel"),
            DefaultButton = ContentDialogButton.Primary,
            IsPrimaryButtonEnabled = false,
            IsSecondaryButtonEnabled = Shortcuts.ChordOf(Session.Suggest, row) is not null,
        };
        dialog.AddHandler(PreviewKeyDownEvent, new KeyEventHandler(OnKey), true);
        var result = await dialog.ShowAsync();
        var chord = _pending;
        _escTimer?.Stop();
        _recorder.Reset();
        _recording = null;
        _dialog = null;
        if (result == ContentDialogResult.Primary && chord is not null)
            _ = Session.SaveSuggest(s => Shortcuts.SetChord(s, row, chord));
        else if (result == ContentDialogResult.Secondary)
            _ = Session.SaveSuggest(s => Shortcuts.SetChord(s, row, null));
        DispatcherQueue.TryEnqueue(() => v.Edit.Focus(FocusState.Keyboard));
    }

    private static bool Down(VirtualKey k) => InputKeyboardSource.GetKeyStateForCurrentThread(k).HasFlag(CoreVirtualKeyStates.Down);

    private void OnKey(object sender, KeyRoutedEventArgs e)
    {
        if (_recording is null)
            return;
        var mods = new Mods(Down(VirtualKey.Control), Down(VirtualKey.Menu), Down(VirtualKey.Shift), Down(VirtualKey.LeftWindows) || Down(VirtualKey.RightWindows));
        // After a taken chord the dialog's own keys work again (Enter saves, Esc closes, Tab moves); any other key records anew.
        if (_paused)
        {
            if (!mods.Ctrl && !mods.Alt && !mods.Shift && !mods.Win && e.Key is VirtualKey.Enter or VirtualKey.Escape or VirtualKey.Tab or VirtualKey.Space)
                return;
            _paused = false;
            _recorder.Reset();
        }
        e.Handled = true;
        Apply(_recorder.Press(Shortcuts.ScanOf(e.KeyStatus.ScanCode, e.KeyStatus.IsExtendedKey), mods, e.KeyStatus.WasKeyDown));
    }

    private void Apply(ChordRecorder.Step step)
    {
        if (_recording is not { } row || _dialog is not { } dialog)
            return;
        switch (step.Kind)
        {
            case ChordRecorder.Kind.WaitForSecondEsc:
                _escTimer?.Start();
                break;
            case ChordRecorder.Kind.Cancel:
                _pending = null;
                dialog.Hide();
                break;
            case ChordRecorder.Kind.Take when step.Chord is { } chord:
                _escTimer?.Stop();
                ShowKeys(_dialogKeys, chord, false);
                var refusal = Shortcuts.Refusal(Session.Suggest, row, chord, S);
                _dialogTaken.Message = refusal ?? "";
                _dialogTaken.IsOpen = refusal is not null;
                _pending = refusal is null ? chord : null;
                dialog.IsPrimaryButtonEnabled = refusal is null;
                _paused = refusal is null;
                break;
        }
    }
}
