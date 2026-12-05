using WritePilot.UI.Core.Settings;

namespace WritePilot.UI.Tests;

public class SettleGateTests
{
    [Fact]
    public void Shows_after_the_first_frame_without_a_change()
    {
        var g = new SettleGate();
        Assert.False(g.Frame(false)); // not in the window yet
        Assert.False(g.Frame(true)); // first layout: the groups got their sizes
        g.Changed(); // the card drops its wrapped spacing a pass later
        Assert.False(g.Frame(true));
        Assert.True(g.Frame(true)); // a frame with no change
    }

    [Fact]
    public void Never_held_longer_than_the_frame_limit()
    {
        var g = new SettleGate();
        var frames = 0;
        do
        {
            g.Changed();
            frames++;
        }
        while (!g.Frame(true));
        Assert.Equal(SettleGate.MaxFrames, frames);
    }

    [Fact]
    public void A_page_that_never_loads_stops_after_the_call_limit()
    {
        var g = new SettleGate();
        var calls = 1;
        while (!g.Frame(false))
            calls++;
        Assert.Equal(SettleGate.MaxCalls, calls);
    }
}
