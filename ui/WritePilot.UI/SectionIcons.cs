using System.Text.RegularExpressions;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.UI.ViewManagement;

namespace WritePilot.UI;

/// <summary>
/// The colour icon of a section (Assets/Sections): only the
/// navigation item, the section header and the rows of Home get it, the cards keep their monochrome glyphs. In a contrast
/// theme the monochrome pair (<c>&lt;key&gt;-mono[-size].svg</c>, one path) is drawn as a <see cref="PathIcon"/>, which takes
/// the foreground colour of the theme; a colour <see cref="SvgImageSource"/> would keep its own colours there.
/// </summary>
internal static partial class SectionIcons
{
    public static bool HighContrast => new AccessibilitySettings().HighContrast;

    /// <summary>The icon of <paramref name="key"/> at <paramref name="size"/> epx (20 — the navigation; 16, 24, 32, 48).</summary>
    public static IconElement Make(string key, int size = 20)
    {
        var file = size == 20 ? key : $"{key}-{size}";
        if (HighContrast && Mono(key, size) is { } mono)
            return mono;
        // shortcut: ms-appx resolves to the exe folder in this unpackaged app, as the title bar's icon.ico does
        var source = new SvgImageSource(new Uri($"ms-appx:///Assets/Sections/{file}.svg"));
        var icon = new ImageIcon { Source = source, Width = size, Height = size };
        Sharp(icon, source, size);
        return icon;
    }

    /// <summary>RasterizePixelWidth/Height count physical pixels, so a 20-epx icon drawn from a 20-px bitmap was
    /// stretched 2.25 times at 225 % and looked blurred; the bitmap follows the scale of the window the icon is in.</summary>
    private static void Sharp(FrameworkElement icon, SvgImageSource source, int size)
    {
        void Fit()
        {
            if (icon.XamlRoot is not { } root)
                return;
            var px = (int)Math.Ceiling(size * root.RasterizationScale);
            if (source.RasterizePixelWidth != px)
                source.RasterizePixelWidth = source.RasterizePixelHeight = px;
        }
        var watching = false;
        icon.Loaded += (_, _) =>
        {
            Fit();
            if (!watching && icon.XamlRoot is { } root)
            {
                watching = true;
                root.Changed += (_, _) => Fit();
            }
        };
    }

    private static readonly Dictionary<string, string?> _paths = [];

    private static PathIcon? Mono(string key, int size)
    {
        var file = size == 20 ? $"{key}-mono" : $"{key}-mono-{size}";
        if (!_paths.TryGetValue(file, out var data))
        {
            data = null;
            try
            {
                var svg = File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "Assets", "Sections", file + ".svg"));
                if (PathData().Match(svg) is { Success: true } m)
                    data = (svg.Contains("evenodd", StringComparison.Ordinal) ? "F0 " : "F1 ") + m.Groups[1].Value;
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                App.Log.Write("section_icon_missing", App.Fields(("file", file)));
            }
            _paths[file] = data;
        }
        if (data is null)
            return null;
        var icon = (PathIcon)Microsoft.UI.Xaml.Markup.XamlReader.Load(
            $"<PathIcon xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' Data='{data}'/>");
        icon.Width = icon.Height = size;
        icon.HorizontalAlignment = HorizontalAlignment.Center;
        icon.VerticalAlignment = VerticalAlignment.Center;
        return icon;
    }

    [GeneratedRegex("\\sd=\"([^\"]+)\"")]
    private static partial Regex PathData();
}
