# Run the developer checkout with the same project and state as ./goverun.
$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath $PSScriptRoot
try {
    & cargo run --quiet --locked --package goverun-cli --features checkout --bin goverun -- --source-checkout @args
    $code = $LASTEXITCODE
} finally {
    Pop-Location
}
exit $code
