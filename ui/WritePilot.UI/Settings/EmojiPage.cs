using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>Emoji (Emoji.tsx): suggestions of emoji on or off, and their skin tone, the neutral variant and gender,
/// unavailable while emoji are off.</summary>
internal sealed class EmojiPage : SettingsPage
{
    protected override string TitleKey => "Emoji_title";

    private bool On => J.Bool(Session.Suggest["emoji"]?["enabled"]);

    private void Set(string key, string value) => Session.SaveSuggest(s => s["emoji"]![key] = value);

    protected override void Build()
    {
        // the section's switch with the section's colour icon, its customization inside
        Expander(Group(), S("Emoji_enabled"), S("Emoji_trigger"),
            Toggle(() => On, on => Session.SaveSuggest(s => s["emoji"]!["enabled"] = on)), SectionIcons.Make("emoji"),
            Card(null, S("Emoji_skinTone"), S("Emoji_skinToneDetail"), Combo(
            [("neutral", "✋ " + S("Emoji_neutral")), ("light", "✋🏻 " + S("Emoji_light")), ("medium_light", "✋🏼 " + S("Emoji_mediumLight")),
             ("medium", "✋🏽 " + S("Emoji_medium")), ("medium_dark", "✋🏾 " + S("Emoji_mediumDark")), ("dark", "✋🏿 " + S("Emoji_dark"))],
            () => J.Str(Session.Suggest["emoji"]?["preferred_skin_tone"]) ?? "neutral", v => Set("preferred_skin_tone", v), () => On)),
            Card(null, S("Emoji_includeNeutral"), S("Emoji_includeNeutralDetail"),
            Toggle(() => J.Bool(Session.Suggest["emoji"]?["include_neutral_variant"]),
                on => Session.SaveSuggest(s => s["emoji"]!["include_neutral_variant"] = on), () => On)),
            Card(null, S("Emoji_gender"), S("Emoji_genderDetail"), Combo(
            [("neutral", S("Emoji_neutral")), ("female", S("Emoji_female")), ("male", S("Emoji_male"))],
            () => J.Str(Session.Suggest["emoji"]?["preferred_gender"]) ?? "neutral", v => Set("preferred_gender", v), () => On)));
    }
}
