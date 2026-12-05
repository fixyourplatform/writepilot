using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using WritePilot.UI.Core;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// Rewrite (Rewrite.tsx): the local model (the default) or a cloud one — provider, model, the
/// file with the key and, if wanted, an own address; «Use» (<c>choose_cloud_rewrite</c>) is the permission. Back to the
/// local model — <c>choose_local_rewrite</c>. The key file is picked with the window's own dialog and only its path
/// goes to the main process: the window never reads the key and shows only the tail the main process answers.
/// «Use your writing profile in Rewrite» — <c>settings.suggest.rewrite_profile</c>.
/// </summary>
internal sealed class RewritePage : SettingsPage
{
    private string _where = "local";
    private bool? _cloudSeen;
    private string _provider = "openai";
    private readonly TextBox _model = new();
    private readonly TextBox _keyFile = new() { HorizontalAlignment = HorizontalAlignment.Stretch };
    private readonly TextBox _address = new();
    private readonly Button _use = new() { Content = S("rw_use") };
    private readonly InfoBar _keyProblem = new() { Severity = InfoBarSeverity.Error, IsClosable = false };
    private SettingsCard _keyCard = null!;
    private StackPanel _cloud = null!;
    private InfoBar _changeNote = null!;

    protected override string TitleKey => "sec_rewrite";

    private JsonNode? R => Session.View["rewrite"];

    protected override void Build()
    {
        var r = R;
        _provider = J.Str(r?["provider"]) ?? "openai";
        _model.Text = J.Str(r?["model"]) ?? "";
        _keyFile.Text = J.Str(r?["key_file"]) ?? "";
        _address.Text = J.Bool(r?["custom_address"]) ? J.Str(r?["address"]) ?? "" : "";

        var lead = Caption("");
        Header(lead);
        var g = Group();
        Bind(() =>
        {
            var key = Shortcuts.ChordOf(Session.Suggest, "rewrite");
            lead.Text = key is null ? S("rw_lead_unassigned") : S("rw_lead").Replace("{key}", string.Join("+", Keys.Caps(key, S("keyAboveTab"))));
        });
        Bind(() =>
        {
            // as the former web useEffect on cloud_chosen: a new saved choice resets the shown one (before the combo shows it)
            var cloud = J.Bool(R?["cloud_chosen"]);
            if (_cloudSeen != cloud)
            {
                _cloudSeen = cloud;
                _where = cloud ? "cloud" : "local";
            }
        });
        var where = Combo([("local", S("rw_local")), ("cloud", S("rw_cloud"))], () => _where, ChooseWhere);
        // the choice stays on the right of the name; SettingsCard itself puts it under the name only in a narrow window
        var model = Card(g, S("rw_model"), null, where);
        Bind(() =>
        {
            var cloud = J.Bool(R?["cloud_chosen"]);
            var name = CloudRewrite.Providers.FirstOrDefault(p => p.Value == J.Str(R?["provider"])).Label ?? "";
            model.Description = cloud ? $"{S("rw_now_cloud")} {J.Str(R?["model"])}, {name}" : S("rw_now_local");
        });
        Card(g, S("rw_profile"), S("rw_profile_detail"),
            Toggle(() => J.Bool(Session.Suggest["rewrite_profile"]), on => Session.SaveSuggest(s => s["rewrite_profile"] = on)));

        _cloud = Group();
        var cloud = new SettingsExpander { Header = S("rw_cloud_title"), HeaderIcon = Icon(CardGlyphs.ByKey["rw_provider"]), IsExpanded = true };
        AutomationProperties.SetName(cloud, S("rw_cloud_title"));
        _cloud.Children.Add(cloud);
        SettingsCard Item(SettingsCard card)
        {
            card.HeaderIcon = null; // the items of an expander carry no icons
            cloud.Items.Add(card);
            return card;
        }
        var provider = new ComboBox { MinWidth = 160 };
        Fill(provider, CloudRewrite.Providers);
        provider.SelectedItem = provider.Items.OfType<ComboBoxItem>().FirstOrDefault(i => (string)i.Tag == _provider);
        provider.SelectionChanged += (_, _) =>
        {
            if (provider.SelectedItem is ComboBoxItem { Tag: string v })
            {
                _provider = v;
                ShowCloud();
            }
        };
        Item(Card(null, S("rw_provider"), null, provider));
        _model.MinWidth = 240;
        Item(Card(null, S("rw_model_id"), S("rw_model_id_detail"), _model));

        var pick = new Button { Content = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, Children = { new FontIcon { Glyph = "", FontSize = 16 }, new TextBlock { Text = S("rw_key_pick") } } } };
        AutomationProperties.SetName(pick, S("rw_key_pick"));
        pick.Click += async (_, _) =>
        {
            if (await SettingsHost.PickFileAsync("*") is { } path)
                _keyFile.Text = path;
        };
        _keyFile.PlaceholderText = S("rw_key_placeholder");
        var keyRow = new Grid { ColumnSpacing = 8, ColumnDefinitions = { new ColumnDefinition(), new ColumnDefinition { Width = GridLength.Auto } } };
        keyRow.Children.Add(_keyFile);
        Grid.SetColumn(pick, 1);
        keyRow.Children.Add(pick);
        AutomationProperties.SetName(_keyFile, S("rw_key"));
        _keyCard = Item(new SettingsCard { Header = S("rw_key"), Content = keyRow, ContentAlignment = ContentAlignment.Vertical, HorizontalContentAlignment = HorizontalAlignment.Stretch });

        _address.PlaceholderText = CloudRewrite.DefaultAddress(R, _provider);
        _address.MinWidth = 240;
        Item(Card(null, S("rw_address"), S("rw_address_detail"), _address));
        _use.Style = StyleOf("AccentButtonStyle");
        _use.Click += (_, _) => Session.Command("choose_cloud_rewrite", Core.CommandArgs.ChooseCloudRewrite(_provider, _address.Text, _model.Text, _keyFile.Text));
        Item(Card(null, S("rw_sends"), S("rw_sends_detail"), _use));
        _keyProblem.Margin = new Thickness(0, 4, 0, 0);
        _cloud.Children.Add(_keyProblem);
        _changeNote = Note(_cloud, S("rw_change_note"));
        _changeNote.Margin = new Thickness(0, 4, 0, 0);

        var notes = Group();
        Note(notes, S("rw_local_note"));

        foreach (var box in new[] { _model, _keyFile, _address })
            box.TextChanged += (_, _) => ShowCloud();
        Bind(ShowCloud);
    }

    private void ChooseWhere(string where)
    {
        _where = where;
        if (where == "local" && J.Bool(R?["cloud_chosen"]))
            _ = Session.Command("choose_local_rewrite");
        ShowCloud();
    }

    /// <summary>The cloud part: shown while «Cloud» is chosen; «Use» on when the fields say something new and complete.</summary>
    private void ShowCloud()
    {
        var r = R;
        _cloud.Visibility = _where == "cloud" ? Visibility.Visible : Visibility.Collapsed;
        _use.IsEnabled = CloudRewrite.CanUse(r, _provider, _model.Text, _keyFile.Text, _address.Text);
        _address.PlaceholderText = CloudRewrite.DefaultAddress(r, _provider);
        var (text, problem) = CloudRewrite.KeyLine(r, _keyFile.Text, S);
        _keyCard.Description = problem ? S("rw_key_detail") : text;
        _keyProblem.Message = problem ? text : "";
        _keyProblem.IsOpen = problem;
        AutomationProperties.SetHelpText(_keyFile, text);
    }
}
