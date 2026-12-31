// Shares the clipboard of this Windows with the Mac that it runs on.
//
// The two talk through a serial port of the virtual machine, which no network
// sees. The driver of the port lets only administrators open it, so a task starts
// this program with their rights when one of them signs in. The other end is
// Boxolotl on the Mac: crates/boxolotl-clipboard has the messages and packets.
//
// "Install clipboard" builds this file with the compiler that is part of Windows,
// so it has to stay with C# 5.

using Microsoft.Win32.SafeHandles;
using System;
using System.Collections.Concurrent;
using System.Collections.Generic;
using System.ComponentModel;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading;
using System.Windows.Forms;

static class Program
{
    public const uint Version = 2;
    const string Port = @"\\.\Global\app.boxolotl.clipboard.0";

    [DllImport("kernel32.dll")]
    static extern uint WTSGetActiveConsoleSessionId();

    // ---- The log ----------------------------------------------------------------

    static readonly object gate = new object();
    static string log, last;
    static int lines;

    /// Never notes what was copied, only that something was.
    public static void Note(string text, params object[] parts)
    {
        lock (gate)
        {
            string s = string.Format(text, parts);
            // It tries again and again, so only news is worth a line.
            if (log == null || s == last || lines++ > 5000) return;
            last = s;
            try { File.AppendAllText(log, DateTime.Now.ToString("HH:mm:ss ") + s + "\r\n"); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
    }

    /// For the log, and for pictures that someone pastes as files.
    public static string Folder = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "Boxolotl");

    static void OpenLog()
    {
        try
        {
            Directory.CreateDirectory(Folder);
            log = Path.Combine(Folder, "clipboard.log");
            File.WriteAllText(log, "");
        }
        catch (IOException) { log = null; }
        catch (UnauthorizedAccessException) { log = null; }
    }

    // Asking for it again would take milliseconds each time.
    static readonly uint session = (uint)Process.GetCurrentProcess().SessionId;

    /// With several people signed in, only the one at the machine's screen shares.
    public static bool InFront()
    {
        return WTSGetActiveConsoleSessionId() == session;
    }

    /// Another port can be named for a test.
    static void Main(string[] args)
    {
        bool first;
        using (var one = new Mutex(true, "Local\\BoxolotlClipboard" + (args.Length > 0 ? "Test" : ""), out first))
        {
            if (!first) return;
            if (args.Length > 1)
            {
                log = args[1];
                Folder = Path.GetDirectoryName(log);
            }
            else OpenLog();
            // Windows would show a message about it otherwise.
            Application.SetUnhandledExceptionMode(UnhandledExceptionMode.CatchException);
            Application.ThreadException += delegate(object s, ThreadExceptionEventArgs e) { Note("error: {0}", e.Exception); };
            var board = new Board();
            var talk = new Talk(args.Length > 0 ? args[0] : Port, board);
            board.Follow(talk.Changed);
            var t = new Thread(talk.Run) { IsBackground = true };
            t.Start();
            Application.Run();
            GC.KeepAlive(one);
        }
    }
}

// ---- The port -------------------------------------------------------------------

/// Reads and writes at the same time, one page each.
sealed class Port : IDisposable
{
    public const int Page = 4096;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true, EntryPoint = "CreateFileW")]
    static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr security, uint how, uint flags, IntPtr like);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool ReadFile(SafeFileHandle file, IntPtr data, int size, IntPtr done, IntPtr state);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool WriteFile(SafeFileHandle file, IntPtr data, int size, IntPtr done, IntPtr state);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GetOverlappedResult(SafeFileHandle file, IntPtr state, out int size, bool wait);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CancelIoEx(SafeFileHandle file, IntPtr state);

    /// Something that Windows finishes later. Its memory stays where it is.
    public sealed class Work
    {
        public readonly IntPtr Data = Marshal.AllocHGlobal(Page);
        public readonly IntPtr State = Marshal.AllocHGlobal(Marshal.SizeOf(typeof(NativeOverlapped)));
        public readonly ManualResetEvent Done = new ManualResetEvent(false);
        public bool Busy;

        public void Prepare()
        {
            Done.Reset();
            Marshal.StructureToPtr(new NativeOverlapped { EventHandle = Done.SafeWaitHandle.DangerousGetHandle() }, State, false);
        }

        public void Free()
        {
            Marshal.FreeHGlobal(Data);
            Marshal.FreeHGlobal(State);
            Done.Close();
        }
    }

    readonly SafeFileHandle file;
    public readonly Work In = new Work(), Out = new Work();

    public Port(string name)
    {
        // Read and write, for nobody else, only if it exists, and overlapped.
        file = CreateFile(name, 0xC0000000, 0, IntPtr.Zero, 3, 0x40000000, IntPtr.Zero);
        if (file.IsInvalid)
        {
            int e = Marshal.GetLastWin32Error();
            In.Free();
            Out.Free();
            throw new Win32Exception(e);
        }
    }

    static void Began(Work w, bool at_once)
    {
        int e = Marshal.GetLastWin32Error();
        // 997: it goes on in the background.
        if (!at_once && e != 997) throw new Win32Exception(e);
        w.Busy = true;
    }

    public void Read()
    {
        In.Prepare();
        Began(In, ReadFile(file, In.Data, Page, IntPtr.Zero, In.State));
    }

    public void Write(byte[] page)
    {
        Out.Prepare();
        Marshal.Copy(page, 0, Out.Data, page.Length);
        Began(Out, WriteFile(file, Out.Data, page.Length, IntPtr.Zero, Out.State));
    }

    /// How much went over, or -1 while it goes on.
    public int End(Work w)
    {
        if (!w.Busy || !w.Done.WaitOne(0)) return -1;
        int n;
        bool ok = GetOverlappedResult(file, w.State, out n, false);
        int e = Marshal.GetLastWin32Error();
        w.Busy = false;
        if (!ok) throw new Win32Exception(e);
        return n;
    }

    public void Dispose()
    {
        foreach (var w in new[] { In, Out }) if (w.Busy) CancelIoEx(file, w.State);
        // The driver may still write to memory that it has not given back. Better
        // lose a page than that.
        foreach (var w in new[] { In, Out }) if (!w.Busy || w.Done.WaitOne(2000)) w.Free();
        file.Dispose();
    }
}

