namespace WritePilot.UI.Core.Settings;

/// <summary>When a freshly built section may show: after a rendered frame in which none of its
/// groups changed height — at most <see cref="MaxFrames"/> frames once in the window, or <see cref="MaxCalls"/> frames
/// in all if it never got there — so late-settling controls settle unseen and a section is never held hidden.</summary>
public sealed class SettleGate
{
    public const int MaxFrames = 8;
    public const int MaxCalls = 60;
    private bool _changed = true;
    private int _frames;
    private int _calls;

    /// <summary>A group changed its height.</summary>
    public void Changed() => _changed = true;

    /// <summary>A frame was rendered; true = show now (and stop asking).</summary>
    public bool Frame(bool loaded)
    {
        if (++_calls >= MaxCalls)
            return true;
        if (!loaded)
            return false;
        if (_changed && ++_frames < MaxFrames)
        {
            _changed = false;
            return false;
        }
        return true;
    }
}
