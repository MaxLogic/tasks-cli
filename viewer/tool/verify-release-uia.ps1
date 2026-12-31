#requires -Version 7.0
<#
.SYNOPSIS
Checks native accessibility of the packaged Windows release through UIA or MSAA.

.DESCRIPTION
Launches one packaged viewer against an isolated synthetic store and settings
root. Reads UIA with an MSAA fallback through Windows client APIs. In screen-reader
mode, the MSAA probe holds the Test voice alert through normal shutdown. The probe
sends no keyboard or pointer input and only inspects the launched viewer.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$BundleRoot,
    [string]$FixtureCli,
    [Parameter(Mandatory)][string]$DataRoot,
    [Parameter(Mandatory)][string]$SettingsRoot,
    [Parameter(Mandatory)][string]$ExpectedProjectName,
    [int]$ExpectedOpenCount = 27,
    [int]$ExpectedTotalCount = 28,
    [int]$TimeoutSeconds = 45
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Get-ReleaseUiaNode {
    param(
        [Parameter(Mandatory)][System.Windows.Automation.AutomationElement]$Window,
        [int]$MaxNodes = 600,
        [int]$MaxDepth = 24
    )

    $walker = [System.Windows.Automation.TreeWalker]::RawViewWalker
    $queue = [System.Collections.Generic.Queue[object]]::new()
    $queue.Enqueue([pscustomobject]@{ Element = $Window; Depth = 0 })
    $nodes = [System.Collections.Generic.List[object]]::new()
    while ($queue.Count -gt 0 -and $nodes.Count -lt $MaxNodes) {
        $entry = $queue.Dequeue()
        try {
            $current = $entry.Element.Current
            $nodes.Add([pscustomobject]@{
                    Name = [string]$current.Name
                    Type = [string]$current.ControlType.ProgrammaticName
                    AutomationId = [string]$current.AutomationId
                    IsEnabled = [bool]$current.IsEnabled
                    Depth = [int]$entry.Depth
                })
            if ($entry.Depth -ge $MaxDepth) { continue }
            $child = $walker.GetFirstChild($entry.Element)
            while ($null -ne $child -and ($queue.Count + $nodes.Count) -lt $MaxNodes) {
                $queue.Enqueue([pscustomobject]@{ Element = $child; Depth = $entry.Depth + 1 })
                $child = $walker.GetNextSibling($child)
            }
        }
        catch [System.Windows.Automation.ElementNotAvailableException] {
            continue
        }
    }
    return @($nodes)
}

function Initialize-ReleaseMsaa {
    if ('ReleaseMsaa' -as [type]) { return }
    Add-Type -AssemblyName Accessibility
    Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class ReleaseMsaa {
    [DllImport("oleacc.dll")]
    public static extern int AccessibleObjectFromWindow(IntPtr hwnd, uint id, ref Guid iid,
        [MarshalAs(UnmanagedType.Interface)] out object result);
    [DllImport("user32.dll")]
    public static extern IntPtr GetWindow(IntPtr hwnd, uint command);
}

// Hold the same out-of-process alert reference a screen reader can retain
// after speaking. The hook is limited to the launched viewer.
public sealed class ReleaseAlert : IDisposable {
    private delegate void Handler(IntPtr hook, uint type, IntPtr hwnd,
        int objectId, int childId, uint thread, uint time);
    [DllImport("user32.dll", SetLastError=true)]
    private static extern IntPtr SetWinEventHook(uint first, uint last, IntPtr module,
        Handler handler, uint process, uint thread, uint flags);
    [DllImport("user32.dll")]
    private static extern bool UnhookWinEvent(IntPtr hook);
    [DllImport("oleacc.dll")]
    private static extern int AccessibleObjectFromEvent(IntPtr hwnd, int objectId,
        int childId, [MarshalAs(UnmanagedType.Interface)] out object element, out object child);

    private const uint SystemAlert = 2;
    private const int Client = -4;
    private readonly Handler handler;
    private readonly IntPtr hook;
    private readonly IntPtr view;
    private int alertId;

    public ReleaseAlert(uint process, IntPtr window) {
        view = ReleaseMsaa.GetWindow(window, 5); // GW_CHILD
        if (view == IntPtr.Zero || process == 0) throw new ArgumentException("Expected a viewer window.");
        handler = (h, type, hwnd, obj, id, thread, time) => {
            if (hwnd == view && obj == Client && id < 0) alertId = id;
        };
        hook = SetWinEventHook(SystemAlert, SystemAlert, IntPtr.Zero, handler, process, 0, 0);
        if (hook == IntPtr.Zero) throw new System.ComponentModel.Win32Exception();
    }

    public object Read() {
        if (alertId == 0) return null;
        int hr = AccessibleObjectFromEvent(view, Client, alertId, out object element, out object child);
        Marshal.ThrowExceptionForHR(hr);
        if (!(child is int id && id == 0) || element == null)
            throw new InvalidOperationException("The viewer did not expose a distinct alert.");
        return element;
    }

    public void Dispose() {
        UnhookWinEvent(hook);
        GC.KeepAlive(handler);
    }
}
"@
}

