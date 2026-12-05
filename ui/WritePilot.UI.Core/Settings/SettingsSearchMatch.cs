namespace WritePilot.UI.Core.Settings;

/// <summary>
/// The matching of «Find a setting»: every word typed must be in the name or the description, case and
/// accents aside; names that hold all the words come first, those that start with the query first of all, then the
/// matches by description; otherwise the order of the sections stays.
/// </summary>
public static class SettingsSearchMatch
{
    public static List<T> Rank<T>(IEnumerable<T> items, string query, Func<T, string> name, Func<T, string?> description)
    {
        var words = query.Split((char[]?)null, StringSplitOptions.RemoveEmptyEntries);
        if (words.Length == 0)
            return [];
        var compare = System.Globalization.CultureInfo.CurrentCulture.CompareInfo;
        const System.Globalization.CompareOptions loose = System.Globalization.CompareOptions.IgnoreCase | System.Globalization.CompareOptions.IgnoreNonSpace;
        bool Has(string? text, string w) => text is not null && compare.IndexOf(text, w, loose) >= 0;
        return items
            .Select((item, order) => (item, order, n: name(item), d: description(item)))
            .Where(x => words.All(w => Has(x.n, w) || Has(x.d, w)))
            .OrderBy(x => compare.IsPrefix(x.n, query.Trim(), loose) ? 0 : words.All(w => Has(x.n, w)) ? 1 : 2)
            .ThenBy(x => x.order)
            .Select(x => x.item)
            .ToList();
    }
}
