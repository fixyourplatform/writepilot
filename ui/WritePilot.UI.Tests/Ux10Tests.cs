using System.Text.Json.Nodes;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

/// <summary>Texts joined after a comma start in lower case; the Setup checks of Home.</summary>
public class Ux10Tests
{
    [Fact]
    public void After_a_comma_the_text_starts_in_lower_case()
    {
        Assert.Equal("does not fit the memory", Format.AfterComma("Does not fit the memory", ru: false));
        Assert.Equal("загружается", Format.AfterComma("Загружается", ru: true));
        // abbreviations and already lower-case texts stay
        Assert.Equal("CUDA0", Format.AfterComma("CUDA0", ru: false));
        Assert.Equal("video card (CUDA)", Format.AfterComma("video card (CUDA)", ru: false));
        Assert.Equal("", Format.AfterComma("", ru: false));
        Assert.Equal("Running, video card (CUDA)", Format.JoinAfterComma(["Running", null, "Video card (CUDA)"], ru: false));
        Assert.Equal("Downloaded, 14.6 GB, keeps up 36 ms", Format.JoinAfterComma(["Downloaded", "14.6 GB", "", "Keeps up 36 ms"], ru: false));
    }

    private static string K(string key) => key;

    private static JsonNode N(string json) => JsonNode.Parse(json)!;

    private static HomeCheck One(IReadOnlyList<HomeCheck> checks, string id) => checks.Single(c => c.Id == id);

    [Fact]
    public void Home_lists_the_seven_checks_of_Setup_in_order()
    {
        var all = HomeChecks.Build(null, null, null, null, null, K, ru: false);
        Assert.Equal(["model", "engine", "typing", "clipboard", "screen", "updates", "launch"], all.Select(c => c.Id).ToArray());
        // nothing read yet: every row waits, the top card is not «All set»
        Assert.All(all, c => Assert.Equal((HomeChecks.Wait, CheckTone.Wait), (c.Status, c.Tone)));
        Assert.False(HomeChecks.AllSet(all));
    }

    [Fact]
    public void All_set_when_the_model_runs_and_Windows_suggestions_are_off_optional_offers_left()
    {
        var all = HomeChecks.Build(
            N("""{"stage":"ready","model_name":"Qwen 3 Instruct 8B","accelerator":"Cuda","models":[]}"""),
            N("""{"engine":{"state":"ready","device":"CUDA0"}}"""),
            N("""{"windows_suggestions":false,"launch_at_login":false}"""),
            N("""{"clipboard_context":false,"screen_context":true}"""),
            N("""{"mode":"portable","version":"0.1.0-20261130-aa3516b","status":{"state":"up_to_date"}}"""), K, ru: false);
        Assert.Equal(("Qwen 3 Instruct 8B, st_onDisk", CheckTone.Ok), (One(all, "model").Status, One(all, "model").Tone));
        Assert.Equal("eng_ready, accelerator_Cuda", One(all, "engine").Status);
        Assert.Equal(("System_off", CheckTone.Ok), (One(all, "typing").Status, One(all, "typing").Tone));
        Assert.Equal(("home_enable", "save:clipboard_context", CheckTone.Optional), (One(all, "clipboard").Action, One(all, "clipboard").Act, One(all, "clipboard").Tone));
        Assert.Equal(("on", (string?)null), (One(all, "screen").Status, One(all, "screen").Action));
        Assert.Equal(("upd_latest", "upd_current_version: 0.1.0-20261130-aa3516b"), (One(all, "updates").Status, One(all, "updates").Detail));
        Assert.Equal(("home_enable", "set_launch_at_login"), (One(all, "launch").Action, One(all, "launch").Act));
        Assert.True(HomeChecks.AllSet(all));
    }

    [Fact]
    public void What_is_still_needed_gets_a_button()
    {
        var all = HomeChecks.Build(
            N("""{"stage":"not_downloaded","pending":"m","models":[{"id":"m","size_bytes":2000000000}]}"""),
            N("""{"engine":{"state":"stopped"}}"""),
            N("""{"windows_suggestions":true,"launch_at_login_other":"D:\\Old\\writepilot.exe"}"""),
            N("""{}"""),
            N("""{"mode":"portable","version":"1","status":{"state":"ready","version":"2"}}"""), K, ru: false);
        var model = One(all, "model");
        Assert.Equal(("recDownload (2.0\u00A0GB)", "start_download", CheckTone.Todo), (model.Action, model.Act, model.Tone));
        Assert.Equal(("eng_stopped", "open:diagnostics"), (One(all, "engine").Status, One(all, "engine").Act));
        Assert.Equal(("home_turn_off", "turn_off_windows_suggestions", CheckTone.Todo), (One(all, "typing").Action, One(all, "typing").Act, One(all, "typing").Tone));
        Assert.Equal(("upd_apply", "apply_update_now"), (One(all, "updates").Action, One(all, "updates").Act));
        Assert.Equal(("System_launchReplace", "replace_launch_at_login", "System_launchOther D:\\Old\\writepilot.exe"),
            (One(all, "launch").Action, One(all, "launch").Act, One(all, "launch").Detail));
        Assert.False(HomeChecks.AllSet(all));
    }

    [Fact]
    public void A_download_shows_its_percent_and_waits()
    {
        var m = HomeChecks.Build(N("""{"stage":"download","progress":{"all_received":450,"all_total":1000},"models":[]}"""), null, null, null, null, K, ru: false)[0];
        Assert.Equal(("st_downloading 45%", CheckTone.Wait, (string?)null), (m.Status, m.Tone, m.Action));
    }
}
