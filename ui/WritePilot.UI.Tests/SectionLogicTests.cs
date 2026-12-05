using System.Text.Json;
using System.Text.Json.Nodes;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

public class ShortcutsLogicTests
{
    private static readonly Mods None = new(false, false, false, false);
    private static Chord C(int scan, bool ctrl = false, bool alt = false, bool shift = false, bool win = false) => new(scan, new Mods(ctrl, alt, shift, win));

    private static JsonObject Suggest() => JsonNode.Parse(
        """{"bindings":{"accept_word":{"scan":15,"mods":{"ctrl":false,"alt":false,"shift":false,"win":false}},"rewrite":null},"labs":{"alternatives":{"key":null},"synonyms":{"key":{"scan":31,"mods":{"ctrl":true,"alt":true,"shift":false,"win":false}}}}}""")!.AsObject();

    [Theory]
    [InlineData(0x2e, true, false, false, false, "sc_rw_editing")] // Ctrl+C
    [InlineData(0x0f, false, true, false, false, "sc_rw_system")] // Alt+Tab
    [InlineData(0xe053, true, true, false, false, "sc_rw_system")] // Ctrl+Alt+Del
    [InlineData(0x20, false, false, false, false, "sc_rw_no_modifier")] // D
    [InlineData(0x20, false, false, true, false, "sc_rw_no_modifier")] // Shift+D
    [InlineData(0x2d, false, false, false, true, "sc_rw_win")] // Win+X
    [InlineData(0x3f, false, false, false, false, null)] // F5
    [InlineData(0x2e, true, false, true, false, null)] // Ctrl+Shift+C
    [InlineData(0x20, true, false, false, false, null)] // Ctrl+D
    public void The_rewrite_key_follows_decision_0189(int scan, bool ctrl, bool alt, bool shift, bool win, string? problem) =>
        Assert.Equal(problem, Shortcuts.RewriteKeyProblem(C(scan, ctrl, alt, shift, win)));

    [Fact]
    public void A_key_taken_by_another_row_is_refused_with_that_rows_name()
    {
        var s = Suggest();
        Assert.Equal("sc_taken: act_accept_word", Shortcuts.Refusal(s, "dismiss", C(0x0f), k => k));
        Assert.Equal("sc_taken: act_labs_syn", Shortcuts.Refusal(s, "accept_all", C(0x1f, ctrl: true, alt: true), k => k));
        Assert.Null(Shortcuts.Refusal(s, "accept_word", C(0x0f), k => k)); // its own key again
        Assert.Equal("sc_rw_no_modifier", Shortcuts.Refusal(s, "rewrite", C(0x20), k => k));
        Assert.Null(Shortcuts.Refusal(s, "rewrite", C(0x20, ctrl: true), k => k));
    }

    [Fact]
    public void A_recorded_key_lands_where_the_row_keeps_it_and_unassign_writes_null()
    {
        var s = Suggest();
        Shortcuts.SetChord(s, "labs_alternatives", C(0xe048, shift: true));
        Shortcuts.SetChord(s, "rewrite", C(0x20, ctrl: true));
        Shortcuts.SetChord(s, "accept_word", null);
        Assert.Equal("""{"scan":57416,"mods":{"ctrl":false,"alt":false,"shift":true,"win":false}}""", s["labs"]!["alternatives"]!["key"]!.ToJsonString());
        Assert.Equal(C(0x20, ctrl: true), Shortcuts.ChordOf(s, "rewrite"));
        Assert.True(s["bindings"]!.AsObject().ContainsKey("accept_word"));
        Assert.Null(s["bindings"]!["accept_word"]);
        Assert.Null(Shortcuts.ChordOf(s, "accept_word"));
    }

    [Theory]
    [InlineData(0x1d, false, null)] // Ctrl alone
    [InlineData(0x2a, false, null)] // Shift alone
    [InlineData(0x5b, true, null)] // Win alone
    [InlineData(0x48, true, 0xe048)] // arrow up (extended)
    [InlineData(0x48, false, 0x48)] // Num 8
    [InlineData(0x29, false, 0x29)] // the key above Tab
    public void Only_keys_the_hook_takes_are_recorded(int scan, bool extended, int? expected) =>
        Assert.Equal(expected, Shortcuts.ScanOf((uint)scan, extended));

    [Fact]
    public void Esc_twice_cancels_and_a_single_esc_is_recorded_after_the_wait()
    {
        var r = new ChordRecorder();
        Assert.Equal(ChordRecorder.Kind.WaitForSecondEsc, r.Press(0x01, None, false).Kind);
        Assert.Equal(ChordRecorder.Kind.Ignore, r.Press(null, None, false).Kind); // a modifier alone keeps the wait
        Assert.Equal(ChordRecorder.Kind.Cancel, r.Press(0x01, None, false).Kind);

        Assert.Equal(ChordRecorder.Kind.WaitForSecondEsc, r.Press(0x01, None, false).Kind);
        Assert.Equal(new ChordRecorder.Step(ChordRecorder.Kind.Take, C(0x01)), r.EscTimeout());
        Assert.Equal(ChordRecorder.Kind.Ignore, r.EscTimeout().Kind);

        Assert.Equal(ChordRecorder.Kind.WaitForSecondEsc, r.Press(0x01, None, false).Kind);
        Assert.Equal(new ChordRecorder.Step(ChordRecorder.Kind.Take, C(0x20)), r.Press(0x20, None, false));
        Assert.Equal(ChordRecorder.Kind.Ignore, r.EscTimeout().Kind);

        Assert.Equal(ChordRecorder.Kind.Ignore, r.Press(0x20, None, true).Kind); // a held key
        Assert.Equal(new ChordRecorder.Step(ChordRecorder.Kind.Take, C(0x0f)), r.Press(0x0f, None, false)); // Tab is a key
        Assert.Equal(new ChordRecorder.Step(ChordRecorder.Kind.Take, C(0x01, ctrl: true)), r.Press(0x01, new Mods(true, false, false, false), false));
    }
}

