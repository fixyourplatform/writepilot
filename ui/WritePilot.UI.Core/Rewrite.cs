using System.Text.Json;

namespace WritePilot.UI.Core;

/// <summary>
/// A Rewrite action (<c>writepilot_core::rewrite::Action</c>, serde <c>tag = "kind", content = "value"</c>):
/// <c>{"kind":"improve"}</c>, <c>{"kind":"tone","value":"kind"}</c>, <c>{"kind":"custom","value":"…"}</c>.
/// </summary>
public sealed record RewriteAction(string Kind, string? Value = null)
{
    public static RewriteAction? Parse(JsonElement e)
    {
        if (e.ValueKind != JsonValueKind.Object || !e.TryGetProperty("kind", out var kind) || kind.ValueKind != JsonValueKind.String)
            return null;
        return new RewriteAction(kind.GetString()!, e.TryGetProperty("value", out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null);
    }

    /// <summary>The argument of <c>rewrite_action</c>.</summary>
    public Dictionary<string, object?> ToArg() => Value is null
        ? new() { ["kind"] = Kind }
        : new() { ["kind"] = Kind, ["value"] = Value };

    /// <summary><paramref name="b"/> without a value matches any value of its kind (the former web <c>same</c>).</summary>
    public static bool Same(RewriteAction? a, RewriteAction b) =>
        a is not null && a.Kind == b.Kind && (b.Value is null || a.Value == b.Value);
}

/// <summary>What the main process sends to the Rewrite window (<c>writepilot_core::rewrite_view::View</c>).</summary>
public sealed record RewriteView(
    bool Open, long Seq, long SessionId, long Revision, long AcknowledgedRevision, string Phase, string Text,
    RewriteAction? Action, string? Refusal, string? Failure, string Source, bool WordSelected, string SpellingLanguage)
{
    public bool Choosing => Phase == "choosing";
    public bool Writing => Phase == "writing";
    public bool Ready => Phase == "ready";
    public bool Refused => Phase == "refused";
    public bool Failed => Phase == "failed";

    /// <summary>The same operation as <paramref name="other"/> (the commands check it again on their side).</summary>
    public bool SameOperation(RewriteView? other) =>
        other is not null && other.Open && other.SessionId == SessionId && other.Revision == Revision;

    public static RewriteView Parse(JsonElement e) => new(
        Bool(e, "open"), Long(e, "seq"), Long(e, "session_id"), Long(e, "revision"), Long(e, "acknowledged_revision"),
        Str(e, "phase") ?? "choosing", Str(e, "text") ?? "",
        e.TryGetProperty("action", out var a) ? RewriteAction.Parse(a) : null,
        Str(e, "refusal"), Str(e, "failure"), Str(e, "source") ?? "", Bool(e, "word_selected"),
        Str(e, "spelling_language") ?? "und");

    private static bool Bool(JsonElement e, string k) => e.TryGetProperty(k, out var v) && v.ValueKind == JsonValueKind.True;
    private static long Long(JsonElement e, string k) => e.TryGetProperty(k, out var v) && v.TryGetInt64(out var n) ? n : 0;
    private static string? Str(JsonElement e, string k) =>
        e.TryGetProperty(k, out var v) && v.ValueKind == JsonValueKind.String ? v.GetString() : null;
}

/// <summary>
/// The payload of the event <c>rewrite_key</c>: <c>{"session_id":N,"key":{"key":"next"|"previous"|"escape"|"accept"}}</c>
/// or <c>{"key":"run","action":{…}}</c> (<c>writepilot_core::rewrite_view::WindowKey</c>).
/// </summary>
public sealed record RewriteKey(long SessionId, string Key, RewriteAction? Action)
{
    public static RewriteKey? Parse(JsonElement e)
    {
        if (e.ValueKind != JsonValueKind.Object || !e.TryGetProperty("session_id", out var s) || !s.TryGetInt64(out var session)
            || !e.TryGetProperty("key", out var k) || k.ValueKind != JsonValueKind.Object
            || !k.TryGetProperty("key", out var name) || name.ValueKind != JsonValueKind.String)
            return null;
        var action = k.TryGetProperty("action", out var a) ? RewriteAction.Parse(a) : null;
        if (name.GetString() == "run" && action is null)
            return null;
        return new RewriteKey(session, name.GetString()!, action);
    }
}

public enum StripMode { Actions, Style, Translate }

/// <summary>
/// One stop of the strip: an action (<see cref="Run"/>), a menu whose options replace the actions (<see cref="Sub"/>),
/// Edit with AI, «back» in front of the options, or the field of the own instruction under the strip (the last stop of
/// <c>Tab</c>: the field is reached from the keyboard).
/// </summary>
public sealed record StripItem(string Id, RewriteAction? Run = null, StripMode? Sub = null, int? Digit = null,
    bool EditAI = false, bool Back = false, bool Field = false);

/// <summary>What <c>Esc</c> from the hook does.</summary>
public enum EscapeOutcome { BackToActions, LeaveEdit, Close }

/// <summary>
/// Where <c>Tab</c> stands on the strip and what it shows, as the former web window had it
/// (app/ui/src/rewrite/RewriteWindow.tsx, <c>step</c>, <c>onWindowKey</c>). No timing: the window waits
/// <see cref="StepDelay"/> before it acts on the item <see cref="Step"/> returns.
/// </summary>
public sealed class RewriteStrip
{
    public static readonly TimeSpan StepDelay = TimeSpan.FromMilliseconds(400);
    public static readonly IReadOnlyList<string> Tones = ["friendly", "neutral", "professional", "natural", "concise", "kind", "casual"];
    public static readonly IReadOnlyList<string> TranslationLanguages = ["russian", "english"];

