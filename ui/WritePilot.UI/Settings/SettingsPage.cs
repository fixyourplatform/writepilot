using System.Numerics;
using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Microsoft.UI.Xaml.Navigation;
using Windows.UI.ViewManagement;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// A settings section: the title fixed at the top (at most
/// 1020 px wide), 24 px under it a scrolled column (at most 1000 px wide, the groups coming in with the entrance and
/// reposition transitions unless Windows turns animations off) of groups — a strong heading and settings cards (<see cref="SettingsCard"/>: name, description under
/// it, control on the right). A section builds its controls once in <see cref="Build"/> and registers with
/// <see cref="Bind"/> how each shows the saved settings; every new <see cref="SettingsSession.View"/> runs them (events
/// of controls set that way are ignored, see <see cref="Refreshing"/>), so the focus stays where it was. A failed save
/// shows its error over the groups. The test step <c>-end</c> scrolls to the end, <c>-mid</c> brings the second group to
/// the top.
/// </summary>
internal abstract class SettingsPage : Page
{
    private readonly ScrollViewer _scroll = new() { HorizontalScrollMode = ScrollMode.Disabled, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
    private readonly StackPanel _column = new() { MaxWidth = 1000 };
    private readonly InfoBar _error = new() { Severity = InfoBarSeverity.Error, IsClosable = true, IsOpen = false, Margin = new Thickness(0, 0, 0, 8) };
    private readonly List<Action> _refresh = [];
    private readonly List<FrameworkElement> _groups = [];
    private UiStep? _step;
    private bool _built;
    private readonly bool _animate;
    private static readonly TimeSpan Entrance = TimeSpan.FromMilliseconds(333);

    protected SettingsSession Session { get; private set; } = null!;

    /// <summary>True while <see cref="Bind"/> actions set controls: their change events must not save.</summary>
    protected bool Refreshing { get; private set; }

    protected static bool Ru => SettingsHost.Ru;

    protected static string S(string key) => SettingsHost.S(key);

    protected abstract string TitleKey { get; }

    // Vertical spacing as Windows Settings, measured with UI Automation and pixels at
    // 96 DPI in Windows 11 26300 («Bluetooth & devices» → Devices) against this window at the same size:
    // title baseline 86 epx from the window top (here 100 with 20) → 6; title baseline → first card 26 (here 40) → 10;
    // 3 epx between cards (here 2); last card → next group's heading line 32 and heading → first card 8, 59 in all with
    // a 19-epx line (here 30 + 6 + 2 around the heading, 58 measured; now 32 + 5 + 3); untitled groups 19–20 epx apart in a
    // screenshot of the page with Bluetooth (the test machine has none to measure it), here 30. Cards are 69 epx high in
    // both, their padding is left as it is.
    private const double TitleTop = 6, TitleToContent = 10, HeadingTop = 32, HeadingBottom = 5, GroupGap = 19;
    protected const double CardGap = 3;

    protected abstract void Build();

    protected SettingsPage()
    {
        var title = new TextBlock { Text = S(TitleKey), Style = StyleOf("TitleTextBlockStyle"), Margin = new Thickness(0, TitleTop, 0, 0), MaxWidth = 1020 };
        AutomationProperties.SetHeadingLevel(title, AutomationHeadingLevel.Level1);
        _column.Children.Add(_error);
        _animate = new UISettings().AnimationsEnabled;
        _scroll.Content = new Grid { Padding = new Thickness(0, 0, 20, 48), Children = { _column } };
        var root = new Grid { Padding = new Thickness(20, 0, 0, 0), RowSpacing = TitleToContent, RowDefinitions = { new RowDefinition { Height = GridLength.Auto }, new RowDefinition() } };
        root.Children.Add(title);
        Grid.SetRow(_scroll, 1);
        root.Children.Add(_scroll);
        Content = root;
        Loaded += (_, _) =>
        {
            if (_built)
                Attach();
        };
        Unloaded += (_, _) => Detach();
    }

    protected override void OnNavigatedTo(NavigationEventArgs e) => Open(e.Parameter as UiStep);

    /// <summary>Opens the page with the test step (or none). The settings window sets the page as the frame's content
    /// and calls this instead of <c>Frame.Navigate</c>: the code-only internal pages are unknown to the XAML type
    /// provider, and Navigate to them crashed the process natively.</summary>
    internal async void Open(UiStep? step)
    {
        _step = step;
        try
        {
            Session = await SettingsHost.SessionAsync();
        }
        catch (Exception ex) when (ex is CommandException or ServerGoneException or InvalidDataException)
        {
            ShowError(ex.Message);
            return;
        }
        Build();
        _built = true;
        Attach();
        Refresh(Session.View);
        UpdateLayout();
        ApplyStep();
        if (_reveal is { } reveal)
        {
            _reveal = null;
            BringCard(reveal);
        }
        ShowWhenSettled(() =>
        {
            if (_clock is { } clock)
                StartMeasure(clock);
        });
    }

    /// <summary>The column stays transparent until a frame passes in which no group changed its height (at most 8
    /// frames), then shows. A SettingsCard first takes the spacing of its wrapped layout (the content under the header,
    /// 8 px more) and drops it one layout pass after its first frame, when the toolkit's state change event reaches it:
    /// settled unseen, the first visible frame of every section has its final sizes.</summary>
    private void ShowWhenSettled(Action shown)
    {
        _column.Opacity = 0;
        if (_animate)
            _column.Translation = new Vector3(0, 50, 0);
        var gate = new SettleGate();
        var groups = _groups.ToList();
        void OnSize(object sender, SizeChangedEventArgs e) => gate.Changed();
        void OnRendered(object? sender, object e)
        {
            if (!gate.Frame(IsLoaded))
                return;
            CompositionTarget.Rendered -= OnRendered;
            foreach (var g in groups)
                g.SizeChanged -= OnSize;
            if (_animate)
            {
                // The entrance (EntranceThemeTransition FromVerticalOffset=50) played on the settled column
                // as a whole: a children transition would have run while it was still transparent and settling.
                _column.OpacityTransition = new ScalarTransition { Duration = Entrance };
                _column.TranslationTransition = new Vector3Transition { Duration = Entrance };
                _column.ChildrenTransitions = new TransitionCollection { new RepositionThemeTransition { IsStaggeringEnabled = false } };
            }
            _column.Opacity = 1;
            _column.Translation = Vector3.Zero;
            shown();
        }
        foreach (var g in groups)
            g.SizeChanged += OnSize;
        CompositionTarget.Rendered += OnRendered;
    }

    private System.Diagnostics.Stopwatch? _clock;
    private string _key = "";

    /// <summary>Starts the clock of the section opening (the window calls it just before showing the page).</summary>
    internal void Measure(string key)
    {
        _key = key;
        _clock = System.Diagnostics.Stopwatch.StartNew();
    }

    /// <summary>The smoothness measure in ui.log: <c>section_shown</c> — milliseconds from the choice of the
    /// section to its first visible frame (after ShowWhenSettled); <c>section_layout</c> — how many times a group changed its height in the
    /// 2 s after that frame (0 = the first frame was the final one), with the first changes.</summary>
    private void StartMeasure(System.Diagnostics.Stopwatch clock)
    {
        _clock = null;
        var changes = 0;
        var details = new List<string>();
        string? parts = null;
        Dictionary<FrameworkElement, (double H, double M)>? first = null;
        void OnSize(object sender, SizeChangedEventArgs e)
        {
            if (Math.Abs(e.NewSize.Height - e.PreviousSize.Height) < 0.5)
                return;
            changes++;
            if (details.Count < 6)
                details.Add($"g{_groups.IndexOf((FrameworkElement)sender)}:{e.PreviousSize.Height:0}->{e.NewSize.Height:0}@{clock.ElapsedMilliseconds}");
            parts ??= Changed(first!);
        }
        void OnRendered(object? sender, object e)
        {
            if (!IsLoaded)
                return;
            CompositionTarget.Rendered -= OnRendered;
            App.Log.Write("section_shown", App.Fields(("section", _key), ("ms", clock.ElapsedMilliseconds)));
            var groups = _groups.ToList();
            first = [];
            foreach (var g in groups)
            {
                Walk(g, fe => first[fe] = (fe.ActualHeight, fe.Margin.Top + fe.Margin.Bottom));
                g.SizeChanged += OnSize;
            }
            // A field: a timer only a local holds may be collected before it ticks (the line was missing in 4 sections).
            var timer = _layoutTimer = DispatcherQueue.CreateTimer();
            timer.Interval = TimeSpan.FromSeconds(2);
            timer.IsRepeating = false;
            timer.Tick += (_, _) =>
            {
                _layoutTimer = null;
                foreach (var g in groups)
                    g.SizeChanged -= OnSize;
                App.Log.Write("section_layout", App.Fields(("section", _key), ("changes", changes), ("detail", string.Join(" ", details)), ("parts", parts)));
            };
            timer.Start();
        }
        CompositionTarget.Rendered += OnRendered;
    }

    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _layoutTimer;

    // ---- «Find a setting» ------------------------------------------------------------------------------------------

    private string? _reveal;

    /// <summary>The cards of the section for the search: the page is built off screen from the data the window already
    /// read (as when it opens, without attaching to the session), so the index follows the pages and has no list of its
    /// own. Header and description as shown, the card's glyph.</summary>
    internal async Task<List<(string Header, string? Description, IconElement? Icon)>> IndexAsync()
    {
        Session = await SettingsHost.SessionAsync();
        Build();
        var found = new List<(string, string?, IconElement?)>();
        Cards(_column, fe =>
        {
            var (description, icon) = fe switch
            {
                SettingsCard c => (c.Description as string, c.HeaderIcon),
                SettingsExpander x => (x.Description as string, x.HeaderIcon),
                _ => (null, null),
            };
            if (HeaderOf(fe) is { } h)
                found.Add((h, description, icon));
        });
        return found;
    }

    /// <summary>Scrolls the card named <paramref name="header"/> to the top of the section (now, or once it is built).</summary>
    internal void Reveal(string header)
    {
        if (_built)
            BringCard(header);
        else
            _reveal = header;
    }

    private void BringCard(string header)
    {
        FrameworkElement? hit = null;
        Cards(_column, fe => hit ??= HeaderOf(fe) == header ? fe : null);
        hit?.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0, AnimationDesired = false });
    }

    private static string? HeaderOf(FrameworkElement fe) => fe switch
    {
        SettingsCard { Header: string h } => h,
        SettingsExpander { Header: string h } => h,
        _ => null,
    };

    /// <summary>The cards and expanders under <paramref name="d"/> by the element tree as built (panels, borders,
    /// expander items), so it works before the page has a visual tree.</summary>
    private static void Cards(object? d, Action<FrameworkElement> visit)
    {
        switch (d)
        {
            case SettingsExpander x:
                visit(x);
                foreach (var item in x.Items)
                    Cards(item, visit);
                break;
            case SettingsCard c:
                visit(c);
                break;
            case Panel p:
                foreach (var child in p.Children)
                    Cards(child, visit);
                break;
            case Border b:
                Cards(b.Child, visit);
                break;
            case ContentControl cc when cc.Content is UIElement:
                Cards(cc.Content, visit);
                break;
        }
    }

    private static void Walk(DependencyObject d, Action<FrameworkElement> visit)
    {
        if (d is FrameworkElement fe)
            visit(fe);
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(d); i++)
            Walk(VisualTreeHelper.GetChild(d, i), visit);
    }

    /// <summary>The innermost elements whose height or vertical margin changed since the first frame (type/name, height,
    /// margin), the first five: where a group's change comes from.</summary>
    private static string Changed(Dictionary<FrameworkElement, (double H, double M)> first)
    {
        bool Moved(FrameworkElement fe) => first.TryGetValue(fe, out var was) &&
            (Math.Abs(fe.ActualHeight - was.H) >= 0.5 || Math.Abs(fe.Margin.Top + fe.Margin.Bottom - was.M) >= 0.5);
        var leaves = first.Keys.Where(fe => Moved(fe) && !Enumerable.Range(0, VisualTreeHelper.GetChildrenCount(fe))
            .Any(i => VisualTreeHelper.GetChild(fe, i) is FrameworkElement c && Moved(c)));
        return string.Join(" ", leaves.Take(5).Select(fe =>
            $"{fe.GetType().Name}/{fe.Name}:h{first[fe].H:0}->{fe.ActualHeight:0},m{first[fe].M:0}->{fe.Margin.Top + fe.Margin.Bottom:0}"));
    }

    private bool _attached;

    private void Attach()
    {
        if (_attached)
            return;
        _attached = true;
        Session.Changed += Refresh;
        Session.Failed += ShowError;
        OnAttach();
    }

    private void Detach()
    {
        if (!_attached)
            return;
        _attached = false;
        Session.Changed -= Refresh;
        Session.Failed -= ShowError;
        OnDetach();
    }

    /// <summary>The page is shown and built: subscribe to the section's own events here.</summary>
    protected virtual void OnAttach()
    {
    }

    /// <summary>The page left the window: unsubscribe what <see cref="OnAttach"/> subscribed.</summary>
    protected virtual void OnDetach()
    {
    }

    private void Refresh(JsonObject _)
    {
        Refreshing = true;
        try
        {
            foreach (var apply in _refresh)
                apply();
        }
        finally
        {
            Refreshing = false;
        }
    }

    /// <summary>Runs the registered actions again (after a section's own data changed).</summary>
    protected void RefreshNow() => Refresh(Session.View);

    /// <summary>Registers how a control shows the settings: in <see cref="BindScope"/> when a section rebuilds part of
    /// itself (it clears that list on a rebuild), else for the page's life.</summary>
    protected void Bind(Action apply) => (BindScope ?? _refresh).Add(apply);

    protected List<Action>? BindScope { get; set; }

    protected void ShowError(string message)
    {
        _error.Message = message;
        _error.IsOpen = true;
    }

    protected void ClearError() => _error.IsOpen = false;

    /// <summary>The test step, half a second after the page is built (as the former web window waited); General calls it
    /// again when the model list arrives.</summary>
    protected void ApplyStep()
    {
        if (_step is not { } step || !(step.ToEnd || step.Mid))
            return;
        var timer = _stepTimer = DispatcherQueue.CreateTimer();
        timer.Interval = TimeSpan.FromMilliseconds(500);
        timer.IsRepeating = false;
        timer.Tick += (_, _) =>
        {
            _stepTimer = null;
            _scroll.UpdateLayout();
            if (step.ToEnd)
                _scroll.ChangeView(null, _scroll.ScrollableHeight, null, true);
            else if (_groups.Count > 1)
                _scroll.ChangeView(null, _groups[1].TransformToVisual(_column).TransformPoint(default).Y, null, true);
        };
        timer.Start();
    }

    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _stepTimer;

    protected static Style StyleOf(string key) => (Style)Application.Current.Resources[key];

    /// <summary>A group: a strong heading (none for the first, untitled group) over cards 2 px apart.</summary>
    protected StackPanel Group(string? title = null, int at = -1, FrameworkElement? aside = null)
    {
        var box = new StackPanel { Spacing = CardGap };
        if (title is not null)
        {
            var head = new TextBlock { Text = title, Style = StyleOf("BodyStrongTextBlockStyle"), VerticalAlignment = VerticalAlignment.Center };
            AutomationProperties.SetHeadingLevel(head, AutomationHeadingLevel.Level2);
            var row = new Grid { Margin = new Thickness(1, HeadingTop, 0, HeadingBottom), ColumnDefinitions = { new ColumnDefinition(), new ColumnDefinition { Width = GridLength.Auto } } };
            row.Children.Add(head);
            if (aside is not null)
            {
                Grid.SetColumn(aside, 1);
                row.Children.Add(aside);
            }
            box.Children.Add(row);
        }
        else if (_groups.Count > 0)
            box.Margin = new Thickness(0, GroupGap, 0, 0);
        if (at < 0)
            _column.Children.Add(box);
        else
            _column.Children.Insert(at, box);
        _groups.Add(box);
        return box;
    }

    /// <summary>The header of the section template: the section's colour icon on a card tile, the section's lead
    /// text beside it. Only sections that have a lead get one.</summary>
    protected void Header(TextBlock lead)
    {
        lead.Style = StyleOf("BodyTextBlockStyle");
        lead.TextWrapping = TextWrapping.Wrap;
        lead.VerticalAlignment = VerticalAlignment.Center;
        var row = new Grid { ColumnSpacing = 16, ColumnDefinitions = { new ColumnDefinition { Width = GridLength.Auto }, new ColumnDefinition() } };
        row.Children.Add(Tile(SectionIcons.Make(_key, 48)));
        Grid.SetColumn(lead, 1);
        row.Children.Add(lead);
        Group().Children.Add(row);
    }

    /// <summary>A 72 epx tile on the card fill with the overlay corner radius, from markup so a live theme change
    /// recolours it.</summary>
    protected static Border Tile(UIElement child)
    {
        var b = (Border)Microsoft.UI.Xaml.Markup.XamlReader.Load(
            "<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Width='72' Height='72' VerticalAlignment='Top' " +
            "CornerRadius='{ThemeResource OverlayCornerRadius}' Background='{ThemeResource CardBackgroundFillColorDefaultBrush}' " +
            "BorderThickness='1' BorderBrush='{ThemeResource CardStrokeColorDefaultBrush}'/>");
        b.Child = child;
        return b;
    }

    /// <summary>Where the next group would go now (to put a group above later ones).</summary>
    protected int ColumnCount => _column.Children.Count;

    /// <summary>A card: the name, the description under it, the control on the right; the control is named after the
    /// card for the screen reader (<paramref name="name"/> when the card's name alone is ambiguous); without a group the caller places it.</summary>
    protected static SettingsCard Card(Panel? group, string header, string? description = null, FrameworkElement? control = null, string? name = null)
    {
        var card = new SettingsCard { Header = header, Description = description, Content = control, HeaderIcon = IconFor(header) };
        if (control is not null)
        {
            AutomationProperties.SetName(control, name ?? header);
            if (description is not null)
                AutomationProperties.SetHelpText(control, description);
            if (control is ComboBox)
                UnderWhenNarrow(card, control);
        }
        group?.Children.Add(card);
        return card;
    }

    /// <summary>The header of a card needs this much beside its control (icon, padding and a few words).</summary>
    private const double HeaderRoom = 300;

    /// <summary>A list as wide as its longest item (<c>Fill</c>; the Esc list is 500 epx) left the header of its card no width, the header wrapped a letter per line and the card grew
    /// tall and empty with the list in its middle. When the card cannot give the header <see cref="HeaderRoom"/> beside the
    /// control, the control goes under the header (SettingsCard's own vertical layout), as at narrow widths.</summary>
    private static void UnderWhenNarrow(SettingsCard card, FrameworkElement control)
    {
        void Fit()
        {
            if (card.ActualWidth <= 0)
                return;
            var want = card.ActualWidth - control.MinWidth < HeaderRoom ? ContentAlignment.Vertical : ContentAlignment.Right;
            if (card.ContentAlignment != want)
                card.ContentAlignment = want;
        }
        card.SizeChanged += (_, _) => Fit();
        control.RegisterPropertyChangedCallback(FrameworkElement.MinWidthProperty, (_, _) => Fit()); // the model list refills
    }

    /// <summary>A main setting with its dependent ones inside (as the WinUI gallery's «Sound» → «Enable Spatial Audio»): the header card holds the main control, <paramref name="items"/> are the
    /// dependent cards. Open from the start: the dependent settings stay in view and in the UIA tree, and nothing changes
    /// height after the first frame.</summary>
    protected static SettingsExpander Expander(Panel group, string header, string? description, FrameworkElement control, IconElement? icon, params SettingsCard[] items)
    {
        var e = new SettingsExpander { Header = header, Description = description, Content = control, HeaderIcon = icon ?? IconFor(header), IsExpanded = true };
        AutomationProperties.SetName(control, header);
        if (description is not null)
            AutomationProperties.SetHelpText(control, description);
        foreach (var c in items)
        {
            c.HeaderIcon = null; // the nested cards have no icons of their own
            e.Items.Add(c);
        }
        group.Children.Add(e);
        return e;
    }

    /// <summary>A card icon: a Segoe Fluent Icons glyph in the theme's text colour, so the
    /// contrast themes recolour it.</summary>
    protected static FontIcon Icon(string glyph) => new() { Glyph = glyph };

    /// <summary>The icon of the card named <paramref name="header"/> (<see cref="CardGlyphs"/>), or none.</summary>
    protected static FontIcon? IconFor(string header) => CardGlyphs.ForHeader(header, S) is { } g ? Icon(g) : null;

    /// <summary>A switch with the on/off words of the window.</summary>
    protected ToggleSwitch Toggle(Func<bool> get, Action<bool> set, Func<bool>? enabled = null)
    {
        var t = new ToggleSwitch { OnContent = S("on"), OffContent = S("off"), MinWidth = 0 };
        t.Toggled += (_, _) =>
        {
            if (!Refreshing)
                set(t.IsOn);
        };
        Bind(() =>
        {
            t.IsOn = get();
            if (enabled is not null)
                t.IsEnabled = enabled();
        });
        return t;
    }

    /// <summary>A choice of a few values, drawn as a combo box.</summary>
    protected ComboBox Combo(IReadOnlyList<(string Value, string Label)> items, Func<string> get, Action<string> set, Func<bool>? enabled = null)
    {
        var c = new ComboBox { MinWidth = 160 };
        Fill(c, items);
        c.SelectionChanged += (_, _) =>
        {
            if (!Refreshing && c.SelectedItem is ComboBoxItem { Tag: string v })
                set(v);
        };
        Bind(() =>
        {
            var v = get();
            c.SelectedItem = c.Items.OfType<ComboBoxItem>().FirstOrDefault(i => (string)i.Tag == v);
            if (enabled is not null)
                c.IsEnabled = enabled();
        });
        return c;
    }

    /// <summary>Replaces the items of a combo box (callers keep <see cref="Refreshing"/> on while doing it) and makes the
    /// closed box as wide as its longest item: the list opens on the box's left edge and is at least as wide as its
    /// items, so a box narrower than them (MinWidth 160 for «Local model, the same as for suggestions») had its list
    /// stick out to the right past the card and the window.</summary>
    protected static void Fill(ComboBox c, IEnumerable<(string Value, string Label)> items)
    {
        c.Items.Clear();
        foreach (var (value, label) in items)
            c.Items.Add(new ComboBoxItem { Content = label, Tag = value });
        FitWidth(c);
    }

    /// <summary>Makes the closed box as wide as its longest text item (see <c>Fill</c>); an item made of an icon and a
    /// text (the model list) carries its text in the panel's <c>Tag</c> and adds the icon column (16 + 10).</summary>
    protected static void FitWidth(ComboBox c)
    {
        var widest = 0.0;
        foreach (var content in c.Items.OfType<ComboBoxItem>().Select(i => i.Content))
        {
            var (label, extra) = content switch { string s => (s, 0.0), Panel { Tag: string s } => (s, 26.0), _ => (null, 0.0) };
            if (label is null)
                continue;
            var t = new TextBlock { Text = label, FontSize = c.FontSize };
            t.Measure(new Windows.Foundation.Size(double.PositiveInfinity, double.PositiveInfinity));
            widest = Math.Max(widest, t.DesiredSize.Width + extra);
        }
        // the box's text padding (12) and drop-down glyph column (38) plus borders; the list item pads its text by 11 + 11
        c.MinWidth = Math.Max(160, Math.Ceiling(widest) + 56);
    }

    protected static Button Button(string text, Action click, bool accent = false)
    {
        var b = new Button { Content = text };
        if (accent)
            b.Style = StyleOf("AccentButtonStyle");
        b.Click += (_, _) => click();
        return b;
    }

    /// <summary>A text field that saves itself after half a second without typing and when it loses the focus
    /// (TextBox.tsx); a new value from outside replaces the text unless it is being edited.</summary>
    protected TextBox AutoSaveBox(Func<string> get, Action<string> save, int rows)
    {
        var box = new TextBox { AcceptsReturn = rows > 1, TextWrapping = rows > 1 ? TextWrapping.Wrap : TextWrapping.NoWrap, IsSpellCheckEnabled = false };
        if (rows > 1)
            box.MinHeight = 20 * rows + 12;
        var saved = "";
        var timer = DispatcherQueue.CreateTimer();
        timer.Interval = TimeSpan.FromMilliseconds(500);
        timer.IsRepeating = false;
        void Flush()
        {
            timer.Stop();
            if (box.Text != saved)
            {
                saved = box.Text;
                save(saved);
            }
        }
        timer.Tick += (_, _) => Flush();
        box.TextChanged += (_, _) =>
        {
            if (Refreshing)
                return;
            timer.Stop();
            timer.Start();
        };
        box.LostFocus += (_, _) => Flush();
        Bind(() =>
        {
            if (timer.IsRunning)
                return;
            saved = get();
            if (box.Text != saved)
                box.Text = saved;
        });
        return box;
    }

    /// <summary>A note in the column (InfoBar without a close button): informational or a problem.</summary>
    protected static InfoBar Note(Panel group, string text, bool problem = false)
    {
        var bar = new InfoBar { Message = text, IsOpen = true, IsClosable = false, Severity = problem ? InfoBarSeverity.Error : InfoBarSeverity.Informational };
        group.Children.Add(bar);
        return bar;
    }

    /// <summary>A caption line (secondary text) for a card's lower part or a group.</summary>
    /// (No explicit secondary brush: a brush taken in code would not follow a live change to a contrast theme.)
    protected static TextBlock Caption(string text) =>
        new() { Text = text, TextWrapping = TextWrapping.Wrap, Style = StyleOf("CaptionTextBlockStyle") };
}
