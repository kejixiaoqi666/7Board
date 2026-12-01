[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$DumpPath,

    [Parameter()]
    [string]$ManifestPath = ""
)

$ErrorActionPreference = "Stop"
$pgRestore = Get-Command pg_restore -ErrorAction SilentlyContinue
if (-not $pgRestore) {
    throw "pg_restore is required. Install the PostgreSQL client tools on the verification host."
}
if (-not (Test-Path -LiteralPath $DumpPath -PathType Leaf)) {
    throw "Backup file not found: $DumpPath"
}

& $pgRestore.Source --list $DumpPath | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw "pg_restore --list failed for $DumpPath"
}

$actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $DumpPath).Hash.ToLowerInvariant()
if ($ManifestPath) {
    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        throw "Manifest file not found: $ManifestPath"
    }
    $manifest = Get-Content -LiteralPath $ManifestPath -Raw | ConvertFrom-Json
    if ($manifest.sha256 -ne $actual) {
        throw "SHA256 mismatch: manifest=$($manifest.sha256), actual=$actual"
    }
}

Write-Host "Backup verification PASS"
Write-Host ("SHA256: {0}" -f $actual)
Write-Host "No database was modified."
