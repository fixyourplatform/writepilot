using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// Statistics (Statistics.tsx): words WritePilot completed and words Rewrite replaced, per active
/// day and per app or site, for the last week, month or year. The period changes only what is shown:
/// <c>get_statistics { days }</c>, nothing is saved. The totals are two cards side by side,
/// each table is a card holding a header row and a list without selection (tabular data is a
/// <see cref="ListView"/> of <see cref="Grid"/> rows under a header <see cref="Grid"/>), numbers on the right. A row is read
/// whole by the screen reader («Mon, November 3: Completed 12, Rewritten 3»). Each period's answer is kept in
/// <see cref="SettingsHost"/> (the 30 days are read when the window opens), so the section opens with its loaded size
/// and a new answer replaces the shown one in place; while it comes, a ring by the period turns.
/// </summary>
internal sealed class StatisticsPage : SettingsPage
{
    /// <summary>A table never grows past this: a year has up to 365 rows, the list scrolls inside its card.</summary>
    private const double TableMaxHeight = 400;

    private string _period = "30";
    private int _request;
    private readonly TextBlock _completed = new(), _rewritten = new();
    private readonly ProgressRing _loading = new() { Width = 20, Height = 20, IsActive = false, Opacity = 0 };
    private FrameworkElement _totals = null!, _byDay = null!, _byPlace = null!, _empty = null!, _note = null!;
    private readonly ListView _dayList = Table(), _placeList = Table();

    protected override string TitleKey => "sec_statistics";

    private int Days => int.Parse(_period, System.Globalization.CultureInfo.InvariantCulture);

    protected override void Build()
    {
        var period = Combo([("7", S("st_week")), ("30", S("st_month")), ("365", S("st_year"))], () => _period, v =>
        {
            _period = v;
            _ = Load();
        });
        AutomationProperties.SetName(period, S("st_period"));
        AutomationProperties.SetName(_loading, S("st_period"));
        var periodRow = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12, Children = { _loading, period } };
        // the period beside the totals' heading, not a card of its own
        var totals = Group(S("st_period"), aside: periodRow);
        var tiles = new Grid { ColumnSpacing = 8, ColumnDefinitions = { new ColumnDefinition(), new ColumnDefinition() } };
        tiles.Children.Add(Total(S("st_completed"), _completed, CardGlyphs.Completed));
        var second = Total(S("st_rewritten"), _rewritten, CardGlyphs.Rewritten);
        Grid.SetColumn(second, 1);
        tiles.Children.Add(second);
        totals.Children.Add(tiles);
        _totals = totals;