// ---- What was copied --------------------------------------------------------------

/// The kinds are those of the messages.
sealed class Clip
{
    public const byte Text = 1, Html = 2, Rtf = 3, Png = 4;
    public const int Most = 32 << 20;
    public readonly SortedDictionary<byte, byte[]> Parts = new SortedDictionary<byte, byte[]>();

    public byte[] this[byte kind]
    {
        get { byte[] d; return Parts.TryGetValue(kind, out d) ? d : null; }
        set { if (value != null && value.Length > 0) Parts[kind] = value; }
    }

    /// Leaves out the largest parts until the rest is small enough.
    public bool Fit()
    {
        for (; ; )
        {
            long all = 0;
            byte largest = 0;
            foreach (var p in Parts)
            {
                all += p.Value.Length;
                if (largest == 0 || p.Value.Length > Parts[largest].Length) largest = p.Key;
            }
            if (all <= Most) return Parts.Count > 0;
            Parts.Remove(largest);
        }
    }

    public byte[] Encode()
    {
        var m = new MemoryStream();
        foreach (var p in Parts)
        {
            m.WriteByte(p.Key);
            m.Write(Bytes.Big((uint)p.Value.Length, 4), 0, 4);
            m.Write(p.Value, 0, p.Value.Length);
        }
        return m.ToArray();
    }

    public static Clip Decode(byte[] all, int at, int end)
    {
        var c = new Clip();
        while (at < end)
        {
            if (end - at < 5) throw new InvalidDataException("a broken clip");
            byte kind = all[at];
            uint size = Bytes.Number(all, at + 1, 4);
            at += 5;
            if (size > end - at) throw new InvalidDataException("a broken clip");
            // A newer Boxolotl may know more kinds.
            if (kind >= Text && kind <= Png) c[kind] = Bytes.Cut(all, at, (int)size);
            at += (int)size;
        }
        return c;
    }

    public override string ToString()
    {
        var s = new List<string>();
        foreach (var p in Parts) s.Add(new[] { "?", "text", "HTML", "RTF", "PNG" }[p.Key] + " " + p.Value.Length);
        return string.Join(", ", s) + " bytes";
    }
}

static class Bytes
{
    public static byte[] Big(uint n, int size)
    {
        var b = new byte[size];
        for (int i = size - 1; i >= 0; i--, n >>= 8) b[i] = (byte)n;
        return b;
    }

    public static uint Number(byte[] b, int at, int size)
    {
        uint n = 0;
        for (int i = 0; i < size; i++) n = n << 8 | b[at + i];
        return n;
    }

    public static byte[] Cut(byte[] b, int at, int size)
    {
        var c = new byte[size];
        Buffer.BlockCopy(b, at, c, 0, size);
        return c;
    }

    public static byte[] Join(params byte[][] all)
    {
        var m = new MemoryStream();
        foreach (var b in all) m.Write(b, 0, b.Length);
        return m.ToArray();
    }
}

/// Between the forms that Windows and macOS use.
static class Forms
{
    static readonly Encoding Strict = new UTF8Encoding(false, true);
    const string Begin = "<!--StartFragment-->", Finish = "<!--EndFragment-->";

