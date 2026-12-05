using System.Runtime.InteropServices;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using Windows.Graphics;
using Windows.UI;
using Windows.UI.ViewManagement;
using WritePilot.UI.Core;
using WritePilot.UI.Wizard;

namespace WritePilot.UI;

/// <summary>
/// The one main window: the settings sections of <see cref="PageRegistry"/> in a NavigationView on Mica. A section
/// page gets the <see cref="UiStep"/> of the test variable (or null) as its navigation parameter, for <c>-end</c>/<c>-mid</c>.
/// A wizard step opens <see cref="SectionPages.Wizard"/> full-window when one is registered, and so does the first
/// opening while the wizard was not gone through (app/ui/src/main.tsx, <c>mode</c>).
/// </summary>
public sealed partial class MainWindow : Window
{
    private readonly PageRegistry _pages;
    private UiStep? _step;

    /// <summary>The open main window (there is one at most): the wizard and the section General reach it here.</summary>
    internal static MainWindow? Instance { get; private set; }

    public MainWindow(PageRegistry pages, UiStep? step)
    {
        InitializeComponent();
        _pages = pages;
        Instance = this;
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(AppTitleBar);
        AppWindow.TitleBar.PreferredHeightOption = TitleBarHeightOption.Tall;
        // The taskbar button and Alt+Tab take the window's own icon, not the title bar's: the product icon of the package.
        AppWindow.SetIcon(System.IO.Path.Combine(AppContext.BaseDirectory, "Assets", "icon.ico"));
        ApplyCaptionColors();
        Root.ActualThemeChanged += (_, _) => ApplyCaptionColors();
        _ui.ColorValuesChanged += (_, _) => DispatcherQueue.TryEnqueue(() =>
        {
            ApplyCaptionColors();
            ContrastChanged();
        });
        SizeWindow();
        Closed += (_, _) => Instance = ReferenceEquals(Instance, this) ? null : Instance;
        AutomationProperties.SetName(Nav, Strings.Get("settingsNav"));
        LocalizeSearch();
        LayoutSearch();
        // the item's icon box is 16 epx by default and shrank the 20-epx colour icons to 13 epx of drawing, too small
        // to read; the box takes the icon at its own size (set before the items get their template)
        Nav.Resources["NavigationViewItemOnLeftIconBoxHeight"] = 20.0;
        foreach (var e in pages.Entries)
            Nav.MenuItems.Add(new NavigationViewItem { Content = Strings.Get(e.TitleKey), Icon = SectionIcons.Make(e.Key), Tag = e.Key });
        _contrast = SectionIcons.HighContrast;
        // The window shows first (title bar, navigation, Mica from its first frame); the section is built after that
        // frame from the data already read. Built here, before Activate, it held the window back ~230 ms.
        _first = step is null && SectionPages.Wizard is not null ? OpenFirst : () => Open(step);
        CompositionTarget.Rendered += OnFirstFrame;
    }

    private Action? _first;

    /// <summary>The window's first frame was rendered (App activates it right after the constructor, in the same
    /// dispatcher callback): the first section or the wizard is built on the next turn of the dispatcher.</summary>
    private void OnFirstFrame(object? sender, object e)
    {
        CompositionTarget.Rendered -= OnFirstFrame;
        DispatcherQueue.TryEnqueue(() =>
        {
            var first = _first;
            _first = null;
            first?.Invoke();
        });
    }

    /// <summary>The first opening without a test step: the wizard until it was gone through, the settings after.
    /// Without an answer to <c>get_settings</c> the window says it could not get its data and offers «Try again», which
    /// asks again (app/ui/src/main.tsx, <c>LoadFailed</c>).</summary>
    private async void OpenFirst()
    {
        var done = true;
        if (App.Pipe is not null)
        {
            try
            {
                // The same read the sections use (one get_settings for both): the first section then opens built.
                var session = await Settings.SettingsHost.SessionAsync();
                done = WizardSettings.Parse(System.Text.Json.JsonSerializer.SerializeToElement(session.View)).WizardDone;
            }
            catch (Exception e) when (e is CommandException or ServerGoneException or InvalidDataException or System.Text.Json.JsonException or KeyNotFoundException)
            {
                App.Log.Write("first_open_settings_failed", App.Fields(("error", e.GetType().Name)));
                ShowLoadFailed(e.Message);
                return;
            }
        }
        if (WizardModel.OpensWizard(null, done))
            ShowWizard(new WizardStart(null, false));
        else
            Open(null);
    }

