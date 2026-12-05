using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

public class SettingsSearchTests
{
    private static readonly (string Name, string? Description)[] Cards =
    [
        ("Language", "The language of this window."),
        ("Model", "The model that writes the suggestions."),
        ("Model files", "Open the folder used for downloaded local models."),
        ("Suggest shorter completions", "On battery, the completion length is one step shorter."),
        ("Use clipboard for context", null),
    ];

    private static List<string> Find(string q) => SettingsSearchMatch.Rank(Cards, q, c => c.Name, c => c.Description).Select(c => c.Name).ToList();

    [Fact]
    public void Names_before_descriptions_and_prefix_first()
    {
        // «model» is in two names and in the description of none other; «Language» mentions no model
        Assert.Equal(["Model", "Model files"], Find("model"));
        // «window» is only in a description
        Assert.Equal(["Language"], Find("WINDOW"));
        // a name that starts with the query comes before one that only contains it, whatever the section order
        var named = new[] { ("Local model", (string?)null), ("Model", null) };
        Assert.Equal(["Model", "Local model"], SettingsSearchMatch.Rank(named, "model", c => c.Item1, c => c.Item2).Select(c => c.Item1));
    }

    [Fact]
    public void Every_word_must_match_in_name_or_description()
    {
        Assert.Equal(["Suggest shorter completions"], Find("shorter battery"));
        Assert.Empty(Find("shorter clipboard"));
        Assert.Empty(Find("   "));
    }

    [Fact]
    public void Case_and_accents_do_not_matter()
    {
        Assert.Equal(["Model files"], Find("FÓLDER"));
    }
}
