using System.Text.Json;
using System.Text.Json.Nodes;
using WritePilot.UI.Core;

namespace WritePilot.UI.Tests;

/// <summary>
/// The samples of the pipe contract (<c>contract/</c>) through <see cref="PipeClient"/> on a real pipe: the
/// Rust tests of <c>app/</c> parse the same files into the dispatcher's argument and answer types.
/// </summary>
public class ContractTests
{
    private static readonly TimeSpan Wait = TimeSpan.FromSeconds(5);
    private static readonly string Dir = Path.Combine(AppContext.BaseDirectory, "contract");

    private static IEnumerable<string> Names(string sub) =>
        Directory.GetFiles(Path.Combine(Dir, sub), "*.json").Select(f => Path.GetFileName(f)).Order(StringComparer.Ordinal);

    private static JsonElement Load(string sub, string name) =>
        JsonDocument.Parse(File.ReadAllText(Path.Combine(Dir, sub, name))).RootElement.Clone();

    public static TheoryData<string> Samples() => new(Names("samples"));

    public static TheoryData<string> Events() => new(Names("events"));

    /// <summary>One frame line: the sample files are indented, a frame is one line.</summary>
    private static string Line(JsonElement e) => JsonNode.Parse(e.GetRawText())?.ToJsonString() ?? "null";

    private static void Same(JsonElement expected, JsonElement actual, string what) =>
        Assert.True(JsonNode.DeepEquals(JsonNode.Parse(expected.GetRawText()), JsonNode.Parse(actual.GetRawText())),
            $"{what}: expected {expected.GetRawText()}, got {actual.GetRawText()}");

    private static async Task<(FakeServer, PipeClient)> ConnectedAsync()
    {
        var server = await FakeServer.StartAsync();
        var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        await server.ReadAsync();
        await server.SendAsync(Line(Load("messages", "welcome.json")));
        await hs.WaitAsync(Wait);
        return (server, client);
    }

    [Fact]
    public void The_samples_cover_the_commands_events_and_service_frames()
    {
        // the full command list is checked against the dispatcher on the Rust side (contract_tests)
        Assert.Equal(54, Names("samples").Select(n => n.Split('.')[0]).Distinct().Count());
        Assert.Equal(new[] { "open_app.json", "rewrite.json", "rewrite_key.json", "state.json", "update.json" }, Names("events"));
        Assert.Equal(new[] { "hello.json", "quit.json", "refused.json", "show.json", "show.rewrite.json", "welcome.json" }, Names("messages"));
    }

    [Theory]
    [MemberData(nameof(Samples))]
    public async Task A_command_sample_goes_out_as_its_args_and_comes_back_as_its_answer(string name)
    {
        var sample = Load("samples", name);
        var cmd = name.Split('.')[0];
        var args = sample.GetProperty("args");
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        await using var __ = client;

        var call = client.CallAsync(cmd, args);
        var frame = await server.ReadAsync();
        Assert.Equal("call", frame.GetProperty("type").GetString());
        Assert.Equal(cmd, frame.GetProperty("cmd").GetString());
        Same(args, frame.GetProperty("args"), name + " args");
        var id = frame.GetProperty("id").GetInt64();

        if (sample.TryGetProperty("ok", out var ok))
        {
            await server.SendAsync($$"""{"type":"reply","id":{{id}},"ok":{{Line(ok)}}}""");
            Same(ok, await call.WaitAsync(Wait), name + " ok");
        }
        else
        {
            var err = sample.GetProperty("err");
            await server.SendAsync($$"""{"type":"reply","id":{{id}},"err":{{Line(err)}}}""");
            var e = await Assert.ThrowsAsync<CommandException>(() => call.WaitAsync(Wait));
            Assert.Equal(err.GetString(), e.Message);
            Assert.Equal(cmd, e.Command);
        }
    }

