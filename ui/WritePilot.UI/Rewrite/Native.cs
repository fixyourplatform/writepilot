using System.Runtime.InteropServices;

namespace WritePilot.UI.Rewrite;

/// <summary>The few Win32 calls the Rewrite window needs (contract, «Окно Rewrite»).</summary>
internal static partial class Native
{
    private const int GWL_EXSTYLE = -20;
    private const long WS_EX_TOOLWINDOW = 0x80, WS_EX_APPWINDOW = 0x40000, WS_EX_NOACTIVATE = 0x08000000;

    [DllImport("user32.dll", EntryPoint = "GetWindowLongPtrW")]
    private static extern nint GetWindowLongPtr(nint hwnd, int index);

    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")]
    private static extern nint SetWindowLongPtr(nint hwnd, int index, nint value);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool SetForegroundWindow(nint hwnd);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(nint hwnd, out uint pid);

    /// <summary>The process of the window in front, for <c>ui.log</c>.</summary>
    public static uint ForegroundPid()
    {
        GetWindowThreadProcessId(GetForegroundWindow(), out var pid);
        return pid;
    }

    [DllImport("user32.dll")]
    public static extern nint GetForegroundWindow();

    [DllImport("user32.dll")]
    public static extern bool AllowSetForegroundWindow(uint pid);

    [DllImport("user32.dll")]
    public static extern bool ReleaseCapture();

    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(nint hwnd);

    /// <summary>No taskbar button, no Alt+Tab entry; not activated by showing or by a click.</summary>
    public static void MakeToolWindow(nint hwnd)
    {
        var ex = (long)GetWindowLongPtr(hwnd, GWL_EXSTYLE);
        SetWindowLongPtr(hwnd, GWL_EXSTYLE, (nint)((ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & ~WS_EX_APPWINDOW));
    }

    /// <summary>The window may take the focus (the user clicked the instruction field) or not.</summary>
    public static void SetActivatable(nint hwnd, bool activatable)
    {
        var ex = (long)GetWindowLongPtr(hwnd, GWL_EXSTYLE);
        SetWindowLongPtr(hwnd, GWL_EXSTYLE, (nint)(activatable ? ex & ~WS_EX_NOACTIVATE : ex | WS_EX_NOACTIVATE));
    }
}
