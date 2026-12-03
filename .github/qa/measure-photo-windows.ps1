param([Parameter(Mandatory)][string]$Binary)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_OS -ne 'Windows' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'This capture uses the spooler of a disposable hosted Windows machine.'
}
$Binary = (Resolve-Path -LiteralPath $Binary).Path
$driver = 'Microsoft Print to PDF'
$feature = 'Printing-PrintToPDFServices-Features'
Set-Service Spooler -StartupType Manual
Start-Service Spooler
if (-not (Get-PrinterDriver -Name $driver -ErrorAction SilentlyContinue)) {
    $current = Get-WindowsOptionalFeature -Online -FeatureName $feature
    if ($current.State -ne 'Enabled') {
        $change = Enable-WindowsOptionalFeature -Online -FeatureName $feature -NoRestart
        if ($change.RestartNeeded) { throw 'The inbox Print to PDF feature requires a restart.' }
    }
    if (-not (Get-PrinterDriver -Name $driver -ErrorAction SilentlyContinue)) {
        Add-PrinterDriver -Name $driver
    }
}
$installed = Get-PrinterDriver -Name $driver
$installed | Select-Object Name, Manufacturer, MajorVersion |
    ConvertTo-Json | Write-Output

$tag = [Guid]::NewGuid().ToString('N')
$output = New-Item -ItemType Directory -Path (Join-Path $PWD 'lightcraft-print-output')
$queues = @{}
$ports = @{}
try {
    foreach ($case in 'letter-color', 'a4-gray') {
        $name = "LightCraft QA $tag $case"
        $port = Join-Path $output.FullName "$case.pdf"
        if ((Test-Path -LiteralPath $port) -or (Get-Printer -Name $name -ErrorAction SilentlyContinue)) {
            throw 'The private destination already exists.'
        }
        Add-PrinterPort -Name $port
        $ports[$case] = $port
        Add-Printer -Name $name -DriverName $driver -PortName $port
        $queues[$case] = $name
        $queue = Get-Printer -Name $name
        if ($queue.PortName -ne $port -or $queue.Shared -or $queue.DriverName -ne $driver) {
            throw 'The queue is not bound exclusively to the private file port and expected driver.'
        }
        Set-PrintConfiguration -PrinterName $name -PaperSize Letter
        if ((Get-PrintConfiguration -PrinterName $name).PaperSize -ne 'Letter') {
            throw 'Both private queues must start with Letter as their default.'
        }
        if (Get-PrintJob -PrinterName $name) { throw 'The new private queue is not empty.' }
    }
    python .github/qa/drive-photo-print.py $Binary ($queues['letter-color']) ($queues['a4-gray']) $output.FullName
    if ($LASTEXITCODE) { throw 'LightCraft desktop did not complete both jobs' }
    foreach ($case in 'letter-color', 'a4-gray') {
        $deadline = (Get-Date).AddSeconds(60)
        do {
            $file = Get-Item -LiteralPath $ports[$case] -ErrorAction SilentlyContinue
            if ($file.Length -gt 0 -and -not (Get-PrintJob -PrinterName $queues[$case])) { break }
            if ((Get-Date) -gt $deadline) { throw "Timed out waiting for $case PDF output." }
            Start-Sleep -Seconds 1
        } while ($true)
        Get-FileHash -LiteralPath $file.FullName | Format-List
    }
} finally {
    foreach ($name in $queues.Values) {
        try { Remove-Printer -Name $name } catch { Write-Warning "Could not remove private queue: $_" }
    }
    foreach ($path in $ports.Values) {
        try {
            $port = Get-PrinterPort | Where-Object Name -eq $path
            if ($port) { Remove-PrinterPort -InputObject $port }
        } catch { Write-Warning "Could not remove private file port on disposable runner: $_" }
    }
}
