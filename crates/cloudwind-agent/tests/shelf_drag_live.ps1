param(
    [string]$Exe = 'target/release/cloudwind.exe',
    [int]$LanPort = 47945,
    [int]$DashboardPort = 47946
)

# Run with Windows PowerShell in an interactive desktop session.
# Python 3 is used to verify the payload persisted in the disposable SQLite store.
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path $Exe).Path
Add-Type -AssemblyName System.Windows.Forms
Add-Type -ReferencedAssemblies System.Windows.Forms,System.Drawing -TypeDefinition @'
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

public class ShelfDragFixture : Form {
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr hwnd);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] static extern short GetAsyncKeyState(int key);
    [DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
    [DllImport("user32.dll")] static extern void mouse_event(uint flags, int x, int y, int data, UIntPtr extra);
    DataObject pendingDrag;
    DragDropEffects dragResult;
    int presses;

    protected override void WndProc(ref Message message) {
        if (message.Msg == 0x201 || message.Msg == 0xa1)
            presses++;
        base.WndProc(ref message);
    }

    protected override void OnMouseDown(MouseEventArgs e) {
        if (e.Button == MouseButtons.Left && pendingDrag != null) {
            var data = pendingDrag;
            pendingDrag = null;
            dragResult = DoDragDrop(data, DragDropEffects.Copy);
        }
        base.OnMouseDown(e);
    }

    public static IntPtr Shelf(int pid) {
        var hwnd = IntPtr.Zero;
        while ((hwnd = FindWindowEx(IntPtr.Zero, hwnd, null, "Perch Shelf")) != IntPtr.Zero) {
            int owner;
            GetWindowThreadProcessId(hwnd, out owner);
            if (owner == pid) return hwnd;
        }
        return IntPtr.Zero;
    }

    public static void Key(byte key, bool down) {
        keybd_event(key, 0, down ? 0u : 2u, UIntPtr.Zero);
    }

    public static void Button(bool down) {
        mouse_event(down ? 2u : 4u, 0, 0, 0, UIntPtr.Zero);
    }

    public static void MoveTo(int x, int y) {
        Cursor.Position = new Point(x, y);
    }

    public static void Pump(int milliseconds) {
        var deadline = System.Diagnostics.Stopwatch.StartNew();
        while (deadline.ElapsedMilliseconds < milliseconds) {
            Application.DoEvents();
            Thread.Sleep(10);
        }
    }

    public void VerifyCaptionDrag(int pid) {
        var before = Location;
        var screen = Screen.FromHandle(Handle).Bounds;
        int x = Left + Width / 2, y = Top + 12;
        var input = new Thread(() => {
            try {
                Thread.Sleep(200);
                MoveTo(x + 20, y - 12);
                Thread.Sleep(140);
                MoveTo(screen.Left + screen.Width / 2, screen.Top + 45);
                Thread.Sleep(140);
                MoveTo(screen.Left + screen.Width / 2, screen.Top);
                Thread.Sleep(500);
            } finally {
                Button(false);
            }
        });
        MoveTo(x, y);
        Pump(60);
        Button(true);
        input.Start();
        Pump(1300);
        input.Join();
        if (Location == before && !IsZoomed(Handle))
            throw new Exception("The fixture caption drag did not move the window.");
        if (IsWindowVisible(Shelf(pid)))
            throw new Exception("A caption drag opened the shelf.");
        WindowState = FormWindowState.Maximized;
        Pump(300);
        var point = new Point(screen.Left + screen.Width / 2, screen.Top);
        if (WindowFromPoint(point) != Handle)
            throw new Exception("The idle hot zone blocked the outer row of a maximized window.");
        MoveTo(point.X, point.Y);
        int beforeClick = presses;
        Button(true);
        Button(false);
        Pump(150);
        if (presses != beforeClick + 1)
            throw new Exception("The maximized window did not receive the outer-row click.");
        WindowState = FormWindowState.Normal;
        Location = before;
        Pump(300);
    }

    public DragDropEffects Drag(int pid, string file, string text, string scenario) {
        var data = new DataObject();
        if (file != null && file.Length != 0)
            data.SetData(DataFormats.FileDrop, false, new[] { file });
        else if (scenario == "bitmap") {
            var png = new MemoryStream();
            using (var image = new Bitmap(2, 2)) {
                image.SetPixel(0, 0, Color.Blue);
                image.Save(png, ImageFormat.Png);
            }
            png.Position = 0;
            data.SetData("PNG", false, png);
        }
        else
            data.SetData(DataFormats.UnicodeText, false, text);

        var screen = Screen.FromHandle(Handle).Bounds;
        int center = screen.Left + screen.Width / 2;
        int top = screen.Top;
        // The shelf canvas is 992 logical px wide. Derive physical positions using
        // the fixture's monitor DPI so the test also works above 100%.
        float scale;
        using (var graphics = CreateGraphics()) { scale = graphics.DpiX / 96; }
        // Drop targets: History, then the seeded Work category, with Quick Send on the right.
        int targetX = center - (int)((scenario == "history" ? 376 : 255) * scale);
        if (scenario == "quick-send") targetX = center + (int)(300 * scale);
        int targetY = top + (int)(105 * scale);
        int wideX = center + (int)(405 * scale);
        int wideY = top + (int)(80 * scale);
        var origin = PointToScreen(new Point(55, 65));
        Exception inputFailure = null;
        var input = new Thread(() => {
            try {
                Thread.Sleep(250);
                if (scenario == "already-open") {
                    // Enter through the browse body, away from the hot-zone strip.
                    MoveTo(center, targetY);
                } else if (scenario == "left-edge") {
                    MoveTo(screen.Left, screen.Top + screen.Height / 2);
                } else {
                    // Jump to the outer row without traversing the old inset strip.
                    MoveTo(center, top);
                }
                Thread.Sleep(100);
                MoveTo(Cursor.Position.X + (scenario == "left-edge" ? 0 : 3),
                    Cursor.Position.Y + (scenario == "left-edge" ? 3 : 0));
                Thread.Sleep(350);
                var shelf = Shelf(pid);
                if (shelf == IntPtr.Zero || !IsWindowVisible(shelf) ||
                    WindowFromPoint(new Point(wideX, wideY)) != shelf)
                    throw new Exception("The drag view did not open for " + scenario +
                        " (shelf " + shelf + ", under cursor " + WindowFromPoint(Cursor.Position) +
                        ", left button " + GetAsyncKeyState(1) + ")");

                if (scenario == "leave") {
                    MoveTo(origin.X, origin.Y);
                    Thread.Sleep(950);
                    if (IsWindowVisible(shelf))
                        throw new Exception("The shelf stayed open after leaving during a drag.");
                    return;
                }
                MoveTo(targetX, targetY);
                Thread.Sleep(280);
                MoveTo(targetX + 3, targetY);
                Thread.Sleep(80);
                if (scenario == "escape") {
                    Key(27, true);
                    Thread.Sleep(70);
                    Key(27, false);
                }
            } catch (Exception error) {
                inputFailure = error;
            } finally {
                Button(false);
            }
        });
        pendingDrag = data;
        dragResult = DragDropEffects.None;
        MoveTo(origin.X, origin.Y);
        Pump(80);
        Button(true);
        input.Start();
        Pump(2100);
        input.Join();
        if (pendingDrag != null) throw new Exception("The OLE source did not receive the mouse press.");
        if (inputFailure != null) throw inputFailure;
        return dragResult;
    }
}
'@

