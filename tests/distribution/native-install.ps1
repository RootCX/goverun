# Run in a new PowerShell process. Intercept only the installer's HTTP transport.
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ("goverun " + [guid]::NewGuid().ToString("N"))
$binaryFile = (Resolve-Path -LiteralPath $Binary).Path
$release = & $binaryFile --version
if ($LASTEXITCODE -ne 0) { throw 'Cannot run the candidate binary.' }
$digest = (Get-FileHash -LiteralPath $binaryFile -Algorithm SHA256).Hash
$template = Get-Content -Raw -LiteralPath "$PSScriptRoot/../../scripts/install.ps1.in"
$architecture = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
$label = switch ($architecture) {
    'AMD64' { 'x86_64' }
    'ARM64' { 'aarch64' }
    default { throw 'Unsupported runner architecture.' }
}
$script:corrupt = $false
function Invoke-GoverunOfflineDownload {
    if ($args[-1] -eq 'https://github.com/RootCX/goverun/releases/latest/download/install.ps1') {
        if ($script:interrupted) {
            $global:LASTEXITCODE = 18
            return 'throw "Executed an incomplete installer."'
        }
        $global:LASTEXITCODE = 0
        return $script:offlineInstaller
    }
    $source = $args[-3]
    $destination = $args[-1]
    if ($source -ne "https://github.com/RootCX/goverun/releases/download/v$script:expectedCandidate/goverun-windows-$label.exe" -or $args[-2] -ne '-o') {
        throw 'Unexpected release URL or arguments.'
    }
    [IO.File]::Copy($binaryFile, $destination)
    if ($script:corrupt) { [IO.File]::AppendAllText($destination, 'altered') }
    $global:LASTEXITCODE = 0
}

function Invoke-GoverunInstaller([string]$Candidate) {
    $script:expectedCandidate = $Candidate
    $text = $template.Replace('@VERSION@', $Candidate)
    $selected = '@WINDOWS_' + $label.ToUpperInvariant() + '@'
    $text = $text.Replace($selected, $digest)
    # A swapped checksum must fail even when the asset URL is correct.
    $text = $text.Replace('@WINDOWS_X86_64@', ('0' * 64)).Replace('@WINDOWS_AARCH64@', ('0' * 64))
    $text = $text.Replace('& curl.exe ', '& Invoke-GoverunOfflineDownload ')
    if ($text.Contains('curl.exe') -or !$text.Contains('& Invoke-GoverunOfflineDownload ')) {
        throw 'Unexpected installer transport.'
    }
    $script:offlineInstaller = $text
    $script = Invoke-GoverunOfflineDownload -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.ps1 | Out-String; if ($LASTEXITCODE -ne 0) { throw 'Download failed' }; & ([scriptblock]::Create($script))
}

function Assert-GoverunUnsafeProfileRefused {
    $message = Join-Path $root 'rejection.txt'
    $result = Start-Process -FilePath $installedPath -ArgumentList 'link' -NoNewWindow -Wait -PassThru -RedirectStandardError $message
    if ($result.ExitCode -ne 1 -or (Get-Content -Raw -LiteralPath $message) -notmatch 'private local NTFS') {
        throw 'Expected to reject the test profile.'
    }
}

$initialPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$env:GOVERUN_HOME = Join-Path $root 'Private & local'
$env:GOVERUN_INSTALL_DIR = Join-Path $root 'user home\goverun\bin'
$env:GOVERUN_NO_MODIFY_PATH = '1'
$env:Path = "$env:SystemRoot\System32;$env:SystemRoot"
try {
    foreach ($tool in 'node','npm','npx','bun','cargo','rustc') {
        if (Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue) {
            throw "Unexpected external tool on the test PATH ($tool)."
        }
    }
    $script:interrupted = $true
    try {
        Invoke-GoverunInstaller $release
        throw 'Accepted an incomplete download.'
    } catch {
        if ($_.Exception.Message -ne 'Download failed') { throw }
    }
    $script:interrupted = $false
    Invoke-GoverunInstaller $release
    $installedPath = Join-Path $env:GOVERUN_INSTALL_DIR 'goverun.exe'
    if ((& goverun.exe --version) -ne $release) { throw 'Installed version mismatch.' }
    Invoke-GoverunInstaller $release
    $script:corrupt = $true
    try {
        Invoke-GoverunInstaller $release
        throw 'Accepted modified payload.'
    } catch {
        if ($_.Exception.Message -notmatch 'checksum mismatch') { throw }
    }
    $script:corrupt = $false
    try {
        Invoke-GoverunInstaller '0.0.0-wrong'
        throw 'Accepted incorrect version.'
    } catch {
        if ($_.Exception.Message -notmatch 'Unexpected Goverun version') { throw }
    }
    if ((Get-FileHash -LiteralPath $installedPath -Algorithm SHA256).Hash -ne $digest) { throw 'Previous install lost.' }
    if (@(Get-ChildItem -Force -LiteralPath $env:GOVERUN_INSTALL_DIR).Count -ne 1) { throw 'Temporary files left behind.' }
    if ([Environment]::GetEnvironmentVariable('Path', 'User') -ne $initialPath) { throw 'Changed the user PATH during a test.' }
    $app = Join-Path $root ('L' + [char]0xE9 + 'a shop')
    [void][IO.Directory]::CreateDirectory($app)
    Push-Location $app
    try {
        & goverun.exe link --server https://team.example.org --app shop
        if ($LASTEXITCODE -ne 0 -or (& goverun.exe link) -notmatch 'shop .*team\.example\.org') { throw 'Link failed.' }
        $junction = Join-Path $env:GOVERUN_HOME 'redirect'
        [void](New-Item -ItemType Junction -Path $junction -Target $app)
        try {
            Assert-GoverunUnsafeProfileRefused
        } finally {
            [IO.Directory]::Delete($junction)
        }
        if (!(Test-Path -LiteralPath $app)) { throw 'Junction target disappeared.' }
        $fixture = Join-Path $env:GOVERUN_HOME 'synthetic-only'
        [IO.File]::WriteAllText($fixture,'fixture')
        & "$env:SystemRoot\System32\icacls.exe" $fixture /grant '*S-1-1-0:R'
        if ($LASTEXITCODE -ne 0) { throw 'Test ACL setup failed.' }
        Assert-GoverunUnsafeProfileRefused
    } finally {
        Pop-Location
    }
    Write-Output "PASS $label installation, upgrade, integrity and private profile."
    $global:LASTEXITCODE = 0
} finally {
    if (Test-Path -LiteralPath $root) { Remove-Item -Recurse -Force -LiteralPath $root }
}