    public static byte[] TextFrom(byte[] wide)
    {
        if (wide == null) return null;
        string s = Encoding.Unicode.GetString(wide);
        int end = s.IndexOf('\0');
        return Encoding.UTF8.GetBytes((end < 0 ? s : s.Substring(0, end)).Replace("\r\n", "\n"));
    }

    public static byte[] TextTo(byte[] text)
    {
        if (text == null) return null;
        string s = Encoding.UTF8.GetString(text).Replace("\r\n", "\n").Replace("\n", "\r\n");
        return Encoding.Unicode.GetBytes(s + "\0");
    }

    /// Windows puts a few lines in front, which say where the HTML is.
    public static byte[] HtmlFrom(byte[] all)
    {
        if (all == null) return null;
        string head = Encoding.ASCII.GetString(all, 0, Math.Min(all.Length, 1024));
        foreach (var part in new[] { "HTML", "Fragment" })
        {
            var a = Regex.Match(head, "Start" + part + ":\\s*(\\d{1,10})");
            var b = Regex.Match(head, "End" + part + ":\\s*(\\d{1,10})");
            if (!a.Success || !b.Success) continue;
            long from = long.Parse(a.Groups[1].Value), to = Math.Min(long.Parse(b.Groups[1].Value), all.Length);
            if (from >= to) continue;
            // Programs on a Mac guess another encoding when nothing says which.
            return Bytes.Join(Encoding.ASCII.GetBytes("<meta charset=\"utf-8\">"), Bytes.Cut(all, (int)from, (int)(to - from)));
        }
        return null;
    }

    public static byte[] HtmlTo(byte[] html)
    {
        if (html == null) return null;
        string s;
        try { s = Strict.GetString(html); }
        catch (ArgumentException) { return null; }
        int from = s.IndexOf(Begin, StringComparison.OrdinalIgnoreCase), to = s.LastIndexOf(Finish, StringComparison.OrdinalIgnoreCase);
        if (from < 0 || to < from)
        {
            // A whole document, or only a piece of one.
            var body = Regex.Match(s, "<body(\\s[^>]*)?>", RegexOptions.IgnoreCase);
            from = body.Success ? body.Index + body.Length : 0;
            to = body.Success ? s.LastIndexOf("</body", StringComparison.OrdinalIgnoreCase) : s.Length;
            if (to < from) to = s.Length;
            string before = s.Substring(0, from), after = s.Substring(to);
            if (!body.Success)
            {
                before = "<html><body>\r\n";
                after = "\r\n</body></html>";
            }
            s = before + Begin + s.Substring(from, to - from) + Finish + after;
            from = before.Length;
            to = s.Length - after.Length - Finish.Length;
        }
        const string Head = "Version:0.9\r\nStartHTML:{0:D10}\r\nEndHTML:{1:D10}\r\nStartFragment:{2:D10}\r\nEndFragment:{3:D10}\r\n";
        int start = string.Format(Head, 0, 0, 0, 0).Length;
        int first = start + Encoding.UTF8.GetByteCount(s.Substring(0, from + Begin.Length));
        int last = start + Encoding.UTF8.GetByteCount(s.Substring(0, to));
        int end = start + Encoding.UTF8.GetByteCount(s);
        return Encoding.UTF8.GetBytes(string.Format(Head, start, end, first, last) + s + "\0");
    }

    public static byte[] RtfFrom(byte[] rtf)
    {
        if (rtf == null) return null;
        int end = Array.IndexOf(rtf, (byte)0);
        return end < 0 ? rtf : Bytes.Cut(rtf, 0, end);
    }

    /// A picture as Windows keeps it is a file without its first 14 bytes.
    public static byte[] PngFrom(byte[] dib)
    {
        if (dib == null || dib.Length < 40) return null;
        int head = BitConverter.ToInt32(dib, 0), bits = BitConverter.ToInt16(dib, 14);
        int kind = BitConverter.ToInt32(dib, 16), colors = BitConverter.ToInt32(dib, 32);
        if (head < 40 || head > dib.Length || colors < 0 || colors > 256) return null;
        if (colors == 0 && bits <= 8) colors = 1 << bits;
        int at = 14 + head + (bits <= 8 ? colors * 4 : 0) + (head > 40 ? 0 : kind == 3 ? 12 : kind == 6 ? 16 : 0);
        var file = new MemoryStream();
        file.Write(new[] { (byte)'B', (byte)'M' }, 0, 2);
        file.Write(BitConverter.GetBytes(14 + dib.Length), 0, 4);
        file.Write(new byte[4], 0, 4);
        file.Write(BitConverter.GetBytes(at), 0, 4);
        file.Write(dib, 0, dib.Length);
        file.Position = 0;
        return Png(file);
    }

