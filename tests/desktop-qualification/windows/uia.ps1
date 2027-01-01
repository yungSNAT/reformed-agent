param([Parameter(Mandatory=$true)][int]$AppId, [ValidateSet('chat','cancel','approval','reconnect','legacy','migrated')][string]$Case)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes
$root = (Get-Location).Path
$bin = Join-Path $env:ProgramFiles 'Reformed Agent Desktop'
if ((Split-Path -Parent $root) -ne $PSScriptRoot -or $env:HERMES_HOME -ne "$root\demo" -or
    $env:WEBVIEW2_USER_DATA_FOLDER -ne "$root\webview" -or $env:USERPROFILE -ne "$root\home" -or
    $env:REFORMED_AGENT_HOME -ne "$root\demo" -or $env:TEMP -ne "$root\tmp") { throw 'Profile isolation failed' }
$app = Get-Process -Id $AppId
$null = $app.Handle
if ($app.Path -ne "$bin\reformed-desktop.exe") { throw 'Unexpected desktop' }
$scope = [System.Windows.Automation.TreeScope]::Descendants
$textOnly = [System.Windows.Automation.PropertyCondition]::new(
    [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
    [System.Windows.Automation.ControlType]::Text)

function Write-TestStep([string]$Name) {
    '{0} {1}' -f [DateTime]::UtcNow.ToString('o'), $Name
}
function Wait-TestCondition([string]$Step, [scriptblock]$Probe, [int]$Timeout = 12) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $stale = 0
    do {
        if ($app.HasExited) { throw ('Desktop exited during {0}, code {1}' -f $Step,$app.ExitCode) }
        try {
            if (& $Probe) { return }
        } catch [System.Windows.Automation.ElementNotAvailableException] {
            # WebView2 can replace a control between lookup and use. The next probe finds it again.
            $stale++
        }
        Start-Sleep -Milliseconds 140
    } until ($watch.Elapsed.TotalSeconds -ge $Timeout)
    throw ('Timed out during {0} after {1} stale controls' -f $Step,$stale)
}
function Get-TestControl([string]$Name, [string]$Kind = 'Button') {
    $byName = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::NameProperty, $Name)
    $items = @($window.FindAll($scope,$byName) | Where-Object {
        $_.Current.ControlType.ProgrammaticName -eq ('ControlType.' + $Kind)
    })
    if ($items.Count -gt 1) { throw ('Ambiguous control {0}' -f $Name) }
    if ($items.Count -eq 1) { return $items[0] }
}
function Get-TestText {
    foreach ($item in $window.FindAll($scope,$textOnly)) {
        $s = $item.Current.Name
        if ($s -match 'managed policy load failed') { throw 'Managed policy denied submission' }
        if ($s) { $s.Trim() }
    }
}
function Invoke-TestButton([string]$Name) {
    Wait-TestCondition $Name { (Get-TestControl $Name).Current.IsEnabled }
    $button = Get-TestControl $Name
    if (!$button.Current.IsEnabled) { throw ('Disabled control {0}' -f $Name) }
    $button.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
}
function Wait-TestIdle {
    Wait-TestCondition 'idle' {
        $stop = Get-TestControl 'Stop'
        $stop -and !$stop.Current.IsEnabled -and ((Get-TestText) -contains 'Connected')
    }
}
function Send-TestPrompt([string]$Key, [switch]$Queued) {
    if ($Case -ne 'legacy' -and !$Queued) { Wait-TestIdle }
    $box = Get-TestControl 'Message' 'Edit'
    $value = $box.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
    if ($value.Current.IsReadOnly -or $value.Current.Value) { throw 'Unexpected draft or locked editor' }
    $value.SetValue($Key)
    Start-Sleep -Milliseconds 480
    if ($value.Current.Value -cne $Key) { throw 'Prompt was not entered' }
    Invoke-TestButton 'Send'
    Write-TestStep ('Sent {0}' -f $Key)
}
function Wait-TestReply([string]$Key) {
    Wait-TestCondition ('reply ' + $Key) { (Get-TestText) -contains ('Checked ' + $Key) }
    Wait-TestIdle
    Write-TestStep ('Reply {0}' -f $Key)
}
function Get-TestGateway {
    $children = @(Get-CimInstance -ClassName Win32_Process -Filter "ParentProcessId=$AppId AND Name='reformed.exe'" -Property ProcessId,ParentProcessId,ExecutablePath |
        Where-Object { $_.ExecutablePath -eq "$bin\reformed.exe" })
    if ($children.Count -gt 1) { throw 'Ambiguous gateway' }
    if ($children.Count -eq 1) { return [int]$children[0].ProcessId }
}
function Assert-TestEffect([int]$Count) {
    $file = "$root\tmp\mark.txt"
    if ($Count -eq 0) {
        if (Test-Path -LiteralPath $file) { throw 'Unexpected command effect' }
    } elseif ([IO.File]::ReadAllText($file).Replace([string][char]13,'') -cne ('marker' + [char]10)) {
        throw 'Expected one marker'
    }
}
function Test-ApprovalChoice([string]$Key, [string]$Choice, [int]$Before, [int]$After) {
    Send-TestPrompt $Key
    $command = [IO.File]::ReadAllText("$root\request.txt")
    Wait-TestCondition 'approval card' { (Get-TestControl 'Refuse') -and (Get-TestControl 'Allow once') }
    $details = Get-TestControl 'What the command does' 'Group'
    if ($details) {
        $scroll = $null
        if ($details.TryGetCurrentPattern([System.Windows.Automation.ScrollPattern]::Pattern,[ref]$scroll) -and
            $scroll.Current.VerticallyScrollable) { $scroll.SetScrollPercent(-1,100) }
    }
    Wait-TestCondition 'card command' { (Get-TestText) -ccontains $command }
    Wait-TestCondition 'allow once ready' { (Get-TestControl 'Allow once').Current.IsEnabled }
    Assert-TestEffect $Before
    if ((Get-TestText) -cnotcontains $command) { throw 'Command changed' }
    Invoke-TestButton $Choice
    Wait-TestCondition ('tool response ' + $Key) { (Get-TestText) -match ('^(reported|denied) ' + $Key + '$') }
    Wait-TestIdle
    if (Get-TestControl 'Refuse') { throw 'Card is still open' }
    Assert-TestEffect $After
    Write-TestStep ('{0}, marker lines {1}' -f $Choice,$After)
}
function Test-InterruptedTurn([string]$Key) {
    Send-TestPrompt $Key
    Wait-TestCondition ('stream started ' + $Key) { (Get-TestText) -contains ('Working ' + $Key) }
    if ($Key -eq 'cancel104') {
        Send-TestPrompt 'collision110' -Queued
        Wait-TestCondition 'queued follow-up' { (Get-TestText) -contains 'Waiting for its turn' }
    }
    if (Test-Path -LiteralPath "$root\delays.jsonl") { throw 'Reply finished before interruption' }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    if ($Key -eq 'cancel104') {
        Invoke-TestButton 'Stop'
        Wait-TestIdle
        Wait-TestCondition 'queued text preserved' {
            $text = Get-TestText
            $text -contains 'Stopped' -and $text -contains 'Not sent' -and $text -contains 'collision110'
        }
        if (Test-Path -LiteralPath "$root\delays.jsonl") { throw 'Stop missed the reply' }
        Write-TestStep ('Stopped after {0} ms' -f $watch.ElapsedMilliseconds)
    } else {
        $oldId = Get-TestGateway
        if (!$oldId) { throw 'No owned gateway' }
        $old = Get-Process -Id $oldId
        $null = $old.Handle
        if ($old.Path -ne "$bin\reformed.exe" -or $old.StartTime -lt $app.StartTime -or
            $app.HasExited -or (Get-TestGateway) -ne $oldId) { throw 'Gateway ownership changed' }
        $watch.Restart()
        $old.Kill()
        if (!$old.WaitForExit(4000)) { throw 'Old engine did not exit' }
        Wait-TestCondition 'new engine' { $next = Get-TestGateway; $next -and $next -ne $oldId } -Timeout 25
        Wait-TestIdle
        Write-TestStep ('Gateway {0} replaced by {1}, ready in {2} ms' -f $oldId,(Get-TestGateway),$watch.ElapsedMilliseconds)
        Wait-TestCondition 'interruption warning' { (Get-TestText) -match 'previous reply was interrupted' }
        Invoke-TestButton 'Dismiss previous reply notice'
    }
    Send-TestPrompt 'health108'
    Wait-TestReply 'health108'
    Wait-TestCondition 'delayed reply finished' { Test-Path -LiteralPath "$root\delays.jsonl" } -Timeout 18
    Start-Sleep -Milliseconds 900
    if ((Get-TestText) -match ('Checked ' + $Key)) { throw 'Late completion' }
    Write-TestStep 'No late completion after the delay'
}

