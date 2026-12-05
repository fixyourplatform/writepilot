using System.Text.Json;
using System.Xml.Linq;
using WritePilot.UI.Core;

namespace WritePilot.UI.Tests;

public class WizardTests
{
    private static Fmt F(string lang)
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Strings", lang == "ru" ? "ru-RU" : "en-US", "Resources.resw");
        var map = XDocument.Load(path).Root!.Elements("data")
            .ToDictionary(d => (string)d.Attribute("name")!, d => (string?)d.Element("value") ?? "");
        return new Fmt(k => map.GetValueOrDefault(k, k), lang);
    }

    private static ModelRow Row(string id, bool onDisk = false, bool downloading = false, bool selected = false, bool inUse = false) =>
        new(id, id.ToUpperInvariant(), "Light", 2_000_000_000, onDisk, downloading, selected, inUse, true, null, null);

    private static FlowState State(string stage, params ModelRow[] rows) =>
        new(stage, null, null, null, null, null, null, null, null, null, null, null, null, null, rows, null);

    /// <summary>The serde form of firstrun::State with the fields the window reads (snake_case, p95_ms, an own file).</summary>
    private const string StateJson = """
        {"stage":"download","hardware":{"cpu":{"name":"Ryzen","physical_cores":8,"performance_cores":null,"logical_processors":16},
         "memory":{"total_bytes":34359738368,"available_bytes":1},"gpus":[{"name":"RTX","vendor":{"Other":4318},"kind":"Discrete",
         "dedicated_memory_bytes":8589934592,"shared_memory_bytes":0,"driver_version":"1","luid":null,"dedicated_used_bytes":null}],"power":"Battery"},
         "progress":{"item":"qwen3-4b","item_received":500,"item_total":1000,"all_received":1500000000,"all_total":3000000000,
         "bytes_per_s":12300000.0,"eta_s":125.0,"unpacking":false},"retrying":null,"model":null,"model_name":null,"accelerator":null,
         "keeps_up":null,"download_next":null,"recommended":"qwen3-4b","disk":null,"pending":null,"switch_offer":null,"problem":null,
         "user_choice_problem":null,"target_p95_ms":120,"models":[{"id":"qwen3-4b","name":"Qwen3 4B","group":"Medium","size_bytes":2500000000,
         "on_disk":false,"downloading":true,"selected":false,"in_use":false,"fits":true,"p95_ms":87.5,"keeps_up":true}],
         "own_file":{"id":"own","path":"D:\\m.gguf","name":"m.gguf","size_bytes":0,"in_use":false,"fits":null,"p95_ms":null,"keeps_up":null}}
        """;

    [Fact]
    public void The_state_of_the_main_process_reads_into_the_types()
    {
        var s = FlowState.Parse(JsonDocument.Parse(StateJson).RootElement);
        Assert.Equal("download", s.Stage);
        Assert.Equal(1_500_000_000, s.Progress!.AllReceived);
        Assert.Equal(125.0, s.Progress.EtaS);
        Assert.Equal(87.5, s.Rows[0].P95Ms);
        Assert.True(s.Rows[0].Downloading);
        Assert.Equal("D:\\m.gguf", s.OwnFile!.Path);
        Assert.Equal("Battery", s.Hardware!.Power);
        Assert.Equal(8589934592, s.Hardware.Gpus[0].DedicatedMemoryBytes);
        Assert.Equal(50, WizardModel.Percent(s));
        Assert.Equal(50, WizardModel.RowPercent(s, s.Rows[0])!.Value.Percent);
    }

    [Fact]
    public void The_settings_give_the_wizard_flag_and_the_keys()
    {
        var view = JsonDocument.Parse("""
            {"settings":{"wizard_done":true,"suggest":{"bindings":{"accept_word":{"scan":15,"mods":{"ctrl":false,"alt":false,"shift":false,"win":false}},
             "accept_all":{"scan":41,"mods":{"ctrl":false,"alt":false,"shift":false,"win":false}},"rewrite":null}}}}
            """).RootElement;
        var s = WizardSettings.Parse(view);
        Assert.True(s.WizardDone);
        Assert.Equal(15, s.AcceptWord!.Scan);
        Assert.Null(s.Rewrite);
        var rows = WizardModel.KeyRows(F("ru"), s);
        Assert.Equal(["Tab"], rows[0].Keys);
        Assert.Equal(["Ё"], rows[1].Keys);
        Assert.Empty(rows[2].Keys);
    }

    [Fact]
    public void Next_on_the_model_step_waits_for_a_model_there_or_coming()
    {
        Assert.False(WizardModel.ModelStepDone(null));
        Assert.False(WizardModel.ModelStepDone(State("choice", Row("a"))));
        Assert.True(WizardModel.ModelStepDone(State("download", Row("a"))));
        Assert.True(WizardModel.ModelStepDone(State("choice", Row("a", onDisk: true))));
        // A model chosen in the list counts only once it is there or coming, whatever the stage.
        Assert.False(WizardModel.ModelStepDone(State("ready", Row("a", onDisk: true, inUse: true), Row("b", selected: true))));
        Assert.True(WizardModel.ModelStepDone(State("ready", Row("b", selected: true, downloading: true))));
    }

    [Fact]
    public void The_window_opens_the_wizard_until_it_was_gone_through_and_at_the_stand_step()
    {
        Assert.True(WizardModel.OpensWizard(null, wizardDone: false));
        Assert.False(WizardModel.OpensWizard(null, wizardDone: true));
        Assert.True(WizardModel.OpensWizard(UiStep.Parse("try"), wizardDone: true));
        Assert.False(WizardModel.OpensWizard(UiStep.Parse("settings-general"), wizardDone: false));
        Assert.Equal(4, WizardModel.StartIndex(UiStep.Parse("try"), fromSettings: false));
        Assert.Equal(1, WizardModel.StartIndex(UiStep.Parse("model-end"), fromSettings: false));
        Assert.Equal(0, WizardModel.StartIndex(UiStep.Parse("done"), fromSettings: true));
        Assert.Equal(0, WizardModel.StartIndex(null, fromSettings: false));
    }

    [Fact]
    public void Sizes_and_times_read_as_in_the_former_web_window()
    {
        var ru = F("ru");
        var en = F("en");
        Assert.Equal("4,6\u00A0ГБ", ru.Bytes(4_600_000_000));
        Assert.Equal("850.0\u00A0MB", en.Bytes(850_000_000));
        Assert.Equal("32\u00A0ГБ", ru.Memory(34_359_738_368));
        Assert.Equal("около 21 минуты", ru.Remaining(21 * 60));
        Assert.Equal("около 5 минут", ru.Remaining(5 * 60));
        Assert.Equal("около 11 минут", ru.Remaining(11 * 60));
        Assert.Equal("about 2 hours", en.Remaining(2 * 3600));
        Assert.Equal("Less than a minute left", en.RemainingSentence(30));
        Assert.Equal("Осталось меньше минуты", ru.RemainingSentence(30));
        Assert.Equal("35\u00A0%", ru.Percent(35));
        Assert.Equal("1,5\u00A0ГБ из 3,0\u00A0ГБ", ru.ReceivedOf(1_500_000_000, 3_000_000_000));
    }

    [Fact]
    public void Key_caps_put_modifiers_first_and_draw_the_key_above_tab_in_the_window_language()
    {
        Assert.Equal(["Ctrl", "Alt", "Ё"], Keys.Caps(new Chord(0x29, new Mods(true, true, false, false)), "Ё"));
        Assert.Equal(["Shift", "Win", "0x99"], Keys.Caps(new Chord(0x99, new Mods(false, false, true, true)), "`"));
        Assert.Equal(["Ctrl", "D"], Keys.Caps(new Chord(0x20, new Mods(true, false, false, false)), "`"));
    }

    [Fact]
    public void The_download_step_shows_the_running_transfer_with_stop()
    {
        var s = FlowState.Parse(JsonDocument.Parse(StateJson).RootElement);
        var v = WizardModel.Download(s, F("en"), null);
        Assert.Equal("Qwen3 4B", v.Title);
        Assert.Equal(50, v.Percent);
        Assert.Equal(3, v.Stats.Count);
        Assert.Equal("About 2 minutes left", v.Stats[2]);
        Assert.Equal(["cancel_download"], v.Commands.Select(c => c.Cmd));
        Assert.True(v.NextWhileDownloading);

        var failed = WizardModel.Download(s with { Stage = "error", Problem = "net", Progress = null }, F("en"), "boom");
        Assert.Null(failed.Percent);
        Assert.Equal(["resume_download"], failed.Commands.Select(c => c.Cmd));
        Assert.Equal([$"{F("en").T("problem")}: net", "boom"], failed.Notes.Select(n => n.Text));
    }

    [Fact]
    public void The_recommended_model_has_the_one_button_that_fetches_it()
    {
        var f = F("en");
        var waiting = State("not_downloaded", Row("a"), Row("b")) with { Recommended = "a", Pending = "b" };
        var v = WizardModel.Recommended(waiting, f)!;
        Assert.Equal("B", v.Name);
        Assert.Equal("start_download", v.Button!.Cmd);

        var chosen = State("ready", Row("a", onDisk: true, inUse: true), Row("b", selected: true)) with { Recommended = "a" };
        Assert.Equal("download_chosen", WizardModel.Recommended(chosen, f)!.Button!.Cmd);

        var coming = State("download", Row("a", downloading: true)) with { Recommended = "a" };
        var c = WizardModel.Recommended(coming, f)!;
        Assert.Null(c.Button);
        Assert.Contains(f.T("nextWhileDownloading"), c.Captions);

        var stopped = State("cancelled", Row("a")) with { Recommended = "a" };
        Assert.Equal("resume_download", WizardModel.Recommended(stopped, f)!.Button!.Cmd);
        Assert.Null(WizardModel.Recommended(State("choice", Row("a")), f));
    }

    [Fact]
    public void The_model_list_filters_by_name_and_keeps_the_command_row()
    {
        var s = State("choice", Row("qwen3-4b"), Row("gemma-3-1b") with { InTable = true });
        var all = WizardModel.Groups(s, F("en"), "");
        Assert.Equal(3, all.Count);
        Assert.Equal(WizardModel.ChooseFileId, all[^1].Rows[^1].Id);
        Assert.StartsWith(F("en").T("hintInstruct"), all[0].Rows[0].Hint);
        var found = WizardModel.Groups(s, F("en"), " GEMMA ");
        Assert.Equal(["gemma-3-1b", WizardModel.ChooseFileId], found.SelectMany(g => g.Rows).Select(r => r.Id));
    }
}
