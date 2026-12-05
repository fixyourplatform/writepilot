using Microsoft.UI.Xaml.Markup;
using Microsoft.Windows.ApplicationModel.Resources;

namespace WritePilot.UI;

/// <summary>
/// Window strings from Strings/&lt;lang&gt;/Resources.resw (compiled into the app's .pri, read by MRT Core without
/// MSIX). The language is the main process's (<c>get_language</c>), not Windows': an explicit
/// <see cref="ResourceContext"/> with the <c>Language</c> qualifier. Keys are flat; a missing
/// key shows as the key itself.
/// </summary>
internal static class Strings
{
    private static readonly ResourceManager Manager = new();
    private static readonly ResourceMap Map = Manager.MainResourceMap.GetSubtree("Resources");
    private static ResourceContext _context = Manager.CreateResourceContext();

    /// <summary>The language in use: <c>en-US</c>, <c>ru-RU</c> or <c>zh-Hans</c>.</summary>
    public static string Language { get; private set; } = "en-US";

    /// <summary><paramref name="language"/>: <c>en-US</c>, <c>ru-RU</c> or <c>zh-Hans</c>.</summary>
    public static void Use(string language)
    {
        var context = Manager.CreateResourceContext();
        context.QualifierValues["Language"] = language;
        _context = context;
        Language = language;
        WritePilot.UI.Core.Settings.UiLanguage.Current = language;
    }

    public static string Get(string key) => Map.TryGetValue(key, _context)?.ValueAsString ?? key;
}

/// <summary>A string in XAML: <c>Text="{local:Str Key=sec_general}"</c>.</summary>
[MarkupExtensionReturnType(ReturnType = typeof(string))]
public sealed partial class Str : MarkupExtension
{
    public string Key { get; set; } = "";

    protected override object ProvideValue() => Strings.Get(Key);
}
