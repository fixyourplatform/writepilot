using System.Globalization;
using System.Runtime.InteropServices.WindowsRuntime;
using System.Text.Json;
using System.Text.Json.Nodes;
using CommunityToolkit.WinUI.Controls;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Settings;

/// <summary>
/// App Settings (Apps.tsx): completions by default; an entry added by its name or address
/// (<c>add_app_rule</c>) or by picking the program's file (<c>pick_app_rule { path }</c>); the search; each own
/// entry with its icon (<c>app_icon</c>), badge, removal or reset (<c>remove_app_rule</c>) and its settings: suggestions
/// and <c>Tab</c> (default/on/off), for code editors the editor and code areas, own instructions, the language, recording,
/// the saved texts with deletion (<c>delete_saved</c>), the font (<c>font_families</c>), «Improve compatibility»; the
/// built-in entries with «Customize». A click on the field icon (<see cref="SettingsHost.FocusApp"/>) brings that entry
/// into view, or fills the add field when it has none.
/// </summary>
internal sealed class AppsPage : SettingsPage
{
    /// <summary>Languages offered for an entry (languages.ts <c>LANGUAGE_TAGS</c>, the names <c>rules::language_name</c> knows).</summary>
    private static readonly string[] Languages = ["ru", "en", "de", "fr", "es", "it", "pt", "uk", "pl", "nl", "tr", "ja", "zh", "ko", "hy", "kk", "be"];

    private static readonly Dictionary<string, Task<ImageSource?>> Icons = [];

    private readonly TextBox _input = new() { PlaceholderText = S("apps_add_placeholder"), MinWidth = 240 };
    // the search box: an AutoSuggestBox with the find glyph, the label as its header
    private readonly AutoSuggestBox _search = new() { PlaceholderText = S("Apps_searchPlaceholder"), Header = S("Apps_search"), QueryIcon = new SymbolIcon(Symbol.Find), Margin = new Thickness(0, 0, 0, 8) };
    private readonly TextBlock _empty = new() { Text = S("apps_empty") };
    private readonly TextBlock _noMatches = new() { Text = S("Apps_noMatches") };
    private readonly StackPanel _rules = new() { Spacing = 8 };
    private StackPanel _builtins = null!;
    private readonly List<Action> _ruleBinds = [];
    private readonly Dictionary<string, FrameworkElement> _entries = [];
    private string _shape = "";
    private JsonNode? _saved;
    private List<string> _families = [];
    private string? _focus;

    protected override string TitleKey => "sec_apps";

    protected override void Build()
    {
        _focus = SettingsHost.FocusApp;
        SettingsHost.FocusApp = null;
        Header(Caption(S("apps_lead")));
        var g = Group();
        Card(g, S("Apps_enableDefault"), S("Apps_enableDefaultDetail"),
            Toggle(() => J.Bool(Session.Suggest["enabled_by_default"], true), on => Session.SaveSuggest(s => s["enabled_by_default"] = on)));

        var add = new Button { Content = S("apps_add"), IsEnabled = false };
        add.Click += (_, _) => Add();
        _input.TextChanged += (_, _) => add.IsEnabled = _input.Text.Trim().Length > 0;
        _input.KeyDown += (_, e) =>
        {
            if (e.Key == Windows.System.VirtualKey.Enter)
            {
                e.Handled = true;
                Add();
            }
        };
        AutomationProperties.SetName(_input, S("apps_add_label"));
        var pick = new HyperlinkButton { Content = S("apps_pick") };
        pick.Click += async (_, _) =>
        {
            if (await SettingsHost.PickFileAsync(".exe") is { } path)
                _ = Session.Command("pick_app_rule", Core.CommandArgs.PickAppRule(path));
        };
        var line = new Grid { ColumnSpacing = 8, ColumnDefinitions = { new ColumnDefinition(), new ColumnDefinition { Width = GridLength.Auto } } };
        line.Children.Add(_input);
        Grid.SetColumn(add, 1);
        line.Children.Add(add);
        var addBox = new StackPanel { Spacing = 4, HorizontalAlignment = HorizontalAlignment.Stretch };
        addBox.Children.Add(line);
        addBox.Children.Add(pick);
        var addCard = new SettingsCard { Header = S("apps_add_label"), HeaderIcon = Icon(CardGlyphs.ByKey["apps_add_label"]), Content = addBox, ContentAlignment = ContentAlignment.Vertical, HorizontalContentAlignment = HorizontalAlignment.Stretch };
        g.Children.Add(addCard);

        var list = Group();
        AutomationProperties.SetName(_search, S("Apps_search"));
        _search.TextChanged += (_, _) => RefreshNow();
        list.Children.Add(_search);
        list.Children.Add(Caption(S("Apps_inheritance")));
        list.Children.Add(_empty);
        list.Children.Add(_noMatches);
        list.Children.Add(_rules);
        _builtins = Group(S("Apps_builtins"));
        Bind(ShowRules);
        if (_focus is not null && !RuleInfos().Any(r => string.Equals(J.Str(r["name"]), _focus, StringComparison.OrdinalIgnoreCase)))
            _input.Text = _focus;
        _saved = SettingsHost.LastNode("get_saved_data");
        if (SettingsHost.Last("font_families") is { ValueKind: JsonValueKind.Array } cached)
            _families = Families(cached);
        _ = LoadSaved();
        _ = LoadFamilies();
    }

