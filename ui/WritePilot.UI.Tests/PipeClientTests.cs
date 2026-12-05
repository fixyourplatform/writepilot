using System.IO.Pipes;
using System.Text;
using System.Text.Json;
using WritePilot.UI.Core;

namespace WritePilot.UI.Tests;

/// <summary>A real named pipe pair: the test plays writepilot.exe on the server end.</summary>
internal sealed class FakeServer : IAsyncDisposable
{
    public readonly NamedPipeServerStream Pipe;
    public readonly NamedPipeClientStream ClientEnd;
    private readonly StreamReader _reader;

    private FakeServer(NamedPipeServerStream pipe, NamedPipeClientStream client)
    {
        Pipe = pipe;
        ClientEnd = client;
        _reader = new StreamReader(pipe, new UTF8Encoding(false), false, 4096, leaveOpen: true);
    }

    public static async Task<FakeServer> StartAsync()
    {
        var name = "WritePilot.UI.Test." + Guid.NewGuid().ToString("N");
        var server = new NamedPipeServerStream(name, PipeDirection.InOut, 1, PipeTransmissionMode.Byte, PipeOptions.Asynchronous);
        var client = new NamedPipeClientStream(".", name, PipeDirection.InOut, PipeOptions.Asynchronous);
        await Task.WhenAll(server.WaitForConnectionAsync(), client.ConnectAsync(5000));
        return new FakeServer(server, client);
    }

    public async Task<JsonElement> ReadAsync()
    {
        using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var line = await _reader.ReadLineAsync(cts.Token) ?? throw new EndOfStreamException();
        return JsonDocument.Parse(line).RootElement.Clone();
    }

    public async Task<string> ReadRawAsync()
    {
        using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        return await _reader.ReadLineAsync(cts.Token) ?? throw new EndOfStreamException();
    }

    public async Task SendAsync(string json)
    {
        await Pipe.WriteAsync(Encoding.UTF8.GetBytes(json + "\n"));
        await Pipe.FlushAsync();
    }

    public async ValueTask DisposeAsync()
    {
        await Pipe.DisposeAsync();
        await ClientEnd.DisposeAsync();
    }
}

public class PipeClientTests
{
    private static readonly TimeSpan Wait = TimeSpan.FromSeconds(5);

    private static async Task<(FakeServer, PipeClient)> ConnectedAsync()
    {
        var server = await FakeServer.StartAsync();
        var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        await server.ReadAsync();
        await server.SendAsync("""{"type":"welcome","contract":1}""");
        await hs.WaitAsync(Wait);
        return (server, client);
    }

    [Fact]
    public async Task Hello_is_one_json_line_with_the_contract_version()
    {
        await using var server = await FakeServer.StartAsync();
        var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        Assert.Equal("""{"type":"hello","contract":1}""", await server.ReadRawAsync());
        await server.SendAsync("""{"type":"welcome","contract":1}""");
        await hs.WaitAsync(Wait);
    }


    [Fact]
    public async Task Refused_carries_the_reason()
    {
        await using var server = await FakeServer.StartAsync();
        var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        await server.ReadAsync();
        await server.SendAsync("""{"type":"refused","reason":"contract 2 expected"}""");
        var e = await Assert.ThrowsAsync<ContractRefusedException>(() => hs.WaitAsync(Wait));
        Assert.Equal("contract 2 expected", e.Reason);
    }

    [Fact]
    public async Task Welcome_of_another_version_is_refused()
    {
        await using var server = await FakeServer.StartAsync();
        var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        await server.ReadAsync();
        await server.SendAsync("""{"type":"welcome","contract":2}""");
        var e = await Assert.ThrowsAsync<ContractRefusedException>(() => hs.WaitAsync(Wait));
        Assert.Contains("contract 2", e.Reason);
    }

    [Fact]
    public async Task Pipe_closed_before_welcome_is_server_gone()
    {
        var server = await FakeServer.StartAsync();
        var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        await server.ReadAsync();
        await server.Pipe.DisposeAsync();
        await Assert.ThrowsAsync<ServerGoneException>(() => hs.WaitAsync(Wait));
        await server.ClientEnd.DisposeAsync();
    }

