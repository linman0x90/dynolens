# Hand a log to Haltech NSP by dropping it onto NSP's window, exactly like dragging it there from
# File Explorer. NSP's main form (NSP.dll BM) accepts a dropped *.hlgzip and calls BM.a(path, false),
# the same code its "Choose Log for Playback" menu reaches, without going through a file dialog.
# The drop is an ordinary OLE drag-and-drop started here with the mouse pointer held over NSP's title
# bar; it is only let go while the pointer is over NSP's own window, otherwise it is cancelled.
# Input: $env:DYNOLENS_NSP_LOG. Output: lines "T:..." (timing), then one "OK:<message>" or
# "ERR:<message>". The script may keep running after printing OK while NSP asks a question.
$ErrorActionPreference = 'Stop'
try {
    Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Windows.Forms
    Add-Type -ReferencedAssemblies System.Windows.Forms -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Threading;
using ComDataObject = System.Runtime.InteropServices.ComTypes.IDataObject;

[ComImport, Guid("00000121-0000-0000-C000-000000000046"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IDlDropSource {
    [PreserveSig] int QueryContinueDrag(int fEscapePressed, uint grfKeyState);
    [PreserveSig] int GiveFeedback(uint dwEffect);
}

public static class DlWin {
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X; public int Y; }
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(POINT p);
    [DllImport("user32.dll")] static extern IntPtr GetAncestor(IntPtr h, uint flags);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int i);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("ole32.dll")] static extern int OleInitialize(IntPtr p);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] static extern bool PostThreadMessage(uint tid, uint msg, IntPtr w, IntPtr l);
    [DllImport("ole32.dll")] static extern int DoDragDrop([MarshalAs(UnmanagedType.Interface)] ComDataObject data, IDlDropSource src, int okEffects, out int effect);

    // Visible top-level windows of one process (asking Windows directly avoids touching other apps' windows).
    public static IntPtr[] Windows(int pid) {
        var list = new List<IntPtr>();
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p); if (p == (uint)pid && IsWindowVisible(h)) list.Add(h); return true; }, IntPtr.Zero);
        return list.ToArray();
    }

    // The top-level window under a screen point.
    public static IntPtr RootAt(int x, int y) {
        POINT p; p.X = x; p.Y = y;
        IntPtr w = WindowFromPoint(p);
        return w == IntPtr.Zero ? IntPtr.Zero : GetAncestor(w, 2 /* GA_ROOT */);
    }

    // A point on NSP's title bar that really shows NSP (not a window above it), or null.
    public static int[] DropPoint(IntPtr main) {
        RECT r;
        if (!GetWindowRect(main, out r)) return null;
        int cap = GetSystemMetrics(4 /* SM_CYCAPTION */);
        int top = Math.Max(r.Top, 0) + Math.Max(cap / 2, 6);
        int w = r.Right - r.Left;
        int[] xs = { r.Left + w / 2, r.Left + w / 3, r.Left + (2 * w) / 3, r.Left + w / 4 };
        int[] ys = { top, top + 4, r.Top + (r.Bottom - r.Top) / 2 };
        foreach (int y in ys) foreach (int x in xs) {
            if (RootAt(x, y) == main) return new int[] { x, y };
        }
        return null;
    }

    // Lets go of the drag only while the pointer is over NSP's window; cancels otherwise.
    class Source : IDlDropSource {
        public IntPtr Main; public int Calls; public Stopwatch Clock = Stopwatch.StartNew();
        public int QueryContinueDrag(int esc, uint keys) {
            Calls++; QueryCalls = Calls;
            if (esc != 0) return 0x00040101; // DRAGDROP_S_CANCEL
            POINT p; GetCursorPos(out p);
            if (RootAt(p.X, p.Y) != Main) return 0x00040101;
            if (Calls >= 3 && Clock.ElapsedMilliseconds >= 300) return 0x00040100; // DRAGDROP_S_DROP
            if (Clock.ElapsedMilliseconds > 5000) return 0x00040101;
            return 0; // keep dragging (lets NSP see the drag arrive first)
        }
        public int GiveFeedback(uint effect) { return 0x00040102; } // DRAGDROP_S_USEDEFAULTCURSORS
    }

    // "" while the drag runs; then "dropped", "refused" (NSP didn't take it) or "cancelled: ...".
    public static volatile string DropState = "";
    public static volatile int QueryCalls = 0;
    public static volatile string Stage = "";

    // Start the drag on its own STA thread, with the pointer held over NSP's title bar.
    public static void StartDrop(string path, IntPtr main, int x, int y) {
        var t = new Thread(() => {
            Timer jiggle = null;
            try {
                Stage = "ole " + OleInitialize(IntPtr.Zero).ToString("X");
                var data = new System.Windows.Forms.DataObject();
                data.SetData(System.Windows.Forms.DataFormats.FileDrop, new string[] { path });
                SetCursorPos(x, y);
                int k = 0;
                uint tid = GetCurrentThreadId();
                // Windows' drag loop only looks again when the pointer moves; with no mouse button held
                // those moves don't reach it, so hand it pointer moves (as a hand dragging would).
                jiggle = new Timer(_ => {
                    k++;
                    int px = x + (k % 2);
                    SetCursorPos(px, y);
                    PostThreadMessage(tid, 0x0200 /* WM_MOUSEMOVE */, IntPtr.Zero, (IntPtr)((y << 16) | (px & 0xFFFF)));
                }, null, 30, 40);
                var src = new Source(); src.Main = main;
                Stage += " dragging";
                int effect;
                int hr = DoDragDrop(data, src, 1 /* DROPEFFECT_COPY */, out effect);
                jiggle.Dispose(); jiggle = null;
                if (hr == 0x00040100) DropState = effect != 0 ? "dropped" : "refused";
                else DropState = "cancelled: the pointer left NSP's window (0x" + hr.ToString("X") + ")";
            } catch (Exception e) {
                DropState = "cancelled: " + e.Message;
            } finally {
                if (jiggle != null) jiggle.Dispose();
            }
        });
        t.SetApartmentState(ApartmentState.STA);
        t.IsBackground = true;
        t.Start();
    }
}
'@
    [DlWin]::SetProcessDPIAware() | Out-Null
    $log = $env:DYNOLENS_NSP_LOG
    if (-not (Test-Path -LiteralPath $log)) { 'ERR:The log file wasn''t found.'; exit 8 }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $AE = [System.Windows.Automation.AutomationElement]
    $TS = [System.Windows.Automation.TreeScope]
    $CT = [System.Windows.Automation.ControlType]
    function WaitFor([int]$secs, [scriptblock]$f) {
        $end = (Get-Date).AddSeconds($secs)
        while ((Get-Date) -lt $end) {
            $r = & $f
            if ($r) { return $r }
            Start-Sleep -Milliseconds 300
        }
        return $null
    }
    # A top-level window of NSP with this title (dialogs are their own windows).
    function NspWindow([int]$procId, [string]$name) {
        foreach ($h in [DlWin]::Windows($procId)) {
            try { $t = $AE::FromHandle($h); if ($t.Current.Name -eq $name) { return $t } } catch {}
        }
        return $null
    }
    function WindowText($w) {
        ($w.FindAll($TS::Descendants, (New-Object System.Windows.Automation.PropertyCondition($AE::ControlTypeProperty, $CT::Text))) | ForEach-Object { $_.Current.Name } | Where-Object { $_ }) -join ' '
    }
    $mapPrompt = 'Use the current map or the map from log file?'

    $p = WaitFor 150 {
        Get-Process NSP -ErrorAction SilentlyContinue | Where-Object { $_.MainWindowHandle -ne 0 -and $_.MainWindowTitle -like 'Haltech NSP*' } | Select-Object -First 1
    }
    if (-not $p) { 'ERR:Haltech NSP''s main window didn''t appear.'; exit 2 }
    $nspPid = $p.Id
    $hwnd = [IntPtr]$p.MainWindowHandle
    'T:main ' + $sw.Elapsed.TotalSeconds
    if (NspWindow $nspPid $mapPrompt) { 'ERR:NSP is still asking which map to use for the last log. Answer it in NSP, then try again.'; exit 3 }
    # A freshly started NSP is busy for a while (splash, reading definitions) before it takes drops.
    $ready = WaitFor 90 { if ([DlWin]::IsWindowEnabled($hwnd)) { $true } }
    if (-not $ready) { 'ERR:NSP is showing a window that needs an answer first. Close it in NSP, then try again.'; exit 4 }
    if ([DlWin]::IsIconic($hwnd)) { [DlWin]::ShowWindow($hwnd, 9) | Out-Null }
    [DlWin]::SetForegroundWindow($hwnd) | Out-Null
    [DlWin]::BringWindowToTop($hwnd) | Out-Null
    $pt = WaitFor 5 { [DlWin]::DropPoint($hwnd) }
    if (-not $pt) { 'ERR:NSP''s window is hidden behind another window.'; exit 5 }
    'T:point ' + $sw.Elapsed.TotalSeconds + ' at ' + $pt[0] + ',' + $pt[1]

    $before = New-Object DlWin+POINT
    [DlWin]::GetCursorPos([ref]$before) | Out-Null
    [DlWin]::StartDrop($log, $hwnd, $pt[0], $pt[1])
    $restored = $false
    $end = (Get-Date).AddSeconds(40)
    $droppedAt = $null
    while ((Get-Date) -lt $end) {
        Start-Sleep -Milliseconds 250
        $state = [DlWin]::DropState
        if (-not $restored -and $state -ne '') { [DlWin]::SetCursorPos($before.X, $before.Y) | Out-Null; $restored = $true }
        foreach ($t in 'Error', 'Drag-And-Drop Failed') {
            $err = NspWindow $nspPid $t
            if ($err) {
                if (-not $restored) { [DlWin]::SetCursorPos($before.X, $before.Y) | Out-Null }
                'ERR:NSP showed an error: ' + (WindowText $err)
                exit 10
            }
        }
        if (NspWindow $nspPid $mapPrompt) {
            if (-not $restored) { [DlWin]::SetCursorPos($before.X, $before.Y) | Out-Null }
            'T:prompt ' + $sw.Elapsed.TotalSeconds
            'OK:NSP opened the log and is asking whether to use the current map or the map from the log file.'
            exit 0
        }
        if ($state -like 'cancelled*') { 'ERR:The drop onto NSP was ' + $state; exit 6 }
        if ($state -eq 'refused') { 'ERR:NSP didn''t accept the dropped file.'; exit 7 }
        if ($state -eq 'dropped') {
            if (-not $droppedAt) { $droppedAt = Get-Date; 'T:dropped ' + $sw.Elapsed.TotalSeconds }
            # Give NSP a moment to report a problem with the file.
            if (((Get-Date) - $droppedAt).TotalSeconds -ge 6) { 'OK:NSP is playing back the log.'; exit 0 }
        }
    }
    if (-not $restored) { [DlWin]::SetCursorPos($before.X, $before.Y) | Out-Null }
    if ($droppedAt) { 'OK:NSP is playing back the log.'; exit 0 }
    'T:stage ' + [DlWin]::Stage + ' calls ' + [DlWin]::QueryCalls + ' state ' + [DlWin]::DropState
    'OK:The log was handed to NSP; it is still opening it.'
} catch {
    'ERR:' + $_.Exception.Message
    exit 1
}
