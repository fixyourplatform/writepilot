using System.Text.Json.Nodes;

namespace WritePilot.UI.Core.Settings;

/// <summary>How a Setup check stands: <c>Ok</c> done, <c>Todo</c> needed before WritePilot is set up (the top card says
/// so), <c>Optional</c> an offer that is not needed (an «Enable» button under «All set!»), <c>Wait</c>
/// not known yet or under way.</summary>
public enum CheckTone { Ok, Todo, Optional, Wait }

/// <summary>A row of Home's check list: the name, the explanation under it, on the right the state or a button
/// (<paramref name="Action"/> its label, <paramref name="Act"/> what it does: a pipe command, <c>save:&lt;setting&gt;</c> to switch
/// a setting on, <c>open:&lt;section&gt;</c>).</summary>
public sealed record HomeCheck(string Id, string Title, string Detail, string? Status, string? Action, string? Act, CheckTone Tone);

/// <summary>
/// Home, the first settings section: «All set!» or what is still
/// needed, and the checks — the model, the suggestion engine, Windows text suggestions, the clipboard and the screen
/// context, updates and launch at login. Only what WritePilot already does and shows in the wizard or General; the data
/// are the answers <c>SettingsHost</c> keeps (first-run state, diagnostics, Windows status, settings, update view).
/// </summary>
public static class HomeChecks
{
    public const string Wait = "…";

    /// <summary>How long after the window process starts a not yet running engine counts as starting:
    /// past it Home says the engine's real state instead of «Checking…».</summary>
    public static readonly TimeSpan Grace = TimeSpan.FromSeconds(30);

    /// <param name="waitedOut">The <see cref="Grace"/> is over: an engine that is still not running is a step to look at.</param>
    public static IReadOnlyList<HomeCheck> Build(JsonNode? state, JsonNode? diagnostics, JsonNode? system, JsonNode? settings, JsonNode? update,
        Func<string, string> s, bool ru, bool waitedOut = false) =>
    [
        Model(state, s, ru),
        Engine(state, diagnostics, waitedOut, s, ru),
        Typing(system, s),
        Setting("clipboard", "ctx_clipboard", "ctx_clipboard_detail", "clipboard_context", settings, s),
        Setting("screen", "ctx_screen", "ctx_screen_detail", "screen_context", settings, s),
        Updates(update, s, ru),
        Launch(system, s),
    ];

    /// <summary>Set up when no check is <see cref="CheckTone.Todo"/> or <see cref="CheckTone.Wait"/>.</summary>
    public static bool AllSet(IEnumerable<HomeCheck> checks) => checks.All(c => c.Tone is CheckTone.Ok or CheckTone.Optional);

    private static HomeCheck Model(JsonNode? state, Func<string, string> s, bool ru)
    {
        HomeCheck Row(string? status, CheckTone tone, string? action = null, string? act = null) =>
            new("model", s("modelTitle"), s("home_model_detail"), status, action, act, tone);
        if (state is null)
            return Row(Wait, CheckTone.Wait);
        var stage = J.Str(state["stage"]);
        switch (stage)
        {
            case "ready":
                return Row(Format.JoinAfterComma([J.Str(state["model_name"]), s("st_onDisk")], ru), CheckTone.Ok);
            case "download" or "libraries":
                var p = state["progress"];
                var total = J.Num(p?["all_total"]) ?? 0;
                var percent = total > 0 ? Format.Percent((int)Math.Floor(Math.Min(J.Num(p!["all_received"]) ?? 0, total) * 100 / total), ru) : null;
                return Row(string.Join(" ", new[] { s("st_downloading"), percent }.Where(x => x is not null)), CheckTone.Wait);
            case "not_downloaded":
                var pending = new ModelText(s, ru).DownloadPending(state);
                return pending is null
                    ? Row(s("stage_not_downloaded"), CheckTone.Todo, s("open"), "open:general")
                    : Row(null, CheckTone.Todo, pending.Button, pending.Command);
            case "error" or "cancelled":
                return Row(s($"stage_{stage}"), CheckTone.Todo, s("open"), "open:general");
            default:
                return Row(stage is null ? Wait : s($"stage_{stage}"), CheckTone.Wait);
        }
    }

