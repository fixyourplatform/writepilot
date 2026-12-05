using System.Text.Json;
using System.Text.Json.Nodes;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

public class SettingsSessionTests
{
    private static JsonObject View(bool record = false, string length = "medium") => JsonNode.Parse(
        $$"""{"settings":{"language":"system","screen_context":false,"suggest":{"record":{{(record ? "true" : "false")}},"length":"{{length}}","autocorrect":{"show_fixes":true,"hold_back":true} } },"rules":[],"system_language":"en"}""")!.AsObject();

    private static JsonElement El(JsonNode? n) => JsonDocument.Parse(n?.ToJsonString() ?? "null").RootElement.Clone();

    /// <summary>A fake main process: records each call and answers what <paramref name="answer"/> gives.</summary>
    private sealed class Fake(Func<string, JsonObject?, JsonNode?> answer)
    {
        public readonly List<(string Cmd, string Args)> Calls = [];

        public Task<JsonElement> Call(string cmd, object? args)
        {
            var json = JsonSerializer.Serialize(args);
            Calls.Add((cmd, json));
            var parsed = JsonNode.Parse(json) as JsonObject;
            return Task.FromResult(El(answer(cmd, parsed)));
        }
    }

    [Fact]
    public async Task A_top_level_change_sends_only_its_key_and_shows_what_the_main_process_saved()
    {
        var fake = new Fake((cmd, args) =>
        {
            var saved = View();
            saved["settings"]!["language"] = "ru-saved"; // the answer, not the projection, is what stays
            return saved;
        });
        var session = new SettingsSession(fake.Call, View());
        var projected = new List<string?>();
        session.Changed += v => projected.Add(J.Str(v["settings"]!["language"]));

        Assert.True(await session.Save("language", "ru"));

        Assert.Equal(("update_settings", """{"patch":{"language":"ru"}}"""), fake.Calls.Single());
        Assert.Equal(new string?[] { "ru", "ru-saved" }, projected);
        Assert.Equal("ru-saved", J.Str(session.Settings["language"]));
    }

    [Fact]
    public async Task A_labs_value_made_once_is_saved_although_the_edit_runs_on_the_projection_and_the_saved_form()
    {
        var fake = new Fake((cmd, args) =>
        {
            var saved = View();
            saved["settings"]!["suggest"] = args!["patch"]!["suggest"]!.DeepClone();
            return saved;
        });
        var view = View();
        view["settings"]!["suggest"]!["labs"] = JsonNode.Parse("""{"alternatives":{"enabled":false,"mode":"pause"}}""");
        var session = new SettingsSession(fake.Call, view);
        string? error = null;
        session.Failed += e => error = e;
        JsonNode on = true; // as LabsPage gets it: one node, made before the edit

        Assert.True(await session.SaveSuggest(s => Shortcuts.SetLab(s, "alternatives", "enabled", on)));

        Assert.Null(error);
        var sent = JsonNode.Parse(fake.Calls.Single().Args)!["patch"]!["suggest"]!;
        Assert.True(J.Bool(sent["labs"]!["alternatives"]!["enabled"]));
        Assert.True(J.Bool(session.Suggest["labs"]!["alternatives"]!["enabled"]));
    }

    [Fact]
    public async Task A_suggest_change_after_a_failed_one_is_built_from_the_saved_settings_not_the_failed_projection()
    {
        var first = true;
        string? error = null;
        var fake = new Fake((cmd, args) =>
        {
            if (first)
            {
                first = false;
                throw new InvalidOperationException("disk full");
            }
            var saved = View();
            saved["settings"]!["suggest"] = args!["patch"]!["suggest"]!.DeepClone();
            return saved;
        });
        var session = new SettingsSession(fake.Call, View());
        session.Failed += e => error = e;

        var a = session.SaveSuggest(s => s["record"] = true);
        var b = session.SaveSuggest(s => s["length"] = "long");
        Assert.False(await a);
        Assert.True(await b);

        Assert.Equal("disk full", error);
        var sent = JsonNode.Parse(fake.Calls[1].Args)!["patch"]!["suggest"]!;
        Assert.False(J.Bool(sent["record"], true));
        Assert.Equal("long", J.Str(sent["length"]));
        Assert.True(J.Bool(sent["autocorrect"]!["hold_back"])); // the whole suggest object goes, untouched fields too
        Assert.False(J.Bool(session.Suggest["record"], true));
        Assert.Equal("long", J.Str(session.Suggest["length"]));
    }

    [Fact]
    public async Task A_command_answering_null_keeps_the_settings_and_ask_reports_a_failure_as_null()
    {
        string? error = null;
        var fake = new Fake((cmd, _) => cmd == "boom" ? throw new InvalidOperationException("no") : null);
        var session = new SettingsSession(fake.Call, View(record: true));
        session.Failed += e => error = e;

        Assert.True(await session.Command("pick_app_rule", new Dictionary<string, object?> { ["path"] = @"C:\a.exe" }));
        Assert.True(J.Bool(session.Suggest["record"]));
        Assert.Null(await session.Ask("boom"));
        Assert.Equal("no", error);
        Assert.Equal("""{"path":"C:\\a.exe"}""", fake.Calls[0].Args);
    }
}