    [Fact]
    public async Task Call_frame_has_id_cmd_and_args_as_given()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        var call = client.CallAsync("choose_model", new Dictionary<string, object> { ["id"] = "qwen3-4b" });
        var frame = await server.ReadAsync();
        Assert.Equal("call", frame.GetProperty("type").GetString());
        Assert.Equal("choose_model", frame.GetProperty("cmd").GetString());
        Assert.Equal("qwen3-4b", frame.GetProperty("args").GetProperty("id").GetString());
        var id = frame.GetProperty("id").GetInt64();
        await server.SendAsync($$"""{"type":"reply","id":{{id}},"ok":null}""");
        Assert.Equal(JsonValueKind.Null, (await call.WaitAsync(Wait)).ValueKind);
    }

    [Fact]
    public async Task Call_without_args_sends_an_empty_object()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        var call = client.CallAsync("get_language");
        var frame = await server.ReadAsync();
        Assert.Equal("{}", frame.GetProperty("args").GetRawText());
        await server.SendAsync($$"""{"type":"reply","id":{{frame.GetProperty("id").GetInt64()}},"ok":"ru"}""");
        Assert.Equal("ru", (await call.WaitAsync(Wait)).GetString());
    }

    [Fact]
    public async Task Parallel_calls_get_their_own_replies_answered_out_of_order()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        var calls = Enumerable.Range(0, 5).Select(i => client.CallAsync("echo", new Dictionary<string, object> { ["n"] = i })).ToList();
        var frames = new List<JsonElement>();
        for (var i = 0; i < 5; i++)
            frames.Add(await server.ReadAsync());
        Assert.Equal(5, frames.Select(f => f.GetProperty("id").GetInt64()).Distinct().Count());
        frames.Reverse();
        foreach (var f in frames)
            await server.SendAsync($$$"""{"type":"reply","id":{{{f.GetProperty("id").GetInt64()}}},"ok":{"n":{{{f.GetProperty("args").GetProperty("n").GetInt32()}}}}}""");
        for (var i = 0; i < 5; i++)
            Assert.Equal(i, (await calls[i].WaitAsync(Wait)).GetProperty("n").GetInt32());
    }

    [Fact]
    public async Task Err_reply_throws_with_the_server_text()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        var call = client.CallAsync("choose_model", new Dictionary<string, object> { ["id"] = "x" });
        var frame = await server.ReadAsync();
        await server.SendAsync($$"""{"type":"reply","id":{{frame.GetProperty("id").GetInt64()}},"err":"the model x is not in the catalog"}""");
        var e = await Assert.ThrowsAsync<CommandException>(() => call.WaitAsync(Wait));
        Assert.Equal("the model x is not in the catalog", e.Message);
        Assert.Equal("choose_model", e.Command);
    }

    [Fact]
    public async Task Event_show_and_quit_reach_their_handlers()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        var evt = new TaskCompletionSource<(string, string)>();
        var show = new TaskCompletionSource<ShowMessage>();
        var quit = new TaskCompletionSource();
        client.Event += (name, payload) => evt.TrySetResult((name, payload.GetProperty("stage").GetString()!));
        client.Show += m => show.TrySetResult(m);
        client.Quit += () => quit.TrySetResult();
        await server.SendAsync("""{"type":"event","name":"state","payload":{"stage":"ready"}}""");
        await server.SendAsync("""{"type":"show","window":"main","step":"settings-labs"}""");
        await server.SendAsync("""{"type":"show","window":"rewrite","step":null}""");
        await server.SendAsync("""{"type":"quit"}""");
        Assert.Equal(("state", "ready"), await evt.Task.WaitAsync(Wait));
        Assert.Equal(new ShowMessage("main", "settings-labs"), await show.Task.WaitAsync(Wait));
        await quit.Task.WaitAsync(Wait);
    }

    [Fact]
    public async Task Pipe_break_fails_pending_calls_raises_gone_once_and_refuses_new_calls()
    {
        var (server, client) = await ConnectedAsync();
        var gone = 0;
        var goneTcs = new TaskCompletionSource<string>();
        client.ServerGone += r => { Interlocked.Increment(ref gone); goneTcs.TrySetResult(r); };
        var pending = client.CallAsync("get_state");
        await server.ReadAsync();
        await server.Pipe.DisposeAsync();
        await Assert.ThrowsAsync<ServerGoneException>(() => pending.WaitAsync(Wait));
        Assert.Equal("eof", await goneTcs.Task.WaitAsync(Wait));
        await Assert.ThrowsAsync<ServerGoneException>(() => client.CallAsync("get_state").WaitAsync(Wait));
        await client.DisposeAsync();
        Assert.Equal(1, gone);
    }

    [Fact]
    public async Task Bad_frame_is_treated_as_the_server_gone()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        var goneTcs = new TaskCompletionSource<string>();
        client.ServerGone += r => goneTcs.TrySetResult(r);
        var pending = client.CallAsync("get_state");
        await server.ReadAsync();
        await server.SendAsync("not json");
        Assert.Equal("bad_frame", await goneTcs.Task.WaitAsync(Wait));
        await Assert.ThrowsAsync<ServerGoneException>(() => pending.WaitAsync(Wait));
    }
}

public class PendingShowsTests
{
    [Fact]
    public void One_request_per_window_is_kept_in_the_order_asked()
    {
        var p = new PendingShows();
        p.Add(new ShowMessage("rewrite", null));
        p.Add(new ShowMessage("main", "first"));
        p.Add(new ShowMessage("main", "models"));
        Assert.Equal([new ShowMessage("rewrite", null), new ShowMessage("main", "models")], p.TakeAll());
        Assert.Empty(p.TakeAll());
    }
}