    private static HomeCheck Engine(JsonNode? state, JsonNode? diagnostics, bool waitedOut, Func<string, string> s, bool ru)
    {
        var engine = diagnostics?["engine"];
        var loop = J.Str(diagnostics?["loop_state"]);
        // get_diagnostics has no engine view while the loop is not running or the engine has not reported yet
        var on = J.Str(engine?["state"]) ?? (diagnostics is null ? null : loop == "running" ? "starting" : "stopped");
        var accel = J.Str(state?["accelerator"]) is { Length: > 0 } a ? s($"accelerator_{a}") : J.Str(engine?["device"]);
        // no model yet (downloaded or chosen): the engine waits for it, the model row says what is going on
        var waitsForModel = engine is null && loop == "no_model" && J.Str(state?["stage"]) != "ready";
        var tone = on switch
        {
            "ready" => CheckTone.Ok,
            "stopped" or "unavailable" when engine is not null => CheckTone.Todo,
            _ when waitsForModel => CheckTone.Wait,
            _ => waitedOut ? CheckTone.Todo : CheckTone.Wait,
        };
        var status = on switch
        {
            "ready" => Format.JoinAfterComma([s("eng_ready"), accel], ru),
            null => waitedOut ? s("eng_unavailable") : Wait,
            // a loop not running in the first seconds is the app starting: no «Stopped» before «Starting»
            "stopped" when engine is null && tone == CheckTone.Wait && !waitsForModel => Wait,
            _ => s($"eng_{on}"),
        };
        return new("engine", s("dg_engine"), s("home_engine_detail"), status, tone == CheckTone.Todo ? s("open") : null,
            tone == CheckTone.Todo ? "open:diagnostics" : null, tone);
    }

    private static HomeCheck Typing(JsonNode? system, Func<string, string> s)
    {
        var on = J.NBool(system?["windows_suggestions"]);
        return on switch
        {
            true => new("typing", s("System_typing"), s("home_typing_detail"), null, s("home_turn_off"), "turn_off_windows_suggestions", CheckTone.Todo),
            false => new("typing", s("System_typing"), s("home_typing_detail"), s("System_off"), null, null, CheckTone.Ok),
            // unreadable: the user checks it in Windows Settings (General's card says so); not a step WritePilot can finish
            null => new("typing", s("System_typing"), s("home_typing_detail"), system is null ? Wait : s("caret_unknown"),
                system is null ? null : s("System_typingOpen"), system is null ? null : "open_typing_settings", system is null ? CheckTone.Wait : CheckTone.Optional),
        };
    }

    private static HomeCheck Setting(string id, string title, string detail, string key, JsonNode? settings, Func<string, string> s) =>
        settings is null
            ? new(id, s(title), s(detail), Wait, null, null, CheckTone.Wait)
            : J.Bool(settings[key])
                ? new(id, s(title), s(detail), s("on"), null, null, CheckTone.Ok)
                : new(id, s(title), s(detail), null, s("home_enable"), $"save:{key}", CheckTone.Optional);

    private static HomeCheck Updates(JsonNode? update, Func<string, string> s, bool ru)
    {
        if (update is null)
            return new("updates", s("gen_updates"), s("upd_current_version"), Wait, null, null, CheckTone.Wait);
        var mode = J.Str(update["mode"]);
        if (mode == "off")
            return new("updates", s("gen_updates"), s("upd_development_detail"), s("upd_development"), null, null, CheckTone.Ok);
        var detail = $"{s("upd_current_version")}: {J.Str(update["version"]) ?? s("upd_development")}";
        var status = UpdateText.Status(update["status"], s, ru);
        // «Update now» as in the card, for both copies; no other action: no «Download installer»
        var (action, act) = UpdateText.Button(update) == "apply" ? (s("upd_apply"), "apply_update_now") : ((string?)null, (string?)null);
        return new("updates", s("gen_updates"), detail, action is null ? status : null, action, act, action is null ? CheckTone.Ok : CheckTone.Optional);
    }

    private static HomeCheck Launch(JsonNode? system, Func<string, string> s)
    {
        HomeCheck Row(string detail, string? status, string? action, string? act, CheckTone tone) => new("launch", s("System_launch"), detail, status, action, act, tone);
        if (J.NBool(system?["launch_at_login"]) is { } on)
            return on ? Row(s("System_launchDetail"), s("System_on"), null, null, CheckTone.Ok)
                : Row(s("System_launchDetail"), null, s("home_enable"), "set_launch_at_login", CheckTone.Optional);
        if (J.Str(system?["launch_at_login_other"]) is { } other)
            return Row($"{s("System_launchOther")} {other}", null, s("System_launchReplace"), "replace_launch_at_login", CheckTone.Optional);
        return Row(s("System_launchDetail"), system is null ? Wait : s("caret_unknown"), null, null, system is null ? CheckTone.Wait : CheckTone.Optional);
    }
}
