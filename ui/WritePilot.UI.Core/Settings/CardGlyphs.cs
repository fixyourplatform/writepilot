namespace WritePilot.UI.Core.Settings;

/// <summary>
/// The icons of the settings cards: a Segoe Fluent Icons glyph in the card's <c>HeaderIcon</c>, one per setting, keyed by
/// the resource key of the card's name. Settings that Windows Settings also has take the usual glyphs (language
/// <c>F2B7</c>, run at startup <c>F71C</c>, tray icon <c>E75B</c>, updates <c>E895</c>, diagnostic data <c>E9D9</c>,
/// shortcut <c>EDA7</c>); the rest are picked by meaning from the Segoe Fluent Icons table on Microsoft Learn.
/// Status rows (facts, pending actions, per-app entries) have no icon.
/// </summary>
public static class CardGlyphs
{
    public const string Completed = "\uE73E"; // CheckMark
    public const string Rewritten = "\uE70F"; // Edit
    public const string Shortcut = "\uEDA7"; // KeyboardShortcut
    public const string Log = "\uE9F9"; // ReportDocument

    public static readonly IReadOnlyDictionary<string, string> ByKey = new Dictionary<string, string>
    {
        // General
        ["gen_language"] = "\uF2B7", // LocaleLanguage
        ["System_launch"] = "\uF71C", // StartPresenting
        ["System_tray"] = "\uE75B", // SIPRedock
        ["System_folder"] = "\uE8B7", // Folder
        ["System_typing"] = "\uE765", // KeyboardClassic
        ["General_enabledByDefault"] = "\uE7E8", // PowerButton
        ["gen_length"] = "\uED5E", // Ruler
        ["gen_inside"] = "\uE8AC", // Rename
        ["gen_icon"] = "\uE890", // View
        ["gen_capture"] = "\uE9A9", // PasswordKeyHide
        ["gen_wizard"] = "\uE7BE", // Education
        ["ac_fixes"] = "\uE8FB", // Accept
        ["ac_hold"] = "\uE7BA", // Warning
        ["ac_period"] = "\uE843", // PeriodKey
        ["bat_lighter"] = "\uE8BE", // Leaf
        ["bat_shorter"] = "\uEBA5", // Battery5 (not the Ruler of «gen_length» on the same page)
        ["bat_on_demand"] = Shortcut,
        ["upd_current_version"] = "\uE895", // Sync
        ["upd_available_version"] = "\uE896", // Download
        // Context
        ["ctx_screen"] = "\uE7F4", // TVMonitor
        ["ctx_clipboard"] = "\uE77F", // Paste
        ["Context_improvePositioning"] = "\uE81D", // Location
        // Personalization
        ["pers_record"] = "\uE81C", // History
        ["pers_record_all"] = "\uE7C3", // Page
        ["pers_strength"] = "\uE771", // Personalize
        ["pers_saved"] = "\uE8A5", // Document
        ["pers_confirm"] = "\uE74D", // Delete
        ["pers_instructions_about"] = "\uE77B", // Contact
        // Emoji
        ["Emoji_gender"] = "\uE716", // People
        ["Emoji_skinTone"] = "\uE790", // Color
        ["Emoji_includeNeutral"] = "\uE76E", // Emoji2
        // Apps
        ["Apps_enableDefault"] = "\uE7E8", // PowerButton
        ["apps_add_label"] = "\uE71D", // AllApps
        ["rule_saved"] = "\uE8A5", // Document
        // Shortcuts
        ["tab_enabled"] = "\uE7FD", // HorizontalTabKey
        ["sc_space"] = "\uE75D", // UnderscoreSpace
        ["act_dismiss"] = "\uE711", // Cancel
        // Labs
        ["labs_enabled"] = "\uE7E8", // PowerButton
        ["labs_show"] = "\uE890", // View
        ["labs_strip_place"] = "\uE7C2", // Move
        ["labs_delay"] = "\uE916", // Stopwatch
        ["labs_digits"] = "\uE8EF", // Calculator
        // Statistics
        ["st_period"] = "\uE787", // Calendar
        // Rewrite
        ["rw_model"] = "\uE9F5", // Processing
        ["rw_profile"] = "\uE77B", // Contact
        ["rw_provider"] = "\uE753", // Cloud
        ["rw_model_id"] = "\uE943", // Code
        ["rw_key"] = "\uE8D7", // Permissions
        ["rw_address"] = "\uE774", // Globe
        ["rw_sends"] = "\uE724", // Send
        // Diagnostics
        ["dg_send_diagnostics"] = "\uE9D9", // Diagnostic
        ["dg_log"] = Log,
    };

    /// <summary>The glyph of a card whose name is <paramref name="header"/> in the window's language
    /// (<paramref name="s"/> gives the text of a key); null for a card without an icon.</summary>
    public static string? ForHeader(string header, Func<string, string> s)
    {
        foreach (var (key, glyph) in ByKey)
        {
            if (s(key) == header)
                return glyph;
        }
        return null;
    }
}