    static byte[] Png(Stream file)
    {
        using (var picture = new Bitmap(file))
        {
            // Cameras note how they were held. 274 is that note.
            if (Array.IndexOf(picture.PropertyIdList, 274) >= 0)
            {
                int turned = BitConverter.ToUInt16(picture.GetPropertyItem(274).Value, 0);
                var turns = new[]
                {
                    RotateFlipType.RotateNoneFlipX, RotateFlipType.Rotate180FlipNone, RotateFlipType.Rotate180FlipX,
                    RotateFlipType.Rotate90FlipX, RotateFlipType.Rotate90FlipNone, RotateFlipType.Rotate270FlipX,
                    RotateFlipType.Rotate270FlipNone,
                };
                if (turned >= 2 && turned <= 8)
                {
                    picture.RotateFlip(turns[turned - 2]);
                    picture.RemovePropertyItem(274);
                }
            }
            var png = new MemoryStream();
            picture.Save(png, ImageFormat.Png);
            return png.ToArray();
        }
    }

    /// Whoever copies the file of a picture means the picture. `drop` is a
    /// DROPFILES: where the names begin, a place, and whether they are Unicode.
    public static byte[] PngOfFile(byte[] drop)
    {
        if (drop == null || drop.Length < 22 || BitConverter.ToInt32(drop, 16) == 0) return null;
        int at = BitConverter.ToInt32(drop, 0);
        if (at < 20 || at >= drop.Length) return null;
        var names = Encoding.Unicode.GetString(drop, at, drop.Length - at).Split('\0');
        // One name, and an empty one that ends the list.
        if (names.Length < 2 || names[1].Length > 0) return null;
        // Nothing from a network: this program would sign in there.
        if (!Regex.IsMatch(names[0], @"^[A-Za-z]:\\.*\.(png|jpe?g|gif|bmp|tiff?)$", RegexOptions.IgnoreCase | RegexOptions.Singleline)) return null;
        var file = new FileInfo(names[0]);
        if (!file.Exists || file.Length > 4L * Clip.Most) return null;
        var all = File.ReadAllBytes(file.FullName);
        return all.Length > 8 && Bytes.Number(all, 0, 4) == 0x89504E47 ? all : Png(new MemoryStream(all));
    }

    /// Writes it to a file, and returns the DROPFILES for that.
    public static byte[] FileOf(byte[] png)
    {
        var folder = Directory.CreateDirectory(Path.Combine(Program.Folder, "Pictures"));
        // Whoever pasted an earlier one may still be reading it.
        foreach (var old in folder.GetFiles("Picture from Mac *.png"))
        {
            if (DateTime.UtcNow - old.LastWriteTimeUtc < TimeSpan.FromHours(1)) continue;
            try { old.Delete(); }
            catch (IOException) { }
            catch (UnauthorizedAccessException) { }
        }
        string name = DateTime.Now.ToString("'Picture from Mac 'yyyy-MM-dd HH.mm.ss", CultureInfo.InvariantCulture);
        string file = Path.Combine(folder.FullName, name + ".png");
        for (int i = 2; File.Exists(file); i++) file = Path.Combine(folder.FullName, name + " (" + i + ").png");
        File.WriteAllBytes(file, png);
        var head = new byte[20];
        head[0] = 20;
        head[16] = 1;
        return Bytes.Join(head, Encoding.Unicode.GetBytes(file + "\0\0"));
    }

    /// For the many programs that do not know PNG. They have no transparency
    /// either, so what is behind the picture gets white.
    public static byte[] DibFrom(byte[] png)
    {
        if (png == null) return null;
        using (var picture = new Bitmap(new MemoryStream(png)))
        using (var flat = new Bitmap(picture.Width, picture.Height, PixelFormat.Format24bppRgb))
        {
            if (picture.HorizontalResolution > 0) flat.SetResolution(picture.HorizontalResolution, picture.VerticalResolution);
            using (var g = Graphics.FromImage(flat))
            {
                g.Clear(Color.White);
                g.InterpolationMode = InterpolationMode.NearestNeighbor;
                g.PixelOffsetMode = PixelOffsetMode.Half;
                g.DrawImage(picture, new Rectangle(0, 0, flat.Width, flat.Height), 0, 0, picture.Width, picture.Height, GraphicsUnit.Pixel);
            }
            var file = new MemoryStream();
            flat.Save(file, ImageFormat.Bmp);
            return Bytes.Cut(file.GetBuffer(), 14, (int)file.Length - 14);
        }
    }
}

// ---- The clipboard of Windows -------------------------------------------------------