function Close-ReleaseViewer {
    param(
        [Parameter(Mandatory)][System.Diagnostics.Process]$Process,
        [Parameter(Mandatory)][intptr]$WindowHandle,
        [Parameter(Mandatory)][bool]$CheckAlert,
        [Parameter(Mandatory)][int]$TimeoutSeconds
    )
    $alert = $null
    if ($CheckAlert) {
        Add-Type -AssemblyName System.Windows.Forms
        $voice = @(Get-ReleaseMsaaNode -WindowHandle $WindowHandle -IncludeElement |
            Where-Object { $_.Type -eq 'ControlType.Button' -and $_.Name -eq 'Test voice (Alt+Y)' })
        if ($voice.Count -ne 1) { throw 'Expected one Test voice button.' }
        $watch = [ReleaseAlert]::new($Process.Id, $WindowHandle)
        try {
            $voice[0].Element.accDoDefaultAction($voice[0].Child)
            $clock = [Diagnostics.Stopwatch]::StartNew()
            do {
                [System.Windows.Forms.Application]::DoEvents()
                $alert = $watch.Read()
                if ($null -ne $alert) { break }
                Start-Sleep -Milliseconds 50
            } while (-not $Process.HasExited -and $clock.Elapsed.TotalSeconds -lt $TimeoutSeconds)
            if ($null -eq $alert -or $alert.accName(0) -ne 'This is Bella. Spoken announcements are enabled.') {
                throw 'Expected the screen-reader test announcement before closing.'
            }
        }
        finally { $watch.Dispose() }
    }
    if (-not $Process.CloseMainWindow() -or -not $Process.WaitForExit($TimeoutSeconds * 1000)) {
        throw 'The packaged viewer did not close normally.'
    }
    [GC]::KeepAlive($alert)
    if ($Process.ExitCode -ne 0) { throw "The packaged viewer crashed on close (exit $($Process.ExitCode))." }
    return [pscustomobject]@{ ExitCode = $Process.ExitCode; HeldAlert = $null -ne $alert }
}

function Get-ReleaseMsaaNode {
    param([Parameter(Mandatory)][intptr]$WindowHandle, [switch]$IncludeElement)
    Initialize-ReleaseMsaa
    $childWindow = [ReleaseMsaa]::GetWindow($WindowHandle, 5)
    if ($childWindow -eq [intptr]::Zero) { return }
    $iid = [guid]'618736e0-3c3d-11cf-810c-00aa00389b71'
    $accessible = $null
    $hr = [ReleaseMsaa]::AccessibleObjectFromWindow($childWindow, [uint32]4294967292,
        [ref]$iid, [ref]$accessible)
    if ($hr -ne 0 -or $null -eq $accessible) { return }
    $queue = [collections.generic.queue[object]]::new()
    $queue.Enqueue(@{ Element = $accessible; Child = 0; Depth = 0 })
    $visited = 0
    while ($queue.Count -gt 0 -and $visited -lt 600) {
        $entry = $queue.Dequeue()
        $visited++
        $element = $entry.Element
        # Flutter's native root can reject accName while its children are valid.
        try {
            $name = [string]$element.accName($entry.Child)
            $role = [int]$element.accRole($entry.Child)
            $type = switch ($role) {
                18 { 'ControlType.Dialog' }
                20 { 'ControlType.Custom' }
                41 { 'ControlType.Text' }
                42 { 'ControlType.Edit' }
                43 { 'ControlType.Button' }
                46 { 'ControlType.ComboBox' }
                51 { 'ControlType.Slider' }
                default { "MSAA.Role.$role" }
            }
            $node = [pscustomobject]@{
                Name = $name; Type = $type; NativeRole = $role; Depth = $entry.Depth
            }
            if ($IncludeElement) {
                $node | Add-Member -NotePropertyName Element -NotePropertyValue $element
                $node | Add-Member -NotePropertyName Child -NotePropertyValue $entry.Child
            }
            $node
        }
        catch { Write-Verbose "MSAA name/role unavailable at depth $($entry.Depth): $($_.Exception.Message)" }
        if ($entry.Child -ne 0 -or $entry.Depth -ge 24) { continue }
        try { $count = [int]$element.accChildCount } catch { continue }
        for ($i = 1; $i -le $count -and ($visited + $queue.Count) -lt 600; $i++) {
            try { $child = $element.accChild($i) } catch { $child = $null }
            if ($null -ne $child) {
                $queue.Enqueue(@{ Element = $child; Child = 0; Depth = $entry.Depth + 1 })
            }
            else {
                $queue.Enqueue(@{ Element = $element; Child = $i; Depth = $entry.Depth + 1 })
            }
        }
    }
}

