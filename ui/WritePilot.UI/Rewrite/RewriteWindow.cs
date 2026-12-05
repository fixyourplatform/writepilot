using System.Runtime.InteropServices;
using System.Text.Json;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Input;
using Microsoft.UI.Text;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.System;
using Windows.UI.Core;
using WritePilot.UI.Core;
using DispatcherQueueTimer = Microsoft.UI.Dispatching.DispatcherQueueTimer;

namespace WritePilot.UI.Rewrite;

/// <summary>
/// The Rewrite window «Лента», drawn from the view of the main process as the former web
/// window drew it (app/ui/src/rewrite/RewriteWindow.tsx). The main process places, shows and hides it by its handle,
/// never activated; <c>Enter</c>, <c>Esc</c>, <c>Tab</c>, <c>Shift+Tab</c> and <c>1</c>–<c>3</c> are caught by its
/// keyboard hook while the application with the text keeps the focus and come here as <c>rewrite_key</c> (all but
/// <c>Enter</c>). The window has the focus only while the user types in the instruction field or Edit with AI.
/// </summary>
internal sealed partial class RewriteWindow : Window
{
    private const int MaxInstruction = 500;
    private static readonly TimeSpan FocusCheck = TimeSpan.FromMilliseconds(250);
    private static readonly string[] SpellingLanguages =
        ["ru", "en", "de", "fr", "es", "it", "pt", "uk", "pl", "nl", "tr", "ja", "zh", "ko", "hy", "kk", "be", "und", "any"];

    private sealed record Word(bool? Saved, string Language, bool Guessed);
    private sealed record PendingEdit(long Nonce, long SessionId, long? Revision);

    private readonly PipeClient _pipe;
    private readonly DispatcherQueueTimer _stepTimer;
    private readonly RewriteStrip _strip = new();
    private RewriteView? _view;
    private bool _receivedEvent;
    private long _clearedSeq;
    private long _langSeq = -1;
    private (double Height, long Seq) _reported = (-1, -1);
    private long _drawnSeq = -1;
    private (bool, long, long, bool) _stepKey;
    private (bool, long, long, string, bool) _wordKey;
    private (string Id, StripMode Mode)? _resting;

    private string _instruction = "";
    private bool _typing, _editAI, _editPending, _menu, _allowClose, _settingText;
    private string? _editError, _copied;
    private long _requestNonce, _wordNonce;
    private PendingEdit? _pendingEdit;
    private Word? _word;
    private bool _wordPending, _wordError;