    /// <summary>
    /// The arguments the screens send are built by <see cref="CommandArgs"/> only: rebuilt from the values of each sample,
    /// they are the sample's <c>args</c> (keys and values). A key renamed in the builder fails here.
    /// </summary>
    [Theory]
    [MemberData(nameof(Samples))]
    public void The_screens_build_the_args_of_each_sample(string name)
    {
        var args = Load("samples", name).GetProperty("args");
        string S(string k) => args.GetProperty(k).GetString()!;
        long L(string k) => args.GetProperty(k).GetInt64();
        bool B(string k) => args.GetProperty(k).GetBoolean();
        string? OptS(string k) => args.TryGetProperty(k, out var v) ? v.GetString() : null;
        bool? OptB(string k) => args.TryGetProperty(k, out var v) ? v.GetBoolean() : null;
        JsonNode? N(string k) => JsonNode.Parse(args.GetProperty(k).GetRawText());
        string C(string k) => args.GetProperty("choice").GetProperty(k).GetString()!;
        var built = name.Split('.')[0] switch
        {
            "choose_model" => CommandArgs.ChooseModel(S("id")),
            "choose_file" => CommandArgs.ChooseFile(S("path")),
            "set_screen_context" => CommandArgs.SetScreenContext(B("on")),
            "set_clipboard_context" => CommandArgs.SetClipboardContext(B("on")),
            "set_launch_at_login" => OptB("replace_other") is true ? CommandArgs.ReplaceLaunchAtLogin() : CommandArgs.SetLaunchAtLogin(B("enabled")),
            "app_icon" => CommandArgs.AppIcon(S("exe")),
            "update_settings" => CommandArgs.UpdateSettings((JsonObject)N("patch")!),
            "add_app_rule" => CommandArgs.AddAppRule(S("input")),
            "pick_app_rule" => CommandArgs.PickAppRule(S("path")),
            "remove_app_rule" => CommandArgs.RemoveAppRule(N("key")),
            "get_statistics" => CommandArgs.GetStatistics(args.GetProperty("days").GetInt32()),
            "choose_cloud_rewrite" => CommandArgs.ChooseCloudRewrite(C("provider"), C("address"), C("model"), C("key_file")),
            "delete_saved" => CommandArgs.DeleteSaved(OptS("scope")),
            "rewrite_ready" => CommandArgs.RewriteReady(L("hwnd")),
            "rewrite_resize" => CommandArgs.RewriteResize(args.GetProperty("height").GetDouble(), L("seq")),
            "rewrite_action" => CommandArgs.RewriteAction(L("expectedSessionId"), L("expectedRevision"), RewriteAction.Parse(args.GetProperty("action"))!),
            "rewrite_edit" => CommandArgs.RewriteEdit(L("expectedSessionId"), L("expectedRevision"), S("instruction")),
            "rewrite_return_focus" => CommandArgs.RewriteReturnFocus(L("expectedSessionId"), L("expectedRevision"), B("toSource")),
            "rewrite_spelling_word" => CommandArgs.RewriteSpellingWord(L("expectedSessionId"), L("expectedRevision"), OptS("language"), OptB("included")),
            "rewrite_accept" or "rewrite_cancel" or "rewrite_copy" or "rewrite_take_focus" =>
                CommandArgs.RewriteOperation(L("expectedSessionId"), L("expectedRevision")),
            // a command the screens call without arguments: PipeClient sends {}
            _ => new Dictionary<string, object?>(),
        };
        Same(args, JsonDocument.Parse(JsonSerializer.Serialize(built)).RootElement, name + " built args");
    }

    [Theory]
    [MemberData(nameof(Events))]
    public async Task An_event_sample_reaches_the_event_with_its_payload(string name)
    {
        var payload = Load("events", name).GetProperty("payload");
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        await using var __ = client;
        var got = new TaskCompletionSource<(string, JsonElement)>(TaskCreationOptions.RunContinuationsAsynchronously);
        client.Event += (n, p) => got.TrySetResult((n, p));

        var eventName = Path.GetFileNameWithoutExtension(name);
        await server.SendAsync($$"""{"type":"event","name":"{{eventName}}","payload":{{Line(payload)}}}""");
        var (n, p) = await got.Task.WaitAsync(Wait);
        Assert.Equal(eventName, n);
        Same(payload, p, name);
    }