function Find-ReleaseUiaElement {
    param(
        [Parameter(Mandatory)][System.Windows.Automation.AutomationElement]$Window,
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][System.Windows.Automation.ControlType]$ControlType
    )

    $walker = [System.Windows.Automation.TreeWalker]::RawViewWalker
    $queue = [System.Collections.Generic.Queue[object]]::new()
    $queue.Enqueue([pscustomobject]@{ Element = $Window; Depth = 0 })
    while ($queue.Count -gt 0) {
        $entry = $queue.Dequeue()
        try {
            $current = $entry.Element.Current
            if ($current.Name -like $Name -and $current.ControlType -eq $ControlType) {
                return $entry.Element
            }
            if ($entry.Depth -ge 24) { continue }
            $child = $walker.GetFirstChild($entry.Element)
            while ($null -ne $child) {
                $queue.Enqueue([pscustomobject]@{ Element = $child; Depth = $entry.Depth + 1 })
                $child = $walker.GetNextSibling($child)
            }
        }
        catch [System.Windows.Automation.ElementNotAvailableException] {
            continue
        }
    }
    return $null
}

function Test-ReleaseUiaSettingsSnapshot {
    param([Parameter(Mandatory)][AllowEmptyCollection()][object[]]$Nodes)

    $required = @(
        @{ Name = 'Settings'; Types = @('ControlType.Dialog', 'ControlType.Custom') },
        @{ Name = 'Tasks CLI path (Alt+E)'; Types = @('ControlType.Edit') },
        @{ Name = 'Data root (Alt+D)'; Types = @('ControlType.Edit') },
        @{ Name = 'Theme (Alt+H)*'; Types = @('ControlType.ComboBox', 'ControlType.Button') },
        @{ Name = 'Text size (Alt+Z)*'; Types = @('ControlType.ComboBox', 'ControlType.Button') },
        @{ Name = 'Bella volume (Alt+V)'; Types = @('ControlType.Slider') },
        @{ Name = 'Cancel (Alt+C)'; Types = @('ControlType.Button') },
        @{ Name = 'Save (Ctrl+S)'; Types = @('ControlType.Button') }
    )
    $findings = [System.Collections.Generic.List[string]]::new()
    foreach ($item in $required) {
        if (@($Nodes | Where-Object { $_.Name -like $item.Name -and $_.Type -in $item.Types }).Count -eq 0) {
            $findings.Add("Settings did not expose '$($item.Name)' as $($item.Types -join ' or ').")
        }
    }
    return [pscustomobject]@{ Ok = $findings.Count -eq 0; Findings = @($findings) }
}

