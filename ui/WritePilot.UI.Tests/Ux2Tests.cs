using System.Text.Json.Nodes;
using System.Xml.Linq;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

/// <summary>The card icons and the data of Statistics.</summary>
public class Ux2Tests
{
    private static Dictionary<string, string> Load(string lang) =>
        XDocument.Load(Path.Combine(AppContext.BaseDirectory, "Strings", lang, "Resources.resw")).Root!.Elements("data")
            .ToDictionary(d => (string)d.Attribute("name")!, d => (string?)d.Element("value") ?? "");

    [Theory]
    [InlineData("en-US")]
    [InlineData("ru-RU")]
    public void Every_card_icon_is_keyed_by_an_existing_name_and_is_one_Segoe_Fluent_glyph(string lang)
    {
        var strings = Load(lang);
        Assert.Empty(CardGlyphs.ByKey.Keys.Where(k => !strings.ContainsKey(k)));
        Assert.All(CardGlyphs.ByKey.Values, g => Assert.True(g.Length == 1 && g[0] >= '\uE700' && g[0] <= '\uF8FF', $"U+{(int)g[0]:X4}"));
    }

    [Fact]
    public void A_card_finds_its_icon_by_its_name_in_the_window_language()
    {
        var ru = Load("ru-RU");
        string S(string key) => ru[key];
        Assert.Equal("\uF2B7", CardGlyphs.ForHeader(ru["gen_language"], S));
        Assert.Equal("\uE787", CardGlyphs.ForHeader(ru["st_period"], S));
        Assert.Null(CardGlyphs.ForHeader("winword.exe", S));
    }

    [Fact]
    public void Statistics_reads_the_totals_and_both_tables_in_order()
    {
        var v = StatsView.Read(JsonNode.Parse(
            """{"total":{"completed":1835,"rewritten":2129},"by_day":[["2026-11-29",{"completed":67,"rewritten":0}],["2026-11-28",{"completed":4,"rewritten":184}]],"by_place":[["winword.exe",{"completed":71,"rewritten":184}]]}"""), false)!;
        Assert.Equal(1835, v.Completed);
        Assert.Equal(2129, v.Rewritten);
        Assert.False(v.Empty);
        Assert.Equal(new[] { new StatRow("Sun, November 29", "67", "0"), new StatRow("Sat, November 28", "4", "184") }, v.Days);
        Assert.Equal(new[] { new StatRow("winword.exe", "71", "184") }, v.Places);
    }

    [Fact]
    public void Statistics_without_days_is_empty_and_without_an_answer_is_not_shown()
    {
        var empty = StatsView.Read(JsonNode.Parse("""{"total":{"completed":0,"rewritten":0},"by_day":[],"by_place":[]}"""), true)!;
        Assert.True(empty.Empty);
        Assert.Equal(0, empty.Completed);
        Assert.Null(StatsView.Read(null, false));
        Assert.Null(StatsView.Read(JsonNode.Parse("[]"), false));
    }

    [Fact]
    public void Each_period_of_Statistics_has_its_own_cache_key() =>
        Assert.Equal(new[] { "get_statistics:7", "get_statistics:30", "get_statistics:365" }, new[] { 7, 30, 365 }.Select(StatsView.Key));
}
