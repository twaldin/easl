using System;
using System.Runtime.InteropServices;

public static class WinProbe {
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll", SetLastError=true)] public static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")] public static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out Rect rect);
    [DllImport("user32.dll")] static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int w, int h, uint flags);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr hwnd, uint flags);
    [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr hwnd, ref Point p);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, uint dx, uint dy, int data, UIntPtr extra);
    [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("d3d11.dll")] static extern int D3D11CreateDevice(IntPtr adapter, int type, IntPtr software, uint flags, IntPtr levels, uint count, uint sdk, out IntPtr device, out int level, out IntPtr context);
    [DllImport("kernel32.dll", SetLastError=true)] static extern bool CreatePipe(out IntPtr read, out IntPtr write, IntPtr attrs, uint size);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll")] static extern int CreatePseudoConsole(int size, IntPtr input, IntPtr output, uint flags, out IntPtr h);
    [DllImport("kernel32.dll")] static extern int ResizePseudoConsole(IntPtr h, int size);
    [DllImport("kernel32.dll")] static extern void ClosePseudoConsole(IntPtr h);

    public static string D3D(int driver) {
        IntPtr device, context; int level;
        int hr = D3D11CreateDevice(IntPtr.Zero, driver, IntPtr.Zero, 0x20, IntPtr.Zero, 0, 7, out device, out level, out context);
        if (context != IntPtr.Zero) Marshal.Release(context);
        if (device != IntPtr.Zero) Marshal.Release(device);
        return String.Format("D3D11 type={0} HRESULT=0x{1:X8} level=0x{2:X}", driver, hr, level);
    }

    public static string ConPty() {
        IntPtr input = IntPtr.Zero, inWriter = IntPtr.Zero, outReader = IntPtr.Zero, output = IntPtr.Zero, con = IntPtr.Zero;
        try {
            if (!CreatePipe(out input, out inWriter, IntPtr.Zero, 0) || !CreatePipe(out outReader, out output, IntPtr.Zero, 0))
                throw new InvalidOperationException("CreatePipe failed: " + Marshal.GetLastWin32Error());
            int create = CreatePseudoConsole(80 | (24 << 16), input, output, 0, out con);
            if (create != 0) return String.Format("ConPTY CreatePseudoConsole HRESULT=0x{0:X8}", create);
            int resize = ResizePseudoConsole(con, 100 | (30 << 16));
            return String.Format("ConPTY CreatePseudoConsole HRESULT=0x{0:X8}; ResizePseudoConsole HRESULT=0x{1:X8}", create, resize);
        } finally {
            foreach (IntPtr h in new[] { input, inWriter, outReader, output }) if (h != IntPtr.Zero) CloseHandle(h);
            if (con != IntPtr.Zero) ClosePseudoConsole(con);
        }
    }

    public static Point ScreenPoint(IntPtr hwnd, int x, int y) {
        Point p = new Point { X = x, Y = y };
        if (!ClientToScreen(hwnd, ref p)) throw new InvalidOperationException("ClientToScreen failed");
        return p;
    }

    public static bool Activate(IntPtr hwnd) {
        if (GetForegroundWindow() == hwnd || SetForegroundWindow(hwnd)) return true;
        const uint NoMoveSizeActivate = 0x13;
        if (!SetWindowPos(hwnd, (IntPtr)(-1), 0, 0, 0, 0, NoMoveSizeActivate)) return false;
        try {
            Point p = ScreenPoint(hwnd, 10, 10);
            if (GetAncestor(WindowFromPoint(p), 2) != hwnd) return false;
            Mouse(hwnd, 10, 10, 0);
            for (int i = 0; i < 20 && GetForegroundWindow() != hwnd; i++) {
                System.Threading.Thread.Sleep(25);
            }
            return GetForegroundWindow() == hwnd;
        } finally {
            SetWindowPos(hwnd, (IntPtr)(-2), 0, 0, 0, 0, NoMoveSizeActivate);
        }
    }

    public static void Mouse(IntPtr hwnd, int x, int y, int wheel) {
        Point p = ScreenPoint(hwnd, x, y);
        if (!SetCursorPos(p.X, p.Y)) throw new InvalidOperationException("SetCursorPos failed");
        if (wheel != 0) mouse_event(0x800, 0, 0, wheel, UIntPtr.Zero);
        else {
            mouse_event(2, 0, 0, 0, UIntPtr.Zero);
            mouse_event(4, 0, 0, 0, UIntPtr.Zero);
        }
    }

    public static void TypeSpike() {
        foreach (byte key in new byte[] {83, 80, 73, 75, 69}) {
            keybd_event(key, 0, 0, UIntPtr.Zero);
            keybd_event(key, 0, 2, UIntPtr.Zero);
        }
    }
}
