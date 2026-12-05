using System.Text.Json.Nodes;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

/// <summary>The sections of the model list and its memory and disk thresholds.</summary>
public class Ux9Tests
{
    private const long Gib = 1L << 30;

    [Fact]
    public void Memory_and_disk_thresholds_pick_the_warning()
    {
        // unknown size: no warning at all
        Assert.Null(ModelSections.Warning(0, 16 * Gib, 1 * Gib));
        // size + 4 GiB above the memory: 13 + 4 > 16
        Assert.Equal(("warnMemory", 0), ModelSections.Warning(13 * Gib, 16 * Gib, 100 * Gib));
        // exactly a quarter of the memory warns with the share
        Assert.Equal(("warnShare", 25), ModelSections.Warning(4 * Gib, 16 * Gib, 100 * Gib));
        // 3.9 GiB of 16 is 24 %: silent about memory; 3.9 + 2 > 5 free: the disk
        Assert.Equal(("warnDisk", 0), ModelSections.Warning(4_187_593_113, 16 * Gib, 5 * Gib));
        Assert.Null(ModelSections.Warning(4_187_593_113, 16 * Gib, 7 * Gib));
        // the memory text wins over the disk text; the share is rounded down (5 / 16 = 31.25 %)
        Assert.Equal(("warnShare", 31), ModelSections.Warning(5 * Gib, 16 * Gib, 1 * Gib));
        // memory unknown: only the disk is checked
        Assert.Equal(("warnDisk", 0), ModelSections.Warning(4 * Gib, null, 1 * Gib));
        Assert.Null(ModelSections.Warning(2 * Gib, 32 * Gib, 100 * Gib));
    }

    private static readonly ModelText Text = new(k => k, ru: false);

    [Fact]
    public void The_list_has_three_sections_and_the_warning_follows_the_chosen_model_not_on_disk()
    {
        var state = JsonNode.Parse("""
            {"stage":"ready","model":"a","model_name":"A","hardware":{"memory":{"total_bytes":17179869184}},"disk_free_bytes":1073741824,
             "models":[
              {"id":"a","name":"A","group":"Light","size_bytes":1000000000,"on_disk":true,"downloading":false,"selected":false,"in_use":true,"fits":true,"p95_ms":null,"keeps_up":null,"in_table":true},
              {"id":"b","name":"B","group":"Senior","size_bytes":5368709120,"on_disk":false,"downloading":false,"selected":true,"in_use":false,"fits":true,"p95_ms":null,"keeps_up":null,"in_table":false},
              {"id":"c","name":"C","group":"Light","size_bytes":800000000,"on_disk":false,"downloading":false,"selected":false,"in_use":false,"fits":true,"p95_ms":null,"keeps_up":null,"in_table":true}],
             "own_file":{"id":"own","path":"D:\\m.gguf","name":"m.gguf","size_bytes":0,"in_use":false,"fits":null,"p95_ms":null,"keeps_up":null},
             "recommended":"a","disk":null}
            """)!;
        var groups = Text.List(state);
        Assert.Equal(new[] { "secRecommended", "secOther", "secCustom" }, groups.Select(g => g.Title));
        Assert.Equal(new[] { "a", "c" }, groups[0].Rows.Select(r => r.Id));
        Assert.Equal(new[] { true, false }, groups[0].Rows.Select(r => r.OnDisk));
        Assert.Equal("b", groups[1].Rows.Single().Id);
        Assert.Equal(new[] { "own", ModelText.ChooseFile }, groups[2].Rows.Select(r => r.Id));
        Assert.True(groups[2].Rows[0].OnDisk);
        // 5 GiB of 16 GiB: the share, although the disk is short too
        Assert.Equal("warnShare", Text.Recommend(state)!.Memory);

        // the chosen model downloaded: no warning, only a model that is not available is checked
        state["models"]![1]!["on_disk"] = true;
        Assert.Null(Text.Recommend(state)!.Memory);
    }

    [Fact]
    public void The_share_is_written_into_the_text()
    {
        var text = new ModelText(k => k == "warnShare" ? "Part ({0}) of memory." : k, ru: false);
        var state = JsonNode.Parse("""
            {"hardware":{"memory":{"total_bytes":17179869184}},"disk_free_bytes":null,"models":[]}
            """)!;
        var chosen = JsonNode.Parse("""{"size_bytes":5368709120}""")!;
        Assert.Equal("Part (31%) of memory.", text.MemoryWarning(state, chosen));
    }
}