    /// <summary>What happened and «Try again» in the middle of the window, without the navigation.</summary>
    private void ShowLoadFailed(string detail)
    {
        ShowPane(false);
        var retry = new Button { Content = Strings.Get("retry"), Style = (Style)Application.Current.Resources["AccentButtonStyle"], HorizontalAlignment = HorizontalAlignment.Center };
        retry.Click += (_, _) => OpenFirst();
        var text = new TextBlock { Text = Strings.Get("loadFailed"), TextWrapping = TextWrapping.Wrap, TextAlignment = TextAlignment.Center };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetLiveSetting(text, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Assertive);
        var panel = new StackPanel { Spacing = 12, MaxWidth = 480, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
        panel.Children.Add(text);
        panel.Children.Add(new TextBlock { Text = detail, TextWrapping = TextWrapping.Wrap, TextAlignment = TextAlignment.Center, Style = (Style)Application.Current.Resources["CaptionTextBlockStyle"] });
        panel.Children.Add(retry);
        ContentFrame.Content = panel;
    }

    /// <summary>Opens the wizard again from the settings (the section General): its «Done» comes back to the settings.
    /// Call: <c>MainWindow.Instance?.OpenWizard();</c></summary>
    public void OpenWizard()
    {
        _first = null;
        _step = null;
        ShowWizard(new WizardStart(null, true));
    }

    /// <summary>The wizard's «Done» succeeded: back to the settings when it was opened from them, else the window closes.</summary>
    public void WizardFinished(bool fromSettings)
    {
        if (fromSettings)
            Open(new UiStep(true, "general", false, false));
        else
            Close();
    }

    private WizardStart? _wizard;
    private bool _contrast;

    /// <summary>A contrast theme turned on or off: the colour section icons and their monochrome pairs swap in
    /// the navigation and, built again, in the header of the open section.</summary>
    private void ContrastChanged()
    {
        if (SectionIcons.HighContrast == _contrast)
            return;
        _contrast = !_contrast;
        foreach (var item in Nav.MenuItems.OfType<NavigationViewItem>())
            if (item.Tag is string key)
                item.Icon = SectionIcons.Make(key);
        if (Nav.IsPaneVisible && Nav.SelectedItem is NavigationViewItem { Tag: string open })
            Navigate(open);
    }

    /// <summary>The window's language changed (<see cref="Settings.SettingsHost.SaveLanguage"/>): the section names and
    /// the page on screen are built again from the strings of the new language; the wizard, if open, starts again where it
    /// was opened.</summary>
    public void Relocalize()
    {
        AutomationProperties.SetName(Nav, Strings.Get("settingsNav"));
        LocalizeSearch();
        foreach (var item in Nav.MenuItems.OfType<NavigationViewItem>())
            if (item.Tag is string key && _pages.Find(key) is { } entry)
                item.Content = Strings.Get(entry.TitleKey);
        if (!Nav.IsPaneVisible && _wizard is { } start)
            ShowWizard(start);
        else if (Nav.SelectedItem is NavigationViewItem { Tag: string key })
            Navigate(key);
    }

    private void ShowWizard(WizardStart start)
    {
        _wizard = start;
        if (SectionPages.Wizard is null)
        {
            App.Log.Write("step_unrouted", App.Fields(("step", start.Step?.Name ?? "wizard")));
            return;
        }
        ShowPane(false);
        ContentFrame.Navigate(SectionPages.Wizard, start, Transition());
    }

    /// <summary>Opens the step's section or wizard step; without a step, the first section.</summary>
    public void Open(UiStep? step)
    {
        _first = null; // a show with a step before the first frame: this one wins
        _step = step;
        if (step is { Settings: false })
        {
            ShowWizard(new WizardStart(step, false));
            return;
        }
        ShowPane(true);
        var key = step?.Name ?? _pages.Entries.FirstOrDefault()?.Key;
        var item = Nav.MenuItems.OfType<NavigationViewItem>().FirstOrDefault(i => (string)i.Tag == key);
        if (step is not null && item is null)
            App.Log.Write("step_unrouted", App.Fields(("step", "settings-" + step.Name)));
        if (item is not null && !ReferenceEquals(Nav.SelectedItem, item))
            Nav.SelectedItem = item; // navigates in Nav_SelectionChanged
        else if (item is not null)
            Navigate((string)item.Tag);
    }

    /// <summary>The pane and, below the expanded width, its button in the title bar (the button only in
    /// the compact and minimal modes, where the pane can be closed).</summary>
    private void ShowPane(bool visible)
    {
        Nav.IsPaneVisible = visible;
        Search.Visibility = visible ? Visibility.Visible : Visibility.Collapsed; // not over the full-window wizard
        AppTitleBar.IsPaneToggleButtonVisible = visible && Nav.DisplayMode != NavigationViewDisplayMode.Expanded;
    }

    private void Nav_DisplayModeChanged(NavigationView sender, NavigationViewDisplayModeChangedEventArgs args) => ShowPane(Nav.IsPaneVisible);

    private void AppTitleBar_PaneToggleRequested(TitleBar sender, object args) => Nav.IsPaneOpen = !Nav.IsPaneOpen;

    private readonly UISettings _ui = new();

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    /// <summary>The window size for a navigation pane plus content (1100–1300 × 720–840):
    /// 1200 × 800 effective pixels, at least 480 × 480; AppWindow sizes in physical pixels.</summary>
    private void SizeWindow()
    {
        var scale = GetDpiForWindow(Win32Interop.GetWindowFromWindowId(AppWindow.Id)) / 96.0;
        if (scale <= 0)
            scale = 1;
        AppWindow.Resize(new SizeInt32((int)(1200 * scale), (int)(800 * scale)));
        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.PreferredMinimumWidth = (int)(480 * scale);
            p.PreferredMinimumHeight = (int)(480 * scale);
        }
    }

