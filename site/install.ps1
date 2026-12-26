# Windows PowerShell 5.1 or later
& {
    $ErrorActionPreference = 'Stop'
    $installer = curl.exe -q -fsSL --proto '=https' --proto-redir '=https' https://github.com/RootCX/goverun/releases/latest/download/install.ps1 | Out-String
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($installer)) {
        throw 'Goverun installer download failed.'
    }
    & ([scriptblock]::Create($installer))
}
