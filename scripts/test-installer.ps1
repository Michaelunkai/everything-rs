[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string] $SetupPath
)

$ErrorActionPreference = 'Stop'
$setup = (Resolve-Path -LiteralPath $SetupPath).Path
$installDir = Join-Path $env:RUNNER_TEMP ("everything-rs-installer-smoke-" + [Guid]::NewGuid().ToString('N'))
$uninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{59DA7157-F8A8-4F98-A44A-4DB8EC1F2059}_is1'

try {
    $setupArgs = @(
        '/VERYSILENT',
        '/SUPPRESSMSGBOXES',
        '/NORESTART',
        '/CURRENTUSER',
        "/DIR=`"$installDir`""
    )
    $install = Start-Process -FilePath $setup -ArgumentList $setupArgs -Wait -PassThru
    if ($install.ExitCode -ne 0) { throw "Installer exited with code $($install.ExitCode)." }

    $appExe = Join-Path $installDir 'everything-rs.exe'
    if (-not (Test-Path -LiteralPath $appExe -PathType Leaf)) {
        throw "The application was not installed at the selected destination: $installDir"
    }

    if (-not (Test-Path -LiteralPath $uninstallKey)) {
        throw 'The per-user uninstall registry entry was not created.'
    }
    $entry = Get-ItemProperty -LiteralPath $uninstallKey
    if ($entry.DisplayName -ne 'everything-rs') {
        throw "Unexpected uninstall display name: $($entry.DisplayName)"
    }

    $uninstaller = Join-Path $installDir 'unins000.exe'
    if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) {
        throw 'The Inno Setup uninstaller executable is missing.'
    }
    $uninstall = Start-Process -FilePath $uninstaller -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -Wait -PassThru
    if ($uninstall.ExitCode -ne 0) { throw "Uninstaller exited with code $($uninstall.ExitCode)." }
    if (Test-Path -LiteralPath $appExe) { throw 'The application executable remains after uninstall.' }
    if (Test-Path -LiteralPath $uninstallKey) { throw 'The uninstall registry entry remains after uninstall.' }

    Write-Host "Installer smoke test passed: installed at the explicit custom path '$installDir', found the per-user uninstall entry, and uninstalled cleanly."
}
finally {
    if (Test-Path -LiteralPath $installDir) {
        Remove-Item -LiteralPath $installDir -Recurse -Force
    }
}
