using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>Personalization (Personalization.tsx): recording, recording without an accepted suggestion, the
/// strength of personalized word choice (four stops), the custom instructions with «Reset to Default», and the saved
/// texts: the total on an expander whose rows per app or site (with deletion) are built when it is first opened, «Delete All…» with its confirmation; a store that cannot be used
/// says so and is made anew by «Delete All…».</summary>
internal sealed class PersonalizationPage : SettingsPage
{
    private JsonNode? _data;
    private bool _confirm;
    private StackPanel _dataGroup = null!;
    private readonly List<FrameworkElement> _dataRows = [];
    private Button _deleteAll = null!;
    private SettingsExpander _saved = null!;
    private readonly TextBlock _count = new() { VerticalAlignment = VerticalAlignment.Center };

    protected override string TitleKey => "sec_personalization";

    protected override void Build()
    {
        var g = Group();
        // «Record all» works only while «Record» is on: inside it
        Expander(g, S("pers_record"), S("pers_record_detail"),
            Toggle(() => J.Bool(Session.Suggest["record"]), on => Session.SaveSuggest(s => s["record"] = on)), null,
            Card(null, S("pers_record_all"), S("pers_record_all_detail"),
                Toggle(() => J.Bool(Session.Suggest["record_unaccepted"]), on => Session.SaveSuggest(s => s["record_unaccepted"] = on),
                    () => J.Bool(Session.Suggest["record"]))));
        Card(g, S("pers_strength"), S("pers_strength_detail"), Combo(
            [("off", S("str_off")), ("low", S("str_low")), ("medium", S("str_medium")), ("strong", S("str_strong"))],
            () => J.Str(Session.Suggest["personalize"]) ?? "medium", v => Session.SaveSuggest(s => s["personalize"] = v)));
        Note(g, S("pers_never"));

        var reset = Button(S("pers_reset"), () => Session.Command("reset_instructions"));
        var ins = Group(S("pers_instructions"), aside: reset);
        var box = AutoSaveBox(() => J.Str(Session.Suggest["instructions"]) ?? "", text => Session.SaveSuggest(s => s["instructions"] = text), 5);
        box.HorizontalAlignment = HorizontalAlignment.Stretch;
        var about = Card(ins, S("pers_instructions_about"), S("pers_instructions_detail"), box, S("pers_instructions"));
        // under the name and as wide as the card, as a multi-line field needs (the card's default puts it on the right)
        about.ContentAlignment = ContentAlignment.Vertical;
        about.HorizontalContentAlignment = HorizontalAlignment.Stretch;

        _deleteAll = Button(S("pers_delete_all"), () =>
        {
            _confirm = true;
            ShowData();
        });
        _dataGroup = Group(S("pers_data"), aside: _deleteAll);
        // Rows per app or site only once the expander is opened: hundreds of cards built with the section held it back.
        _saved = new SettingsExpander { Header = S("pers_saved"), HeaderIcon = IconFor(S("pers_saved")), Content = _count };
        AutomationProperties.SetName(_saved, S("pers_saved"));
        _saved.RegisterPropertyChangedCallback(SettingsExpander.IsExpandedProperty, (_, _) => ShowScopes());
        _dataGroup.Children.Add(_saved);
        Note(Group(), S("pers_data_note"));
        _data = SettingsHost.LastNode("get_saved_data");
        ShowData();
        _ = Load();
    }

    private async Task Load()
    {
        if (await SettingsHost.AskCached(Session, "get_saved_data") is { } d)
            _data = JsonNode.Parse(d.GetRawText());
        ShowData();
    }

    private async Task Remove(string? scope)
    {
        _confirm = false;
        if (await Session.Ask("delete_saved", Core.CommandArgs.DeleteSaved(scope)) is { } d)
        {
            _data = JsonNode.Parse(d.GetRawText());
            SettingsHost.Remember("get_saved_data", d);
        }
        ShowData();
    }

    /// <summary>The rows of «Existing data» from the latest answer of the store.</summary>
    private void ShowData()
    {
        foreach (var row in _dataRows)
            _dataGroup.Children.Remove(row);
        _dataRows.Clear();
        var store = _data?["store"] as JsonObject;
        var broken = store is not null && J.Str(store["state"]) != "ready";
        var total = J.Num(_data?["total"]) ?? 0;
        _deleteAll.Visibility = _confirm ? Visibility.Collapsed : Visibility.Visible;
        _deleteAll.IsEnabled = _data is not null && (total > 0 || broken);
        _count.Text = _data is null ? "" : Format.Count(total, Ru);
        if (broken)
        {
            var reason = J.Str(store!["reason"]);
            _dataRows.Add(Card(_dataGroup, S(J.Str(store["state"]) == "unavailable" ? "pers_store_unavailable" : "pers_store_failed"),
                S("pers_store_fix") + (reason is null ? "" : $" {S("dg_reason")}: {reason}.")));
        }
        if (_confirm)
        {
            var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8 };
            var cancel = Button(S("sc_cancel"), () =>
            {
                _confirm = false;
                ShowData();
                _deleteAll.Focus(FocusState.Programmatic);
            });
            buttons.Children.Add(cancel);
            buttons.Children.Add(Button(S("pers_delete_all_now"), () => _ = Remove(null), accent: true));
            var confirm = Card(_dataGroup, S("pers_confirm"), S("pers_confirm_detail"), buttons);
            AutomationProperties.SetName(buttons, S("pers_confirm"));
            _dataRows.Add(confirm);
            cancel.Loaded += (_, _) => cancel.Focus(FocusState.Programmatic);
        }
        ShowScopes();
    }

    /// <summary>The rows per app or site inside «Saved texts», only while it is open; closed, it holds none and the
    /// next opening builds them from the latest answer.</summary>
    private void ShowScopes()
    {
        _saved.Items.Clear();
        if (!_saved.IsExpanded)
            return;
        foreach (var pair in (_data?["by_scope"] as JsonArray)?.OfType<JsonArray>() ?? [])
        {
            var scope = J.Str(pair[0]) ?? "";
            var line = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 16 };
            line.Children.Add(new TextBlock { Text = Format.Count(J.Num(pair[1]) ?? 0, Ru), VerticalAlignment = VerticalAlignment.Center });
            var delete = new HyperlinkButton { Content = S("pers_delete") };
            AutomationProperties.SetName(delete, $"{S("pers_delete")} {scope}");
            delete.Click += (_, _) => _ = Remove(scope);
            line.Children.Add(delete);
            _saved.Items.Add(new SettingsCard { Header = scope, Content = line });
        }
    }
}
