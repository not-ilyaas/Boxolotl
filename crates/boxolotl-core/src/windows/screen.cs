// Follows the screen size that Boxolotl asks for while Windows runs.
//
// The driver for virtio graphics learns of a new size by itself, but only a
// program in the person's session can make Windows use it. The driver's own
// helper stops at the first display that is not from virtio, which is always
// there on ARM. This one looks at all of them.
//
// "Install screen driver" builds this file with the compiler that is part of
// Windows, so it has to stay with C# 5.

using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

static class Screen
{
    const string Card = "VEN_1AF4&DEV_1050";
    const uint NoMode = 0xFFFFFFFF;

    // ---- What Windows offers ----------------------------------------------------

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Device
    {
        public int Size;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Name;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Text;
        public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Id;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Key;
    }

    // DEVMODEW, with the names of the parts that matter for a display.
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Mode
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string DeviceName;
        public ushort SpecVersion, DriverVersion, Size, DriverExtra;
        public uint Fields;
        public int X, Y;
        public uint Orientation, FixedOutput;
        public short Color, Duplex, YResolution, TTOption, Collate;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string FormName;
        public ushort LogPixels;
        public uint BitsPerPel, Width, Height, DisplayFlags, Frequency;
        public uint IcmMethod, IcmIntent, MediaType, DitherType, Reserved1, Reserved2, PanningWidth, PanningHeight;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Luid
    {
        public uint Low;
        public int High;
    }

    // DISPLAYCONFIG_PATH_INFO: a source, a target, and flags.
    [StructLayout(LayoutKind.Sequential)]
    struct Route
    {
        public Luid SourceCard;
        public uint SourceId, SourceMode, SourceStatus;
        public Luid TargetCard;
        public uint TargetId, TargetMode, Technology, Rotation, Scaling, RateTop, RateBottom, LineOrder;
        public int Available;
        public uint TargetStatus, Flags;
    }

