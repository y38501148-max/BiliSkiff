param([Parameter(Mandatory)][string]$AppDirectory, [string]$AppName = 'BiliSkiff.exe')
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$env:BILISKIFF_CONFIG_DIR = Join-Path $env:RUNNER_TEMP 'BiliSkiff-gui-test'
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = '--force-renderer-accessibility'
$exe = Join-Path $AppDirectory $AppName
$process = Start-Process -FilePath $exe -PassThru
try {
    $deadline = (Get-Date).AddSeconds(60)
    $found = $false
    do {
        Start-Sleep -Milliseconds 800
        $process.Refresh()
        if ($process.HasExited) { throw "GUI exited with $($process.ExitCode)" }
        if ($process.MainWindowHandle -eq 0) { continue }
        $window = [System.Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
        if ($window.Current.Name -ne 'BiliSkiff') { continue }
        $tree = [System.Windows.Automation.TreeScope]::Descendants
        $condition = [System.Windows.Automation.Condition]::TrueCondition
        $elements = $window.FindAll($tree, $condition)
        $names = @($elements | ForEach-Object { $_.Current.Name })
        $found = ($names -contains '我的收藏') -and ($names -contains '新建下载') -and ($names -contains '开始下载')
    } while (-not $found -and (Get-Date) -lt $deadline)
    if (-not $found) {
        Write-Host "Accessible names:" ($names -join ', ')
        throw 'Failed to render the download form in WebView2'
    }
    $favorites = $elements | Where-Object { $_.Current.Name -eq '我的收藏' -and $_.Current.ControlType.ProgrammaticName -eq 'ControlType.Button' } | Select-Object -First 1
    $favorites.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
    $deadline = (Get-Date).AddSeconds(12)
    do {
        Start-Sleep -Milliseconds 300
        $after = @($window.FindAll($tree, $condition) | ForEach-Object { $_.Current.Name })
    } while ($after -notcontains '登录后查看收藏夹' -and (Get-Date) -lt $deadline)
    if ($after -notcontains '登录后查看收藏夹') { throw 'The favorites view did not open' }
    Write-Host 'Desktop form and signed-out favorites view passed.'
} finally {
    if (-not $process.HasExited) {
        [void]$process.CloseMainWindow()
        if (-not $process.WaitForExit(12000)) { Stop-Process -Id $process.Id -Force }
    }
}
