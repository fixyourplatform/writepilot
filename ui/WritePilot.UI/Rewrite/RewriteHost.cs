using System.Diagnostics;
using System.Text.Json;
using Microsoft.UI.Dispatching;
using WritePilot.UI.Core;

namespace WritePilot.UI.Rewrite;

/// <summary>
/// Owns the one Rewrite window of the process: made hidden on <c>show {window:"rewrite"}</c> and reported with
/// <c>rewrite_ready</c>; gets the events <c>rewrite</c> and <c>rewrite_key</c>; destroyed after <see cref="Idle"/>
/// hidden, as the former web window was. Runs on the UI thread.
/// </summary>
internal sealed class RewriteHost
{
    /// <summary>As <c>IDLE</c> of the former web window (git show master:app/src/rewrite_window.rs).</summary>
    private static readonly TimeSpan Idle = TimeSpan.FromMinutes(10);

    private readonly PipeClient _pipe;
    private readonly DispatcherQueueTimer _idleTimer;
    private RewriteWindow? _window;
    private DateTime? _hiddenSince;

    public RewriteHost(PipeClient pipe, DispatcherQueue ui)
    {
        _pipe = pipe;
        _idleTimer = ui.CreateTimer();
        _idleTimer.Interval = TimeSpan.FromMinutes(1);
        _idleTimer.Tick += (_, _) => CheckIdle();
        _idleTimer.Start();
    }

    /// <summary>The main process asks for the window: it has none (or lost its handle) and waits for <c>rewrite_ready</c>.</summary>
    public void Show() => _ = (_window ?? Create()).ReadyAsync();

    public void OnEvent(string name, JsonElement payload)
    {
        if (name == "rewrite" && payload.ValueKind == JsonValueKind.Object)
        {
            var view = RewriteView.Parse(payload);
            if (_window is null)
            {
                // Destroyed while hidden just as a Rewrite started (the main process checked the handle before): made
                // anew and reported, so the Rewrite still shows.
                if (!view.Open)
                    return;
                _ = Create().ReadyAsync();
            }
            _window!.OnView(view);
        }
        else if (name == "rewrite_key" && RewriteKey.Parse(payload) is { } key)
            _window?.OnKey(key);
    }

    private RewriteWindow Create()
    {
        var started = Stopwatch.StartNew();
        var window = new RewriteWindow(_pipe);
        window.Closed += (_, _) => { if (_window == window) _window = null; };
        _window = window;
        _hiddenSince = null;
        // UI test runs read cold and warm shows from app.log; this says how much of a cold one the window took.
        App.Log.Write("rewrite_created", App.Fields(("ms", started.ElapsedMilliseconds),
            ("since_process_ms", (long)(DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMilliseconds)));
        return window;
    }

    private void CheckIdle()
    {
        if (_window is null)
            return;
        if (Native.IsWindowVisible(_window.Hwnd))
        {
            _hiddenSince = null;
            return;
        }
        _hiddenSince ??= DateTime.UtcNow;
        if (DateTime.UtcNow - _hiddenSince < Idle)
            return;
        App.Log.Write("rewrite_destroyed", App.Fields(("idle_s", (long)Idle.TotalSeconds)));
        var w = _window;
        _window = null;
        w.Destroy();
    }
}
