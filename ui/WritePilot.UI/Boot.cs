using System.Diagnostics;
using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml.Media;
using WritePilot.UI.Core;

namespace WritePilot.UI;

/// <summary>
/// Marks of the window process start for <c>ui.log</c>: the process creation (from Windows), the first code of this
/// assembly (module initializer, before the XAML application starts), the first frame of the main window. With
/// <c>ui_start</c> of <c>app.log</c> they show where the time to the first window goes.
/// </summary>
internal static class Boot
{
    internal static long MainMs { get; private set; }

#pragma warning disable CA2255 // the first code of the process is what is measured
    [ModuleInitializer]
    internal static void Init() => MainMs = Now();
#pragma warning restore CA2255

    internal static long Now() => DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();

    internal static long? ProcessStartMs()
    {
        try
        {
            return new DateTimeOffset(Process.GetCurrentProcess().StartTime.ToUniversalTime()).ToUnixTimeMilliseconds();
        }
        catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception or NotSupportedException)
        {
            return null;
        }
    }

    private static bool _framed;

    /// <summary>One <c>frame</c> line at the first frame rendered after the main window is made.</summary>
    internal static void LogFirstFrame(JsonLog log)
    {
        if (_framed)
            return;
        _framed = true;
        EventHandler<object>? once = null;
        once = (_, _) =>
        {
            CompositionTarget.Rendering -= once;
            log.Write("frame", null);
        };
        CompositionTarget.Rendering += once;
    }
}