public class SettingsTextTests
{
    [Fact]
    public void Numbers_are_written_as_the_former_web_window_wrote_them()
    {
        Assert.Equal("4,6\u00A0ГБ", Format.Bytes(4_600_000_000, ru: true));
        Assert.Equal("512.0\u00A0MB", Format.Bytes(512_000_000, ru: false));
        Assert.Equal("32\u00A0GB", Format.Memory(32L << 30, ru: false));
        Assert.Equal("1,5\u00A0ГБ", Format.Memory(1.5 * (1L << 30), ru: true));
        Assert.Equal("43\u00A0мс", Format.Millis(42.6, true, "мс"));
        Assert.Equal("35\u00A0%", Format.Percent(35, true));
        Assert.Equal("35%", Format.Percent(35, false));
    }

    [Fact]
    public void Icon_pixels_become_premultiplied_bgra()
    {
        Assert.Equal(new byte[] { 30, 20, 10, 255, 0, 0, 128, 128 }, IconPixels.ToBgraPremultiplied([10, 20, 30, 255, 255, 0, 0, 128]));
    }

    [Theory]
    [InlineData(null, false, "default")]
    [InlineData(true, false, "on")]
    [InlineData(false, false, "off")]
    [InlineData(true, true, "off")]
    public void The_rule_switch_reads_the_legacy_flag_as_off(bool? value, bool legacy, string expected)
    {
        Assert.Equal(expected, RuleSwitch.Value(value, legacy));
        Assert.Equal(expected == "default" ? null : expected == "on", RuleSwitch.Selected(expected));
    }

    [Fact]
    public void The_update_line_fills_the_version_and_the_percent()
    {
        static string S(string k) => k switch { "upd_downloading" => "Downloading {v}", "upd_error" => "Failed: {v}", _ => k };
        Assert.Equal("Downloading 40%", UpdateText.Status(JsonNode.Parse("""{"state":"downloading","percent":40}"""), S, false));
        Assert.Equal("Failed: offline", UpdateText.Status(JsonNode.Parse("""{"state":"error","message":"offline"}"""), S, false));
        Assert.Equal("upd_idle", UpdateText.Status(null, S, false));
        Assert.True(UpdateText.Busy(JsonNode.Parse("""{"status":{"state":"checking"}}""")));
        Assert.False(UpdateText.Busy(JsonNode.Parse("""{"status":{"state":"ready","version":"1"}}""")));
    }

    private static readonly ModelText Text = new(k => k == "ModelHint_qwen3-4b-base" ? "Own line." : k, ru: false);

    [Fact]
    public void The_model_list_marks_the_model_in_use_until_the_user_chooses_and_shows_a_running_download()
    {
        var state = JsonNode.Parse("""
            {"stage":"ready","models":[
              {"id":"qwen3-4b-base","name":"Qwen 4B","group":"Light","size_bytes":2500000000,"on_disk":true,"downloading":false,"selected":false,"in_use":true,"fits":true,"p95_ms":40,"keeps_up":true,"in_table":true},
              {"id":"qwen3-8b","name":"Qwen 8B","group":"Senior","size_bytes":5000000000,"on_disk":false,"downloading":true,"selected":false,"in_use":false,"fits":true,"p95_ms":null,"keeps_up":null}],
             "progress":{"item":"qwen3-8b","item_received":1000,"item_total":4000},"own_file":null,"recommended":"qwen3-4b-base"}
            """)!;
        var groups = Text.List(state);
        Assert.Equal(new[] { "secRecommended", "secOther", "secCustom" }, groups.Select(g => g.Title));
        var light = groups[0].Rows.Single();
        Assert.True(light.Checked);
        Assert.Equal(("st_keepsUp", "40\u00A0ms"), (light.State, light.Figure));
        Assert.Equal("hintBase Own line.", light.Hint);
        var senior = groups[1].Rows.Single();
        Assert.False(senior.Checked);
        Assert.Equal(("st_downloading", "25%", true), (senior.State, senior.Figure, senior.Active));
        Assert.True(groups[2].Rows.Single().Command);
        Assert.Null(Text.Recommend(state)!.TakeRecommended);
    }

    [Fact]
    public void A_chosen_model_not_on_disk_offers_its_download_and_the_recommendation_back()
    {
        var state = JsonNode.Parse("""
            {"stage":"ready","model":"a","model_name":"A","models":[
              {"id":"a","name":"A","group":"Light","size_bytes":1000000000,"on_disk":true,"downloading":false,"selected":false,"in_use":true,"fits":true,"p95_ms":null,"keeps_up":null,"in_table":true},
              {"id":"b","name":"B","group":"Medium","size_bytes":3000000000,"on_disk":false,"downloading":false,"selected":true,"in_use":false,"fits":true,"p95_ms":null,"keeps_up":false}],
             "own_file":null,"recommended":"a","disk":null}
            """)!;
        var line = Text.Recommend(state)!;
        Assert.Equal(new ActionLine("chosenWaits A.", "recDownload (3.0\u00A0GB)", "download_chosen"), line.PickedWaits);
        Assert.Equal("recWarnSlow", line.Warning);
        Assert.Equal("recTakeSelect", line.TakeRecommended);
        Assert.Equal("st_notOnDisk", Text.List(state)[1].Rows.Single().State);
    }
}
