using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>Context (Context.tsx): the screen context (its handling of snapshots in an expander), «Improve suggestion positioning» (follows the screen
/// context until set) and «Use clipboard for context».</summary>
internal sealed class ContextPage : SettingsPage
{
    protected override string TitleKey => "sec_context";

    protected override void Build()
    {
        var g = Group();
        // The first line describes the card; how the snapshots are handled goes into the expander under it: the
        // details of a setting stay in its SettingsExpander.
        var screen = Toggle(() => J.Bool(Session.Settings["screen_context"]), on => Session.Save("screen_context", on));
        AutomationProperties.SetName(screen, S("ctx_screen"));
        AutomationProperties.SetHelpText(screen, S("ctx_screen_detail"));
        var how = new SettingsExpander { Header = S("ctx_screen"), Description = S("ctx_screen_detail"), HeaderIcon = IconFor(S("ctx_screen")), Content = screen };
        how.Items.Add(new SettingsCard
        {
            ContentAlignment = ContentAlignment.Left,
            Content = new TextBlock { Text = string.Join("\n", S("screen_local"), S("screen_kept"), S("screen_passwords")), TextWrapping = TextWrapping.Wrap },
        });
        g.Children.Add(how);
        Card(g, S("Context_improvePositioning"), S("Context_improvePositioningDetail"),
            Toggle(() => J.NBool(Session.Settings["improve_positioning"]) ?? J.Bool(Session.Settings["screen_context"]),
                on => Session.Save("improve_positioning", on)));
        Card(g, S("ctx_clipboard"), S("ctx_clipboard_detail"),
            Toggle(() => J.Bool(Session.Settings["clipboard_context"]), on => Session.Save("clipboard_context", on)));
    }
}
