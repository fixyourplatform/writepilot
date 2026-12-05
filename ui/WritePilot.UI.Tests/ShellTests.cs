using System.Text.Json;
using System.Text.RegularExpressions;
using System.Xml.Linq;
using WritePilot.UI.Core;

namespace WritePilot.UI.Tests;

public class ResourceTests
{
    /// <summary>Keys of the former web window (Data/keys-master.txt, 588).</summary>
    private static HashSet<string> TypeScriptKeys() =>
        File.ReadLines(Path.Combine(AppContext.BaseDirectory, "keys-ts-master.txt"))
            .Where(l => l.Length > 0 && !l.StartsWith('#')).ToHashSet();

    /// <summary>The keys listed under a "### …" heading of Data/parity.md (lines "- `key` — reason").</summary>
    private static HashSet<string> ParityList(string heading)
    {
        var lines = File.ReadAllLines(Path.Combine(AppContext.BaseDirectory, "PARITY.md"));
        var start = Array.IndexOf(lines, "### " + heading);
        Assert.True(start >= 0, $"PARITY.md has no heading «### {heading}»");
        return lines.Skip(start + 1).TakeWhile(l => !l.StartsWith('#'))
            .Select(l => Regex.Match(l, @"^- `([^`]+)`")).Where(m => m.Success).Select(m => m.Groups[1].Value).ToHashSet();
    }

    private static Dictionary<string, string> Load(string lang)
    {
        var path = Path.Combine(AppContext.BaseDirectory, "Strings", lang, "Resources.resw");
        return XDocument.Load(path).Root!.Elements("data")
            .ToDictionary(d => (string)d.Attribute("name")!, d => (string?)d.Element("value") ?? "");
    }

    private static readonly string[] Languages = ["en-US", "ru-RU", "zh-Hans"];

    [Fact]
    public void Every_language_has_the_same_keys_and_no_empty_value()
    {
        var en = Load("en-US");
        foreach (var lang in Languages)
        {
            var other = Load(lang);
            Assert.True(en.Keys.ToHashSet().SetEquals(other.Keys),
                $"{lang}: missing [{string.Join(", ", en.Keys.Except(other.Keys))}], extra [{string.Join(", ", other.Keys.Except(en.Keys))}]");
            Assert.Empty(other.Where(p => string.IsNullOrWhiteSpace(p.Value)).Select(p => p.Key));
        }
    }

    [Fact]
    public void Both_languages_hold_the_former_keys_minus_the_removed_plus_the_added()
    {
        var ts = TypeScriptKeys();
        var removed = ParityList("Удалённые ключи");
        var added = ParityList("Добавленные ключи");
        Assert.Equal(588, ts.Count);
        Assert.NotEmpty(removed);
        Assert.Empty(removed.Except(ts)); // a removed key must have been there
        Assert.Empty(added.Intersect(ts));
        var expected = ts.Except(removed).Union(added).ToHashSet();
        foreach (var lang in Languages)
        {
            var keys = Load(lang).Keys.ToHashSet();
            Assert.True(keys.SetEquals(expected),
                $"{lang}: missing [{string.Join(", ", expected.Except(keys))}], extra [{string.Join(", ", keys.Except(expected))}]");
        }
    }

    [Fact]
    public void Keys_have_no_dot_and_placeholders_match_between_languages()
    {
        var en = Load("en-US");
        var ph = new Regex(@"\{[A-Za-z_0-9]+\}");
        foreach (var lang in Languages.Skip(1))
        {
            var other = Load(lang);
            foreach (var (key, value) in en)
            {
                Assert.Matches("^[A-Za-z0-9_-]+$", key);
                var a = ph.Matches(value).Select(m => m.Value).Order();
                var b = ph.Matches(other[key]).Select(m => m.Value).Order();
                Assert.True(a.SequenceEqual(b), $"{lang} {key}: placeholders differ");
            }
        }
    }

