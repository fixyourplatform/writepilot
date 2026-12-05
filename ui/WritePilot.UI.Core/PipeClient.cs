using System.Collections.Concurrent;
using System.IO.Pipes;
using System.Text;
using System.Text.Json;

namespace WritePilot.UI.Core;

/// <summary>Version of the pipe contract between the main process and the window process.</summary>
public static class Contract
{
    public const int Version = 1;
}

/// <summary>The main process answered <c>refused</c> or a welcome of another contract version.</summary>
public sealed class ContractRefusedException(string reason) : Exception(reason)
{
    public string Reason { get; } = reason;
}

/// <summary>A command answered <c>err</c>; the message is the text of the Rust <c>Err</c>.</summary>
public sealed class CommandException(string command, string error) : Exception(error)
{
    public string Command { get; } = command;
}

/// <summary>The pipe is gone (the main process quit, crashed or broke the protocol).</summary>
public sealed class ServerGoneException(string reason) : Exception("the main process is gone: " + reason)
{
    public string Reason { get; } = reason;
}

/// <summary><c>{"type":"show","window":…,"step":…}</c>.</summary>
public sealed record ShowMessage(string Window, string? Step);

/// <summary>
/// The <c>show</c> requests that came before the window process was ready: the last one per window, in the order they
/// came (a <c>show main</c> after a <c>show rewrite</c> must not drop the Rewrite window).
/// </summary>
public sealed class PendingShows
{
    private readonly List<ShowMessage> _shows = [];

    public void Add(ShowMessage m)
    {
        _shows.RemoveAll(s => s.Window == m.Window);
        _shows.Add(m);
    }

    /// <summary>Every waiting request, emptying the list.</summary>
    public List<ShowMessage> TakeAll()
    {
        var all = new List<ShowMessage>(_shows);
        _shows.Clear();
        return all;
    }
}

/// <summary>
/// Client side of the pipe to writepilot.exe: one UTF-8 JSON message per line. Call <see cref="HandshakeAsync"/> once,
/// then <see cref="CallAsync"/> from any thread. Events are raised on the reader thread.
/// </summary>
public sealed class PipeClient : IAsyncDisposable
{
    private static readonly UTF8Encoding Utf8 = new(false);
    private readonly Stream _stream;
    private readonly StreamReader _reader;
    private readonly SemaphoreSlim _write = new(1, 1);
    private readonly ConcurrentDictionary<long, TaskCompletionSource<JsonElement>> _pending = new();
    private long _nextId;
    private int _gone;
    private string? _goneReason;
    private Task? _readLoop;

    public PipeClient(Stream stream)
    {
        _stream = stream;
        _reader = new StreamReader(stream, Utf8, false, 4096, leaveOpen: true);
    }

    /// <summary><c>event</c>: name and payload.</summary>
    public event Action<string, JsonElement>? Event;

    public event Action<ShowMessage>? Show;

    public event Action? Quit;

    /// <summary>PID of writepilot.exe from <c>welcome</c> (<c>host_pid</c>): <c>AllowSetForegroundWindow</c> before
    /// <c>rewrite_return_focus</c>; null before the handshake or when the field is missing.</summary>
    public int? HostPid { get; private set; }

    /// <summary>Raised once when the pipe closes or a frame cannot be read; the argument is a short reason code.</summary>
    public event Action<string>? ServerGone;

    /// <summary>Connects to <c>\\.\pipe\&lt;name&gt;</c>; <paramref name="pipeName"/> may carry the <c>\\.\pipe\</c> prefix.</summary>
    public static async Task<PipeClient> ConnectAsync(string pipeName, TimeSpan timeout, CancellationToken ct = default)
    {
        const string prefix = @"\\.\pipe\";
        var name = pipeName.StartsWith(prefix, StringComparison.OrdinalIgnoreCase) ? pipeName[prefix.Length..] : pipeName;
        var pipe = new NamedPipeClientStream(".", name, PipeDirection.InOut, PipeOptions.Asynchronous);
        try
        {
            await pipe.ConnectAsync(timeout, ct).ConfigureAwait(false);
        }
        catch
        {
            await pipe.DisposeAsync().ConfigureAwait(false);
            throw;
        }
        return new PipeClient(pipe);
    }

    /// <summary>Sends <c>hello</c> and waits for <c>welcome</c>; throws <see cref="ContractRefusedException"/> on
    /// <c>refused</c> or another version, <see cref="ServerGoneException"/> when the pipe closes first.</summary>
    public async Task HandshakeAsync(CancellationToken ct = default)
    {
        await WriteAsync(new Dictionary<string, object> { ["type"] = "hello", ["contract"] = Contract.Version }, ct)
            .ConfigureAwait(false);
        string? line;
        try
        {
            line = await _reader.ReadLineAsync(ct).ConfigureAwait(false);
        }
        catch (IOException)
        {
            line = null;
        }
        if (line is null)
            throw new ServerGoneException("eof");
        using var doc = Parse(line) ?? throw new ServerGoneException("bad_frame");
        var root = doc.RootElement;
        switch (Str(root, "type"))
        {
            case "welcome":
                var version = root.TryGetProperty("contract", out var v) && v.ValueKind == JsonValueKind.Number ? v.GetInt32() : -1;
                if (version != Contract.Version)
                    throw new ContractRefusedException($"contract {version}, this window speaks {Contract.Version}");
                HostPid = root.TryGetProperty("host_pid", out var pid) && pid.TryGetInt32(out var hostPid) ? hostPid : null;
                break;
            case "refused":
                throw new ContractRefusedException(Str(root, "reason") ?? "");
            default:
                throw new ServerGoneException("bad_frame");
        }
        _readLoop = Task.Run(ReadLoopAsync, CancellationToken.None);
    }

