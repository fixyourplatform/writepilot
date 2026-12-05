using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using WritePilot.UI.Core;

namespace WritePilot.UI;

/// <summary>
/// The window process: started by writepilot.exe with <c>--pipe &lt;name&gt;</c>, it connects, shakes hands, takes the
/// language with <c>get_language</c> and opens windows on <c>show</c>. On <c>quit</c> or a broken pipe the windows
/// close with a short message and the process exits (a watchdog ends it if the exit hangs).
/// </summary>
public partial class App : Application
{
    internal static readonly JsonLog Log = new(JsonLog.DefaultPath());
    internal static readonly PageRegistry Pages = new(SectionPages.All);
    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(10);
    private static readonly TimeSpan GoneMessageTime = TimeSpan.FromSeconds(1.5);
    private const int ExitWatchdogMs = 5000;

    private DispatcherQueue _ui = null!;
    private PipeClient? _pipe;

    /// <summary>The connected pipe for the pages (null before the handshake).</summary>
    internal static PipeClient? Pipe { get; private set; }
    private MainWindow? _main;
    private Rewrite.RewriteHost? _rewrite;
    private UiStep? _envStep;
    private bool _ready;
    private readonly PendingShows _pendingShows = new();
    private int _closing;

    /// <summary>Unix ms of the start phases for <c>ui.log</c> (the window process start time is measured).</summary>
    private static readonly long AppMs = Boot.Now();

    public App()
    {
        _ = AppMs;
        InitializeComponent();
        // Kept warm by writepilot.exe for its whole life: closing the last window does not end the
        // process; it ends on quit, a broken pipe or a refused handshake (Exit).
        DispatcherShutdownMode = DispatcherShutdownMode.OnExplicitShutdown;
        UnhandledException += (_, e) => Log.Write("unhandled", Fields(("type", e.Exception?.GetType().Name), ("hresult", e.Exception?.HResult)));
    }

    protected override async void OnLaunched(LaunchActivatedEventArgs args)
    {
        _ui = DispatcherQueue.GetForCurrentThread();
        var argv = Environment.GetCommandLineArgs();
        var at = Array.IndexOf(argv, "--pipe");
        var pipeName = at >= 0 && at + 1 < argv.Length ? argv[at + 1] : null;
        // The test variable comes in the environment writepilot.exe passes on.
        _envStep = UiStep.Parse(Environment.GetEnvironmentVariable("WRITEPILOT_UI_STEP"));
        Log.Write("start", Fields(("version", typeof(App).Assembly.GetName().Version?.ToString()), ("pipe", pipeName is not null),
            ("step", _envStep is null ? null : (_envStep.Settings ? "settings-" : "") + _envStep.Name),
            ("proc_ms", Boot.ProcessStartMs()), ("main_ms", Boot.MainMs), ("app_ms", AppMs)));
        if (pipeName is null)
        {
            Shutdown("no_pipe");
            return;
        }
        try
        {
            _pipe = await PipeClient.ConnectAsync(pipeName, ConnectTimeout);
            Log.Write("connected", null);
            _pipe.Show += m => _ui.TryEnqueue(() => OnShow(m));
            _pipe.Quit += () => _ui.TryEnqueue(() => CloseAll("quit"));
            _pipe.ServerGone += reason => _ui.TryEnqueue(() => CloseAll("server_gone", reason));
            await _pipe.HandshakeAsync();
            var language = WritePilot.UI.Core.Settings.UiLanguage.FromMain((await _pipe.CallAsync("get_language")).GetString());
            Strings.Use(language);
            Pipe = _pipe;
            _rewrite = new Rewrite.RewriteHost(_pipe, _ui);
            _pipe.Event += (name, payload) => _ui.TryEnqueue(() => _rewrite.OnEvent(name, payload));
            // strings_found: the app's .pri resolved a key (false means a broken install, every label would show its key).
            Log.Write("welcome", Fields(("contract", Contract.Version), ("language", language),
                ("strings_found", Strings.Get("sec_general") != "sec_general")));
        }
        catch (ContractRefusedException e)
        {
            Log.Write("refused", Fields(("reason", e.Reason)));
            Shutdown("refused");
            return;
        }
        catch (Exception e) when (e is TimeoutException or IOException or UnauthorizedAccessException
                                      or ServerGoneException or CommandException or InvalidOperationException)
        {
            Log.Write("connect_failed", Fields(("error", e.GetType().Name), ("hresult", e.HResult)));
            Shutdown("connect_failed");
            return;
        }
        _ready = true;
        // The window process stays warm: the section data is read now, not when the window opens, so the window
        // shows without waiting for it and the sections open with it.
        _ = Settings.SettingsHost.PreloadQuietAsync();
        foreach (var pending in _pendingShows.TakeAll())
            OnShow(pending);
    }

    private void OnShow(ShowMessage m)
    {
        if (_closing != 0)
            return;
        if (!_ready)
        {
            _pendingShows.Add(m); // show before the language arrived: open once the strings are loaded
            return;
        }
        Log.Write("show", Fields(("window", m.Window), ("step", m.Step)));
        if (m.Window == "rewrite" && _rewrite is not null)
        {
            _rewrite.Show();
            return;
        }
        if (m.Window != "main")
        {
            Log.Write("show_unhandled", Fields(("window", m.Window)));
            return;
        }
        var step = UiStep.Parse(m.Step) ?? _envStep;
        if (_main is null)
        {
            _main = new MainWindow(Pages, step);
            _main.Closed += (_, _) => _main = null;
            Log.Write("window", null);
            Boot.LogFirstFrame(Log);
            _main.Activate();
        }
        else
        {
            if (step is not null)
                _main.Open(step);
            _main.BringToFront();
        }
    }

    /// <summary>The main process quit or is gone: the message in the open window, then exit.</summary>
    private void CloseAll(string why, string? reason = null)
    {
        if (Interlocked.Exchange(ref _closing, 1) != 0)
            return;
        Log.Write(why, Fields(("reason", reason), ("window_open", _main is not null)));
        StartWatchdog();
        if (_main is null)
        {
            Exit();
            return;
        }
        _main.ShowGone(Strings.Get("Shell_mainGone"));
        var timer = _ui.CreateTimer();
        timer.Interval = GoneMessageTime;
        timer.IsRepeating = false;
        timer.Tick += (_, _) => Exit();
        timer.Start();
    }

    private void Shutdown(string why)
    {
        Log.Write("exit", Fields(("why", why)));
        StartWatchdog();
        Exit();
    }

    private static void StartWatchdog() =>
        new Thread(() => { Thread.Sleep(ExitWatchdogMs); Environment.Exit(0); }) { IsBackground = true }.Start();

    internal static Dictionary<string, object?> Fields(params (string Key, object? Value)[] fields) =>
        fields.ToDictionary(f => f.Key, f => f.Value);
}
