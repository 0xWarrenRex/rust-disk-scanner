# Automated Privacy & Binary Sanitization Check (Windows)
# Verifies that tracked source files and compiled binaries contain no local paths or OS usernames.

param(
    [string]$BinaryPath = "dist\RustDisk.exe",
    [string[]]$ExtraBlockedTerms = @()
)

$ErrorActionPreference = "Stop"
Set-Location (Split-Path $PSScriptRoot -Parent)

$failed = $false
$currentUser = $env:USERNAME

Write-Host "=== Privacy & Build Sanitization Check ===" -ForegroundColor Cyan

# Build regex patterns dynamically from current environment (no hardcoded secrets in this script)
$sourcePattern = '(C:\\Users\\[^\\\s`"''<>]+|/Users/[^/\s`"''<>]+|/home/[^/\s`"''<>]+)'
$binaryTerms = @('C:\Users\', '/Users/', '/home/')
$genericUsers = @('runner', 'root', 'admin', 'administrator', 'user', 'builder')
if (-not [string]::IsNullOrWhiteSpace($currentUser) -and $currentUser.Length -ge 3 -and ($genericUsers -notcontains $currentUser.ToLowerInvariant())) {
    $binaryTerms += $currentUser
}
$binaryTerms += $ExtraBlockedTerms

# 1. Check Git-tracked files (excluding this standard/script documentation examples)
Write-Host "`n[1/2] Checking Git-tracked files..." -ForegroundColor Yellow
$tracked = git ls-files | Where-Object {
    $_ -ne "PRIVACY_SANITIZATION.md" -and
    $_ -notlike "scripts/sanitize-check.*"
}

foreach ($file in $tracked) {
    if (-not (Test-Path $file)) { continue }
    $content = Get-Content $file -Raw -ErrorAction SilentlyContinue
    if ([string]::IsNullOrEmpty($content)) { continue }

    if ($content -match $sourcePattern) {
        Write-Host "  [FAIL] Local path pattern found in $file : $($Matches[0])" -ForegroundColor Red
        $failed = $true
    }
    if (-not [string]::IsNullOrWhiteSpace($currentUser) -and $currentUser.Length -ge 3) {
        if ($content -match [regex]::Escape($currentUser)) {
            Write-Host "  [FAIL] Current OS username found in $file" -ForegroundColor Red
            $failed = $true
        }
    }
    foreach ($term in $ExtraBlockedTerms) {
        if (-not [string]::IsNullOrWhiteSpace($term) -and $content -match [regex]::Escape($term)) {
            Write-Host "  [FAIL] Blocked term '$term' found in $file" -ForegroundColor Red
            $failed = $true
        }
    }
}

# 2. Check compiled release binary (if present)
Write-Host "`n[2/2] Checking compiled binary ($BinaryPath)..." -ForegroundColor Yellow
if (Test-Path $BinaryPath) {
    $bytes = [System.IO.File]::ReadAllBytes((Resolve-Path $BinaryPath))
    $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)

    foreach ($term in $binaryTerms) {
        if ([string]::IsNullOrWhiteSpace($term)) { continue }
        $pattern = [regex]::Escape($term)
        $matches = [regex]::Matches($ascii, $pattern, [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)
        if ($matches.Count -gt 0) {
            Write-Host "  [FAIL] Binary contains '$term' ($($matches.Count) hits)" -ForegroundColor Red
            $failed = $true
        }
    }
} else {
    Write-Host "  [SKIP] Binary not found at $BinaryPath" -ForegroundColor Gray
}

if ($failed) {
    Write-Host "`n[ERROR] Sanitization check FAILED. Please scrub the findings above before publishing." -ForegroundColor Red
    exit 1
} else {
    Write-Host "`n[PASS] All privacy and binary sanitization checks passed (0 leaks)." -ForegroundColor Green
    exit 0
}