    /// <summary>Calls a command: the <c>ok</c> value, or <see cref="CommandException"/> with the <c>err</c> text.
    /// <paramref name="args"/> is serialized as is (keys as the contract names them); null sends <c>{}</c>.</summary>
    public async Task<JsonElement> CallAsync(string cmd, object? args = null, CancellationToken ct = default)
    {
        if (Volatile.Read(ref _gone) != 0)
            throw new ServerGoneException(_goneReason ?? "closed");
        var id = Interlocked.Increment(ref _nextId);
        var tcs = new TaskCompletionSource<JsonElement>(TaskCreationOptions.RunContinuationsAsynchronously);
        _pending[id] = tcs;
        var frame = new Dictionary<string, object?>
        {
            ["type"] = "call", ["id"] = id, ["cmd"] = cmd, ["args"] = args ?? new Dictionary<string, object>(),
        };
        try
        {
            await WriteAsync(frame, ct).ConfigureAwait(false);
        }
        catch (IOException)
        {
            Gone("io");
        }
        // The pipe may have closed between the check above and adding the entry: fail it here, not never.
        if (Volatile.Read(ref _gone) != 0 && _pending.TryRemove(id, out _))
            throw new ServerGoneException(_goneReason ?? "closed");
        using (ct.Register(() => { if (_pending.TryRemove(id, out var t)) t.TrySetCanceled(ct); }))
        {
            try
            {
                return await tcs.Task.ConfigureAwait(false);
            }
            catch (CommandException e)
            {
                // A fresh exception per call keeps the caller's stack; the text stays the server's.
                throw new CommandException(cmd, e.Message);
            }
        }
    }

    private async Task WriteAsync(object message, CancellationToken ct)
    {
        var bytes = JsonSerializer.SerializeToUtf8Bytes(message);
        await _write.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            await _stream.WriteAsync(bytes, ct).ConfigureAwait(false);
            await _stream.WriteAsync("\n"u8.ToArray(), ct).ConfigureAwait(false);
            await _stream.FlushAsync(ct).ConfigureAwait(false);
        }
        finally
        {
            _write.Release();
        }
    }

    private async Task ReadLoopAsync()
    {
        while (true)
        {
            string? line;
            try
            {
                line = await _reader.ReadLineAsync().ConfigureAwait(false);
            }
            catch (Exception e) when (e is IOException or ObjectDisposedException)
            {
                Gone("io");
                return;
            }
            if (line is null)
            {
                Gone("eof");
                return;
            }
            if (line.Length == 0)
                continue;
            using var doc = Parse(line);
            if (doc is null || !Dispatch(doc.RootElement))
            {
                Gone("bad_frame");
                return;
            }
        }
    }

    private bool Dispatch(JsonElement root)
    {
        switch (Str(root, "type"))
        {
            case "reply":
                if (!root.TryGetProperty("id", out var idEl) || !idEl.TryGetInt64(out var id))
                    return false;
                if (!_pending.TryRemove(id, out var tcs))
                    return true; // cancelled by the caller
                if (root.TryGetProperty("ok", out var ok))
                    tcs.TrySetResult(ok.Clone());
                else if (root.TryGetProperty("err", out var err))
                    tcs.TrySetException(new CommandException("", err.ValueKind == JsonValueKind.String ? err.GetString()! : err.GetRawText()));
                else
                    return false;
                return true;
            case "event":
                var name = Str(root, "name");
                if (name is null)
                    return false;
                Event?.Invoke(name, root.TryGetProperty("payload", out var payload) ? payload.Clone() : default);
                return true;
            case "show":
                var window = Str(root, "window");
                if (window is null)
                    return false;
                Show?.Invoke(new ShowMessage(window, Str(root, "step")));
                return true;
            case "quit":
                Quit?.Invoke();
                return true;
            default:
                return false;
        }
    }

    private void Gone(string reason)
    {
        if (Interlocked.Exchange(ref _gone, 1) != 0)
            return;
        _goneReason = reason;
        foreach (var id in _pending.Keys)
            if (_pending.TryRemove(id, out var tcs))
                tcs.TrySetException(new ServerGoneException(reason));
        ServerGone?.Invoke(reason);
    }

    private static JsonDocument? Parse(string line)
    {
        try
        {
            var doc = JsonDocument.Parse(line);
            if (doc.RootElement.ValueKind == JsonValueKind.Object)
                return doc;
            doc.Dispose();
        }
        catch (JsonException)
        {
        }
        return null;
    }

    private static string? Str(JsonElement e, string name) =>
        e.TryGetProperty(name, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;

    public async ValueTask DisposeAsync()
    {
        await _stream.DisposeAsync().ConfigureAwait(false);
        if (_readLoop is not null)
            await _readLoop.ConfigureAwait(false);
        Gone("closed");
        _reader.Dispose();
        _write.Dispose();
    }
}
