using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Threading;

public static class WinProbe
{
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }

    [DllImport("user32.dll", SetLastError = true)] static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll", SetLastError = true)] static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll", SetLastError = true)] public static extern bool GetClientRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int w, int h, uint flags);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr hwnd, uint flags);
    [DllImport("user32.dll", SetLastError = true)] static extern bool ClientToScreen(IntPtr hwnd, ref Point point);
    [DllImport("user32.dll", SetLastError = true)] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, uint dx, uint dy, int data, UIntPtr extra);
    [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll", SetLastError = true)] static extern bool PostMessageW(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);

    public static void CheckInputDesktop()
    {
        IntPtr desktop = OpenInputDesktop(0, false, 1); // DESKTOP_READOBJECTS
        if (desktop == IntPtr.Zero) throw new Win32Exception(Marshal.GetLastWin32Error(), "OpenInputDesktop failed");
        if (!CloseDesktop(desktop)) throw new Win32Exception(Marshal.GetLastWin32Error(), "CloseDesktop failed");
    }

    public static Point ScreenPoint(IntPtr hwnd, int x, int y)
    {
        var point = new Point { X = x, Y = y };
        if (!ClientToScreen(hwnd, ref point)) throw new Win32Exception(Marshal.GetLastWin32Error(), "ClientToScreen failed");
        return point;
    }

    public static bool Activate(IntPtr hwnd)
    {
        if (GetForegroundWindow() == hwnd || SetForegroundWindow(hwnd)) return true;
        const uint noMoveSizeActivate = 0x13;
        if (!SetWindowPos(hwnd, (IntPtr)(-1), 0, 0, 0, 0, noMoveSizeActivate)) return false;
        try
        {
            if (GetAncestor(WindowFromPoint(ScreenPoint(hwnd, 10, 10)), 2) != hwnd) return false;
            Mouse(hwnd, 10, 10, 0);
            for (int i = 0; i < 20 && GetForegroundWindow() != hwnd; ++i) Thread.Sleep(25);
            return GetForegroundWindow() == hwnd;
        }
        finally
        {
            SetWindowPos(hwnd, (IntPtr)(-2), 0, 0, 0, 0, noMoveSizeActivate);
        }
    }

    public static void Mouse(IntPtr hwnd, int x, int y, int wheel)
    {
        Point p = ScreenPoint(hwnd, x, y);
        if (GetAncestor(WindowFromPoint(p), 2) != hwnd) throw new InvalidOperationException("Input point does not hit the spike HWND");
        if (!SetCursorPos(p.X, p.Y)) throw new Win32Exception(Marshal.GetLastWin32Error(), "SetCursorPos failed");
        if (wheel != 0) mouse_event(0x800, 0, 0, wheel, UIntPtr.Zero);
        else
        {
            mouse_event(2, 0, 0, 0, UIntPtr.Zero);
            mouse_event(4, 0, 0, 0, UIntPtr.Zero);
        }
    }

    public static void TypeSpike()
    {
        foreach (byte key in new byte[] { 83, 80, 73, 75, 69 })
        {
            keybd_event(key, 0, 0, UIntPtr.Zero);
            keybd_event(key, 0, 2, UIntPtr.Zero);
        }
    }

    public static void CloseWindow(IntPtr hwnd)
    {
        if (!PostMessageW(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "PostMessage(WM_CLOSE) failed");
    }
}
