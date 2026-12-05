using System.Text.Json;
using WritePilot.UI.Core;

namespace WritePilot.UI.Tests;

public class RewriteTests
{
    private static JsonElement J(string json) => JsonDocument.Parse(json).RootElement.Clone();

    [Fact]
    public void The_actions_keep_the_order_of_decision_0203_with_the_digits_on_translate_improve_fix()
    {
        Assert.Equal(["edit_ai", "translate", "improve", "fix", "shorter", "longer", "style"], RewriteStrip.Actions.Select(a => a.Id));
        Assert.Equal([null, 1, 2, 3, null, null, null], RewriteStrip.Actions.Select(a => a.Digit));
        Assert.Equal(["edit_ai", "translate", "improve", "fix", "shorter", "longer", "style", "instruction"],
            RewriteStrip.Ring(withField: true).Select(a => a.Id));
    }

    [Fact]
    public void The_view_is_read_as_the_main_process_serializes_it()
    {
        var v = RewriteView.Parse(J("""
            {"open":true,"seq":7,"session_id":3,"revision":12,"acknowledged_revision":11,"phase":"refused","text":"Привет",
             "action":{"kind":"tone","value":"kind"},"refusal":"field_changed","failure":null,"source":"src","source_chars":3,
             "word_selected":true,"spelling_language":"ru"}
            """));
        Assert.Equal(new RewriteView(true, 7, 3, 12, 11, "refused", "Привет", new RewriteAction("tone", "kind"), "field_changed",
            null, "src", true, "ru"), v);
        Assert.True(v.Refused);
        Assert.Null(RewriteView.Parse(J("""{"open":false,"seq":0,"action":null}""")).Action);
        Assert.Equal(new RewriteAction("improve"), RewriteAction.Parse(J("""{"kind":"improve"}""")));
    }

    [Fact]
    public void Window_keys_are_read_and_a_run_without_its_action_is_refused()
    {
        Assert.Equal(new RewriteKey(4, "run", new RewriteAction("translate", "english")),
            RewriteKey.Parse(J("""{"session_id":4,"key":{"key":"run","action":{"kind":"translate","value":"english"}}}""")));
        Assert.Equal(new RewriteKey(4, "next", null), RewriteKey.Parse(J("""{"session_id":4,"key":{"key":"next"}}""")));
        Assert.Null(RewriteKey.Parse(J("""{"session_id":4,"key":{"key":"run"}}""")));
        Assert.Null(RewriteKey.Parse(J("""{"key":{"key":"next"}}""")));
    }

    [Fact]
    public void An_action_goes_to_the_main_process_with_kind_and_value_only_when_it_has_one()
    {
        Assert.Equal("""{"kind":"fix"}""", JsonSerializer.Serialize(new RewriteAction("fix").ToArg()));
        Assert.Equal("""{"kind":"tone","value":"casual"}""", JsonSerializer.Serialize(new RewriteAction("tone", "casual").ToArg()));
    }

    [Fact]
    public void Tab_starts_after_the_current_action_rounds_through_the_field_and_shift_tab_goes_back()
    {
        var s = new RewriteStrip();
        var improve = RewriteStrip.OnIndex(new RewriteAction("improve"), editAI: false);
        Assert.Equal(2, improve);
        Assert.Equal("fix", s.Step(1, improve, withField: true).Id);
        s.Reset();
        Assert.Equal("edit_ai", s.Step(1, -1, withField: true).Id);
        Assert.Equal("instruction", s.Step(-1, -1, withField: true).Id);
        Assert.Equal("style", s.Step(-1, -1, withField: true).Id);
        s.Reset();
        // Edit with AI hides the field: the ring is the actions alone.
        Assert.Equal("style", s.Step(-1, -1, withField: false).Id);
        Assert.Equal("edit_ai", s.Step(1, -1, withField: false).Id);
    }

    [Fact]
    public void Over_the_options_tab_leaves_past_the_last_for_the_stop_after_the_menu_and_esc_returns_to_the_menu()
    {
        var s = new RewriteStrip();
        s.Open(StripMode.Translate);
        Assert.Equal("russian", s.Step(1, -1, true).Id);
        Assert.Equal("english", s.Step(1, -1, true).Id);
        Assert.Equal("improve", s.Step(1, -1, true).Id);
        Assert.Equal(StripMode.Actions, s.Mode);

        s.Open(StripMode.Style);
        Assert.Equal("longer", s.Step(-1, -1, true).Id);
        s.Open(StripMode.Style);
        for (var i = 0; i < RewriteStrip.Tones.Count; i++)
            s.Step(1, -1, true);
        Assert.Equal("instruction", s.Step(1, -1, true).Id);

        s.Open(StripMode.Style);
        Assert.Equal(EscapeOutcome.BackToActions, s.Escape(editAI: false, editPending: false));
        Assert.Equal((StripMode.Actions, 6), (s.Mode, s.Cursor));
        Assert.Equal(EscapeOutcome.LeaveEdit, s.Escape(editAI: true, editPending: false));
        Assert.Equal(EscapeOutcome.Close, s.Escape(editAI: true, editPending: true));
    }

    [Fact]
    public void A_rested_tab_acts_only_on_what_the_strip_still_shows()
    {
        var s = new RewriteStrip();
        Assert.Equal("shorter", s.Find("shorter", StripMode.Actions, true)?.Id);
        Assert.Null(s.Find("instruction", StripMode.Actions, withField: false));
        s.Open(StripMode.Style);
        Assert.Null(s.Find("shorter", StripMode.Actions, true));
        Assert.Equal(new RewriteAction("tone", "kind"), s.Find("kind", StripMode.Style, true)?.Run);
    }

    [Fact]
    public void A_digit_shows_the_actions_with_the_cursor_on_its_action()
    {
        var s = new RewriteStrip();
        s.Open(StripMode.Style);
        s.Run(new RewriteAction("translate", "russian"));
        Assert.Equal((StripMode.Actions, 1), (s.Mode, s.Cursor));
        s.Run(new RewriteAction("fix"));
        Assert.Equal(3, s.Cursor);
    }

    [Fact]
    public void The_current_action_is_any_tone_for_style_and_any_language_for_translate()
    {
        Assert.Equal(6, RewriteStrip.OnIndex(new RewriteAction("tone", "kind"), false));
        Assert.Equal(1, RewriteStrip.OnIndex(new RewriteAction("translate", "russian"), false));
        Assert.Equal(0, RewriteStrip.OnIndex(new RewriteAction("fix"), true));
        Assert.Equal(-1, RewriteStrip.OnIndex(new RewriteAction("custom", "x"), false));
    }
}