function Test-ReleaseUiaSnapshot {
    param(
        [Parameter(Mandatory)][object[]]$Nodes,
        [Parameter(Mandatory)][string]$ProjectName,
        [Parameter(Mandatory)][int]$OpenCount,
        [Parameter(Mandatory)][int]$TotalCount
    )

    $list = @($Nodes | Where-Object { $_.Name -eq 'Projects' -and $_.Type -eq 'ControlType.Custom' })
    $search = @($Nodes | Where-Object { $_.Name -eq 'Search projects (Ctrl+F)' -and $_.Type -eq 'ControlType.Edit' })
    $sort = @($Nodes | Where-Object { $_.Name -like 'Sort (Alt+O)*' -and $_.Type -eq 'ControlType.Button' })
    $row = @($Nodes | Where-Object {
            $_.Name -like "$([System.Management.Automation.WildcardPattern]::Escape($ProjectName)).*" -and
            $_.Name -like "*$OpenCount open, $TotalCount total*"
        })
    $findings = [System.Collections.Generic.List[string]]::new()
    if ($list.Count -eq 0) { $findings.Add('No named Projects region appeared with the expected UIA role.') }
    if ($search.Count -eq 0) { $findings.Add('Search projects was not exposed as a named UIA Edit control.') }
    if ($sort.Count -eq 0) { $findings.Add('Sort was not exposed as a named UIA Button.') }
    if ($row.Count -eq 0) {
        $findings.Add("No project row exposed '$ProjectName' with $OpenCount open and $TotalCount total in its UIA name.")
    }
    return [pscustomobject]@{
        Ok = $findings.Count -eq 0
        Findings = @($findings)
        ProjectsRegions = $list.Count
        SearchEdits = $search.Count
        SortButtons = $sort.Count
        MatchingRows = $row.Count
    }
}