    private void Add()
    {
        var input = _input.Text;
        if (input.Trim().Length == 0)
            return;
        ClearError();
        _ = AddAsync();
        async Task AddAsync()
        {
            if (await Session.Command("add_app_rule", Core.CommandArgs.AddAppRule(input)))
                _input.Text = "";
        }
    }

    private async Task LoadSaved()
    {
        if (await SettingsHost.AskCached(Session, "get_saved_data") is { } d)
            _saved = JsonNode.Parse(d.GetRawText());
        RefreshNow();
    }

    private async Task LoadFamilies()
    {
        if (await SettingsHost.AskCached(Session, "font_families") is { ValueKind: JsonValueKind.Array } f)
            _families = Families(f);
        RefreshNow();
    }

    private static List<string> Families(JsonElement f) => f.EnumerateArray().Select(x => x.GetString() ?? "").Where(x => x.Length > 0).ToList();

    private IEnumerable<JsonObject> RuleInfos() => J.Objects(Session.View["rules"]);

    /// <summary>The metadata of a rule key (<c>info</c>): from <c>rules</c>, else made from the key.</summary>
    private JsonObject Info(JsonNode key) => RuleInfos().FirstOrDefault(r => J.SameKey(r["key"], key)) ?? new JsonObject
    {
        ["key"] = key.DeepClone(),
        ["name"] = J.IsSite(key) ? J.KeyName(key) : J.KeyName(key) + ".exe",
        ["site"] = J.IsSite(key),
        ["code_editor"] = false,
        ["scope"] = J.KeyName(key),
    };

    private bool Matches(JsonNode r) =>
        $"{J.Str(r["name"])} {J.Str(r["scope"])}".ToLower(CultureInfo.CurrentCulture).Contains(_search.Text.Trim().ToLower(CultureInfo.CurrentCulture), StringComparison.Ordinal);

    private double Texts(string scope) =>
        (_saved?["by_scope"] as JsonArray)?.OfType<JsonArray>().Where(p => J.Str(p[0]) == scope).Select(p => J.Num(p[1]) ?? 0).FirstOrDefault() ?? 0;

    /// <summary>The entries: rebuilt when which entries are shown changes (or the font list arrives), then every entry's
    /// controls show the saved values.</summary>
    private void ShowRules()
    {
        var rules = J.Objects(Session.Suggest["rules"]).ToList();
        var shown = rules.Where(e => Matches(Info(e["key"]!))).ToList();
        var builtins = RuleInfos().Where(r => J.Bool(r["builtin"]) && !rules.Any(e => J.SameKey(e["key"], r["key"])) && Matches(r)).ToList();
        _empty.Visibility = rules.Count == 0 ? Visibility.Visible : Visibility.Collapsed;
        _noMatches.Visibility = _search.Text.Length > 0 && !RuleInfos().Any(Matches) ? Visibility.Visible : Visibility.Collapsed;
        var shape = string.Join("|", shown.Select(e => Info(e["key"]!).ToJsonString())) + "#" + string.Join("|", builtins.Select(r => r.ToJsonString())) + "#" + _families.Count;
        if (shape != _shape)
        {
            _shape = shape;
            _ruleBinds.Clear();
            _entries.Clear();
            _rules.Children.Clear();
            BindScope = _ruleBinds;
            try
            {
                foreach (var e in shown)
                    _rules.Children.Add(Entry(e["key"]!));
                while (_builtins.Children.Count > 1)
                    _builtins.Children.RemoveAt(1);
                foreach (var r in builtins)
                    _builtins.Children.Add(Builtin(r));
            }
            finally
            {
                BindScope = null;
            }
            BringFocusedIntoView();
        }
        foreach (var apply in _ruleBinds)
            apply();
    }

