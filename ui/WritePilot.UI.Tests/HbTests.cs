using System.Text.Json.Nodes;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

/// <summary>Home's engine row and top card follow the engine instead of hanging on «Checking…».</summary>
public class HbTests
{
    private static string K(string key) => key;

    private static JsonNode N(string json) => JsonNode.Parse(json)!;

    private static readonly JsonNode Ready = N("""{"stage":"ready","model_name":"Qwen 3 Instruct 8B","accelerator":"Cuda","models":[]}""");
    private static readonly JsonNode Sys = N("""{"windows_suggestions":false,"launch_at_login":true}""");
    private static readonly JsonNode Settings = N("""{"clipboard_context":true,"screen_context":true}""");
    private static readonly JsonNode Update = N("""{"mode":"installed","version":"0.1.0","status":{"state":"idle"}}""");

    private static IReadOnlyList<HomeCheck> Home(JsonNode? diagnostics, bool waitedOut, JsonNode? state = null) =>
        HomeChecks.Build(state ?? Ready, diagnostics, Sys, Settings, Update, K, ru: false, waitedOut);

    private static HomeCheck Engine(IReadOnlyList<HomeCheck> checks) => checks.Single(c => c.Id == "engine");

    [Fact]
    public void The_loop_runs_and_the_engine_has_not_reported_yet_the_engine_is_starting()
    {
        // get_diagnostics right after the start: loop running, no engine view (runtime_link Diagnostics.engine = None)
        var d = N("""{"loop_state":"running","engine":null}""");
        Assert.Equal(("eng_starting", CheckTone.Wait), (Engine(Home(d, false)).Status, Engine(Home(d, false)).Tone));
        Assert.False(HomeChecks.AllSet(Home(d, false)));
        // still starting past the grace: a step to look at, the top card is «Almost there», not «Checking…»
        var late = Engine(Home(d, true));
        Assert.Equal(("eng_starting", CheckTone.Todo, "open", "open:diagnostics"), (late.Status, late.Tone, late.Action, late.Act));
    }

    [Fact]
    public void The_engine_report_that_comes_later_makes_Home_all_set()
    {
        var all = Home(N("""{"loop_state":"running","engine":{"state":"ready","device":"CUDA0"}}"""), false);
        Assert.Equal(("eng_ready, accelerator_Cuda", CheckTone.Ok), (Engine(all).Status, Engine(all).Tone));
        Assert.True(HomeChecks.AllSet(all));
    }

    [Fact]
    public void No_answer_at_all_waits_only_for_the_grace()
    {
        Assert.Equal((HomeChecks.Wait, CheckTone.Wait), (Engine(Home(null, false)).Status, Engine(Home(null, false)).Tone));
        var late = Engine(Home(null, true));
        Assert.Equal(("eng_unavailable", CheckTone.Todo, "open:diagnostics"), (late.Status, late.Tone, late.Act));
    }

    [Fact]
    public void A_loop_that_is_not_running_says_stopped_after_the_grace()
    {
        var d = N("""{"loop_state":"not_started"}""");
        Assert.Equal((HomeChecks.Wait, CheckTone.Wait), (Engine(Home(d, false)).Status, Engine(Home(d, false)).Tone));
        Assert.Equal(("eng_stopped", CheckTone.Todo), (Engine(Home(d, true)).Status, Engine(Home(d, true)).Tone));
        // paused with the model ready: also stopped
        Assert.Equal(CheckTone.Todo, Engine(Home(N("""{"loop_state":"no_model"}"""), true)).Tone);
    }

    [Fact]
    public void While_the_model_downloads_the_engine_waits_for_it()
    {
        var downloading = N("""{"stage":"download","progress":{"all_received":1,"all_total":10},"models":[]}""");
        var e = Engine(Home(N("""{"loop_state":"no_model"}"""), true, downloading));
        Assert.Equal(("eng_stopped", CheckTone.Wait, (string?)null), (e.Status, e.Tone, e.Action));
    }

    [Fact]
    public void A_stopped_engine_is_a_step_at_once()
    {
        var e = Engine(Home(N("""{"loop_state":"running","engine":{"state":"stopped"}}"""), false));
        Assert.Equal(("eng_stopped", CheckTone.Todo), (e.Status, e.Tone));
    }
}