function Test-ReleaseUiaBareFlutterViewSnapshot {
    <#
    .SYNOPSIS
    True when a snapshot is exactly the OS's own default MSAA object for the
    FLUTTERVIEW child window, not anything Flutter's accessibility bridge
    produced.

    .DESCRIPTION
    A 2026-09-30 run (HEAD 47ab4f5) timed out after 45 s with a snapshot of
    exactly one node: Name "FLUTTERVIEW" (the raw win32 class name, which
    Windows uses as a fallback display name when nothing set a real
    accessible name) and a generic "MSAA.Role.<n>" type (the synthesized
    label `Get-ReleaseMsaaNode` uses for any MSAA role it doesn't recognize
    as one of Flutter's own control roles). That combination only appears
    when Windows answered the query with its own default accessible object
    for the window instead of Flutter's, i.e. the accessibility bridge had
    not attached at all. Flutter's own nodes never carry this signature: a
    working run's single nodes (if any existed) would have a recognized
    ControlType/role or non-default content.
    #>
    param([Parameter(Mandatory)][AllowEmptyCollection()][object[]]$Nodes)

    if ($Nodes.Count -ne 1) { return $false }
    $node = $Nodes[0]
    return ($node.Name -eq 'FLUTTERVIEW') -and ([string]$node.Type).StartsWith('MSAA.Role.', [System.StringComparison]::Ordinal)
}

function Wait-ReleaseUiaSettingsSnapshot {
    param(
        [Parameter(Mandatory)][scriptblock]$ReadSnapshot,
        [Parameter(Mandatory)][scriptblock]$HasExited,
        [Parameter(Mandatory)][double]$TimeoutSeconds
    )
    # Settings gets its own deadline, starting after its native Invoke action.
    # Startup tree traversal must not consume the dialog's readiness budget.
    $watch = [System.Diagnostics.Stopwatch]::StartNew()
    $nodes = @()
    $checks = $null
    do {
        if (& $HasExited) {
            return [pscustomobject]@{
                Ok = $false; TimedOut = $false
                Reason = 'The packaged viewer exited while opening Settings.'
                Nodes = $nodes; Checks = $checks
            }
        }
        $nodes = @(& $ReadSnapshot)
        $checks = Test-ReleaseUiaSettingsSnapshot -Nodes $nodes
        # A read started within the budget can return late under load. Its
        # complete controls still prove readiness; do not report an empty timeout.
        if ($checks.Ok) {
            return [pscustomobject]@{
                Ok = $true; TimedOut = $false; Reason = $null
                Nodes = $nodes; Checks = $checks
            }
        }
        $remainingMs = ($TimeoutSeconds - $watch.Elapsed.TotalSeconds) * 1000
        if ($remainingMs -le 0) { break }
        Start-Sleep -Milliseconds ([int][math]::Min(200, [math]::Ceiling($remainingMs)))
    } while ($watch.Elapsed.TotalSeconds -lt $TimeoutSeconds)
    return [pscustomobject]@{
        Ok = $false; TimedOut = $true
        Reason = "Settings readiness timed out after $TimeoutSeconds s. $($checks.Findings -join ' ')"
        Nodes = $nodes; Checks = $checks
    }
}

function Invoke-ReleaseUiaAttempt {
    <#
    .SYNOPSIS
    Launches one packaged viewer and runs the timed UIA/MSAA wait loop once.
    Startup and Settings return a result object whose Ok flag and Findings/Nodes
    describe either the successful snapshot or why the attempt failed, so
    the caller can decide whether a bare-FLUTTERVIEW timeout deserves one
    retry. A failed shutdown is fatal and never retried.

    The first UIA query waits AttachDelaySeconds after launch, like a screen
    reader started after the viewer. Flutter's Windows embedder drops
    semantics updates until the first WM_GETOBJECT, so a viewer that sends its
    full tree only once (at its first frame) passes an early query but leaves
    a late screen reader with an empty tree (TSK-080). The delay makes that
    late attach part of every run instead of a timing accident.
    #>
    param(
        [Parameter(Mandatory)][string]$ViewerExe,
        [Parameter(Mandatory)][string]$BundleFull,
        [Parameter(Mandatory)][string]$CliExe,
        [Parameter(Mandatory)][string]$DataRootFull,
        [Parameter(Mandatory)][string]$SettingsRootFull,
        [Parameter(Mandatory)][string]$ExpectedProjectName,
        [Parameter(Mandatory)][int]$ExpectedOpenCount,
        [Parameter(Mandatory)][int]$ExpectedTotalCount,
        [Parameter(Mandatory)][int]$TimeoutSeconds,
        [int]$AttachDelaySeconds = 5
    )

    $startInfo = [System.Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $ViewerExe
    $startInfo.WorkingDirectory = $BundleFull
    $startInfo.UseShellExecute = $false
    foreach ($argument in @('--test-mode', '--data-root', $DataRootFull,
            '--tasks-exe', $CliExe, '--settings-root', $SettingsRootFull)) {
        [void]$startInfo.ArgumentList.Add($argument)
    }

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $process = [System.Diagnostics.Process]::Start($startInfo)
    try {
        $attachAt = [datetime]::UtcNow.AddSeconds($AttachDelaySeconds)
        while ([datetime]::UtcNow -lt $attachAt -and -not $process.HasExited) {
            Start-Sleep -Milliseconds 100
        }
        $deadline = [datetime]::UtcNow.AddSeconds($TimeoutSeconds)
        $condition = [System.Windows.Automation.PropertyCondition]::new(
            [System.Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
        $lastNodes = @()
        $lastCheck = $null
        $windowName = $null
        do {
            if ($process.HasExited) {
                return [pscustomobject]@{
                    Ok = $false
                    TimedOut = $false
                    Reason = "The packaged viewer exited before the UIA tree was ready (exit $($process.ExitCode))."
                    Nodes = @()
                    NodeCount = 0
                    ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                    Backend = $null
                    WindowName = $null
                    SettingsChecks = $null
                    SettingsNodes = @()
                    ProcessId = $process.Id
                }
            }
            $windows = [System.Windows.Automation.AutomationElement]::RootElement.FindAll(
                [System.Windows.Automation.TreeScope]::Children, $condition)
            for ($i = 0; $i -lt $windows.Count; $i++) {
                $window = $windows.Item($i)
                if ($window.Current.ControlType -ne [System.Windows.Automation.ControlType]::Window) { continue }
                $windowName = $window.Current.Name
                $lastNodes = @(Get-ReleaseUiaNode -Window $window)
                $lastCheck = Test-ReleaseUiaSnapshot -Nodes $lastNodes -ProjectName $ExpectedProjectName `
                    -OpenCount $ExpectedOpenCount -TotalCount $ExpectedTotalCount
                $backend = 'UIA'
                if (-not $lastCheck.Ok) {
                    $lastNodes = @(Get-ReleaseMsaaNode -WindowHandle $window.Current.NativeWindowHandle)
                    if ($lastNodes.Count -eq 0) { continue }
                    $lastCheck = Test-ReleaseUiaSnapshot -Nodes $lastNodes -ProjectName $ExpectedProjectName `
                        -OpenCount $ExpectedOpenCount -TotalCount $ExpectedTotalCount
                    $backend = 'MSAA'
                }
                if ($lastCheck.Ok) {
                    if ($backend -eq 'MSAA') {
                        $settingsButton = @(Get-ReleaseMsaaNode -WindowHandle $window.Current.NativeWindowHandle -IncludeElement |
                            Where-Object { $_.Name -like 'Settings*' -and $_.Type -eq 'ControlType.Button' })
                        if ($settingsButton.Count -ne 1) {
                            return [pscustomobject]@{
                                Ok = $false
                                TimedOut = $false
                                Reason = 'Expected exactly one accessible Settings button.'
                                Nodes = $lastNodes
                                NodeCount = $lastNodes.Count
                                ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                                Backend = $backend
                                WindowName = $windowName
                                SettingsChecks = $null
                                SettingsNodes = @()
                                ProcessId = $process.Id
                            }
                        }
                        $settingsButton[0].Element.accDoDefaultAction($settingsButton[0].Child)
                    }
                    else {
                        $settingsButton = Find-ReleaseUiaElement -Window $window -Name 'Settings*' `
                            -ControlType ([System.Windows.Automation.ControlType]::Button)
                        if ($null -eq $settingsButton) {
                            return [pscustomobject]@{
                                Ok = $false
                                TimedOut = $false
                                Reason = 'Settings is absent from the packaged release UIA tree.'
                                Nodes = $lastNodes
                                NodeCount = $lastNodes.Count
                                ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                                Backend = $backend
                                WindowName = $windowName
                                SettingsChecks = $null
                                SettingsNodes = @()
                                ProcessId = $process.Id
                            }
                        }
                        $invoke = $settingsButton.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
                        if ($null -eq $invoke) {
                            return [pscustomobject]@{
                                Ok = $false
                                TimedOut = $false
                                Reason = 'Settings has no native UIA Invoke action.'
                                Nodes = $lastNodes
                                NodeCount = $lastNodes.Count
                                ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                                Backend = $backend
                                WindowName = $windowName
                                SettingsChecks = $null
                                SettingsNodes = @()
                                ProcessId = $process.Id
                            }
                        }
                        $invoke.Invoke()
                    }
                    $settingsWait = Wait-ReleaseUiaSettingsSnapshot -TimeoutSeconds $TimeoutSeconds `
                        -HasExited { $process.HasExited } -ReadSnapshot {
                        if ($backend -eq 'MSAA') {
                            @(Get-ReleaseMsaaNode -WindowHandle $window.Current.NativeWindowHandle)
                        } else {
                            @(Get-ReleaseUiaNode -Window $window)
                        }
                    }
                    $settingsCheck = $settingsWait.Checks
                    $settingsNodes = $settingsWait.Nodes
                    if (-not $settingsWait.Ok) {
                        return [pscustomobject]@{
                            Ok = $false
                            TimedOut = $settingsWait.TimedOut
                            Reason = "$($settingsWait.Reason) Backend: $backend."
                            Nodes = $lastNodes
                            NodeCount = $lastNodes.Count
                            ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                            Backend = $backend
                            WindowName = $windowName
                            SettingsChecks = $settingsCheck
                            SettingsNodes = $settingsNodes
                            ProcessId = $process.Id
                        }
                    }
                    $checkAlert = $backend -eq 'MSAA' -and
                        ($settingsNodes.Name -contains "Announcements (Alt+A)`nScreen reader only")
                    $shutdown = Close-ReleaseViewer -Process $process -WindowHandle $window.Current.NativeWindowHandle `
                        -CheckAlert $checkAlert -TimeoutSeconds $TimeoutSeconds
                    return [pscustomobject]@{
                        Ok = $true
                        Shutdown = $shutdown
                        TimedOut = $false
                        Reason = $null
                        Nodes = $lastNodes
                        NodeCount = $lastNodes.Count
                        ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
                        Backend = $backend
                        WindowName = $windowName
                        Checks = $lastCheck
                        SettingsChecks = $settingsCheck
                        SettingsNodes = $settingsNodes
                        ProcessId = $process.Id
                    }
                }
            }
            Start-Sleep -Milliseconds 300
        } while ([datetime]::UtcNow -lt $deadline)

        $reason = if ($null -eq $lastCheck) { 'No window owned by the launched process appeared in UIA.' }
        else { $lastCheck.Findings -join ' ' }
        return [pscustomobject]@{
            Ok = $false
            Reason = "Release UIA check timed out after $TimeoutSeconds s. $reason"
            Nodes = $lastNodes
            NodeCount = $lastNodes.Count
            ElapsedSeconds = [math]::Round($sw.Elapsed.TotalSeconds, 2)
            Backend = $null
            WindowName = $windowName
            SettingsChecks = $null
            SettingsNodes = @()
            ProcessId = $process.Id
            TimedOut = $true
        }
    }
    finally {
        if (-not $process.HasExited) {
            $process.Kill($true)
            if (-not $process.WaitForExit(10000)) {
                throw "The probe could not stop its own packaged viewer process $($process.Id)."
            }
        }
        $process.Dispose()
    }
}

function Invoke-ReleaseUiaProbe {
    <#
    .DESCRIPTION
    Runs one attempt with separate startup and Settings deadlines. A 2026-09-30 run
    (HEAD 47ab4f5) timed out after 45 s with the OS's own default
    FLUTTERVIEW MSAA object (see Test-ReleaseUiaBareFlutterViewSnapshot);
    the identical exe hash re-ran cleanly moments later. When, and only
    when, a timed-out attempt ends on that exact bare-default signature,
    this relaunches the packaged viewer and runs one more timed attempt
    before failing; any other failure (a real content mismatch, a crash, a
    Settings defect) fails on the first attempt with no retry. The first
    attempt's own snapshot, node count and elapsed time are always kept in
    the result so a retry is visible rather than silently swallowed.
    #>
    param(
        [Parameter(Mandatory)][string]$BundleRoot,
        [string]$FixtureCli,
        [Parameter(Mandatory)][string]$DataRoot,
        [Parameter(Mandatory)][string]$SettingsRoot,
        [Parameter(Mandatory)][string]$ExpectedProjectName,
        [int]$ExpectedOpenCount = 27,
        [int]$ExpectedTotalCount = 28,
        [int]$TimeoutSeconds = 45,
        # Test seam only: real callers never pass this. It lets Pester stub
        # the timed launch-and-wait attempt so the retry-on-bare-FLUTTERVIEW
        # decision can be unit-tested without opening a real window.
        [scriptblock]$AttemptFunction = (Get-Item Function:\Invoke-ReleaseUiaAttempt).ScriptBlock
    )

    if (-not $IsWindows) { throw 'The release UIA gate requires Windows.' }
    if ($TimeoutSeconds -lt 1) { throw 'TimeoutSeconds must be positive.' }
    Add-Type -AssemblyName UIAutomationClient -ErrorAction Stop
    Add-Type -AssemblyName UIAutomationTypes -ErrorAction Stop
    $bundleFull = [System.IO.Path]::GetFullPath($BundleRoot)
    $viewerExe = Join-Path $bundleFull 'tasks_viewer.exe'
    $cliExe = Join-Path $bundleFull 'tasks.exe'
    # Production clients cannot seed or open a standalone synthetic backlog.
    # Record both hashes when the isolated test runner supplies a fixture CLI.
    if ([string]::IsNullOrWhiteSpace($FixtureCli)) { $FixtureCli = $cliExe }
    $appImage = Join-Path $bundleFull 'data/app.so'
    foreach ($path in @($viewerExe, $cliExe, $appImage)) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "The packaged executable '$path' is missing." }
    }
    if (-not (Test-Path -LiteralPath $DataRoot -PathType Container)) { throw "The synthetic store '$DataRoot' is missing." }
    if (-not (Test-Path -LiteralPath $SettingsRoot -PathType Container)) { throw "The isolated settings root '$SettingsRoot' is missing." }

    $fixtureHash = (Get-FileHash -LiteralPath $FixtureCli -Algorithm SHA256).Hash.ToLowerInvariant()
    $viewerHash = (Get-FileHash -LiteralPath $viewerExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $cliHash = (Get-FileHash -LiteralPath $cliExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $appHash = (Get-FileHash -LiteralPath $appImage -Algorithm SHA256).Hash.ToLowerInvariant()
    $dataRootFull = [System.IO.Path]::GetFullPath($DataRoot)
    $settingsRootFull = [System.IO.Path]::GetFullPath($SettingsRoot)

    $attemptArgs = @{
        ViewerExe = $viewerExe
        BundleFull = $bundleFull
        CliExe = $FixtureCli
        DataRootFull = $dataRootFull
        SettingsRootFull = $settingsRootFull
        ExpectedProjectName = $ExpectedProjectName
        ExpectedOpenCount = $ExpectedOpenCount
        ExpectedTotalCount = $ExpectedTotalCount
        TimeoutSeconds = $TimeoutSeconds
    }

    [Console]::Error.WriteLine("UIA attempt 1 starting; timeout ${TimeoutSeconds}s; session $([System.Diagnostics.Process]::GetCurrentProcess().SessionId).")
    $first = & $AttemptFunction @attemptArgs
    [Console]::Error.WriteLine("UIA attempt 1 finished: ok=$($first.Ok), nodes=$($first.NodeCount), elapsed=$($first.ElapsedSeconds)s, reason=$($first.Reason)")
    $attempt = $first
    $retried = $false
    $timeoutProperty = $first.PSObject.Properties['TimedOut']
    if (-not $first.Ok -and $null -ne $timeoutProperty -and $timeoutProperty.Value -and
        (Test-ReleaseUiaBareFlutterViewSnapshot -Nodes $first.Nodes)) {
        $retried = $true
        [Console]::Error.WriteLine('UIA attempt 2 starting after the bare-FLUTTERVIEW startup signature.')
        $attempt = & $AttemptFunction @attemptArgs
        [Console]::Error.WriteLine("UIA attempt 2 finished: ok=$($attempt.Ok), nodes=$($attempt.NodeCount), elapsed=$($attempt.ElapsedSeconds)s, reason=$($attempt.Reason)")
    }

    if ($attempt.Ok) {
        return [pscustomobject]@{
            Ok = $true
            AccessibilityBackend = $attempt.Backend
            ViewerExe = $viewerExe
            ViewerSha256 = $viewerHash
            CliSha256 = $cliHash
            FixtureCliSha256 = $fixtureHash
            AppSha256 = $appHash
            ProcessId = $attempt.ProcessId
            WindowName = $attempt.WindowName
            NodeCount = $attempt.NodeCount
            Checks = $attempt.Checks
            Nodes = $attempt.Nodes
            SettingsChecks = $attempt.SettingsChecks
            SettingsNodes = $attempt.SettingsNodes
            Shutdown = $attempt.Shutdown
            Retried = $retried
            FirstAttempt = if ($retried) {
                [pscustomobject]@{
                    Ok = $first.Ok; Reason = $first.Reason; NodeCount = $first.NodeCount
                    ElapsedSeconds = $first.ElapsedSeconds; Backend = $first.Backend; Nodes = $first.Nodes
                }
            } else { $null }
        }
    }

    $sample = ($attempt.Nodes | Select-Object -First 30 | ConvertTo-Json -Compress -Depth 3)
    $retryNote = if ($retried) {
        $firstSample = ($first.Nodes | Select-Object -First 30 | ConvertTo-Json -Compress -Depth 3)
        "Retried once after a bare FLUTTERVIEW snapshot (first attempt: $($first.Reason) elapsed $($first.ElapsedSeconds)s, $($first.NodeCount) nodes: $firstSample)."
    }
    else { 'Not retried: the failure was not a bare FLUTTERVIEW snapshot.' }
    throw "$($attempt.Reason) Bundle: $bundleFull. app.so sha256: $appHash; viewer sha256: $viewerHash; CLI sha256: $cliHash. $retryNote Final snapshot had $($attempt.NodeCount) nodes: $sample"
}

if ($MyInvocation.InvocationName -ne '.') {
    try {
        $result = Invoke-ReleaseUiaProbe -BundleRoot $BundleRoot -FixtureCli $FixtureCli -DataRoot $DataRoot -SettingsRoot $SettingsRoot `
            -ExpectedProjectName $ExpectedProjectName -ExpectedOpenCount $ExpectedOpenCount `
            -ExpectedTotalCount $ExpectedTotalCount -TimeoutSeconds $TimeoutSeconds
        $result | ConvertTo-Json -Depth 6
    }
    catch {
        Write-Error $_.Exception.Message
        exit 1
    }
}