public class RewriteAndTextTests
{
    private static JsonObject Rewrite(bool cloud = true, bool custom = false) => JsonNode.Parse(
        $$"""{"cloud_chosen":{{(cloud ? "true" : "false")}},"provider":"openai","address":"{{(custom ? "https://my.example/v1" : "https://api.openai.com/v1")}}","custom_address":{{(custom ? "true" : "false")}},"model":"gpt-x","key_file":"C:\\k.txt","key_tail":"…a1b2","key_problem":null,"default_addresses":[["openai","https://api.openai.com/v1"],["anthropic","https://api.anthropic.com"]]}""")!.AsObject();

    [Fact]
    public void The_cloud_choice_goes_with_the_fields_as_typed()
    {
        var json = JsonSerializer.Serialize(CloudRewrite.Args("anthropic", "", " claude ", @"D:\keys\a.txt"));
        Assert.Equal("""{"choice":{"provider":"anthropic","address":"","model":" claude ","key_file":"D:\\keys\\a.txt"}}""", json);
    }

    [Fact]
    public void Use_is_off_while_the_fields_say_what_is_saved_or_lack_the_model_or_the_key()
    {
        var r = Rewrite();
        Assert.True(CloudRewrite.SameAsSaved(r, "openai", "gpt-x ", "C:\\k.txt", "")); // the default address
        Assert.False(CloudRewrite.CanUse(r, "openai", "gpt-x", "C:\\k.txt", ""));
        Assert.True(CloudRewrite.CanUse(r, "anthropic", "gpt-x", "C:\\k.txt", ""));
        Assert.True(CloudRewrite.CanUse(r, "openai", "gpt-x", "C:\\k.txt", "https://other/v1"));
        Assert.False(CloudRewrite.CanUse(r, "anthropic", " ", "C:\\k.txt", ""));
        Assert.False(CloudRewrite.CanUse(r, "anthropic", "m", "", ""));
        Assert.True(CloudRewrite.CanUse(Rewrite(cloud: false), "openai", "gpt-x", "C:\\k.txt", ""));
        Assert.True(CloudRewrite.SameAsSaved(Rewrite(custom: true), "openai", "gpt-x", "C:\\k.txt", "https://my.example/v1"));
        Assert.Equal("https://api.anthropic.com", CloudRewrite.DefaultAddress(r, "anthropic"));
        Assert.Equal("", CloudRewrite.DefaultAddress(r, "deepseek"));
    }

    [Fact]
    public void Only_the_saved_key_file_shows_its_tail_or_its_problem()
    {
        var r = Rewrite();
        Assert.Equal(("rw_key_ends …a1b2", false), CloudRewrite.KeyLine(r, "C:\\k.txt", k => k));
        Assert.Equal(("rw_key_detail", false), CloudRewrite.KeyLine(r, "C:\\other.txt", k => k));
        r["key_problem"] = "The file is empty";
        Assert.Equal(("The file is empty", true), CloudRewrite.KeyLine(r, " C:\\k.txt ", k => k));
    }

    [Fact]
    public async Task The_language_is_read_again_only_after_a_saved_change()
    {
        var calls = 0;
        Task<string?> Get(string? answer)
        {
            calls++;
            return Task.FromResult(answer);
        }
        Assert.Null(await UiLanguage.AfterSave(false, () => Get("ru"), "en-US"));
        Assert.Equal(0, calls);
        Assert.Equal("ru-RU", await UiLanguage.AfterSave(true, () => Get("ru"), "en-US"));
        Assert.Equal("en-US", await UiLanguage.AfterSave(true, () => Get("en"), "ru-RU"));
        Assert.Null(await UiLanguage.AfterSave(true, () => Get("ru"), "ru-RU"));
        Assert.Null(await UiLanguage.AfterSave(true, () => Get(null), "ru-RU")); // not read: keep it
        Assert.Equal(4, calls);
    }

    [Fact]
    public void Texts_of_statistics_labs_and_diagnostics()
    {
        Assert.Equal("Mon, November 2", SectionText.Day("2026-11-02", false, "en-US"));
        Assert.Equal("11月2日 周一", SectionText.Day("2026-11-02", false, "zh-Hans"));
        Assert.Equal(("zh-Hans", "ru-RU", "en-US", "en-US"), (UiLanguage.FromMain("zh"), UiLanguage.FromMain("ru"), UiLanguage.FromMain("en"), UiLanguage.FromMain(null)));
        Assert.Equal("bad", SectionText.Day("bad", false));
        Assert.Equal("0.6 s", SectionText.Seconds(600, false, "s"));
        Assert.Equal("1,5 с", SectionText.Seconds(1500, true, "с"));
        Assert.Equal("119\u00A0seconds", SectionText.Span(119_000, false, k => k));
        Assert.Equal("2\u00A0minutes", SectionText.Span(125_000, false, k => k));
    }

    [Fact]
    public void A_projected_int_reads_as_a_number_like_a_parsed_one()
    {
        var o = new JsonObject { ["delay_ms"] = 700, ["big"] = 5_000_000_000L };
        Assert.Equal(700, J.Num(o["delay_ms"]));
        Assert.Equal(5_000_000_000d, J.Num(o["big"]));
        Assert.Equal(700, J.Num(JsonNode.Parse("700")));
        Assert.Null(J.Num(JsonValue.Create("700")));
    }
}
