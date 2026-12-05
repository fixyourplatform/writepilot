using System.Text.Json.Nodes;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

/// <summary>One button «Update now» once the new version is downloaded and checked, for both copies;
/// no «Download installer» as a way to update; the download page only as the fallback of a failed update.</summary>
public class Upd2Tests
{
    private static string K(string key) => key;

    private static JsonNode N(string json) => JsonNode.Parse(json)!;

    private static HomeCheck Home(string update) =>
        HomeChecks.Build(null, null, null, null, N(update), K, ru: false).Single(c => c.Id == "updates");

    [Theory]
    [InlineData("""{"mode":"portable","version":"1","status":{"state":"ready","version":"2"}}""", "apply")]
    [InlineData("""{"mode":"installed","version":"1","status":{"state":"ready","version":"2"}}""", "apply")]
    [InlineData("""{"mode":"installed","version":"1","status":{"state":"downloading","percent":40}}""", "check")]
    [InlineData("""{"mode":"portable","version":"1","status":{"state":"checking"}}""", "check")]
    [InlineData("""{"mode":"installed","version":"1","status":{"state":"error","message":"x"}}""", "check")]
    [InlineData("""{"mode":"installed","version":"1","status":{"state":"available","version":"2"}}""", "check")]
    [InlineData("""{"mode":"portable","version":"1","status":{"state":"applying","version":"2"}}""", "check")]
    [InlineData("""{"mode":"off","version":null,"status":{"state":"idle"}}""", null)]
    public void The_card_shows_one_button(string view, string? button) =>
        Assert.Equal(button, UpdateText.Button(N(view)));

    [Fact]
    public void Nothing_before_the_first_answer() => Assert.Null(UpdateText.Button(null));

    [Fact]
    public void Home_offers_Update_now_for_the_installed_copy_too()
    {
        var row = Home("""{"mode":"installed","version":"1","status":{"state":"ready","version":"2"}}""");
        Assert.Equal(("upd_apply", "apply_update_now", (string?)null, CheckTone.Optional), (row.Action, row.Act, row.Status, row.Tone));
    }

    [Theory]
    [InlineData("""{"mode":"installed","version":"1","status":{"state":"available","version":"2"}}""", "upd_idle")]
    [InlineData("""{"mode":"installed","version":"1","status":{"state":"error","message":"no installer"}}""", "upd_error")]
    [InlineData("""{"mode":"portable","version":"1","status":{"state":"downloading","percent":40}}""", "upd_downloading")]
    public void Home_has_no_download_installer_button(string update, string status)
    {
        var row = Home(update);
        Assert.Equal(((string?)null, (string?)null, status, CheckTone.Ok), (row.Action, row.Act, row.Status, row.Tone));
    }

    [Theory]
    [InlineData("""{"mode":"installed","status":{"state":"error","message":"signature"}}""", true)]
    [InlineData("""{"mode":"portable","status":{"state":"error","message":"offline"}}""", true)]
    [InlineData("""{"mode":"portable","status":{"state":"ready","version":"2"}}""", false)]
    [InlineData("""{"mode":"off","status":{"state":"error","message":"x"}}""", false)]
    public void Only_a_failed_update_offers_the_download_page(string view, bool failed) =>
        Assert.Equal(failed, UpdateText.Failed(N(view)));
}
