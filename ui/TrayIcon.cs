using System.Runtime.InteropServices;
using Microsoft.UI.Dispatching;

namespace OpenGCC;

internal sealed class TrayIcon : IDisposable
{
    private const uint NotifyMessage = 0x8000 + 71;
    private const uint Add = 0, Delete = 2, SetFocus = 3, SetVersion = 4;
    private const uint IconId = 1;
    private const uint OpenItem = 1, ExitItem = 2;
    private const uint ContextMenu = 0x007B, LeftButtonUp = 0x0202, RightButtonUp = 0x0205;
    private const uint Select = 0x0400, KeySelect = 0x0401;
    private const uint MenuRightButton = 0x0002, MenuReturnCommand = 0x0100;
    private const uint IconFlags = 0x01 | 0x02 | 0x04 | 0x80;
    private const uint ImageIcon = 1, LoadFromFile = 0x10;
    private const int SmallIconWidth = 49, SmallIconHeight = 50;

    private readonly DispatcherQueue dispatcher = DispatcherQueue.GetForCurrentThread();
    private readonly nint window;
    private readonly Action open, exit;
    private readonly SubclassProc procedure;
    private readonly uint taskbarCreated;
    private string openLabel, exitLabel;
    private bool subclassed, version4;
    private nint loadedIcon;
    private NotifyIconData data;

    public bool Connected { get; private set; }

    public TrayIcon(nint window, string iconPath, Action open, Action exit, string openLabel, string exitLabel)
    {
        this.window = window;
        this.open = open;
        this.exit = exit;
        this.openLabel = openLabel;
        this.exitLabel = exitLabel;
        procedure = Receive;
        taskbarCreated = RegisterWindowMessage("TaskbarCreated");
        loadedIcon = LoadImage(0, iconPath, ImageIcon, GetSystemMetrics(SmallIconWidth), GetSystemMetrics(SmallIconHeight), LoadFromFile);
        data = new NotifyIconData
        {
            Size = (uint)Marshal.SizeOf<NotifyIconData>(), Window = window, Id = IconId,
            Flags = IconFlags, CallbackMessage = NotifyMessage,
            Icon = loadedIcon != 0 ? loadedIcon : LoadIcon(0, 32512), Tip = "OpenGCC", Info = "", InfoTitle = ""
        };
        subclassed = SetWindowSubclass(window, procedure, IconId, 0);
        if (subclassed) AddIcon();
    }

    public void SetLabels(string openLabel, string exitLabel) => (this.openLabel, this.exitLabel) = (openLabel, exitLabel);

    private void AddIcon()
    {
        data.Version = 4;
        Connected = Shell_NotifyIcon(Add, ref data);
        version4 = Connected && Shell_NotifyIcon(SetVersion, ref data);
    }

    private nint Receive(nint hwnd, uint message, nuint wParam, nint lParam, nuint id, nuint reference)
    {
        if (taskbarCreated != 0 && message == taskbarCreated)
        {
            AddIcon();
            if (!Connected) dispatcher.TryEnqueue(() => open());
        }
        else if (message == NotifyMessage)
        {
            var action = (uint)lParam & 0xFFFF;
            if (action == LeftButtonUp || (version4 && action is Select or KeySelect))
                dispatcher.TryEnqueue(() => open());
            else if (version4 ? action == ContextMenu : action == RightButtonUp)
                ShowMenu();
            return 0;
        }
        return DefSubclassProc(hwnd, message, wParam, lParam);
    }

    private void ShowMenu()
    {
        if (!GetCursorPos(out var anchor)) return;
        var menu = CreatePopupMenu();
        if (menu == 0) return;
        try
        {
            if (!AppendMenu(menu, 0, OpenItem, openLabel) || !AppendMenu(menu, 0, ExitItem, exitLabel)) return;
            SetForegroundWindow(window);
            uint action = TrackPopupMenuEx(menu, MenuRightButton | MenuReturnCommand, anchor.X, anchor.Y, window, 0);
            PostMessage(window, 0, 0, 0);
            if (action == OpenItem) dispatcher.TryEnqueue(() => open());
            else if (action == ExitItem) dispatcher.TryEnqueue(() => exit());
            else Shell_NotifyIcon(SetFocus, ref data);
        }
        finally { DestroyMenu(menu); }
    }

    public void Dispose()
    {
        if (subclassed)
        {
            if (Connected) Shell_NotifyIcon(Delete, ref data);
            RemoveWindowSubclass(window, procedure, IconId);
            Connected = subclassed = false;
        }
        if (loadedIcon != 0)
        {
            DestroyIcon(loadedIcon);
            loadedIcon = 0;
        }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct NotifyIconData
    {
        public uint Size;
        public nint Window;
        public uint Id, Flags, CallbackMessage;
        public nint Icon;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Tip;
        public uint State, StateMask;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Info;
        public uint Version;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 64)] public string InfoTitle;
        public uint InfoFlags;
        public Guid Guid;
        public nint BalloonIcon;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct Point { public int X, Y; }

    private delegate nint SubclassProc(nint window, uint message, nuint wParam, nint lParam, nuint id, nuint reference);
    [DllImport("comctl32.dll")] private static extern bool SetWindowSubclass(nint window, SubclassProc callback, nuint id, nuint reference);
    [DllImport("comctl32.dll")] private static extern bool RemoveWindowSubclass(nint window, SubclassProc callback, nuint id);
    [DllImport("comctl32.dll")] private static extern nint DefSubclassProc(nint window, uint message, nuint wParam, nint lParam);
    [DllImport("shell32.dll", EntryPoint = "Shell_NotifyIconW")] private static extern bool Shell_NotifyIcon(uint message, ref NotifyIconData data);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern uint RegisterWindowMessage(string name);
    [DllImport("user32.dll", EntryPoint = "LoadIconW")] private static extern nint LoadIcon(nint instance, nint name);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern nint LoadImage(nint instance, string path, uint type, int width, int height, uint flags);
    [DllImport("user32.dll")] private static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] private static extern bool DestroyIcon(nint icon);
    [DllImport("user32.dll")] private static extern bool GetCursorPos(out Point point);
    [DllImport("user32.dll")] private static extern nint CreatePopupMenu();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern bool AppendMenu(nint menu, uint flags, nuint id, string label);
    [DllImport("user32.dll")] private static extern bool DestroyMenu(nint menu);
    [DllImport("user32.dll")] private static extern bool SetForegroundWindow(nint window);
    [DllImport("user32.dll")] private static extern uint TrackPopupMenuEx(nint menu, uint options, int x, int y, nint window, nint parameters);
    [DllImport("user32.dll", EntryPoint = "PostMessageW")] private static extern bool PostMessage(nint window, uint message, nuint wParam, nint lParam);
}
