[CmdletBinding()]
param(
    [Parameter()]
    [string]$OutputDirectory = "",

    [Parameter()]
    [string]$DatabaseUrl = "",

    [Parameter()]
    [string]$TargetLabel = "sevenboard",

    [Parameter()]
    [switch]$AllowRemote
)

$ErrorActionPreference = "Stop"

function Resolve-Tool([string]$Name) {
    $command = Get-Command $Name -ErrorAction SilentlyContinue
    if (-not $command) {
        throw "$Name is required. Install the PostgreSQL client tools on the backup host."
    }
    return $command.Source
}

function Get-DatabaseHost([string]$Uri) {
    try {
        $parsed = [Uri]$Uri
        if ($parsed.Scheme -notin @("postgres", "postgresql")) {
            throw "unsupported scheme"
        }
        return $parsed.Host
    } catch {
        throw "SEVENBOARD_DATABASE_URL must be a postgres:// or postgresql:// URL."
    }
}

$pgDump = Resolve-Tool "pg_dump"
$pgRestore = Resolve-Tool "pg_restore"
$connection = if ($DatabaseUrl) { $DatabaseUrl } else { $env:SEVENBOARD_DATABASE_URL }
if ([string]::IsNullOrWhiteSpace($connection)) {
    throw "Provide -DatabaseUrl or set SEVENBOARD_DATABASE_URL. The value is never printed."
}

$hostName = Get-DatabaseHost $connection
$isLoopback = $hostName -in @("localhost", "127.0.0.1", "::1")
if (-not $isLoopback -and -not $AllowRemote) {
    throw "Refusing a non-loopback database target. Re-run with -AllowRemote only after confirming the isolated target."
}

if ([string]::IsNullOrWhiteSpace($OutputDirectory)) {
    $OutputDirectory = Join-Path $PSScriptRoot "backups"
}
New-Item -ItemType Directory -Force -Path $OutputDirectory | Out-Null

$safeLabel = ($TargetLabel -replace "[^A-Za-z0-9._-]", "_").Trim("_")
if ([string]::IsNullOrWhiteSpace($safeLabel)) { $safeLabel = "sevenboard" }
$stamp = Get-Date -AsUTC -Format "yyyyMMddTHHmmssZ"
$dumpPath = Join-Path $OutputDirectory ("{0}-{1}.dump" -f $safeLabel, $stamp)
$manifestPath = "$dumpPath.manifest.json"

Write-Host ("Creating PostgreSQL custom-format backup for host '{0}' at '{1}'..." -f $hostName, $dumpPath)
# Do not echo $connection: it can contain a password. pg_dump receives it only as
# an argument to the child process and PostgreSQL client tooling handles the URL.
& $pgDump --format=custom --no-owner --no-privileges --file=$dumpPath $connection
if ($LASTEXITCODE -ne 0) {
    Remove-Item -LiteralPath $dumpPath -Force -ErrorAction SilentlyContinue
    throw "pg_dump failed with exit code $LASTEXITCODE."
}

$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $dumpPath).Hash.ToLowerInvariant()
Write-Host "Checking the dump catalog without restoring or modifying a database..."
& $pgRestore --list $dumpPath | Out-Null
if ($LASTEXITCODE -ne 0) {
    Remove-Item -LiteralPath $dumpPath -Force -ErrorAction SilentlyContinue
    throw "pg_restore --list failed; the dump was removed."
}

$manifest = [ordered]@{
    format = "custom"
    target_label = $safeLabel
    database_host = $hostName
    created_at_utc = (Get-Date).ToUniversalTime().ToString("o")
    dump_file = (Split-Path -Leaf $dumpPath)
    sha256 = $hash
    verified_with = "pg_restore --list"
    restore_policy = "Restore only into a separate PostgreSQL database first; do not overwrite XBoard or the active 7Board database."
}
$manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $manifestPath -Encoding UTF8

Write-Host ("Backup PASS: {0}" -f $dumpPath)
Write-Host ("SHA256: {0}" -f $hash)
Write-Host ("Manifest: {0}" -f $manifestPath)
