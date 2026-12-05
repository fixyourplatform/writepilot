using System.Text.Json.Nodes;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// Labs (Labs.tsx): Word Alternatives (after a pause or only by its key; the strip's place —
/// <c>reset_strip_place</c> brings it back to the caret) and Synonyms for selected words (after the selection stays put
/// or only by its key; the delay 0,2–2 s), choosing an item with a digit. The keys of both lists are
/// assigned in Shortcuts.
/// </summary>
internal sealed class LabsPage : SettingsPage
{
    protected override string TitleKey => "sec_labs";

    private readonly Dictionary<string, CommunityToolkit.WinUI.Controls.SettingsExpander> _features = [];

    private JsonObject Lab(string which) => (JsonObject)Session.Suggest["labs"]![which]!;

    private Task<bool> Set(string which, string key, JsonNode? value) =>
        Session.SaveSuggest(s => Shortcuts.SetLab(s, which, key, value));

    protected override void Build()
    {
        Header(Caption(S("labs_lead")));
        var g = Group();
        Feature(g, "alternatives", S("labs_alt"), S("labs_alt_detail"), S("labs_alt_pause"));
        var reset = Button(S("labs_strip_place_reset"), () => Session.Command("reset_strip_place"));
        var place = Card(g, S("labs_strip_place"), null, reset);
        Bind(() =>
        {
            var moved = Session.Settings["strip_at"] is not null;
            reset.IsEnabled = moved;
            place.Description = moved ? S("labs_strip_place_moved") : S("labs_strip_place_caret");
            AutomationProperties.SetHelpText(reset, place.Description as string ?? "");
        });

        g = Group();
        Feature(g, "synonyms", S("labs_syn"), S("labs_syn_detail"), S("labs_syn_pause"));
        var slider = new Slider { Minimum = 200, Maximum = 2000, StepFrequency = 100, SmallChange = 100, LargeChange = 100, Width = 200, IsThumbToolTipEnabled = false };
        var value = new TextBlock { VerticalAlignment = VerticalAlignment.Center, MinWidth = 48 };
        slider.ValueChanged += (_, e) =>
        {
            value.Text = SectionText.Seconds(e.NewValue, Ru, S("seconds"));
            if (!Refreshing)
                _ = Set("synonyms", "delay_ms", (int)e.NewValue);
        };
        Bind(() =>
        {
            slider.Value = J.Num(Lab("synonyms")["delay_ms"]) ?? 600;
            slider.IsEnabled = J.Str(Lab("synonyms")["mode"]) == "pause";
            value.Text = SectionText.Seconds(slider.Value, Ru, S("seconds"));
        });
        var delay = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 12, Children = { value, slider } };
        var delayCard = Card(null, S("labs_delay"), S("labs_delay_detail"), delay);
        _features["synonyms"].Items.Add(delayCard);
        AutomationProperties.SetName(slider, S("labs_delay"));
        AutomationProperties.SetHelpText(slider, S("labs_delay_detail"));

        g = Group(S("labs_lists"));
        Card(g, S("labs_digits"), S("labs_digits_detail"),
            Toggle(() => J.Bool(Session.Suggest["labs"]?["digits"], true), on => Session.SaveSuggest(s => ((JsonObject)s["labs"]!)["digits"] = on)));

        var notes = Group();
        notes.Children.Add(Caption(S("labs_keys_note")));
    }

    /// <summary>On or off, and when it shows: after a pause or only by its key.</summary>
    private void Feature(Panel g, string which, string title, string detail, string pause)
    {
        // the feature's name and switch in the header, when it shows inside: the two features no
        // longer have two cards each with the same names
        var toggle = Toggle(() => J.Bool(Lab(which)["enabled"]), on => Set(which, "enabled", on));
        var e = Expander(g, title, detail, toggle, IconFor(S("labs_enabled")),
            Card(null, S("labs_show"), null, Combo([("pause", pause), ("shortcut", S("labs_on_key"))],
                () => J.Str(Lab(which)["mode"]) ?? "pause", v => Set(which, "mode", v)), $"{S("labs_show")} {title}"));
        AutomationProperties.SetName(toggle, $"{S("labs_enabled")} {title}");
        _features[which] = e;
    }
}