/// A window that nobody sees. Windows wants one for the clipboard.
sealed class Board : Form
{
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool AddClipboardFormatListener(IntPtr window);
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool OpenClipboard(IntPtr window);
    [DllImport("user32.dll")]
    static extern bool CloseClipboard();
    [DllImport("user32.dll", SetLastError = true)]
    static extern bool EmptyClipboard();
    [DllImport("user32.dll")]
    static extern IntPtr GetClipboardOwner();
    [DllImport("user32.dll")]
    static extern bool IsClipboardFormatAvailable(uint format);
    [DllImport("user32.dll", SetLastError = true)]
    static extern IntPtr GetClipboardData(uint format);
    [DllImport("user32.dll", SetLastError = true)]
    static extern IntPtr SetClipboardData(uint format, IntPtr data);
    [DllImport("user32.dll")]
    static extern uint EnumClipboardFormats(uint after);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, EntryPoint = "GetClipboardFormatNameW")]
    static extern int GetClipboardFormatName(uint format, StringBuilder name, int size);
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true, EntryPoint = "RegisterClipboardFormatW")]
    static extern uint RegisterClipboardFormat(string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr GlobalAlloc(uint flags, UIntPtr size);
    [DllImport("kernel32.dll")]
    static extern IntPtr GlobalFree(IntPtr data);
    [DllImport("kernel32.dll")]
    static extern IntPtr GlobalLock(IntPtr data);
    [DllImport("kernel32.dll")]
    static extern bool GlobalUnlock(IntPtr data);
    [DllImport("kernel32.dll")]
    static extern UIntPtr GlobalSize(IntPtr data);

    const uint Dib = 8, Wide = 13, Files = 15;
    static readonly uint Html = RegisterClipboardFormat("HTML Format"), Rtf = RegisterClipboardFormat("Rich Text Format");
    static readonly uint Png = RegisterClipboardFormat("PNG");
    /// Password managers mark with these what should stay on this computer.
    static readonly uint Exclude = RegisterClipboardFormat("ExcludeClipboardContentFromMonitorProcessing");
    static readonly uint Ignore = RegisterClipboardFormat("Clipboard Viewer Ignore");
    static readonly uint Upload = RegisterClipboardFormat("CanUploadToCloudClipboard");

    Action changed;
    int changes, puts;
    /// The picture on the clipboard, for programs that want a file.
    byte[] asFile;

    /// Grows with every copy that is not from the Mac.
    public int Changes { get { return Thread.VolatileRead(ref changes); } }

    /// Calls `then` after every copy in this Windows.
    public void Follow(Action then)
    {
        changed = then;
        // This also makes the window, which stays hidden.
        if (!AddClipboardFormatListener(Handle)) Program.Note("the clipboard cannot be watched: {0}", Marshal.GetLastWin32Error());
    }

    protected override void WndProc(ref Message m)
    {
        // WM_CLIPBOARDUPDATE. What came from the Mac is still ours.
        if (m.Msg == 0x031D && GetClipboardOwner() != Handle)
        {
            Interlocked.Increment(ref changes);
            changed();
        }
        // WM_RENDERFORMAT: a program waits for the file.
        if (m.Msg == 0x0305 && m.WParam == (IntPtr)Files && asFile != null)
        {
            Try("the file of a picture", delegate { Set(Files, Forms.FileOf(asFile)); });
            return;
        }
        // WM_DESTROYCLIPBOARD: something else was copied.
        if (m.Msg == 0x0307) asFile = null;
        base.WndProc(ref m);
    }

    /// Only one program at a time may use the clipboard, for a moment.
    bool Open()
    {
        for (int i = 0; i < 20; i++)
        {
            if (OpenClipboard(Handle)) return true;
            Thread.Sleep(25);
        }
        Program.Note("another program keeps the clipboard");
        return false;
    }

    static byte[] Get(uint format, long most)
    {
        IntPtr data = IsClipboardFormatAvailable(format) ? GetClipboardData(format) : IntPtr.Zero;
        IntPtr at = data == IntPtr.Zero ? IntPtr.Zero : GlobalLock(data);
        if (at == IntPtr.Zero) return null;
        try
        {
            ulong size = GlobalSize(data).ToUInt64();
            if (size == 0 || size > (ulong)most) return null;
            var b = new byte[size];
            Marshal.Copy(at, b, 0, b.Length);
            return b;
        }
        finally { GlobalUnlock(data); }
    }

    static void Set(uint format, byte[] b)
    {
        if (b == null) return;
        IntPtr data = GlobalAlloc(2, new UIntPtr((uint)b.Length));
        IntPtr at = data == IntPtr.Zero ? IntPtr.Zero : GlobalLock(data);
        if (at != IntPtr.Zero)
        {
            Marshal.Copy(b, 0, at, b.Length);
            GlobalUnlock(data);
            // Windows owns it from now on.
            if (SetClipboardData(format, data) != IntPtr.Zero) return;
        }
        Program.Note("Windows did not take format {0}: {1}", format, Marshal.GetLastWin32Error());
        if (data != IntPtr.Zero) GlobalFree(data);
    }

    /// The names of everything that was copied, for the log. Never the content.
    static string Formats()
    {
        var all = new List<string>();
        for (uint f = 0; (f = EnumClipboardFormats(f)) != 0 && all.Count < 40;)
        {
            var name = new StringBuilder(80);
            all.Add(GetClipboardFormatName(f, name, name.Capacity) > 0 ? name.ToString() : f.ToString());
        }
        return string.Join(", ", all);
    }

    static bool Private()
    {
        if (IsClipboardFormatAvailable(Exclude) || IsClipboardFormatAvailable(Ignore)) return true;
        var b = Get(Upload, 64);
        return b != null && b.Length >= 4 && BitConverter.ToInt32(b, 0) == 0;
    }

    /// Reads what was copied and gives it to `then`, on another thread. `null` when
    /// there is nothing to share.
    public void Ask(Action<Clip> then)
    {
        BeginInvoke((Action)delegate
        {
            byte[] text = null, html = null, rtf = null, png = null, dib = null, file = null;
            string formats = "";
            if (Open())
            {
                try
                {
                    if (!Private())
                    {
                        formats = Formats();
                        text = Get(Wide, 2L * Clip.Most);
                        png = Get(Png, Clip.Most);
                        if (png == null) dib = Get(Dib, 512L << 20);
                        // With copied files, these are only their names. A
                        // screenshot can come as a picture and as a file.
                        if (IsClipboardFormatAvailable(Files))
                        {
                            if (png == null && dib == null) file = Get(Files, 1 << 20);
                        }
                        else
                        {
                            html = Get(Html, Clip.Most);
                            rtf = Get(Rtf, Clip.Most);
                        }
                    }
                }
                finally { CloseClipboard(); }
            }
            // The rest can take a while, and other programs wait for this window.
            ThreadPool.QueueUserWorkItem(delegate
            {
                var c = new Clip();
                Try("text", delegate { c[Clip.Text] = Forms.TextFrom(text); });
                Try("HTML", delegate { c[Clip.Html] = Forms.HtmlFrom(html); });
                Try("RTF", delegate { c[Clip.Rtf] = Forms.RtfFrom(rtf); });
                Try("a picture", delegate { c[Clip.Png] = png ?? Forms.PngFrom(dib) ?? Forms.PngOfFile(file); });
                bool some = c.Fit();
                if (!some && formats != "") Program.Note("nothing for the Mac in: {0}", formats);
                then(some ? c : null);
            });
        });
    }

    /// One form that a program has written badly does not spoil the others.
    static void Try(string what, Action a)
    {
        try { a(); }
        catch (Exception e) { Program.Note("{0} was left out: {1}", what, e.Message); }
    }

    /// Puts this on the clipboard, unless something newer comes first. Calls
    /// `then` in any case, on another thread.
    public void Put(Clip c, Action then)
    {
        int number = Interlocked.Increment(ref puts), before = Changes;
        ThreadPool.QueueUserWorkItem(delegate
        {
            byte[] text = null, html = null, dib = null;
            Try("text", delegate { text = Forms.TextTo(c[Clip.Text]); });
            Try("HTML", delegate { html = Forms.HtmlTo(c[Clip.Html]); });
            Try("a picture", delegate { dib = Forms.DibFrom(c[Clip.Png]); });
            BeginInvoke((Action)delegate
            {
                try
                {
                    if (number != Thread.VolatileRead(ref puts) || before != Changes)
                    {
                        Program.Note("something newer came before: {0}", c);
                        return;
                    }
                    if (!Open()) return;
                    try
                    {
                        EmptyClipboard();
                        // Programs take the first form that they know.
                        Set(Html, html);
                        Set(Rtf, c[Clip.Rtf]);
                        Set(Png, c[Clip.Png]);
                        Set(Dib, dib);
                        Set(Wide, text);
                        // The Explorer and the desktop only paste files. This one
                        // is written when a program asks for it, and not before.
                        if (text == null && c[Clip.Png] != null)
                        {
                            asFile = c[Clip.Png];
                            SetClipboardData(Files, IntPtr.Zero);
                        }
                    }
                    finally { CloseClipboard(); }
                    Program.Note("from the Mac: {0}", c);
                }
                finally { then(); }
            });
        });
    }
}

