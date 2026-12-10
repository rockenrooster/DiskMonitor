using System.Runtime.InteropServices;

namespace DiskMonitor.App;

/// <summary>
/// Disk Monitor is a background program: it runs at the lowest CPU, I/O and memory priority (Windows background mode),
/// so it never competes with a game or whatever else is in front. Programs it starts inherit that (CHKDSK, its own
/// helpers, a silent update: fine); anything the user sees (Explorer, a browser, Event Viewer) starts through
/// <see cref="Normal{T}"/> so it runs normally.
/// </summary>
internal static class BackgroundPriority
{
    private const uint IdlePriorityClass = 0x40;
    private const uint NormalPriorityClass = 0x20;
    private const uint ProcessModeBackgroundBegin = 0x00100000;
    private const uint ProcessModeBackgroundEnd = 0x00200000;

    private static readonly Lock Gate = new();
    private static bool _lowered;

    /// <summary>Lowest CPU, I/O and memory priority for the rest of this process and what it starts.</summary>
    public static void Lower()
    {
        lock (Gate)
        {
            Set(low: true);
            _lowered = true;
        }
    }

    /// <summary>
    /// Runs <paramref name="start"/>, which starts a program the user sees, at normal priority so that program
    /// doesn't inherit ours; back to lowest after.
    /// </summary>
    public static T Normal<T>(Func<T> start)
    {
        lock (Gate)
        {
            if (!_lowered)
            {
                return start();
            }

            Set(low: false);
            try
            {
                return start();
            }
            finally
            {
                Set(low: true);
            }
        }
    }

    private static void Set(bool low)
    {
        // A failed call leaves the priority as it was.
        IntPtr me = GetCurrentProcess();
        if (low)
        {
            _ = SetPriorityClass(me, ProcessModeBackgroundBegin); // I/O and memory: very low
            _ = SetPriorityClass(me, IdlePriorityClass);
        }
        else
        {
            _ = SetPriorityClass(me, ProcessModeBackgroundEnd);
            _ = SetPriorityClass(me, NormalPriorityClass);
        }
    }

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool SetPriorityClass(IntPtr process, uint priorityClass);
}