    /// <summary>The actions in the order the strip shows them.</summary>
    public static readonly IReadOnlyList<StripItem> Actions =
    [
        new("edit_ai", EditAI: true),
        new("translate", Sub: StripMode.Translate, Digit: 1),
        new("improve", new RewriteAction("improve"), Digit: 2),
        new("fix", new RewriteAction("fix"), Digit: 3),
        new("shorter", new RewriteAction("shorter")),
        new("longer", new RewriteAction("longer")),
        new("style", Sub: StripMode.Style),
    ];

    public static readonly StripItem Field = new("instruction", Field: true);

    public StripMode Mode { get; private set; } = StripMode.Actions;

    /// <summary>The stop <c>Tab</c> stands on: an index into <see cref="Ring"/>, or into <see cref="Options"/>
    /// while they are shown; null for none.</summary>
    public int? Cursor { get; private set; }

    public static IReadOnlyList<StripItem> Options(StripMode mode) => mode switch
    {
        StripMode.Style => Tones.Select(t => new StripItem(t, new RewriteAction("tone", t))).ToList(),
        StripMode.Translate => TranslationLanguages.Select(l => new StripItem(l, new RewriteAction("translate", l))).ToList(),
        _ => [],
    };

    /// <summary>The stops of <c>Tab</c> over the actions: the actions, then the instruction field while it is shown
    /// (Edit with AI hides it).</summary>
    public static IReadOnlyList<StripItem> Ring(bool withField) => withField ? [.. Actions, Field] : Actions;

    /// <summary>The action drawn as the current one: Edit with AI while its field is open, else the action of the
    /// variant (any language for Translate, any tone for Style); -1 for none.</summary>
    public static int OnIndex(RewriteAction? action, bool editAI)
    {
        for (var i = 0; i < Actions.Count; i++)
            if (IsOn(Actions[i], action, editAI))
                return i;
        return -1;
    }

    public static bool IsOn(StripItem item, RewriteAction? action, bool editAI) =>
        item.EditAI ? editAI
        : item.Sub == StripMode.Translate ? action?.Kind == "translate"
        : item.Sub == StripMode.Style ? action?.Kind == "tone"
        : item.Run is not null && RewriteAction.Same(action, item.Run);

    private static int SubIndex(StripMode mode) => Actions.ToList().FindIndex(i => i.Sub == mode);

    /// <summary>A new Rewrite: the actions, nothing under <c>Tab</c>.</summary>
    public void Reset()
    {
        Mode = StripMode.Actions;
        Cursor = null;
    }

    /// <summary>A click or a rested <c>Tab</c> on Style or Translate shows its options; «back» shows the actions.</summary>
    public void Open(StripMode mode)
    {
        Mode = mode;
        Cursor = null;
    }

    /// <summary>A click on an item: <c>Tab</c> starts over from the current action.</summary>
    public void ClearCursor() => Cursor = null;

    /// <summary>
    /// <c>Tab</c> (<paramref name="dir"/> 1) or <c>Shift+Tab</c> (-1): round the actions and the field; over the options
    /// the step past the last or before the first leaves them for the stop after or before the menu. Returns the stop
    /// to rest on.
    /// </summary>
    public StripItem Step(int dir, int onIndex, bool withField)
    {
        var ring = Ring(withField);
        if (Mode == StripMode.Actions)
        {
            var n = ring.Count;
            var from = Cursor ?? onIndex;
            if (from >= n)
                from = n - 1;
            var next = from < 0 ? (dir == 1 ? 0 : n - 1) : ((from + dir) % n + n) % n;
            Cursor = next;
            return ring[next];
        }
        var options = Options(Mode);
        var at = Cursor is null ? (dir == 1 ? 0 : -1) : Cursor.Value + dir;
        if (at < 0 || at >= options.Count)
        {
            var m = ring.Count;
            var to = ((SubIndex(Mode) + (at < 0 ? -1 : 1)) % m + m) % m;
            Mode = StripMode.Actions;
            Cursor = to;
            return ring[to];
        }
        Cursor = at;
        return options[at];
    }

    /// <summary>The stop a rested <c>Tab</c> acts on, if the strip still shows it.</summary>
    public StripItem? Find(string id, StripMode shownIn, bool withField) =>
        shownIn != Mode ? null : (Mode == StripMode.Actions ? Ring(withField) : Options(Mode)).FirstOrDefault(i => i.Id == id);

    /// <summary><c>Esc</c> from the hook: the options go back to the actions (the cursor on the menu), an open Edit
    /// with AI closes, else the window closes.</summary>
    public EscapeOutcome Escape(bool editAI, bool editPending)
    {
        if (Mode != StripMode.Actions)
        {
            Cursor = SubIndex(Mode);
            Mode = StripMode.Actions;
            return EscapeOutcome.BackToActions;
        }
        return editAI && !editPending ? EscapeOutcome.LeaveEdit : EscapeOutcome.Close;
    }

    /// <summary>A digit key (<c>run</c>): the strip shows the actions with the cursor on the digit's action.</summary>
    public void Run(RewriteAction action)
    {
        var at = Actions.ToList().FindIndex(i => i.Run is not null ? RewriteAction.Same(action, i.Run)
            : i.Sub == StripMode.Translate && action.Kind == "translate");
        Mode = StripMode.Actions;
        Cursor = at < 0 ? null : at;
    }
}