    private readonly Grid _root = new() { MaxHeight = 440, Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent) };
    private readonly ScrollViewer _stripScroll = new()
    {
        HorizontalScrollMode = ScrollMode.Enabled, HorizontalScrollBarVisibility = ScrollBarVisibility.Hidden,
        VerticalScrollMode = ScrollMode.Disabled, VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
    };
    private readonly ToolbarGrid _toolbar = new();
    private readonly StackPanel _stripPanel = new()
    {
        Orientation = Orientation.Horizontal, Spacing = 2, Padding = new Thickness(8, 8, 8, 6),
        XYFocusKeyboardNavigation = XYFocusKeyboardNavigationMode.Enabled, Background = Transparent(),
    };
    private readonly StackPanel _body = new() { Spacing = 6, Padding = new Thickness(8, 0, 8, 8), Background = Transparent() };
    private readonly Border _textCard = new() { CornerRadius = new CornerRadius(8), BorderThickness = new Thickness(1), Padding = new Thickness(12, 10, 12, 10) };
    private readonly ScrollViewer _textScroll = new() { MaxHeight = 240, VerticalScrollBarVisibility = ScrollBarVisibility.Auto };
    private readonly TextBlock _text = new() { TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
    private readonly StackPanel _problemInCard = new();
    private readonly StackPanel _editPanel = new() { Spacing = 8, Background = Transparent() };
    private readonly TextBox _aiBox = new()
    {
        AcceptsReturn = true, TextWrapping = TextWrapping.Wrap, Height = 132, MaxLength = MaxInstruction, IsSpellCheckEnabled = false,
    };
    private readonly StackPanel _editStatus = new() { Padding = new Thickness(4, 0, 4, 0) };
    private readonly StackPanel _wordCard = new() { Spacing = 2, Padding = new Thickness(4, 6, 4, 8) };
    private readonly Border _wordBorder = new() { CornerRadius = new CornerRadius(8), BorderThickness = new Thickness(1) };
    private readonly TextBox _field = new() { MaxLength = MaxInstruction, IsSpellCheckEnabled = false, Height = 32 };
    private readonly Grid _footer = new() { Height = 44, Padding = new Thickness(8, 0, 8, 0), BorderThickness = new Thickness(0, 1, 0, 0) };
    private readonly HashSet<object> _dragSurfaces = [];
    private string? _stripSig, _footerSig;

    public nint Hwnd { get; }

    public RewriteWindow(PipeClient pipe)
    {
        _pipe = pipe;
        Title = "WritePilot Rewrite";
        Hwnd = WinRT.Interop.WindowNative.GetWindowHandle(this);
        var presenter = OverlappedPresenter.Create();
        presenter.IsResizable = false;
        presenter.IsMaximizable = false;
        presenter.IsMinimizable = false;
        // Without the title bar, with the border: Windows 11 draws the thin border, the rounded corners and the shadow,
        // as the undecorated former web window had them (git show master:app/src/rewrite_window.rs).
        presenter.SetBorderAndTitleBar(true, false);
        AppWindow.SetPresenter(presenter);
        AppWindow.IsShownInSwitchers = false;
        Native.MakeToolWindow(Hwnd);
        _stepTimer = DispatcherQueue.CreateTimer();
        _stepTimer.IsRepeating = false;
        _stepTimer.Tick += (_, _) => RestedStep();
        AppWindow.Closing += (_, e) =>
        {
            if (_allowClose)
                return;
            // Alt+F4 and closing with Rewrite open are «Close»; the main process hides the window (contract).
            e.Cancel = true;
            if (_view?.Open == true)
                CloseRewrite();
        };
        Activated += (_, e) =>
        {
            // The user went to another window while typing: the window stops taking the focus, the variant stays.
            if (e.WindowActivationState != WindowActivationState.Deactivated || !_typing)
                return;
            _typing = false;
            Native.SetActivatable(Hwnd, false);
            if (_view is { Open: true } v)
                Fire("rewrite_return_focus", CommandArgs.RewriteReturnFocus(v.SessionId, v.Revision, false));
            Render();
        };
        // A transient surface over another app: Acrylic, as the gallery's SystemBackdrops sample and Windows do;
        // the main window keeps Mica. Without input focus Acrylic falls back to its solid tint by itself.
        SystemBackdrop = new Microsoft.UI.Xaml.Media.DesktopAcrylicBackdrop();
        Content = BuildUi();
    }

    /// <summary>The window process destroys a long-hidden window.</summary>
    public void Destroy()
    {
        _allowClose = true;
        _stepTimer.Stop();
        Close();
    }

    /// <summary>Reports the handle; the answer is the current view unless an event came first.</summary>
    public async Task ReadyAsync()
    {
        try
        {
            var current = await _pipe.CallAsync("rewrite_ready", CommandArgs.RewriteReady((long)Hwnd));
            if (!_receivedEvent)
                Apply(RewriteView.Parse(current));
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException)
        {
            App.Log.Write("rewrite_ready_failed", App.Fields(("error", e.GetType().Name)));
        }
    }

    public void OnView(RewriteView view)
    {
        _receivedEvent = true;
        Apply(view);
    }

    public void OnKey(RewriteKey key)
    {
        if (_view is not { Open: true } v || v.SessionId != key.SessionId)
            return;
        // any key of the window ends the wait of the step before it; `accept` is `Enter`, which the main process handles
        CancelStep();
        switch (key.Key)
        {
            case "next":
                Step(1);
                break;
            case "previous":
                Step(-1);
                break;
            case "escape":
                switch (_strip.Escape(_editAI, _editPending))
                {
                    case EscapeOutcome.BackToActions: Render(); break;
                    case EscapeOutcome.LeaveEdit: LeaveEdit(); break;
                    default: CloseRewrite(); break;
                }
                break;
            case "run" when key.Action is not null:
                _strip.Run(key.Action);
                Act(key.Action);
                break;
        }
    }

    // ---- the view -------------------------------------------------------------------------------------------------

    private void Apply(RewriteView v)
    {
        if (v.Seq != _clearedSeq)
        {
            // A new Rewrite: nothing typed, the actions shown, in the same drawing as its first view.
            _clearedSeq = v.Seq;
            _requestNonce++;
            _pendingEdit = null;
            SetInstruction("");
            _menu = false;
            _strip.Reset();
            CancelStep();
            _typing = _editAI = _editPending = false;
            _editError = _copied = null;
            _stripSig = _footerSig = null;
            FetchLanguage(v.Seq);
        }
        var settled = v.Refused || v.Failed;
        var stepKey = (v.Open, v.SessionId, v.Revision, settled);
        if (stepKey != _stepKey)
        {
            _stepKey = stepKey;
            CancelStep();
        }
        var before = _view;
        _view = v;
        CheckPendingEdit(v);
        var wordKey = (v.Open, v.SessionId, v.Revision, v.Phase, v.WordSelected);
        if (wordKey != _wordKey)
        {
            _wordKey = wordKey;
            LoadWord(v);
        }
        Render();
        // The screen reader hears the text taken by Ctrl+D, the finished variant and a refusal or failure.
        if (v.Open && (before is null || before.Seq != v.Seq || before.Phase != v.Phase) && (v.Choosing || v.Ready || v.Refused || v.Failed))
            Announce(_text);
    }

    private async void FetchLanguage(long seq)
    {
        if (seq == 0)
            return;
        try
        {
            var lang = (await _pipe.CallAsync("get_language")).GetString();
            Strings.Use(WritePilot.UI.Core.Settings.UiLanguage.FromMain(lang));
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException or InvalidOperationException)
        {
        }
        if (_view?.Seq != seq)
            return;
        _langSeq = seq;
        _stripSig = _footerSig = null;
        Render();
    }

    private void CheckPendingEdit(RewriteView v)
    {
        if (!_editPending || _pendingEdit is not { } p)
            return;
        var replaced = !v.Open || v.SessionId != p.SessionId || (p.Revision is { } r && v.Revision > r);
        var failedOwn = p.Revision is { } rev && v.Revision == rev && v.AcknowledgedRevision >= rev && (v.Failed || v.Refused);
        if (!replaced && !failedOwn)
            return;
        _requestNonce++;
        _pendingEdit = null;
        _editPending = false;
        // A refused replacement keeps the generated variant visible with Copy.
        _editAI = false;
    }

    // ---- commands -------------------------------------------------------------------------------------------------

    /// <summary>The arguments of the commands that carry only the operation (<see cref="CommandArgs.RewriteOperation"/>).</summary>
    private static Dictionary<string, object?> Expected(RewriteView v) => CommandArgs.RewriteOperation(v.SessionId, v.Revision);

    private void Fire(string cmd, object? args = null) =>
        _pipe.CallAsync(cmd, args).ContinueWith(t => _ = t.Exception, TaskContinuationOptions.OnlyOnFaulted);

    private bool IsCurrent(RewriteView v) => v.SameOperation(_view);

    private void Act(RewriteAction action)
    {
        if (_view is not { } v)
            return;
        _requestNonce++;
        _pendingEdit = null;
        if (_editAI)
        {
            _typing = false;
            ReturnFocus(v);
        }
        _editAI = _editPending = false;
        _editError = _copied = null;
        Fire("rewrite_action", CommandArgs.RewriteAction(v.SessionId, v.Revision, action));
        Render();
    }

    private void Accept()
    {
        CancelStep();
        if (_view is { } v)
            Fire("rewrite_accept", Expected(v));
    }

    private void CloseRewrite()
    {
        CancelStep();
        _requestNonce++;
        _pendingEdit = null;
        _editPending = false;
        // Esc or Alt+F4 in the instruction field: the main process hides the window and gives the focus back to the
        // application with the text, which it may only while this process lends it the foreground (as ReturnFocus does).
        if (Native.GetForegroundWindow() == Hwnd && _pipe.HostPid is { } host)
            Native.AllowSetForegroundWindow((uint)host);
        if (_view is { } v)
            Fire("rewrite_cancel", Expected(v));
    }

    private async void Copy()
    {
        if (_view is not { } v)
            return;
        try
        {
            await _pipe.CallAsync("rewrite_copy", Expected(v));
            if (IsCurrent(v))
                _copied = "done";
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException)
        {
            if (IsCurrent(v))
                _copied = "failed";
        }
        _footerSig = null;
        Render();
    }

    // ---- focus ----------------------------------------------------------------------------------------------------

    /// <summary>
    /// The click in a field (or <c>Tab</c> resting on it, <paramref name="byKey"/>) is the moment the window takes the
    /// focus: it becomes activatable, comes forward and says so with <c>rewrite_take_focus</c>. Taken by a key, Windows
    /// may keep the focus in the application: then after <see cref="FocusCheck"/> the keys go back to the hook and the
    /// field stays for a click.
    /// </summary>
    private async void TakeFocus(TextBox target, bool byKey = false)
    {
        if (_typing)
        {
            target.Focus(FocusState.Programmatic);
            return;
        }
        if (_view is not { Open: true } v)
            return;
        Native.SetActivatable(Hwnd, true);
        var front = Native.ForegroundPid();
        var set = Native.SetForegroundWindow(Hwnd);
        App.Log.Write("rewrite_focus", App.Fields(("step", "take"), ("by_key", byKey), ("front_pid_before", front), ("set", set),
            ("error", Marshal.GetLastWin32Error()), ("in_front", Native.GetForegroundWindow() == Hwnd)));
        try
        {
            await _pipe.CallAsync("rewrite_take_focus", Expected(v));
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException)
        {
            Native.SetActivatable(Hwnd, false);
            return;
        }
        if (!IsCurrent(v))
            return;
        _typing = true;
        Render();
        target.Focus(FocusState.Programmatic);
        if (!byKey)
            return;
        await Task.Delay(FocusCheck);
        App.Log.Write("rewrite_focus", App.Fields(("step", "check"), ("in_front", Native.GetForegroundWindow() == Hwnd),
            ("front_pid", Native.ForegroundPid())));
        if (Native.GetForegroundWindow() == Hwnd || !IsCurrent(v) || !_typing)
            return;
        _typing = false;
        Native.SetActivatable(Hwnd, false);
        Fire("rewrite_return_focus", CommandArgs.RewriteReturnFocus(v.SessionId, v.Revision, false));
        Render();
    }

    /// <summary>The window stops taking the focus and the main process gives it back to the application with the text;
    /// the task ends once the focus is back.</summary>
    private Task ReturnFocus(RewriteView v)
    {
        Native.SetActivatable(Hwnd, false);
        if (_pipe.HostPid is { } host)
            Native.AllowSetForegroundWindow((uint)host);
        return _pipe.CallAsync("rewrite_return_focus", CommandArgs.RewriteReturnFocus(v.SessionId, v.Revision, true));
    }

    private async void LeaveField(Action? then = null)
    {
        _typing = false;
        Render();
        if (_view is not { } v)
            return;
        try
        {
            await ReturnFocus(v);
            if (IsCurrent(v))
                then?.Invoke();
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException)
        {
        }
    }

    /// <summary><c>Enter</c> in the field: the own instruction writes a new variant; empty, it replaces as <c>Enter</c>
    /// outside it. The focus goes back to the application first: the replacement happens there.</summary>
    private void Submit()
    {
        var own = _instruction.Trim();
        if (own.Length > 0)
            LeaveField(() => Act(new RewriteAction("custom", own)));
        else
            LeaveField(_view?.Ready == true ? Accept : null);
    }

    private async void SubmitEdit()
    {
        var own = _instruction.Trim();
        if (own.Length == 0 || _editPending || _view is not { Open: true } captured)
            return;
        var nonce = ++_requestNonce;
        _pendingEdit = new PendingEdit(nonce, captured.SessionId, null);
        _editPending = true;
        _editError = null;
        _typing = false;
        Render();
        try
        {
            // The original application stays the target: the focus returns before the request starts.
            await ReturnFocus(captured);
            if (_requestNonce != nonce)
                return;
            if (_view is not { Open: true } now || now.Seq != captured.Seq || !captured.SameOperation(now))
            {
                _pendingEdit = null;
                _editPending = false;
                Render();
                return;
            }
            var s = await _pipe.CallAsync("rewrite_edit", CommandArgs.RewriteEdit(captured.SessionId, captured.Revision, own));
            if (_requestNonce != nonce)
                return;
            _pendingEdit = new PendingEdit(nonce, s.GetProperty("session_id").GetInt64(), s.GetProperty("revision").GetInt64());
            if (_view is { } latest)
                CheckPendingEdit(latest);
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException or KeyNotFoundException or InvalidOperationException)
        {
            if (_requestNonce != nonce)
                return;
            _pendingEdit = null;
            _editPending = false;
            _editError = e.Message;
        }
        Render();
    }

    /// <summary>Edit with AI closes and the focus goes back; what was typed stays in the instruction field.</summary>
    private void LeaveEdit()
    {
        if (_editPending)
            return;
        CancelStep();
        _requestNonce++;
        _pendingEdit = null;
        _editAI = false;
        _editError = null;
        LeaveField();
    }

    // ---- the strip ------------------------------------------------------------------------------------------------

    private void CancelStep()
    {
        _stepTimer.Stop();
        _resting = null;
    }

    /// <summary>What a click on an item does; <c>Tab</c> resting on it does the same.</summary>
    private void Activate(StripItem item, bool byKey = false)
    {
        if (item.Back)
            _strip.Open(StripMode.Actions);
        else if (item.Sub is { } sub)
            _strip.Open(sub);
        else if (item.EditAI)
        {
            if (_editPending)
                return;
            _requestNonce++;
            _pendingEdit = null;
            _menu = false;
            _editError = null;
            _editAI = !_editAI;
            Render();
            if (_editAI)
                TakeFocus(_aiBox, byKey);
            else
                LeaveField();
            return;
        }
        else if (item.Field)
        {
            Render();
            TakeFocus(_field, byKey);
            return;
        }
        else if (item.Run is { } run)
        {
            Act(run);
            return;
        }
        Render();
    }

    private void Step(int dir)
    {
        if (_view is not { } v)
            return;
        var item = _strip.Step(dir, RewriteStrip.OnIndex(v.Action, _editAI), withField: !_editAI);
        _resting = (item.Id, _strip.Mode);
        _stepTimer.Interval = RewriteStrip.StepDelay;
        _stepTimer.Start();
        Render();
        // The window has no focus of its own: the screen reader hears where Tab stands.
        if ((FrameworkElementAutomationPeer.FromElement(_root) ?? FrameworkElementAutomationPeer.CreatePeerForElement(_root)) is { } peer)
            peer.RaiseNotificationEvent(AutomationNotificationKind.ActionCompleted, AutomationNotificationProcessing.ImportantMostRecent,
                ItemName(item), "rewrite-step");
    }

    private void RestedStep()
    {
        if (_resting is not { } r)
            return;
        _resting = null;
        if (_strip.Find(r.Id, r.Mode, withField: !_editAI) is { } item)
            Activate(item, byKey: true);
    }

    private string ItemLabel(StripItem item)
    {
        var tone = _view?.Action is { Kind: "tone", Value: { } t } ? t : null;
        return item switch
        {
            { Back: true } => Strings.Get(_strip.Mode == StripMode.Style ? "rw_tone" : "rw_translate"),
            { Field: true } => Strings.Get("rw_instruction_label"),
            { EditAI: true } => Strings.Get("rw_edit_ai"),
            { Sub: StripMode.Style } => Strings.Get(tone is null ? "rw_tone" : "tone_" + tone),
            { Sub: StripMode.Translate } => Strings.Get("rw_translate"),
            { Run.Kind: "tone" } => Strings.Get("tone_" + item.Id),
            { Run.Kind: "translate" } => Strings.Get("translation_" + item.Id),
            _ => Strings.Get("rw_" + item.Id),
        };
    }

    /// <summary>The name a screen reader says: «Translate, key 1»; «back» says where it goes; Style says «Style».</summary>
    private string ItemName(StripItem item)
    {
        var name = item.Back ? Strings.Get("rw_back_to_actions") : item.Sub == StripMode.Style ? Strings.Get("rw_tone") : ItemLabel(item);
        return item.Digit is { } d ? $"{name}, {Strings.Get("rw_action_key")} {d}" : name;
    }

    // ---- the spelling word ----------------------------------------------------------------------------------------

    private void LoadWord(RewriteView v)
    {
        var nonce = ++_wordNonce;
        _word = null;
        _wordPending = _wordError = false;
        if (v.Open && v.WordSelected && v.Choosing)
            CallWord(v, nonce, Expected(v), pending: false);
    }

    private async void CallWord(RewriteView v, long nonce, Dictionary<string, object?> args, bool pending)
    {
        bool WordCurrent() => _wordNonce == nonce && IsCurrent(v) && _view!.Choosing;
        try
        {
            var r = await _pipe.CallAsync("rewrite_spelling_word", args);
            if (WordCurrent())
                _word = new Word(r.GetProperty("saved").GetBoolean(), r.GetProperty("language").GetString() ?? "und", r.GetProperty("guessed").GetBoolean());
        }
        catch (Exception e) when (e is CommandException or ServerGoneException or IOException or KeyNotFoundException or InvalidOperationException)
        {
            if (WordCurrent())
                _wordError = true;
        }
        if (pending && WordCurrent())
            _wordPending = false;
        Render();
    }

    private void SelectWordLanguage(string language)
    {
        if (_view is not { } v)
            return;
        var nonce = ++_wordNonce;
        _menu = false;
        _word = new Word(null, language, false);
        _wordPending = true;
        _wordError = false;
        CallWord(v, nonce, CommandArgs.RewriteSpellingWord(v.SessionId, v.Revision, language), pending: true);
        Render();
    }

    private void ChangeWord()
    {
        if (_view is not { } v || _word is not { Saved: { } saved } w || _wordPending)
            return;
        var nonce = ++_wordNonce;
        _wordPending = true;
        _wordError = false;
        CallWord(v, nonce, CommandArgs.RewriteSpellingWord(v.SessionId, v.Revision, w.Language, !saved), pending: true);
        Render();
    }

    private static string LanguageName(string language)
    {
        if (language == "any")
            return Strings.Get("rw_dictionary_all_languages");
        if (language == "und")
            return Strings.Get("rw_dictionary_unknown_language");
        try
        {
            var name = new Windows.Globalization.Language(language).DisplayName;
            return name.Length == 0 ? language : char.ToUpper(name[0]) + name[1..];
        }
        catch (Exception e) when (e is ArgumentException or System.Runtime.InteropServices.COMException)
        {
            return language;
        }
    }

    // ---- drawing --------------------------------------------------------------------------------------------------

    private static SolidColorBrush Transparent() => new(Microsoft.UI.Colors.Transparent);

    /// <summary>The width of the strip's edge fade; an action is brought into view clear of it (as the WebView2 strip, FADE).</summary>
    private const double Fade = 48;
    private readonly Rectangle _fadeLeft = new() { Width = Fade, HorizontalAlignment = HorizontalAlignment.Left, IsHitTestVisible = false, Visibility = Visibility.Collapsed };
    private readonly Rectangle _fadeRight = new() { Width = Fade, HorizontalAlignment = HorizontalAlignment.Right, IsHitTestVisible = false, Visibility = Visibility.Collapsed };

    /// <summary>Where more actions are hidden, the strip's edge fades into the window (the fade tells
    /// that the strip scrolls). XAML has no opacity mask, so the fade is a gradient from the colour under the strip: the
    /// Acrylic backdrop's own colour (its solid tint without focus, the theme's AcrylicBackgroundFillColorDefault).</summary>
    private void UpdateFades()
    {
        var under = Application.Current.Resources["AcrylicBackgroundFillColorDefaultBrush"] switch
        {
            Microsoft.UI.Xaml.Media.AcrylicBrush a => a.FallbackColor,
            SolidColorBrush b => b.Color,
            _ => Microsoft.UI.Colors.Transparent,
        };
        var clear = Windows.UI.Color.FromArgb(0, under.R, under.G, under.B);
        LinearGradientBrush Edge(double from, double to) => new()
        {
            StartPoint = new Windows.Foundation.Point(from, 0), EndPoint = new Windows.Foundation.Point(to, 0),
            GradientStops = { new GradientStop { Color = under, Offset = 0 }, new GradientStop { Color = clear, Offset = 1 } },
        };
        _fadeLeft.Fill = Edge(0, 1);
        _fadeRight.Fill = Edge(1, 0);
        _fadeLeft.Visibility = _stripScroll.HorizontalOffset > 0.5 ? Visibility.Visible : Visibility.Collapsed;
        _fadeRight.Visibility = _stripScroll.HorizontalOffset < _stripScroll.ScrollableWidth - 0.5 ? Visibility.Visible : Visibility.Collapsed;
    }

    private static Brush B(string key) => (Brush)Application.Current.Resources[key];

    private UIElement BuildUi()
    {
        _root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        _root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        _root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        _stripScroll.Content = _stripPanel;
        // The vertical wheel scrolls the strip sideways.
        _stripScroll.PointerWheelChanged += (_, e) =>
        {
            var p = e.GetCurrentPoint(_stripScroll).Properties;
            if (p.IsHorizontalMouseWheel || _stripScroll.ScrollableWidth <= 0)
                return;
            _stripScroll.ChangeView(_stripScroll.HorizontalOffset - p.MouseWheelDelta, null, null, true);
            e.Handled = true;
        };
        _toolbar.Children.Add(_stripScroll);
        _toolbar.Children.Add(_fadeLeft);
        _toolbar.Children.Add(_fadeRight);
        _stripScroll.ViewChanged += (_, _) => UpdateFades();
        _stripScroll.SizeChanged += (_, _) => UpdateFades();
        _stripPanel.SizeChanged += (_, _) => UpdateFades();
        _toolbar.ActualThemeChanged += (_, _) => UpdateFades();
        _root.Children.Add(_toolbar);

        _textScroll.Content = new StackPanel { Children = { _text, _problemInCard } };
        _textCard.Child = _textScroll;
        AutomationProperties.SetLiveSetting(_text, AutomationLiveSetting.Polite);
        _aiBox.TextChanged += (_, _) => SetInstruction(_aiBox.Text);
        _aiBox.PreviewKeyDown += OnAIKey;
        _aiBox.AddHandler(UIElement.PointerPressedEvent, new PointerEventHandler((_, _) => { if (!_editPending) TakeFocus(_aiBox); }), true);
        _editPanel.Children.Add(_aiBox);
        _editPanel.Children.Add(_editStatus);
        _wordBorder.Child = _wordCard;
        _field.TextChanged += (_, _) => SetInstruction(_field.Text);
        _field.PreviewKeyDown += OnFieldKey;
        _field.AddHandler(UIElement.PointerPressedEvent, new PointerEventHandler((_, _) => TakeFocus(_field)), true);
        _body.Children.Add(_editPanel);
        _body.Children.Add(_textCard);
        _body.Children.Add(_wordBorder);
        _body.Children.Add(_field);
        Grid.SetRow(_body, 1);
        _root.Children.Add(_body);
        _footer.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        _footer.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        Grid.SetRow(_footer, 2);
        _root.Children.Add(_footer);

        // A press on an empty place (not on a button, the text or a field) drags the window.
        _dragSurfaces.UnionWith([_root, _body, _editPanel, _footer, _stripPanel]);
        _root.PointerPressed += (_, e) =>
        {
            if (!_dragSurfaces.Contains(e.OriginalSource) || !e.GetCurrentPoint(_root).Properties.IsLeftButtonPressed)
                return;
            if (ReferenceEquals(e.OriginalSource, _stripPanel) && _stripScroll.ScrollableWidth > 0)
                return; // an empty place of a strip that scrolls is for the strip
            Native.ReleaseCapture();
            Fire("rewrite_start_drag");
        };
        // The window reports the height of its content; the StackPanel measures it unbounded.
        _root.SizeChanged += (_, _) => ReportHeight();
        return new Grid { Children = { new StackPanel { Children = { _root } } } }; // on the Acrylic backdrop
    }

    private void SetInstruction(string text)
    {
        if (_settingText)
            return;
        _instruction = text;
        _settingText = true;
        if (_field.Text != text)
            _field.Text = text;
        if (_aiBox.Text != text)
            _aiBox.Text = text;
        _settingText = false;
        _footerSig = null;
        if (_view is not null)
            RenderFooter();
    }

    private void Render()
    {
        if (_view is not { } v)
            return;
        RenderStrip(v);
        RenderBody(v);
        RenderFooter();
        _root.UpdateLayout();
        if (v.Writing)
            _textScroll.ChangeView(null, _textScroll.ScrollableHeight, null, true);
        ReportHeight();
    }

    private void ReportHeight()
    {
        if (_view is not { } v || _langSeq != v.Seq)
            return;
        var height = Math.Ceiling(_root.ActualHeight);
        if (height <= 0 || (height, v.Seq) == _reported)
            return;
        _reported = (height, v.Seq);
        Fire("rewrite_resize", CommandArgs.RewriteResize(height, v.Seq));
        if (_drawnSeq != v.Seq)
        {
            // UI test runs measure the time of the show: Ctrl+D → `rewrite_window shown` in app.log, this line between.
            _drawnSeq = v.Seq;
            App.Log.Write("rewrite_drawn", App.Fields(("seq", v.Seq), ("height", height)));
        }
    }

    private void RenderStrip(RewriteView v)
    {
        IReadOnlyList<StripItem> shown = _strip.Mode == StripMode.Actions ? RewriteStrip.Actions
            : [new StripItem("back", Back: true), .. RewriteStrip.Options(_strip.Mode)];
        var cursorItem = _strip.Cursor is not { } c ? -1 : _strip.Mode == StripMode.Actions ? c : c + 1;
        var sig = $"{Strings.Language}|{v.Seq}|{_strip.Mode}|{cursorItem}|{JsonSerializer.Serialize(v.Action)}|{_editAI}";
        AutomationProperties.SetName(_toolbar, Strings.Get(_strip.Mode switch
        {
            StripMode.Style => "rw_tone", StripMode.Translate => "rw_translate", _ => "rw_actions",
        }));
        // The field of the own instruction is the last stop of Tab: drawn as the stop while Tab stands on it.
        var onField = _strip.Mode == StripMode.Actions && cursorItem == RewriteStrip.Actions.Count;
        _field.BorderThickness = new Thickness(onField ? 2 : 1);
        _field.BorderBrush = onField || _typing ? B("AccentFillColorDefaultBrush") : B("TextControlBorderBrush");
        if (sig == _stripSig)
            return;
        var newStrip = _stripSig is null || _stripSig.Split('|')[1] != v.Seq.ToString() || _stripSig.Split('|')[2] != _strip.Mode.ToString();
        _stripSig = sig;
        _stripPanel.Children.Clear();
        ToggleButton? current = null;
        for (var i = 0; i < shown.Count; i++)
        {
            var item = shown[i];
            var on = _strip.Mode == StripMode.Actions ? RewriteStrip.IsOn(item, v.Action, _editAI)
                : item.Run is not null && RewriteAction.Same(v.Action, item.Run);
            var chip = Chip(item, on, selected: cursorItem == i);
            _stripPanel.Children.Add(chip);
            if (_strip.Cursor is null ? on : cursorItem == i)
                current = chip;
        }
        if (newStrip)
            _stripScroll.ChangeView(0, null, null, true);
        if (current is not null) // clear of the edge fade
            current.StartBringIntoView(new BringIntoViewOptions { TargetRect = new Windows.Foundation.Rect(-Fade, 0, current.ActualWidth + 2 * Fade, current.ActualHeight) });
    }

    private ToggleButton Chip(StripItem item, bool on, bool selected)
    {
        var content = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, VerticalAlignment = VerticalAlignment.Center };
        if (item.Digit is { } d)
            content.Children.Add(Keycap(d.ToString()));
        else if (Icon(item.Id) is { } icon)
            content.Children.Add(icon);
        if (item.Back)
            content.Children.Add(new FontIcon { Glyph = "", FontSize = 12 });
        content.Children.Add(new TextBlock { Text = ItemLabel(item), VerticalAlignment = VerticalAlignment.Center });
        if (item.Sub is not null)
            content.Children.Add(new FontIcon { Glyph = "", FontSize = 12 });
        // aria-pressed of the former web chip: the action that writes the variant shown is checked.
        var b = new ToggleButton
        {
            IsChecked = on, Content = content, Height = 28, Padding = new Thickness(10, 0, 10, 0), CornerRadius = new CornerRadius(4),
            BorderBrush = B("AccentFillColorDefaultBrush"), BorderThickness = new Thickness(selected ? 2 : 0),
            FontWeight = on ? FontWeights.SemiBold : FontWeights.Normal,
        };
        if (!on)
            b.Background = Transparent();
        AutomationProperties.SetName(b, ItemName(item));
        if (item.Sub is not null)
            AutomationProperties.SetHelpText(b, Strings.Get(item.Sub == StripMode.Style ? "rw_tone" : "rw_translate"));
        b.Click += (_, _) =>
        {
            b.IsChecked = on; // the view decides what is checked, not the click
            CancelStep();
            _strip.ClearCursor();
            Activate(item);
        };
        return b;
    }

    /// <summary>Segoe Fluent Icons as in app/ui/src/rewrite/RewriteIcon.tsx; Fix layers a check mark into the lens.</summary>
    private static FrameworkElement? Icon(string id)
    {
        var glyph = id switch
        {
            "improve" => "", "fix" => "", "style" or "edit_ai" => "", "translate" => "",
            "shorter" => "", "longer" => "", _ => null,
        };
        if (glyph is null)
            return null;
        var icon = new FontIcon { Glyph = glyph, FontSize = 16 };
        if (id != "fix")
            return icon;
        var check = new FontIcon { Glyph = "", FontSize = 8, Width = 13, Height = 13, HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top };
        return new Grid { Width = 16, Height = 16, Children = { icon, check } };
    }

    private static Border Keycap(string key) => new()
    {
        MinWidth = 16, Padding = new Thickness(4, 0, 4, 1), CornerRadius = new CornerRadius(3), BorderThickness = new Thickness(1),
        BorderBrush = B("ControlStrokeColorDefaultBrush"), Background = B("ControlFillColorDefaultBrush"), VerticalAlignment = VerticalAlignment.Center,
        Child = new TextBlock { Text = key, FontSize = 11, HorizontalAlignment = HorizontalAlignment.Center },
    };

    private void RenderBody(RewriteView v)
    {
        _textCard.Background = B("CardBackgroundFillColorDefaultBrush");
        _textCard.BorderBrush = B("CardStrokeColorDefaultBrush");
        _wordBorder.Background = B("CardBackgroundFillColorDefaultBrush");
        _wordBorder.BorderBrush = B("CardStrokeColorDefaultBrush");
        _editPanel.Visibility = _editAI ? Visibility.Visible : Visibility.Collapsed;
        _textCard.Visibility = _editAI ? Visibility.Collapsed : Visibility.Visible;
        _field.Visibility = _editAI ? Visibility.Collapsed : Visibility.Visible;
        _field.IsReadOnly = !_typing;
        _field.PlaceholderText = Strings.Get("rw_instruction");
        AutomationProperties.SetName(_field, Strings.Get("rw_instruction_label"));
        _aiBox.IsReadOnly = !_typing || _editPending;
        _aiBox.PlaceholderText = Strings.Get("rw_ai_prompt");
        AutomationProperties.SetName(_aiBox, Strings.Get("rw_edit_ai"));

        // the text taken by Ctrl+D until an action is chosen, then the variant as it is written
        _text.Inlines.Clear();
        _text.Foreground = B("TextFillColorPrimaryBrush");
        var caret = new Run { Text = "▏", Foreground = B("AccentTextFillColorPrimaryBrush") };
        if (v.Choosing)
            _text.Inlines.Add(new Run { Text = v.Source });
        else if (v.Text.Length > 0)
        {
            _text.Inlines.Add(new Run { Text = v.Text });
            if (v.Writing)
                _text.Inlines.Add(caret);
        }
        else if (v.Writing)
        {
            _text.Inlines.Add(new Run { Text = Strings.Get("rw_writing"), Foreground = B("TextFillColorSecondaryBrush") });
            _text.Inlines.Add(caret);
        }
        _text.Visibility = _text.Inlines.Count > 0 ? Visibility.Visible : Visibility.Collapsed;

        var problem = Problem(v);
        _problemInCard.Children.Clear();
        _editStatus.Children.Clear();
        if (_editAI)
        {
            var status = new TextBlock { Text = Strings.Get(_editPending ? "rw_ai_working" : "rw_ai_hint"), Style = Caption(), Foreground = B("TextFillColorSecondaryBrush") };
            if (_editPending)
            {
                AutomationProperties.SetLiveSetting(status, AutomationLiveSetting.Polite);
                _editStatus.Children.Add(new StackPanel
                {
                    Orientation = Orientation.Horizontal, Spacing = 8,
                    Children = { new ProgressRing { IsActive = true, Width = 16, Height = 16 }, status },
                });
            }
            else
                _editStatus.Children.Add(status);
            if (_editError is { } err)
            {
                var error = new TextBlock { Text = err, Style = Caption(), Foreground = B("SystemFillColorCriticalBrush"), TextWrapping = TextWrapping.Wrap };
                AutomationProperties.SetLiveSetting(error, AutomationLiveSetting.Assertive);
                _editStatus.Children.Add(error);
            }
            if (problem is not null)
            {
                problem.Margin = new Thickness(0, 8, 0, 0);
                _editStatus.Children.Add(problem);
            }
        }
        else if (problem is not null)
        {
            problem.Margin = new Thickness(0, _text.Inlines.Count > 0 ? 10 : 0, 0, 0);
            _problemInCard.Children.Add(problem);
        }

        _wordBorder.Visibility = !_editAI && v.Choosing && v.WordSelected ? Visibility.Visible : Visibility.Collapsed;
        if (_wordBorder.Visibility == Visibility.Visible)
            RenderWord(v);
    }

    private static Style Caption() => (Style)Application.Current.Resources["CaptionTextBlockStyle"];

    private StackPanel? Problem(RewriteView v)
    {
        if (!v.Refused && !v.Failed)
            return null;
        var texts = new StackPanel();
        var main = v.Refused && v.Refusal is { } r ? Strings.Get("rf_" + r)
            : v.Failure == "spelling_dictionary_changed" ? Strings.Get("rw_dictionary_changed")
            : Strings.Get(v.Failure is not null ? "rw_failed" : "rw_empty");
        var first = new TextBlock { Text = main, TextWrapping = TextWrapping.Wrap };
        AutomationProperties.SetLiveSetting(first, AutomationLiveSetting.Polite);
        texts.Children.Add(first);
        TextBlock Muted(string t) => new() { Text = t, Style = Caption(), Foreground = B("TextFillColorSecondaryBrush"), TextWrapping = TextWrapping.Wrap };
        if (v.Refused && v.Text.Trim().Length > 0)
            texts.Children.Add(Muted(Strings.Get("rw_kept")));
        if (v.Failed && v.Failure is { } f && f != "spelling_dictionary_changed")
        {
            var raw = Muted(f);
            raw.FontFamily = new FontFamily("Cascadia Mono, Consolas");
            raw.TextWrapping = TextWrapping.WrapWholeWords;
            texts.Children.Add(raw);
        }
        if (_copied == "failed")
            texts.Children.Add(Muted(Strings.Get("rw_copy_failed")));
        var row = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        row.Children.Add(new FontIcon { Glyph = "", FontSize = 16, VerticalAlignment = VerticalAlignment.Top, Foreground = B("TextFillColorSecondaryBrush") });
        row.Children.Add(texts);
        return row;
    }

    private void RenderWord(RewriteView v)
    {
        _wordCard.Children.Clear();
        var language = _word?.Language ?? v.SpellingLanguage;
        var languageButton = new Button
        {
            IsEnabled = _word is not null && !_wordPending, Background = Transparent(), BorderThickness = new Thickness(0),
        };
        languageButton.Content = new StackPanel
        {
            Orientation = Orientation.Horizontal, Spacing = 8,
            Children = { new TextBlock { Text = $"{Strings.Get("rw_dictionary_language")}: {LanguageName(language)}" }, new FontIcon { Glyph = "", FontSize = 12 } },
        };
        AutomationProperties.SetName(languageButton, Strings.Get("rw_dictionary_language"));
        languageButton.Click += (_, _) => { _menu = !_menu; Render(); };
        var change = new Button
        {
            Content = new TextBlock { Text = Strings.Get(_word?.Saved == true ? "rw_dictionary_remove" : "rw_dictionary_add"), TextWrapping = TextWrapping.Wrap },
            IsEnabled = _word is { Saved: not null } && !_wordPending, Background = Transparent(), BorderThickness = new Thickness(0),
            Foreground = B("AccentTextFillColorPrimaryBrush"),
        };
        change.Click += (_, _) => ChangeWord();
        // A Grid, not a horizontal StackPanel: the second button gets the rest of the card and wraps there instead of being cut.
        var buttons = new Grid { ColumnSpacing = 4, ColumnDefinitions = { new ColumnDefinition { Width = GridLength.Auto }, new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) } } };
        change.HorizontalAlignment = HorizontalAlignment.Left;
        Grid.SetColumn(change, 1);
        buttons.Children.Add(languageButton);
        buttons.Children.Add(change);
        _wordCard.Children.Add(buttons);
        if (_menu)
        {
            var list = new StackPanel();
            foreach (var l in SpellingLanguages)
            {
                var option = new Button
                {
                    Content = LanguageName(l), HorizontalAlignment = HorizontalAlignment.Stretch, HorizontalContentAlignment = HorizontalAlignment.Left,
                    Background = l == _word?.Language ? B("SubtleFillColorSecondaryBrush") : Transparent(), BorderThickness = new Thickness(0),
                };
                option.Click += (_, _) => SelectWordLanguage(l);
                list.Children.Add(option);
            }
            var scroll = new ScrollViewer { MaxHeight = 128, Content = list };
            AutomationProperties.SetName(scroll, Strings.Get("rw_dictionary_language"));
            _wordCard.Children.Add(scroll);
        }
        TextBlock Muted(string t) => new() { Text = t, Style = Caption(), Foreground = B("TextFillColorSecondaryBrush"), Margin = new Thickness(8, 0, 8, 0), TextWrapping = TextWrapping.Wrap };
        _wordCard.Children.Add(Muted(Strings.Get("rw_dictionary_scope")));
        if (_word?.Guessed == true)
            _wordCard.Children.Add(Muted(Strings.Get("rw_dictionary_guessed")));
        if (_wordError)
        {
            var error = Muted(Strings.Get("rw_dictionary_error"));
            error.Foreground = B("SystemFillColorCriticalBrush");
            AutomationProperties.SetLiveSetting(error, AutomationLiveSetting.Assertive);
            _wordCard.Children.Add(error);
        }
    }

    private void RenderFooter()
    {
        if (_view is not { } v)
            return;
        var sig = $"{Strings.Language}|{_editAI}|{_editPending}|{_typing}|{_instruction.Trim().Length > 0}|{v.Phase}|{v.Text.Trim().Length > 0}|{_copied}";
        if (sig == _footerSig)
            return;
        _footerSig = sig;
        _footer.Background = B("SolidBackgroundFillColorBaseBrush");
        _footer.BorderBrush = B("DividerStrokeColorDefaultBrush");
        _footer.Children.Clear();
        var keys = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, VerticalAlignment = VerticalAlignment.Center };
        Grid.SetColumn(keys, 1);
        _footer.Children.Add(keys);
        void Key(string key, string label, Action click, bool enabled = true)
        {
            var b = new Button
            {
                Height = 28, Padding = new Thickness(6, 0, 6, 0), IsEnabled = enabled, Background = Transparent(), BorderThickness = new Thickness(0),
                Content = new StackPanel
                {
                    Orientation = Orientation.Horizontal, Spacing = 6,
                    Children = { Keycap(key), new TextBlock { Text = label, Style = Caption(), VerticalAlignment = VerticalAlignment.Center } },
                },
            };
            AutomationProperties.SetName(b, label);
            AutomationProperties.SetAcceleratorKey(b, key);
            b.Click += (_, _) => click();
            keys.Children.Add(b);
        }
        if (_editAI)
        {
            Key("Enter", Strings.Get("rw_apply"), SubmitEdit, !_editPending && _instruction.Trim().Length > 0);
            Key("Esc", Strings.Get("rw_back_to_actions"), LeaveEdit, !_editPending);
        }
        else if (_typing)
        {
            Key("Enter", Strings.Get("rw_apply"), Submit);
            Key("Esc", Strings.Get("rw_close"), CloseRewrite);
        }
        else
        {
            if (v.Refused && v.Text.Trim().Length > 0)
            {
                var copy = new Button
                {
                    Content = Strings.Get(_copied == "done" ? "rw_copied" : "rw_copy"), Height = 28, Margin = new Thickness(4, 0, 0, 0),
                    Style = (Style)Application.Current.Resources["AccentButtonStyle"], VerticalAlignment = VerticalAlignment.Center,
                };
                copy.Click += (_, _) => Copy();
                _footer.Children.Add(copy);
            }
            if (v.Choosing || v.Ready || v.Writing)
                Key("Enter", Strings.Get("rw_replace"), Accept, v.Ready);
            Key("Tab", Strings.Get("rw_next_action"), () => Step(1));
            Key("Esc", Strings.Get("rw_close"), CloseRewrite);
        }
    }

    private static void Announce(TextBlock element)
    {
        if ((FrameworkElementAutomationPeer.FromElement(element) ?? FrameworkElementAutomationPeer.CreatePeerForElement(element)) is { } peer)
            peer.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
    }

    // ---- keys in the fields (the window has the focus there; the hook leaves them to it) ------------------------

    private static bool Down(VirtualKey key) =>
        InputKeyboardSource.GetKeyStateForCurrentThread(key).HasFlag(CoreVirtualKeyStates.Down);

    private void OnFieldKey(object sender, KeyRoutedEventArgs e)
    {
        switch (e.Key)
        {
            case VirtualKey.Escape:
                e.Handled = true;
                _typing = false;
                CloseRewrite();
                break;
            case VirtualKey.Enter:
                e.Handled = true;
                Submit();
                break;
            case VirtualKey.Tab when !Down(VirtualKey.Control) && !Down(VirtualKey.Menu):
                // the field is a stop of Tab: Tab and Shift+Tab go on through the strip from here
                e.Handled = true;
                LeaveField();
                Step(Down(VirtualKey.Shift) ? -1 : 1);
                break;
        }
    }

    private void OnAIKey(object sender, KeyRoutedEventArgs e)
    {
        switch (e.Key)
        {
            case VirtualKey.Escape:
                // back to the strip; the next Esc (from the application, through the hook) closes the window
                e.Handled = true;
                LeaveEdit();
                break;
            case VirtualKey.Tab when !Down(VirtualKey.Control) && !Down(VirtualKey.Menu):
                e.Handled = true;
                LeaveEdit();
                Step(Down(VirtualKey.Shift) ? -1 : 1);
                break;
            case VirtualKey.Enter when !Down(VirtualKey.Shift):
                e.Handled = true;
                SubmitEdit();
                break;
        }
    }
}

/// <summary>The strip as a toolbar for UI Automation (the former web strip was <c>role="toolbar"</c>): the screen reader
/// names the group, and UI tests read its buttons and their pressed state.</summary>
internal sealed partial class ToolbarGrid : Grid
{
    protected override AutomationPeer OnCreateAutomationPeer() => new Peer(this);

    private sealed partial class Peer(FrameworkElement owner) : FrameworkElementAutomationPeer(owner)
    {
        protected override AutomationControlType GetAutomationControlTypeCore() => AutomationControlType.ToolBar;

        protected override string GetClassNameCore() => "ToolBar";
    }
}