    /// <summary>The caption buttons in the colours of the theme (the Fluent text and subtle fill tokens: AppWindowTitleBar
    /// takes colours, not brushes); in a contrast theme Windows draws them in the contrast colours itself.</summary>
    private void ApplyCaptionColors()
    {
        var bar = AppWindow.TitleBar;
        bar.ButtonBackgroundColor = Colors.Transparent;
        bar.ButtonInactiveBackgroundColor = Colors.Transparent;
        if (new AccessibilitySettings().HighContrast)
        {
            bar.ButtonForegroundColor = bar.ButtonHoverForegroundColor = bar.ButtonPressedForegroundColor = bar.ButtonInactiveForegroundColor = null;
            bar.ButtonHoverBackgroundColor = bar.ButtonPressedBackgroundColor = null;
            return;
        }
        var dark = Root.ActualTheme == ElementTheme.Dark;
        Color text = dark ? Colors.White : Color.FromArgb(0xE4, 0, 0, 0);
        bar.ButtonForegroundColor = bar.ButtonHoverForegroundColor = bar.ButtonPressedForegroundColor = text;
        bar.ButtonInactiveForegroundColor = dark ? Color.FromArgb(0x5D, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0x5C, 0, 0, 0);
        bar.ButtonHoverBackgroundColor = dark ? Color.FromArgb(0x0F, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0x09, 0, 0, 0);
        bar.ButtonPressedBackgroundColor = dark ? Color.FromArgb(0x0A, 0xFF, 0xFF, 0xFF) : Color.FromArgb(0x06, 0, 0, 0);
    }

    private void Nav_SelectionChanged(NavigationView sender, NavigationViewSelectionChangedEventArgs args)
    {
        if (args.SelectedItem is NavigationViewItem { Tag: string key })
        {
            var reveal = _searchReveal;
            _searchReveal = null;
            Navigate(key, reveal);
        }
    }

    private void Navigate(string key, string? reveal = null)
    {
        if (_pages.Find(key) is not { } entry)
            return;
        // The test step applies to the section it names, once; a click on another section opens it plainly.
        var parameter = _step is { Settings: true } s && s.Name == key ? s : null;
        _step = null;
        // Not Frame.Navigate: the section pages are code-only internal classes the XAML type provider does not know.
        var page = (Settings.SettingsPage)Activator.CreateInstance(entry.PageType, nonPublic: true)!;
        page.Measure(key);
        ContentFrame.Content = page;
        page.Open(parameter);
        if (reveal is not null)
            page.Reveal(reveal);
    }

    /// <summary>Reduced motion: no page transition when Windows turns animations off.</summary>
    private static NavigationTransitionInfo Transition() =>
        new UISettings().AnimationsEnabled ? new EntranceNavigationTransitionInfo() : new SuppressNavigationTransitionInfo();

    public void BringToFront()
    {
        if (AppWindow.Presenter is OverlappedPresenter { State: OverlappedPresenterState.Minimized } p)
            p.Restore();
        Activate();
        // Activate of a window already shown does not take the foreground; the main process handed this process the
        // right to it (AllowSetForegroundWindow) for this very request.
        var hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        if (!Rewrite.Native.SetForegroundWindow(hwnd))
            App.Log.Write("foreground_refused", null);
    }

    /// <summary>The main process is gone: say so and stop taking input until the process exits.</summary>
    public void ShowGone(string message)
    {
        GoneBar.Message = message;
        GoneBar.IsOpen = true;
        Nav.IsEnabled = false;
    }
}