    [Fact]
    public async Task Hello_and_welcome_are_the_samples_and_welcome_gives_the_host_pid()
    {
        await using var server = await FakeServer.StartAsync();
        await using var client = new PipeClient(server.ClientEnd);
        Assert.Null(client.HostPid);
        var hs = client.HandshakeAsync();
        Same(Load("messages", "hello.json"), await server.ReadAsync(), "hello");
        var welcome = Load("messages", "welcome.json");
        await server.SendAsync(Line(welcome));
        await hs.WaitAsync(Wait);
        Assert.Equal(welcome.GetProperty("host_pid").GetInt32(), client.HostPid);
    }

    [Fact]
    public async Task Refused_sample_gives_its_reason()
    {
        await using var server = await FakeServer.StartAsync();
        await using var client = new PipeClient(server.ClientEnd);
        var hs = client.HandshakeAsync();
        await server.ReadAsync();
        var refused = Load("messages", "refused.json");
        await server.SendAsync(Line(refused));
        var e = await Assert.ThrowsAsync<ContractRefusedException>(() => hs.WaitAsync(Wait));
        Assert.Equal(refused.GetProperty("reason").GetString(), e.Reason);
    }

    [Fact]
    public async Task Show_and_quit_samples_reach_their_events()
    {
        var (server, client) = await ConnectedAsync();
        await using var _ = server;
        await using var __ = client;
        var shows = new List<ShowMessage>();
        var two = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var quit = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        client.Show += s => { lock (shows) { shows.Add(s); if (shows.Count == 2) two.TrySetResult(); } };
        client.Quit += () => quit.TrySetResult();

        await server.SendAsync(Line(Load("messages", "show.json")));
        await server.SendAsync(Line(Load("messages", "show.rewrite.json")));
        await two.Task.WaitAsync(Wait);
        Assert.Equal(new[] { new ShowMessage("main", "models"), new ShowMessage("rewrite", null) }, shows);
        await server.SendAsync(Line(Load("messages", "quit.json")));
        await quit.Task.WaitAsync(Wait);
    }

    /// <summary>The C# models of the screens read the samples of their commands and events.</summary>
    [Fact]
    public void The_screen_models_read_the_samples()
    {
        foreach (var (sub, name, value) in new[]
                 {
                     ("samples", "get_state.json", "ok"), ("samples", "get_state.download.json", "ok"), ("events", "state.json", "payload"),
                 })
        {
            var e = Load(sub, name).GetProperty(value);
            var state = FlowState.Parse(e);
            Assert.Equal(e.GetProperty("stage").GetString(), state.Stage);
            Assert.Equal(e.GetProperty("models").GetArrayLength(), state.Rows.Count);
            Assert.Equal(e.GetProperty("models")[0].GetProperty("id").GetString(), state.Rows[0].Id);
            Assert.Equal(e.GetProperty("hardware").GetProperty("cpu").GetProperty("name").GetString(), state.Hardware!.Cpu.Name);
            Assert.Equal(e.GetProperty("accelerator").ValueKind == JsonValueKind.Null ? null : e.GetProperty("accelerator").GetString(), state.Accelerator);
        }
        var progress = FlowState.Parse(Load("events", "state.json").GetProperty("payload")).Progress!;
        Assert.Equal(734_003_200, progress.ItemReceived);

        var wizard = WizardInfo.Parse(Load("samples", "get_wizard.json").GetProperty("ok"));
        Assert.Equal(new WizardInfo(false, false, true, null, true), wizard);

        var settings = WizardSettings.Parse(Load("samples", "get_settings.json").GetProperty("ok"));
        Assert.False(settings.WizardDone);
        Assert.Equal(new Chord(15, new Mods(false, false, false, false)), settings.AcceptWord);
        Assert.Equal(new Chord(41, new Mods(false, false, false, false)), settings.AcceptAll);
        Assert.Equal(new Chord(32, new Mods(true, false, false, false)), settings.Rewrite);
    }
}
