using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core;

namespace WritePilot.UI.Wizard;

/// <summary>A row of the model list, built once and updated in place while its model downloads.</summary>
internal sealed class RowView
{
    private readonly FontIcon _mark = new() { FontSize = 16 };
    private readonly TextBlock _name = new() { TextWrapping = TextWrapping.Wrap };
    private readonly TextBlock _detail;
    private readonly TextBlock _size;
    private readonly TextBlock _state = new() { VerticalAlignment = VerticalAlignment.Center, MinWidth = 120, TextAlignment = TextAlignment.Right };

    public Grid Root { get; } = new() { Padding = new Thickness(0, 8, 0, 8), ColumnSpacing = 12 };

    /// <param name="page">The resources of the page with the styles <c>Caption</c> and <c>Muted</c>.</param>
    public RowView(ResourceDictionary page)
    {
        _mark.Foreground = (Microsoft.UI.Xaml.Media.Brush)Application.Current.Resources["AccentTextFillColorPrimaryBrush"];
        _detail = new TextBlock { Style = (Style)page["Caption"] };
        _size = new TextBlock { Style = (Style)page["Muted"], VerticalAlignment = VerticalAlignment.Center };
        foreach (var width in new[] { new GridLength(24), new GridLength(1, GridUnitType.Star), GridLength.Auto, GridLength.Auto })
            Root.ColumnDefinitions.Add(new ColumnDefinition { Width = width });
        var names = new StackPanel();
        names.Children.Add(_name);
        names.Children.Add(_detail);
        Grid.SetColumn(names, 1);
        Grid.SetColumn(_size, 2);
        Grid.SetColumn(_state, 3);
        Root.Children.Add(_mark);
        Root.Children.Add(names);
        Root.Children.Add(_size);
        Root.Children.Add(_state);
    }

    public void Set(OptionRow r)
    {
        Root.Tag = r.Id;
        _name.Text = r.Name;
        _detail.Text = r.Detail ?? "";
        _detail.Visibility = r.Detail is null ? Visibility.Collapsed : Visibility.Visible;
        _size.Text = r.Size ?? "";
        var state = string.Join(" ", new[] { r.State, r.Figure }.Where(x => x is not null));
        _state.Text = state;
        _state.FontWeight = r.Active ? FontWeights.SemiBold : FontWeights.Normal;
        _mark.Glyph = r.Command ? "" : r.Checked ? "" : "";
        ToolTipService.SetToolTip(Root, r.Hint);
        // The screen reader hears the row as one item: name, size, state and what the model is.
        AutomationProperties.SetName(Root, string.Join(", ", new[] { r.Name, r.Size, state, r.Hint }.Where(x => !string.IsNullOrEmpty(x))));
    }
}
