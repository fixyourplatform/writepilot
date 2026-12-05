using WritePilot.UI.Core;

namespace WritePilot.UI;

/// <summary>
/// Where the screen packages plug their pages in. A settings section adds one line to <see cref="All"/>, e.g.
/// <c>new PageEntry("general", "sec_general", "", typeof(Settings.GeneralPage))</c>: the key is one of
/// <see cref="PageRegistry.SectionOrder"/>, the title a resource key, the glyph a Segoe Fluent Icons code point.
/// The navigation orders sections by <see cref="PageRegistry.SectionOrder"/>, so the order of lines here does not matter.
/// </summary>
internal static class SectionPages
{
    public static readonly PageEntry[] All =
    [
        // the overview comes first
        new("home", "sec_home", "", typeof(Settings.HomePage)),
        new("general", "sec_general", "\uE713", typeof(Settings.GeneralPage)),
        new("context", "sec_context", "\uE7B3", typeof(Settings.ContextPage)),
        new("personalization", "sec_personalization", "\uE771", typeof(Settings.PersonalizationPage)),
        new("emoji", "Emoji_title", "\uE76E", typeof(Settings.EmojiPage)),
        new("apps", "sec_apps", "\uE71D", typeof(Settings.AppsPage)),
        new("shortcuts", "sec_shortcuts", "", typeof(Settings.ShortcutsPage)),
        new("labs", "sec_labs", "", typeof(Settings.LabsPage)),
        new("statistics", "sec_statistics", "", typeof(Settings.StatisticsPage)),
        new("rewrite", "sec_rewrite", "", typeof(Settings.RewritePage)),
        new("diagnostics", "sec_diagnostics", "", typeof(Settings.DiagnosticsPage)),
    ];

    /// <summary>The wizard page, opened full-window for a wizard step with the <see cref="UiStep"/> as its
    /// navigation parameter.</summary>
    public static readonly Type? Wizard = typeof(global::WritePilot.UI.Wizard.WizardPage);
}