// ---- The talk -----------------------------------------------------------------------

/// Everything in here happens on one thread, which never waits for the clipboard.
sealed class Talk
{
    // Packets: BxSe, kind, number of the talk, size.
    const byte OpenTalk = 1, Opened = 2, Data = 3, Gone = 4;
    const int PacketHead = 11;
    // Messages: BxCl, kind, size.
    const byte Hello = 1, Copy = 2, Got = 3, Ping = 4;
    const int MessageHead = 9;

    static readonly byte[] PacketStart = Encoding.ASCII.GetBytes("BxSe"), MessageStart = Encoding.ASCII.GetBytes("BxCl");
    static readonly Stopwatch Clock = Stopwatch.StartNew();

    readonly string name;
    readonly Board board;
    readonly AutoResetEvent wake = new AutoResetEvent(false);

    // Of the port.
    byte[] raw = new byte[16 * Port.Page];
    int rawSize;
    readonly Queue<byte[]> packets = new Queue<byte[]>();

    // Of this talk.
    uint number;
    bool opened, known;
    byte[] body = new byte[1 << 16];
    int bodySize;
    readonly Queue<byte[]> messages = new Queue<byte[]>();
    byte[] sending;
    int sent;
    long asked, heard, said;

    // Of the clipboard.
    int copied;
    bool fresh, reading;
    int unanswered;
    Clip waiting;
    /// The talks in which something has come to the clipboard since the last look.
    readonly ConcurrentQueue<uint> placed = new ConcurrentQueue<uint>();
    readonly object answerGate = new object();
    bool answered;
    Clip answer;

