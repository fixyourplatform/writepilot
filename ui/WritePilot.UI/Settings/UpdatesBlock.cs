using System.Text.Json;
using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// Updates.tsx, shown only in General (with «Install updates automatically»; Diagnostics no longer repeats it):
/// one card with the version, the state (the available version is in it) and one button — «Check now», or «Update
/// now» once the new version is downloaded and checked — the same for the portable and the installed
/// version, which both update themselves. A failed update (its reason is in the state line) gets an InfoBar
/// with the download page as the fallback. <c>get_update</c> once, then the event <c>update</c>.
/// </summary>
internal sealed class UpdatesBlock
{
    private static string S(string key) => SettingsHost.S(key);

    private static Style StyleOf(string key) => (Style)Application.Current.Resources[key];

    private readonly SettingsCard? _auto;
    private JsonNode? _update;
    private bool _pending;
    private readonly InfoBar _error = new() { Severity = InfoBarSeverity.Error, IsClosable = false };
    private readonly InfoBar _failed = new() { Severity = InfoBarSeverity.Warning, IsClosable = false, Message = S("upd_failed") };
    private readonly SettingsExpander _card;
    private readonly TextBlock _status = new() { TextWrapping = TextWrapping.Wrap };
    private readonly Button _check = new() { Content = S("upd_check") };
    private readonly Button _apply = new() { Content = S("upd_apply") };

    /// <summary>«Version &amp; updates»: one card — the sync glyph, the version as
    /// its header, the state as its description, the accent «Check now» (or «Update now») on the right; automatic
    /// updates inside the card's expansion.</summary>
    public UpdatesBlock(Panel group, SettingsCard? auto = null)
    {
        _auto = auto;
        if (auto is not null)
            auto.HeaderIcon = null; // «Update automatically» without an icon, inside the closed expansion
        AutomationProperties.SetLiveSetting(_status, AutomationLiveSetting.Polite);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
        foreach (var b in new[] { _check, _apply })
        {
            b.Style = StyleOf("AccentButtonStyle");
            buttons.Children.Add(b);
        }
        _check.Click += (_, _) => _ = Run("check_update_now");
        _apply.Click += (_, _) => _ = Run("apply_update_now");
        // the fallback only, not a way to update
        var page = new HyperlinkButton { Content = S("upd_installer") };
        page.Click += (_, _) => _ = Run("open_download_page");
        _failed.ActionButton = page;
        _card = new SettingsExpander
        {
            HeaderIcon = new FontIcon { Glyph = CardGlyphs.ByKey["upd_current_version"] },
            Description = _status,
            Content = buttons,
            // closed by default; it opens only by a click, so the
            // first frame keeps its size
            IsExpanded = false,
        };
        // a fixed name (the header is the version, which changes): the toolkit hands it to the inner Expander, which the
        // reader and the test step «expand» reach by it
        AutomationProperties.SetName(_card, S("gen_updates"));
        if (auto is not null)
            _card.Items.Add(auto);
        group.Children.Add(_card);
        group.Children.Add(_failed);
        group.Children.Add(_error);
        Show();
        _ = Load();
    }

    public void Attach() => SettingsHost.UpdateChanged += OnUpdate;

    public void Detach() => SettingsHost.UpdateChanged -= OnUpdate;

    private static void Problem(InfoBar bar, string? text)
    {
        bar.Message = text ?? "";
        bar.IsOpen = text is not null;
    }

    private async Task Load()
    {
        try
        {
            if (App.Pipe is { } pipe)
            {
                var v = await pipe.CallAsync("get_update");
                SettingsHost.Remember("get_update", v);
                _update ??= JsonNode.Parse(v.GetRawText()); // an event that came first is newer
            }
        }
        catch (Exception e) when (e is CommandException or ServerGoneException)
        {
            Problem(_error, e.Message);
        }
        Show();
    }

    private void OnUpdate(JsonElement payload)
    {
        _update = JsonNode.Parse(payload.GetRawText());
        Problem(_error, null);
        Show();
    }

    private async Task Run(string cmd)
    {
        _pending = true;
        Problem(_error, null);
        Show();
        try
        {
            if (App.Pipe is { } pipe)
                await pipe.CallAsync(cmd);
        }
        catch (Exception e) when (e is CommandException or ServerGoneException)
        {
            Problem(_error, e.Message);
        }
        finally
        {
            _pending = false;
            Show();
        }
    }

    private void Show()
    {
        var mode = J.Str(_update?["mode"]);
        if (_auto is not null)
            _auto.Visibility = mode is "portable" or "installed" ? Visibility.Visible : Visibility.Collapsed;
        _card.Header = _update is null ? "…" : J.Str(_update["version"]) ?? S("upd_development");
        _status.Text = _update is null ? "" : mode == "off" ? S("upd_development_detail") : UpdateText.Status(_update["status"], S, SettingsHost.Ru);
        var button = UpdateText.Button(_update);
        _check.Visibility = button == "check" ? Visibility.Visible : Visibility.Collapsed;
        _check.IsEnabled = !_pending && !UpdateText.Busy(_update);
        _apply.Visibility = button == "apply" ? Visibility.Visible : Visibility.Collapsed;
        _apply.IsEnabled = !_pending;
        _failed.IsOpen = UpdateText.Failed(_update);
    }
}