    private void BringFocusedIntoView()
    {
        if (_focus is null)
            return;
        var name = _focus.ToLowerInvariant();
        if (_entries.TryGetValue(name, out var entry))
        {
            _focus = null;
            entry.Loaded += (_, _) => entry.StartBringIntoView(new BringIntoViewOptions { VerticalAlignmentRatio = 0, AnimationDesired = false });
        }
    }

    private JsonObject? Rule(JsonNode key) =>
        J.Objects(Session.Suggest["rules"]).FirstOrDefault(e => J.SameKey(e["key"], key))?["rule"] as JsonObject;

    private void Change(JsonNode key, Action<JsonObject> edit)
    {
        var k = key.DeepClone();
        _ = Session.SaveSuggest(s =>
        {
            if (J.Objects(s["rules"]).FirstOrDefault(e => J.SameKey(e["key"], k))?["rule"] is JsonObject r)
                edit(r);
        });
    }

    private FrameworkElement Entry(JsonNode key)
    {
        var info = Info(key);
        var name = J.Str(info["name"]) ?? "";
        var scope = J.Str(info["scope"]) ?? "";
        var builtin = J.Bool(info["builtin"]);
        var locked = J.Bool(info["locked"]);
        var restriction = J.Str(info["restriction"]);
        var k = key.DeepClone();
        JsonObject R() => Rule(k) ?? new JsonObject();

        var remove = new HyperlinkButton { Content = S(builtin ? "Apps_reset" : "apps_remove") };
        AutomationProperties.SetName(remove, $"{S(builtin ? "Apps_reset" : "apps_remove")} {name}");
        if (builtin)
            ToolTipService.SetToolTip(remove, S("Apps_resetDetail"));
        remove.Click += (_, _) => _ = Session.Command("remove_app_rule", Core.CommandArgs.RemoveAppRule(k.DeepClone()));
        var badge = builtin ? $"{S("Apps_builtinBadge")}, {S("Apps_customBadge")}" : S("Apps_customBadge");
        var expander = new SettingsExpander
        {
            Header = name,
            Description = restriction is null ? badge : $"{badge}\n{S("Apps_" + restriction)}",
            HeaderIcon = Icon(key, J.Bool(info["site"])),
            Content = remove,
            IsExpanded = true,
        };
        AutomationProperties.SetName(expander, name);
        var items = expander.Items;
        string On(bool on) => S(on ? "on" : "off");
        var suggest = Combo([], () => RuleSwitch.Value(J.NBool(R()["completions"]), J.Bool(R()["excluded"])),
            v => Change(k, r => { r["excluded"] = false; r["completions"] = RuleSwitch.Selected(v); }), () => !locked);
        Bind(() => SwitchItems(suggest, J.Bool(Session.Suggest["enabled_by_default"], true), On, RuleSwitch.Value(J.NBool(R()["completions"]), J.Bool(R()["excluded"]))));
        items.Add(Item(S("rule_suggest"), S(J.Bool(info["site"]) ? "rule_suggest_site" : "rule_suggest_app"), suggest, name));
        var tab = Combo([], () => RuleSwitch.Value(J.NBool(R()["tab"]), J.Bool(R()["tab_disabled"])),
            v => Change(k, r => { r["tab_disabled"] = false; r["tab"] = RuleSwitch.Selected(v); }), () => !locked);
        Bind(() => SwitchItems(tab, J.Bool(Session.Suggest["tab_enabled"], true), On, RuleSwitch.Value(J.NBool(R()["tab"]), J.Bool(R()["tab_disabled"]))));
        items.Add(Item(S("rule_tab"), S("rule_tab_detail"), tab, name));
        if (J.Bool(info["code_editor"]))
        {
            items.Add(Item(S("rule_editor"), S("rule_editor_detail"),
                Toggle(() => J.Bool(R()["editor_enabled"]), on => Change(k, r => r["editor_enabled"] = on)), name));
            items.Add(Item(S("rule_code"), S("rule_code_detail"),
                Toggle(() => J.Bool(R()["complete_in_code_editors"]), on => Change(k, r => r["complete_in_code_editors"] = on), () => J.Bool(R()["editor_enabled"])), name));
        }
        var instructions = AutoSaveBox(() => J.Str(R()["instructions"]) ?? "", text => Change(k, r => r["instructions"] = text), 2);
        instructions.HorizontalAlignment = HorizontalAlignment.Stretch;
        var insCard = Item(S("rule_instructions"), S("rule_instructions_detail"), instructions, name);
        insCard.ContentAlignment = ContentAlignment.Vertical;
        insCard.HorizontalContentAlignment = HorizontalAlignment.Stretch;
        items.Add(insCard);
        var current = J.Str(R()["language"]);
        var languages = new List<(string, string)> { ("", S("rule_language_none")) };
        if (current is not null && !Languages.Contains(current))
            languages.Add((current, current));
        languages.AddRange(Languages.Select(tag => (tag, LanguageName(tag))));
        items.Add(Item(S("rule_language"), S("rule_language_detail"),
            Combo(languages, () => J.Str(R()["language"]) ?? "", v => Change(k, r => r["language"] = v.Length == 0 ? null : v)), name));
        items.Add(Item(S("rule_record"), S("rule_record_detail"),
            Toggle(() => !J.Bool(R()["recording_disabled"]), on => Change(k, r => r["recording_disabled"] = !on)), name));
        var count = new TextBlock { VerticalAlignment = VerticalAlignment.Center };
        var delete = new HyperlinkButton { Content = S("rule_saved_delete") };
        AutomationProperties.SetName(delete, $"{S("rule_saved_delete")} {name}");
        // (a destructive action is confirmed, naming what goes): the texts cannot come back, so the
        // link opens a confirmation with the app's name, as «Delete all» of Personalization asks first
        var confirmText = new TextBlock { TextWrapping = TextWrapping.Wrap, MaxWidth = 320, Margin = new Thickness(0, 0, 0, 12) };
        var confirm = new Button { Content = S("rule_saved_delete"), Style = StyleOf("AccentButtonStyle") };
        var flyout = new Flyout { Content = new StackPanel { Children = { confirmText, confirm } } };
        delete.Click += (_, _) =>
        {
            confirmText.Text = S("rule_saved_confirm").Replace("{0}", name);
            flyout.ShowAt(delete);
        };
        confirm.Click += async (_, _) =>
        {
            flyout.Hide();
            if (await Session.Ask("delete_saved", Core.CommandArgs.DeleteSaved(scope)) is { } d)
            {
                _saved = JsonNode.Parse(d.GetRawText());
                SettingsHost.Remember("get_saved_data", d);
            }
            RefreshNow();
        };
        Bind(() =>
        {
            var n = Texts(scope);
            count.Text = Format.Count(n, Ru);
            delete.IsEnabled = n > 0;
        });
        var saved = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 16 };
        saved.Children.Add(count);
        saved.Children.Add(delete);
        var savedCard = new SettingsCard { Header = S("rule_saved"), Content = saved };
        AutomationProperties.SetName(count, $"{S("rule_saved")} {name}");
        items.Add(savedCard);
        var font = J.Str(R()["font"]);
        var fonts = new List<(string, string)> { ("", S("rule_font_field")) };
        if (font is not null && !_families.Contains(font))
            fonts.Add((font, font));
        fonts.AddRange(_families.Select(f => (f, f)));
        items.Add(Item(S("rule_font"), S("rule_font_detail"),
            Combo(fonts, () => J.Str(R()["font"]) ?? "", v => Change(k, r => r["font"] = v.Length == 0 ? null : v)), name));
        items.Add(Item(S("rule_compat"), S("rule_compat_detail"),
            Toggle(() => J.Bool(R()["improve_compatibility"]), on => Change(k, r => r["improve_compatibility"] = on)), name));
        _entries[name.ToLowerInvariant()] = expander;
        return expander;
    }

    /// <summary>The three choices of a rule switch, «Default» naming what it follows now.</summary>
    /// The combo box is made empty and filled here, after its own binding ran: the saved value is selected again.
    private static void SwitchItems(ComboBox c, bool fallback, Func<bool, string> on, string value)
    {
        var label = $"{S("Apps_default")} ({on(fallback)})";
        if (c.Items.Count != 3 || (string)((ComboBoxItem)c.Items[0]).Content != label)
            Fill(c, [("default", label), ("on", S("on")), ("off", S("off"))]);
        c.SelectedItem = c.Items.OfType<ComboBoxItem>().FirstOrDefault(i => Equals(i.Tag, value));
    }

    /// <summary>A card of an entry; its control is named with the entry («Suggestions winword.exe»).</summary>
    private static SettingsCard Item(string header, string? description, FrameworkElement control, string entry)
    {
        var card = new SettingsCard { Header = header, Description = description, Content = control };
        AutomationProperties.SetName(control, $"{header} {entry}");
        if (description is not null)
            AutomationProperties.SetHelpText(control, description);
        return card;
    }

    private FrameworkElement Builtin(JsonObject r)
    {
        var name = J.Str(r["name"]) ?? "";
        var restriction = J.Str(r["restriction"]);
        FrameworkElement action;
        if (J.Bool(r["locked"]))
            action = new TextBlock { Text = S("Apps_protected"), VerticalAlignment = VerticalAlignment.Center };
        else
        {
            var customize = new HyperlinkButton { Content = S("Apps_customize") };
            AutomationProperties.SetName(customize, $"{S("Apps_customize")} {name}");
            customize.Click += (_, _) => _ = Session.Command("add_app_rule", Core.CommandArgs.AddAppRule(name));
            action = customize;
        }
        var card = new SettingsCard
        {
            Header = name,
            Description = restriction is null ? null : S("Apps_" + restriction),
            HeaderIcon = Icon(r["key"]!, J.Bool(r["site"])),
            Content = action,
        };
        _entries[name.ToLowerInvariant()] = card;
        return card;
    }

    /// <summary>The language's name in the window's language, with a capital (<c>Intl.DisplayNames</c> in the former web window).</summary>
    private static string LanguageName(string tag)
    {
        var ui = CultureInfo.CurrentUICulture;
        try
        {
            CultureInfo.CurrentUICulture = Format.Culture(Ru);
            var name = CultureInfo.GetCultureInfo(tag).DisplayName;
            return name.Length == 0 ? tag : char.ToUpper(name[0], Format.Culture(Ru)) + name[1..];
        }
        catch (CultureNotFoundException)
        {
            return tag;
        }
        finally
        {
            CultureInfo.CurrentUICulture = ui;
        }
    }

    /// <summary>The program's own icon from <c>app_icon</c> (pixels, no files or URLs); a globe for a site, a generic
    /// glyph while it loads or when the program has none.</summary>
    private static IconElement Icon(JsonNode key, bool site)
    {
        var glyph = new FontIcon { Glyph = site ? "" : "", FontSize = 20 };
        if (site)
            return glyph;
        var exe = J.KeyName(key);
        var holder = new ImageIcon { Width = 20, Height = 20 };
        AutomationProperties.SetName(holder, S("Apps_icon"));
        _ = Load();
        return glyph;

        async Task Load()
        {
            if (!Icons.TryGetValue(exe, out var pending))
            {
                if (Icons.Count >= 128)
                    Icons.Remove(Icons.Keys.First());
                Icons[exe] = pending = Fetch(exe);
            }
            if (await pending is { } source)
            {
                holder.Source = source;
                Swap(glyph, holder);
            }
        }
    }

    /// <summary>Puts the loaded icon where the glyph stands (the header icon of a card or an expander).</summary>
    private static void Swap(FontIcon glyph, ImageIcon icon)
    {
        DependencyObject? node = glyph;
        while (node is not null and not SettingsCard and not SettingsExpander)
            node = Microsoft.UI.Xaml.Media.VisualTreeHelper.GetParent(node);
        switch (node)
        {
            case SettingsCard c when ReferenceEquals(c.HeaderIcon, glyph):
                c.HeaderIcon = icon;
                break;
            case SettingsExpander x when ReferenceEquals(x.HeaderIcon, glyph):
                x.HeaderIcon = icon;
                break;
        }
    }

    private static async Task<ImageSource?> Fetch(string exe)
    {
        try
        {
            if (App.Pipe is not { } pipe || await pipe.CallAsync("app_icon", Core.CommandArgs.AppIcon(exe)) is not { ValueKind: JsonValueKind.Object } v)
                return null;
            var w = v.GetProperty("width").GetInt32();
            var h = v.GetProperty("height").GetInt32();
            var rgba = v.GetProperty("rgba").EnumerateArray().Select(b => (byte)b.GetInt32()).ToArray();
            if (w <= 0 || h <= 0 || w > 128 || h > 128 || rgba.Length != w * h * 4)
                return null;
            var bitmap = new WriteableBitmap(w, h);
            using var stream = bitmap.PixelBuffer.AsStream();
            stream.Write(IconPixels.ToBgraPremultiplied(rgba));
            bitmap.Invalidate();
            return bitmap;
        }
        catch (Exception e) when (e is Core.CommandException or Core.ServerGoneException or KeyNotFoundException or InvalidOperationException or FormatException)
        {
            return null;
        }
    }
}