    public Talk(string name, Board board)
    {
        this.name = name;
        this.board = board;
    }

    /// Something was copied in this Windows.
    public void Changed()
    {
        Interlocked.Exchange(ref copied, 1);
        wake.Set();
    }

    public void Run()
    {
        for (int pause = 1000; ; Thread.Sleep(pause))
        {
            pause = 1000;
            if (!Program.InFront()) continue;
            try
            {
                using (var port = new Port(name))
                {
                    Program.Note("the port is open");
                    Speak(port);
                }
            }
            catch (Win32Exception e)
            {
                // 2: no driver, or the clipboard is off in Boxolotl.
                Program.Note(e.NativeErrorCode == 2 ? "there is no port" : "the port: {0} ({1})", e.Message, e.NativeErrorCode);
                pause = 2000;
            }
            catch (Exception e)
            {
                Program.Note("error: {0}", e);
                pause = 5000;
            }
        }
    }

    void Speak(Port port)
    {
        rawSize = 0;
        packets.Clear();
        // An earlier helper may have ended in the middle of a packet. This fills it.
        packets.Enqueue(new byte[Port.Page]);
        Begin();
        asked = -1000;
        port.Read();
        while (Program.InFront())
        {
            var events = port.Out.Busy ? new WaitHandle[] { port.In.Done, wake, port.Out.Done } : new WaitHandle[] { port.In.Done, wake };
            WaitHandle.WaitAny(events, 500);
            int n = port.End(port.In);
            if (n > 0)
            {
                Marshal.Copy(port.In.Data, raw, rawSize, n);
                rawSize += n;
                Sort();
            }
            if (n >= 0) port.Read();
            port.End(port.Out);
            long now = Clock.ElapsedMilliseconds;
            if (opened && now - heard > 12000)
            {
                Program.Note("Boxolotl no longer answers");
                Begin();
            }
            Exchange();
            if (port.Out.Busy) continue;
            var next = Next(now);
            if (next != null)
            {
                port.Write(next);
                said = now;
            }
        }
    }

    /// Asks for a new talk. What belongs to the last one no longer matters.
    void Begin()
    {
        number = BitConverter.ToUInt32(Guid.NewGuid().ToByteArray(), 0);
        opened = known = false;
        bodySize = 0;
        messages.Clear();
        sending = null;
        asked = Clock.ElapsedMilliseconds;
    }

    static byte[] Pack(byte kind, uint talk, byte[] from, int at, int size)
    {
        return Bytes.Join(PacketStart, new[] { kind }, Bytes.Big(talk, 4), Bytes.Big((uint)size, 2), size == 0 ? new byte[0] : Bytes.Cut(from, at, size));
    }

    static byte[] Pack(byte kind, uint talk) { return Pack(kind, talk, null, 0, 0); }

    static byte[] Message(byte kind, byte[] content) { return Bytes.Join(MessageStart, new[] { kind }, Bytes.Big((uint)content.Length, 4), content); }

    /// What goes over next, if anything does.
    byte[] Next(long now)
    {
        if (packets.Count > 0) return packets.Dequeue();
        if (!opened)
        {
            if (now - asked < 1000) return null;
            asked = now;
            return Pack(OpenTalk, number);
        }
        if (sending == null)
        {
            if (messages.Count == 0 && now - said > 3000) messages.Enqueue(Message(Ping, new byte[0]));
            if (messages.Count == 0) return null;
            sending = messages.Dequeue();
            sent = 0;
        }
        int size = Math.Min(sending.Length - sent, Port.Page - PacketHead);
        var p = Pack(Data, number, sending, sent, size);
        sent += size;
        if (sent == sending.Length) sending = null;
        return p;
    }

    static bool Starts(byte[] b, int at, byte[] with)
    {
        for (int i = 0; i < with.Length; i++) if (b[at + i] != with[i]) return false;
        return true;
    }