try {
    Wait-TestCondition 'desktop window' { $app.Refresh(); $app.MainWindowHandle -ne 0 } -Timeout 30
    $window = [System.Windows.Automation.AutomationElement]::FromHandle($app.MainWindowHandle)
    if ($window.Current.ProcessId -ne $AppId) { throw 'Window ownership changed' }
    if ($Case -eq 'legacy') {
        Wait-TestCondition 'prior engine' { (Get-TestText) -match '^Engine: Connected' } -Timeout 25
        Wait-TestCondition 'prior editor' { (Get-TestControl 'Message' 'Edit').Current.IsEnabled }
        Send-TestPrompt 'upgrade101'
        Wait-TestCondition 'prior reply' { (Get-TestText) -contains 'Assistant: Checked upgrade101' } -Timeout 24
        Write-TestStep 'Received reply in the prior desktop'
        return
    }
    Wait-TestCondition 'connection' { (Get-TestText) -contains 'Connected' } -Timeout 24
    Wait-TestCondition 'private engine' { Get-TestGateway }
    if (Get-TestControl 'Stop with the window') { Invoke-TestButton 'Stop with the window' }
    if ($Case -eq 'migrated') {
        $isButton = [System.Windows.Automation.PropertyCondition]::new(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::Button)
        Wait-TestCondition 'prior chat listed' {
            ((Get-TestText) -contains 'Checked upgrade101') -or
            ($window.FindAll($scope,$isButton) | Where-Object { $_.Current.Name -match '\bupgrade101\b' })
        }
        if ((Get-TestText) -notcontains 'Checked upgrade101') {
            $saved = @($window.FindAll($scope,$isButton) | Where-Object { $_.Current.Name -match '\bupgrade101\b' })
            if ($saved.Count -ne 1) { throw 'Expected one prior chat' }
            Invoke-TestButton $saved[0].Current.Name
        }
        Wait-TestReply 'upgrade101'
        if (@(Get-Content -LiteralPath "$root\requests.jsonl").Count -ne 1) { throw 'Reopen resubmitted the chat' }
        Send-TestPrompt 'return102'
        Wait-TestReply 'return102'
        if ((Get-TestText) -notcontains 'Checked upgrade101') { throw 'Lost prior reply on continuation' }
        return
    }
    Send-TestPrompt 'fresh103'
    Wait-TestReply 'fresh103'
    switch ($Case) {
        'approval' {
            Test-ApprovalChoice -Key 'refuse107' -Choice 'Refuse' -Before 0 -After 0
            Test-ApprovalChoice -Key 'allow106' -Choice 'Allow once' -Before 0 -After 1
            Test-ApprovalChoice -Key 'repeat111' -Choice 'Refuse' -Before 1 -After 1
        }
        'cancel' { Test-InterruptedTurn 'cancel104' }
        'reconnect' { Test-InterruptedTurn 'reconnect105' }
    }
} finally {
    if (!$app.HasExited) { $null = $app.CloseMainWindow() }
}