    // DISPLAYCONFIG_MODE_INFO, read as the mode of a source.
    [StructLayout(LayoutKind.Sequential, Size = 64)]
    struct Shape
    {
        public uint Kind, Id;
        public Luid Card;
        public uint Width, Height, Format;
        public int X, Y;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct CardName
    {
        public uint Type, Size;
        public Luid Card;
        public uint Id;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 128)] public string Path;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct OpenByLuid
    {
        public Luid Card;
        public uint Handle;
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct OpenByName
    {
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string Name;
        public uint Handle;
        public Luid Card;
        public uint Source;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Question
    {
        public uint Adapter, Device, Type, Flags;
        public IntPtr Data;
        public uint DataSize, Context;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "EnumDisplayDevicesW")]
    static extern bool EnumDisplayDevices(string device, uint index, ref Device found, uint flags);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "EnumDisplaySettingsW")]
    static extern bool EnumDisplaySettings(string device, int index, ref Mode mode);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "ChangeDisplaySettingsExW")]
    static extern int ChangeDisplaySettingsEx(string device, ref Mode mode, IntPtr window, uint flags, IntPtr more);
    [DllImport("user32.dll")]
    static extern int GetDisplayConfigBufferSizes(uint flags, out uint routes, out uint shapes);
    [DllImport("user32.dll")]
    static extern int QueryDisplayConfig(uint flags, ref uint routes, [Out] Route[] r, ref uint shapes, [Out] Shape[] s, IntPtr topology);
    [DllImport("user32.dll")]
    static extern int SetDisplayConfig(uint routes, [In] Route[] r, uint shapes, [In] Shape[] s, uint flags);
    [DllImport("user32.dll")]
    static extern int DisplayConfigGetDeviceInfo(ref CardName name);
    [DllImport("user32.dll")]
    static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
    [DllImport("user32.dll")]
    static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("gdi32.dll")]
    static extern int D3DKMTOpenAdapterFromLuid(ref OpenByLuid open);
    [DllImport("gdi32.dll", CharSet = CharSet.Unicode)]
    static extern int D3DKMTOpenAdapterFromGdiDisplayName(ref OpenByName open);
    [DllImport("gdi32.dll")]
    static extern int D3DKMTEscape(ref Question question);
    [DllImport("gdi32.dll")]
    static extern int D3DKMTCloseAdapter(ref uint handle);

    // ---- The log ----------------------------------------------------------------

    static string log;
    static int lines;

    static void Note(string text, params object[] parts)
    {
        // Enough to see what happened, without filling the disk.
        if (log == null || lines++ > 2000) return;
        try { File.AppendAllText(log, DateTime.Now.ToString("HH:mm:ss ") + string.Format(text, parts) + "\r\n"); }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    // ---- The displays -----------------------------------------------------------

    static bool Ours(string id)
    {
        return id != null && id.ToUpperInvariant().Contains(Card);
    }

    static List<Device> Devices()
    {
        var all = new List<Device>();
        for (uint i = 0; i < 64; i++)
        {
            var d = new Device { Size = Marshal.SizeOf(typeof(Device)) };
            if (!EnumDisplayDevices(null, i, ref d, 0)) break;
            all.Add(d);
        }
        return all;
    }

    /// The display of our card that shows the desktop.
    static string Name()
    {
        foreach (var d in Devices()) if (Ours(d.Id) && (d.Flags & 1) != 0) return d.Name;
        return null;
    }

    static int Query(out Route[] routes, out Shape[] shapes)
    {
        routes = new Route[0];
        shapes = new Shape[0];
        for (int i = 0; ; i++)
        {
            uint r, s;
            int e = GetDisplayConfigBufferSizes(2, out r, out s);
            if (e != 0) return e;
            routes = new Route[r];
            shapes = new Shape[s];
            e = QueryDisplayConfig(2, ref r, routes, ref s, shapes, IntPtr.Zero);
            Array.Resize(ref routes, e == 0 ? (int)r : 0);
            Array.Resize(ref shapes, e == 0 ? (int)s : 0);
            // 122: a display came in between.
            if (e != 122 || i == 3) return e;
        }
    }

    static string PathOf(Luid card)
    {
        var n = new CardName { Type = 4, Size = (uint)Marshal.SizeOf(typeof(CardName)), Card = card };
        int e = DisplayConfigGetDeviceInfo(ref n);
        return e == 0 ? n.Path : "error " + e;
    }

    static void Describe()
    {
        int i = 0;
        foreach (var d in Devices()) Note("display {0}: {1}, {2}, flags {3:x}, {4}", i++, d.Name, d.Text, d.Flags, d.Id);
        if (i == 0) Note("no displays");
        Route[] routes;
        Shape[] shapes;
        Note("active routes: result {0}", Query(out routes, out shapes));
        foreach (var r in routes)
        {
            Note("route: source {0} mode {1}, target {2} mode {3}, flags {4:x}, {5}", r.SourceId, r.SourceMode, r.TargetId, r.TargetMode, r.Flags, PathOf(r.SourceCard));
            if (r.SourceMode < shapes.Length) Note("  {0} x {1}", shapes[r.SourceMode].Width, shapes[r.SourceMode].Height);
        }
    }

    // ---- The driver -------------------------------------------------------------

    static uint Open()
    {
        Route[] routes;
        Shape[] shapes;
        Query(out routes, out shapes);
        foreach (var r in routes)
        {
            if (!Ours(PathOf(r.SourceCard))) continue;
            var o = new OpenByLuid { Card = r.SourceCard };
            int e = D3DKMTOpenAdapterFromLuid(ref o);
            if (e == 0) return o.Handle;
            Note("opening the card by its number: {0:x}", e);
        }
        string name = Name();
        if (name == null) return 0;
        var n = new OpenByName { Name = name };
        int f = D3DKMTOpenAdapterFromGdiDisplayName(ref n);
        if (f == 0) return n.Handle;
        Note("opening {0}: {1:x}", name, f);
        return 0;
    }

    /// Asks the driver which size the other side wants: two numbers of 16 bits.
    static bool Wanted(uint card, out int width, out int height)
    {
        width = height = 0;
        IntPtr data = Marshal.AllocHGlobal(8);
        try
        {
            Marshal.WriteInt16(data, 0, 1);
            Marshal.WriteInt16(data, 2, 4);
            Marshal.WriteInt32(data, 4, 0);
            var q = new Question { Adapter = card, Data = data, DataSize = 8 };
            int e = D3DKMTEscape(ref q);
            if (e != 0)
            {
                Note("asking the driver: {0:x}", e);
                return false;
            }
            width = (ushort)Marshal.ReadInt16(data, 4);
            height = (ushort)Marshal.ReadInt16(data, 6);
            return true;
        }
        finally { Marshal.FreeHGlobal(data); }
    }

    // ---- The size ---------------------------------------------------------------

    static bool Shows(int width, int height)
    {
        Route[] routes;
        Shape[] shapes;
        if (Query(out routes, out shapes) == 0)
        {
            foreach (var r in routes)
                if (r.SourceMode < shapes.Length && Ours(PathOf(r.SourceCard)))
                    return shapes[r.SourceMode].Width == width && shapes[r.SourceMode].Height == height;
        }
        string name = Name();
        var m = new Mode { Size = (ushort)Marshal.SizeOf(typeof(Mode)) };
        return name != null && EnumDisplaySettings(name, -1, ref m) && m.Width == width && m.Height == height;
    }

    /// Windows asks the driver for its sizes again when it gets a whole
    /// arrangement of displays. Its list of sizes would still be the old one.
    static int Arrange(int width, int height, bool freeSignal)
    {
        Route[] routes;
        Shape[] shapes;
        int e = Query(out routes, out shapes);
        if (e != 0) return e;
        bool found = false;
        for (int i = 0; i < routes.Length; i++)
        {
            uint at = routes[i].SourceMode;
            if (at >= shapes.Length || !Ours(PathOf(routes[i].SourceCard))) continue;
            shapes[at].Width = (uint)width;
            shapes[at].Height = (uint)height;
            if (freeSignal) routes[i].TargetMode = NoMode;
            found = true;
        }
        // Apply this arrangement, let Windows adjust it, and remember it.
        return found ? SetDisplayConfig((uint)routes.Length, routes, (uint)shapes.Length, shapes, 0x80 | 0x20 | 0x400 | 0x200) : -1;
    }

    static int Choose(int width, int height)
    {
        string name = Name();
        var m = new Mode { Size = (ushort)Marshal.SizeOf(typeof(Mode)) };
        if (name == null || !EnumDisplaySettings(name, -1, ref m)) return -1;
        m.Width = (uint)width;
        m.Height = (uint)height;
        m.Fields = 0x80000 | 0x100000;
        return ChangeDisplaySettingsEx(name, ref m, IntPtr.Zero, 1, IntPtr.Zero);
    }

    /// Windows takes no new size from a program while the screen is locked.
    static bool Locked()
    {
        IntPtr desktop = OpenInputDesktop(0, false, 1);
        if (desktop == IntPtr.Zero) return true;
        CloseDesktop(desktop);
        return false;
    }

    static bool Apply(int width, int height)
    {
        if (Shows(width, height)) return true;
        for (int way = 1; way <= 3; way++)
        {
            int e = way == 3 ? Choose(width, height) : Arrange(width, height, way == 2);
            bool ok = Shows(width, height);
            Note("{0} x {1}, way {2}: result {3}, {4}", width, height, way, e, ok ? "done" : "no change");
            if (ok) return true;
        }
        return false;
    }

    static void Main()
    {
        bool first;
        using (var one = new Mutex(true, "Local\\BoxolotlScreen", out first))
        {
            if (!first) return;
            try
            {
                string folder = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Boxolotl");
                Directory.CreateDirectory(folder);
                log = Path.Combine(folder, "screen.log");
                File.WriteAllText(log, "");
            }
            catch (IOException) { log = null; }
            catch (UnauthorizedAccessException) { log = null; }
            Describe();
            Follow();
            GC.KeepAlive(one);
        }
    }

    static void Follow()
    {
        uint card = 0;
        int width = 0, height = 0, tries = 0, wait = 1000;
        for (; ; Thread.Sleep(wait))
        {
            if (card == 0 && (card = Open()) == 0)
            {
                // Large screen can be off, or the driver starts again.
                wait = 5000;
                continue;
            }
            int w, h;
            if (!Wanted(card, out w, out h))
            {
                D3DKMTCloseAdapter(ref card);
                card = 0;
                wait = 5000;
                continue;
            }
            wait = 1000;
            // Only a new wish counts, so that a size chosen in Windows stays.
            if (w == 0 || h == 0 || (w == width && h == height) || Locked()) continue;
            if (tries == 0) Note("wanted: {0} x {1}", w, h);
            if (Apply(w, h) || ++tries == 5)
            {
                width = w;
                height = h;
                tries = 0;
            }
            else wait = 2000;
        }
    }
}
