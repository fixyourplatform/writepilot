using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI;

/// <summary>
/// «Find a setting» in the title bar, as Windows Settings: the words typed are looked for in the names
/// and descriptions of the sections' cards and in the section names; a result opens its section scrolled to the card.
/// The index is built once, on the first focus, from the pages themselves (<see cref="Settings.SettingsPage.IndexAsync"/>),
/// and again after a change of language.
/// </summary>
public sealed partial class MainWindow
{
    private sealed record Hit(string Section, string Header, string? Description, string? Glyph, bool IsSection);

    private Task<List<Hit>>? _index;

    /// <summary>The box as wide as Windows Settings' (516 of 1200 epx: 43 % of the title bar, 240–520 epx), the text
    /// clear of the magnifier drawn on its left (the box does not pass its Padding to its inner TextBox).</summary>
    private void LayoutSearch()
    {
        AppTitleBar.SizeChanged += (_, _) => SearchHost.Width = Math.Clamp(AppTitleBar.ActualWidth * 0.43, 240, 520);
        Search.Loaded += (_, _) =>
        {
            if (Inner<TextBox>(Search) is { } box)
                box.Padding = new Thickness(38, box.Padding.Top, box.Padding.Right, box.Padding.Bottom);
        };
    }

    private static T? Inner<T>(DependencyObject d) where T : DependencyObject
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(d); i++)
        {
            var c = VisualTreeHelper.GetChild(d, i);
            if (c is T t)
                return t;
            if (Inner<T>(c) is { } found)
                return found;
        }
        return null;
    }

    private void LocalizeSearch()
    {
        Search.PlaceholderText = Strings.Get("settingsSearch");
        AutomationProperties.SetName(Search, Strings.Get("settingsSearch"));
        _index = null;
    }

    private async Task<List<Hit>> BuildIndex()
    {
        var hits = new List<Hit>();
        foreach (var e in _pages.Entries)
        {
            if (e.Key == "home")
                continue; // the overview repeats cards of the other sections
            hits.Add(new Hit(e.Key, Strings.Get(e.TitleKey), null, null, true));
            try
            {
                var page = (Settings.SettingsPage)Activator.CreateInstance(e.PageType, nonPublic: true)!;
                foreach (var (header, description, icon) in await page.IndexAsync())
                    hits.Add(new Hit(e.Key, header, description, (icon as FontIcon)?.Glyph, false));
            }
            catch (Exception ex) when (ex is CommandException or ServerGoneException or InvalidDataException)
            {
                App.Log.Write("search_index_failed", App.Fields(("section", e.Key)));
            }
        }
        return hits;
    }

    private void Search_GotFocus(object sender, RoutedEventArgs e) => _index ??= BuildIndex();

    private async void Search_TextChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args)
    {
        if (args.Reason != AutoSuggestionBoxTextChangeReason.UserInput)
            return;
        var query = sender.Text;
        if (string.IsNullOrWhiteSpace(query))
        {
            sender.ItemsSource = null;
            return;
        }
        var index = await (_index ??= BuildIndex());
        if (sender.Text != query)
            return; // typed on while the index was built
        var found = SettingsSearchMatch.Rank(index, query, h => h.Header, h => h.Description);
        sender.ItemsSource = found.Count == 0
            ? new List<object> { new TextBlock { Text = Strings.Get("settingsSearchNone"), Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"] } }
            : found.Select(Row).ToList();
    }

    /// <summary>A result row: the card's glyph (or the section's colour icon), the name, the section on the right.</summary>
    private FrameworkElement Row(Hit h)
    {
        var row = new Grid { ColumnSpacing = 12, Tag = h, Padding = new Thickness(0, 6, 0, 6) };
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        row.ColumnDefinitions.Add(new ColumnDefinition());
        row.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        IconElement icon = h.Glyph is { } g ? new FontIcon { Glyph = g, FontSize = 16 } : SectionIcons.Make(h.Section, 16);
        icon.VerticalAlignment = VerticalAlignment.Center;
        row.Children.Add(icon);
        var name = new TextBlock { Text = h.Header, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center };
        Grid.SetColumn(name, 1);
        row.Children.Add(name);
        var sectionName = _pages.Find(h.Section) is { } entry ? Strings.Get(entry.TitleKey) : h.Section;
        if (!h.IsSection)
        {
            var section = new TextBlock
            {
                Text = sectionName, VerticalAlignment = VerticalAlignment.Center,
                Style = (Style)Application.Current.Resources["CaptionTextBlockStyle"],
                Foreground = (Brush)Application.Current.Resources["TextFillColorSecondaryBrush"],
            };
            Grid.SetColumn(section, 2);
            row.Children.Add(section);
        }
        AutomationProperties.SetName(row, h.IsSection ? h.Header : $"{h.Header}, {sectionName}");
        return row;
    }

    private void Search_QuerySubmitted(AutoSuggestBox sender, AutoSuggestBoxQuerySubmittedEventArgs args)
    {
        // A click on a row and Enter on a row come here (SuggestionChosen also fires while the arrows walk the list);
        // Enter without a chosen row takes the first result, as Windows Settings does
        var h = args.ChosenSuggestion as FrameworkElement ?? (sender.ItemsSource as List<FrameworkElement>)?.FirstOrDefault();
        if (h is { Tag: Hit hit })
            Go(hit);
    }

    private void Go(Hit h)
    {
        var item = Nav.MenuItems.OfType<NavigationViewItem>().FirstOrDefault(i => (string)i.Tag == h.Section);
        if (item is null)
            return;
        if (ReferenceEquals(Nav.SelectedItem, item))
        {
            if (h.IsSection)
                Navigate(h.Section);
            else if (ContentFrame.Content is Settings.SettingsPage page)
                page.Reveal(h.Header);
            return;
        }
        _searchReveal = h.IsSection ? null : h.Header;
        Nav.SelectedItem = item; // navigates in Nav_SelectionChanged, which takes _searchReveal
    }

    private string? _searchReveal;
}