function Assert-Live($Condition, $Message) {
    if (!$Condition) { throw $Message }
}

function Open-Browse {
    foreach ($key in 17,18,16,74) { [ShelfDragFixture]::Key($key, $true) }
    foreach ($key in 74,16,18,17) { [ShelfDragFixture]::Key($key, $false) }
    [ShelfDragFixture]::Pump(600)
    Assert-Live ([ShelfDragFixture]::IsWindowVisible([ShelfDragFixture]::Shelf($agent.Id))) 'Browse hotkey did not open'
}

function Close-Browse {
    [ShelfDragFixture]::Key(27, $true)
    [ShelfDragFixture]::Pump(60)
    [ShelfDragFixture]::Key(27, $false)
    [ShelfDragFixture]::Pump(450)
    Assert-Live (![ShelfDragFixture]::IsWindowVisible([ShelfDragFixture]::Shelf($agent.Id))) 'Shelf did not close'
}

$temp = Join-Path $env:TEMP ("cloudwind-shelf-ole-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path "$temp/inbox" | Out-Null
$config = "$temp/config.json"
& $Exe --config $config init | Out-Null
Assert-Live ($LASTEXITCODE -eq 0) 'Could not initialize the disposable agent'
$settings = Get-Content $config -Raw | ConvertFrom-Json
$settings | Add-Member -Force NoteProperty files_dir "$temp/files"
$settings | Add-Member -Force NoteProperty receive_dir "$temp/received"
$settings | Add-Member -Force NoteProperty shelf @{
    hotkey = 'Ctrl+Alt+Shift+J'
    hot_zone_enabled = $true
    hover_open_enabled = $false
    auto_reveal = $false
}
$settings | ConvertTo-Json -Depth 10 | Set-Content $config -Encoding Ascii

$dpi = [ShelfDragFixture]::SetThreadDpiAwarenessContext([IntPtr](-4))
$pointer = [System.Windows.Forms.Cursor]::Position
$foreground = [ShelfDragFixture]::GetForegroundWindow()
$priorTrace = $env:CLOUDWIND_SHELF_DRAG_TRACE
$env:CLOUDWIND_SHELF_DRAG_TRACE = '1'
$window = New-Object ShelfDragFixture
$agent = $null
try {
    $agent = Start-Process -FilePath $Exe -ArgumentList "--config `"$config`" run --bind 127.0.0.1 --port $LanPort --ui-port $DashboardPort" -WorkingDirectory $temp -WindowStyle Hidden -PassThru -RedirectStandardError "$temp/agent-err.log" -RedirectStandardOutput "$temp/agent-out.log"
    $window.Text = 'Cloudwind OLE drag fixture'
    $window.StartPosition = 'CenterScreen'
    $window.Size = New-Object System.Drawing.Size(380,260)
    $window.Show()
    $window.Activate()
    [ShelfDragFixture]::Pump(1400)
    Assert-Live (!$agent.HasExited) 'Disposable agent exited'

    $db = "$temp/state/shelf.db"
    @'
import os, sqlite3, sys
# Read-only checks: writes go through the agent, since the schema's sync triggers need a newer
# SQLite (unixepoch('subsec')) than some Python builds bundle.
db = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
work = os.environ["CW_WORK_CATEGORY"]
if sys.argv[2] == "lane":
    row = db.execute("SELECT lane, category FROM items WHERE text=?", (sys.argv[4],)).fetchone()
    assert row == ((sys.argv[3], None) if sys.argv[3] != "none" else None), row
elif sys.argv[2] == "image":
    assert db.execute("SELECT count(*) FROM items WHERE category=? AND kind='image'", (work,)).fetchone() == (1,)
else:
    column = "file_name" if sys.argv[2] == "file" else "text"
    assert db.execute(f"SELECT category FROM items WHERE {column}=?", (sys.argv[3],)).fetchone() == (work,)
'@ | Set-Content "$temp/check.py" -Encoding Ascii
    # Seed the Work category through the Library API (local Host, no Origin), which returns its id.
    $seeded = Invoke-RestMethod -Method Post -Uri "http://127.0.0.1:$DashboardPort/api/shelf/categories" -ContentType 'application/json' -Body '{"name":"Work"}'
    Assert-Live ($null -ne $seeded.id) 'Could not seed Work category'
    $env:CW_WORK_CATEGORY = $seeded.id

    $file = "$temp/probe.txt"
    [IO.File]::WriteAllText($file, 'Cloudwind OLE file fixture')
    $copied = [System.Windows.Forms.DragDropEffects]::Copy
    $none = [System.Windows.Forms.DragDropEffects]::None
    $window.VerifyCaptionDrag($agent.Id)
    Assert-Live ($window.Drag($agent.Id, $file, '', 'hidden-file') -eq $copied) 'File drop did not report Copy'
    [ShelfDragFixture]::Pump(400)
    py -3 "$temp/check.py" $db file 'probe.txt'
    Assert-Live ($LASTEXITCODE -eq 0) 'File did not land in Work'
    Close-Browse

    $text = 'Cloudwind OLE text fixture ' + [char]0x2601
    Assert-Live ($window.Drag($agent.Id, '', $text, 'hidden-text') -eq $copied) 'Text drop did not report Copy'
    [ShelfDragFixture]::Pump(400)
    py -3 "$temp/check.py" $db text $text
    Assert-Live ($LASTEXITCODE -eq 0) 'Text did not land in Work'
    Close-Browse

    Open-Browse
    $text = 'Cloudwind OLE text fixture (already open)'
    Assert-Live ($window.Drag($agent.Id, '', $text, 'already-open') -eq $copied) 'Open browse shelf did not accept the drop'
    [ShelfDragFixture]::Pump(400)
    py -3 "$temp/check.py" $db text $text
    Assert-Live ($LASTEXITCODE -eq 0) 'Text dropped on open browse shelf did not land in Work'
    Close-Browse

    # With no paired phone, the Quick Send drop shows a pairing message and stores nothing.
    foreach ($target in @(@('history', 'clipboard'), @('quick-send', 'none'))) {
        $text = 'Cloudwind OLE text fixture (' + $target[0] + ')'
        Assert-Live ($window.Drag($agent.Id, '', $text, $target[0]) -eq $copied) "$($target[0]) drop did not report Copy"
        [ShelfDragFixture]::Pump(400)
        py -3 "$temp/check.py" $db lane $target[1] $text
        Assert-Live ($LASTEXITCODE -eq 0) "Text dropped on $($target[0]) was stored incorrectly (expected lane $($target[1]))"
        if ([ShelfDragFixture]::IsWindowVisible([ShelfDragFixture]::Shelf($agent.Id))) { Close-Browse }
    }

    foreach ($scenario in 'escape', 'leave') {
        Assert-Live ($window.Drag($agent.Id, '', "Cancelled ($scenario)", $scenario) -eq $none) "$scenario reported a successful drop"
        [ShelfDragFixture]::Pump(500)
        Assert-Live (![ShelfDragFixture]::IsWindowVisible([ShelfDragFixture]::Shelf($agent.Id))) "Shelf stayed visible after $scenario"
    }

    Assert-Live ($window.Drag($agent.Id, '', '', 'bitmap') -eq $copied) 'Raw PNG drop did not report Copy'
    [ShelfDragFixture]::Pump(400)
    py -3 "$temp/check.py" $db image
    Assert-Live ($LASTEXITCODE -eq 0) 'Raw PNG did not land in Work'
    Close-Browse

    Invoke-RestMethod -Uri "http://127.0.0.1:$DashboardPort/api/settings" -Method Post -ContentType 'application/json' -Body '{"shelf":{"hot_zone_edge":"left"}}' | Out-Null
    [ShelfDragFixture]::Pump(400)
    $text = 'Cloudwind OLE text fixture (left edge)'
    Assert-Live ($window.Drag($agent.Id, '', $text, 'left-edge') -eq $copied) 'Left edge did not open and accept the drop'
    [ShelfDragFixture]::Pump(400)
    py -3 "$temp/check.py" $db text $text
    Assert-Live ($LASTEXITCODE -eq 0) 'Text dropped from left edge did not land in Work'
    Close-Browse

    'Passed cross-process OLE file, Unicode text and PNG drops, History and Quick Send targets, open browse, Escape, drag leave, caption drag, and the left edge.'
} finally {
    [ShelfDragFixture]::Button($false)
    $window.Close()
    if ($agent -and !$agent.HasExited) { $agent.Kill(); $agent.WaitForExit() }
    if ($foreground -ne [IntPtr]::Zero) { [ShelfDragFixture]::SetForegroundWindow($foreground) | Out-Null }
    [System.Windows.Forms.Cursor]::Position = $pointer
    [ShelfDragFixture]::SetThreadDpiAwarenessContext($dpi) | Out-Null
    $env:CLOUDWIND_SHELF_DRAG_TRACE = $priorTrace
    "Fixture logs and state are in $temp"
}