    [Fact]
    public void Known_strings_came_over_from_typescript()
    {
        Assert.Equal("Общие", Load("ru-RU")["sec_general"]);
        Assert.Equal("Emoji", Load("en-US")["Emoji_title"]);
        Assert.Equal("Windows integration", Load("en-US")["System_title"]);
        Assert.Contains("{v}", Load("ru-RU")["upd_ready"]);
        Assert.Equal("常规", Load("zh-Hans")["sec_general"]);
        Assert.Equal("中文（简体）", Load("en-US")["lang_zh"]);
    }

    [Fact]
    public void Fill_replaces_named_placeholders()
    {
        Assert.Equal("1,6 GB of 4,6 GB", Text.Fill("{got} of {total}", ("got", "1,6 GB"), ("total", "4,6 GB")));
        Assert.Equal("{v} stays", Text.Fill("{v} stays", ("x", 1)));
    }
}

public class UiStepTests
{
    [Theory]
    [InlineData(null, null)]
    [InlineData("  ", null)]
    [InlineData("intro", "wizard:intro:False:False")]
    [InlineData("MODEL-END", "wizard:model:True:False")]
    [InlineData("nonsense", "wizard:intro:False:False")]
    [InlineData("settings-labs", "settings:labs:False:False")]
    [InlineData("settings-apps-end", "settings:apps:True:False")]
    [InlineData("settings-rewrite-mid", "settings:rewrite:False:True")]
    [InlineData("settings-home", "settings:home:False:False")]
    [InlineData("settings-nope", "settings:general:False:False")]
    public void Parse_reads_the_stand_variable_as_the_former_web_window(string? raw, string? expected)
    {
        var s = UiStep.Parse(raw);
        Assert.Equal(expected, s is null ? null : $"{(s.Settings ? "settings" : "wizard")}:{s.Name}:{s.ToEnd}:{s.Mid}");
    }
}

public class PageRegistryTests
{
    [Fact]
    public void Entries_follow_the_section_order_not_the_registration_order()
    {
        var r = new PageRegistry([
            new PageEntry("diagnostics", "sec_diagnostics", "", typeof(string)),
            new PageEntry("general", "sec_general", "", typeof(int)),
        ]);
        Assert.Equal(["general", "diagnostics"], r.Entries.Select(e => e.Key));
        Assert.Equal(typeof(int), r.Find("general")!.PageType);
        Assert.Null(r.Find("labs"));
    }

    [Fact]
    public void Unknown_or_twice_registered_section_is_rejected()
    {
        Assert.Throws<ArgumentException>(() => new PageRegistry([new PageEntry("genral", "x", "", typeof(int))]));
        Assert.Throws<ArgumentException>(() => new PageRegistry([
            new PageEntry("labs", "a", "", typeof(int)), new PageEntry("labs", "b", "", typeof(int))]));
    }
}

public class JsonLogTests
{
    [Fact]
    public void Lines_are_json_with_event_fields_and_time_and_a_full_segment_moves_whole()
    {
        var dir = Path.Combine(Path.GetTempPath(), "wp-ui-log-" + Guid.NewGuid().ToString("N"));
        try
        {
            var log = new JsonLog(Path.Combine(dir, "logs", "ui.log"), maxBytes: 200);
            log.Write("start", new Dictionary<string, object?> { ["pipe"] = true });
            var first = JsonDocument.Parse(File.ReadAllLines(log.Path).Single()).RootElement;
            Assert.Equal("start", first.GetProperty("event").GetString());
            Assert.True(first.GetProperty("pipe").GetBoolean());
            Assert.True(first.GetProperty("unix_ms").GetInt64() > 1_700_000_000_000);
            for (var i = 0; i < 10; i++)
                log.Write("show", new Dictionary<string, object?> { ["n"] = i });
            var previous = Path.Combine(dir, "logs", "ui.previous.jsonl");
            Assert.True(File.Exists(previous));
            Assert.True(new FileInfo(log.Path).Length <= 200);
            foreach (var line in File.ReadAllLines(previous).Concat(File.ReadAllLines(log.Path)))
                JsonDocument.Parse(line).Dispose();
        }
        finally
        {
            Directory.Delete(dir, true);
        }
    }
}