    /// Takes the packets out of what has arrived.
    void Sort()
    {
        int at = 0;
        while (rawSize - at >= PacketHead)
        {
            int size = (int)Bytes.Number(raw, at + 9, 2);
            if (!Starts(raw, at, PacketStart) || size > Port.Page - PacketHead)
            {
                at++;
                continue;
            }
            if (rawSize - at < PacketHead + size) break;
            byte kind = raw[at + 4];
            bool ours = Bytes.Number(raw, at + 5, 4) == number;
            int from = at + PacketHead;
            at = from + size;
            if (!ours) continue;
            if (kind == Opened && !opened)
            {
                opened = true;
                heard = said = Clock.ElapsedMilliseconds;
                messages.Enqueue(Message(Hello, Bytes.Big(Program.Version, 4)));
                // What was on its way may be lost.
                if (unanswered > 0) fresh = true;
                unanswered = 0;
            }
            else if (kind == Data && opened)
            {
                heard = Clock.ElapsedMilliseconds;
                if (bodySize + size > body.Length) Array.Resize(ref body, Math.Max(2 * body.Length, bodySize + size));
                Buffer.BlockCopy(raw, from, body, bodySize, size);
                bodySize += size;
                try { Listen(); }
                catch (InvalidDataException e)
                {
                    Program.Note("Boxolotl sent {0}", e.Message);
                    packets.Enqueue(Pack(Gone, number));
                    Begin();
                }
            }
            else if (kind == Gone)
            {
                Program.Note("Boxolotl has ended the talk");
                Begin();
            }
        }
        rawSize -= at;
        Buffer.BlockCopy(raw, at, raw, 0, rawSize);
    }

    /// Takes the messages out of the talk.
    void Listen()
    {
        int at = 0;
        while (bodySize - at >= MessageHead)
        {
            uint size = Bytes.Number(body, at + 5, 4);
            if (!Starts(body, at, MessageStart) || size > Clip.Most + 20) throw new InvalidDataException("something else than a clipboard");
            if (bodySize - at < MessageHead + size) break;
            byte kind = body[at + 4];
            int from = at + MessageHead;
            at = from + (int)size;
            if (kind != Hello && !known) throw new InvalidDataException("no greeting");
            if (kind == Hello)
            {
                known = true;
                Program.Note("connected to Boxolotl");
            }
            else if (kind == Copy)
            {
                Arrived(Clip.Decode(body, from, at));
            }
            else if (kind == Got && unanswered > 0) unanswered--;
        }
        // Most packets only add to a message.
        if (at == 0) return;
        bodySize -= at;
        Buffer.BlockCopy(body, at, body, 0, bodySize);
        // A large one does not come every day.
        if (body.Length > 1 << 22 && bodySize < 1 << 16) Array.Resize(ref body, 1 << 16);
    }

    void Arrived(Clip c)
    {
        // It left before the Mac saw what this end has just sent, and the Mac takes
        // that. Without this, the two would change places.
        if (unanswered > 0 || c.Parts.Count == 0) Took();
        // The same, if there turns out to be something to send.
        else if (fresh || reading) Wait(c);
        else Put(c);
    }

    /// Tells the Mac that a copy is where it belongs, or no longer matters. The
    /// Mac waits for that before it pastes.
    void Took() { messages.Enqueue(Message(Got, new byte[0])); }

    void Wait(Clip c)
    {
        if (waiting != null) Took();
        waiting = c;
    }

    void Put(Clip c)
    {
        uint mine = number;
        board.Put(c, delegate
        {
            placed.Enqueue(mine);
            wake.Set();
        });
    }

    /// Sends what was copied here.
    void Exchange()
    {
        if (Interlocked.Exchange(ref copied, 0) != 0) fresh = true;
        uint talk;
        while (placed.TryDequeue(out talk)) if (talk == number) Took();
        bool done;
        Clip c;
        lock (answerGate)
        {
            done = answered;
            c = answer;
            answered = false;
            answer = null;
        }
        if (done)
        {
            reading = false;
            // Something newer came, or nobody was there to get it.
            if (!known) fresh |= c != null;
            else if (!fresh && c != null)
            {
                messages.Enqueue(Message(Copy, c.Encode()));
                unanswered++;
                Wait(null);
                Program.Note("to the Mac: {0}", c);
            }
        }
        if (fresh && known && !reading && messages.Count == 0 && sending == null)
        {
            fresh = false;
            reading = true;
            board.Ask(delegate(Clip read)
            {
                lock (answerGate)
                {
                    answered = true;
                    answer = read;
                }
                wake.Set();
            });
        }
        if (waiting != null && !fresh && !reading)
        {
            Put(waiting);
            waiting = null;
        }
    }
}