        var empty = Group();
        Note(empty, S("st_empty"));
        _empty = empty;
        _byDay = TableGroup(S("st_by_day"), S("st_day"), _dayList);
        _byPlace = TableGroup(S("st_by_place"), S("st_place"), _placeList);
        var note = Group();
        note.Children.Add(Caption(S("st_note")));
        note.Padding = new Thickness(1, 0, 0, 0);
        _note = note;
        Show(StatsView.Read(SettingsHost.LastNode(SettingsHost.StatisticsKey(Days)), Ru));
        _ = Load();
    }

    /// <summary>A total as a card: the icon, the name, the number on the right.</summary>
    private static SettingsCard Total(string label, TextBlock number, string glyph)
    {
        number.Style = StyleOf("TitleTextBlockStyle");
        AutomationProperties.SetName(number, label);
        return new SettingsCard { Header = label, HeaderIcon = Icon(glyph), Content = number };
    }

    private static ListView Table() => new()
    {
        SelectionMode = ListViewSelectionMode.None,
        IsItemClickEnabled = false,
        MaxHeight = TableMaxHeight,
        Padding = new Thickness(0, 0, 0, 4),
    };

    /// <summary>A strong heading over one card: the header row with the column names, a rule, the rows.</summary>
    private StackPanel TableGroup(string title, string first, ListView list)
    {
        var g = Group(title);
        AutomationProperties.SetName(list, title);
        var body = new StackPanel();
        body.Children.Add(Columns(first, S("st_completed"), S("st_rewritten"), true));
        body.Children.Add(new MenuFlyoutSeparator { Padding = new Thickness(0), Margin = new Thickness(0, 0, 0, 2) });
        body.Children.Add(list);
        // a SettingsCard with left content sizes the content to itself, so the columns stopped at their widths
        // and the right part of the card stayed empty; a plain card border stretches the header and the rows to its width
        var card = (Border)Microsoft.UI.Xaml.Markup.XamlReader.Load(
            "<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Padding='0,8,0,4' " +
            "CornerRadius='{ThemeResource ControlCornerRadius}' Background='{ThemeResource CardBackgroundFillColorDefaultBrush}' " +
            "BorderThickness='1' BorderBrush='{ThemeResource CardStrokeColorDefaultBrush}'/>");
        card.Child = body;
        g.Children.Add(card);
        return g;
    }

    private static Grid Columns(string a, string b, string c, bool head)
    {
        var grid = new Grid
        {
            Padding = head ? new Thickness(16, 4, 16, 8) : new Thickness(4, 0, 4, 0),
            ColumnSpacing = 12,
            ColumnDefinitions = { new ColumnDefinition(), new ColumnDefinition { Width = new GridLength(140) }, new ColumnDefinition { Width = new GridLength(140) } },
        };
        foreach (var (text, i) in new[] { (a, 0), (b, 1), (c, 2) })
        {
            var t = head ? Caption(text) : new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap };
            t.TextAlignment = i == 0 ? TextAlignment.Left : TextAlignment.Right;
            t.VerticalAlignment = VerticalAlignment.Center;
            Grid.SetColumn(t, i);
            grid.Children.Add(t);
        }
        return grid;
    }

    /// <summary>Reads the period; the shown answer (the kept one of this period, or the last one) stays until the new
    /// one comes, so the page keeps its size.</summary>
    private async Task Load()
    {
        var id = ++_request;
        var key = SettingsHost.StatisticsKey(Days);
        if (StatsView.Read(SettingsHost.LastNode(key), Ru) is { } kept)
            Show(kept);
        _loading.IsActive = true;
        _loading.Opacity = 1;
        var stats = await Session.Ask("get_statistics", Core.CommandArgs.GetStatistics(Days));
        SettingsHost.Remember(key, stats);
        if (id != _request)
            return;
        _loading.IsActive = false;
        _loading.Opacity = 0;
        if (StatsView.Read(stats is { } s ? JsonNode.Parse(s.GetRawText()) : null, Ru) is { } view)
            Show(view);
    }

    /// <summary>Nothing loaded yet: only the period; empty: the note «no words yet»; else the totals and the tables.</summary>
    private void Show(StatsView? view)
    {
        var shown = view is not null;
        _totals.Visibility = _note.Visibility = shown ? Visibility.Visible : Visibility.Collapsed;
        _empty.Visibility = view is { Empty: true } ? Visibility.Visible : Visibility.Collapsed;
        _byDay.Visibility = _byPlace.Visibility = view is { Empty: false } ? Visibility.Visible : Visibility.Collapsed;
        if (view is null)
            return;
        _completed.Text = Format.Count(view.Completed, Ru);
        _rewritten.Text = Format.Count(view.Rewritten, Ru);
        Fill(_dayList, view.Days);
        Fill(_placeList, view.Places);
    }

    /// <summary>Replaces the rows only when they differ (the same answer again changes nothing on screen).</summary>
    private static void Fill(ListView list, IReadOnlyList<StatRow> rows)
    {
        if (list.Tag is IReadOnlyList<StatRow> shown && shown.SequenceEqual(rows))
            return;
        list.Tag = rows;
        list.Items.Clear();
        foreach (var r in rows)
        {
            var item = new ListViewItem { Content = Columns(r.Name, r.Completed, r.Rewritten, false), HorizontalContentAlignment = HorizontalAlignment.Stretch };
            AutomationProperties.SetName(item, $"{r.Name}: {S("st_completed")} {r.Completed}, {S("st_rewritten")} {r.Rewritten}");
            list.Items.Add(item);
        }
    }
}
