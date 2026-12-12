<#
.SYNOPSIS
  Bumps climinal's version (SemVer), updates CHANGELOG.md, commits and tags. Does not push.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts/bump-version.ps1 minor
  powershell -ExecutionPolicy Bypass -File scripts/bump-version.ps1 0.4.0-beta.1
  powershell -ExecutionPolicy Bypass -File scripts/bump-version.ps1 patch -DryRun
#>
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Bump,                  # major | minor | patch | X.Y.Z[-pre]
    [string]$Root = "",
    [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
$utf8 = New-Object System.Text.UTF8Encoding $false
$semver = '^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$'

function Fail($msg) { Write-Host "error: $msg" -ForegroundColor Red; exit 1 }

function Parse-Version($v) {
    $m = [regex]::Match($v, $semver)
    if (-not $m.Success) { return $null }
    [pscustomobject]@{
        Major = [int]$m.Groups[1].Value; Minor = [int]$m.Groups[2].Value; Patch = [int]$m.Groups[3].Value
        Pre = $m.Groups[4].Value; Text = $v
    }
}

# SemVer precedence for what we need: compare the core, then "no pre-release" > "pre-release",
# then pre-release identifiers (numeric < alphanumeric, numbers compared numerically).
function Compare-Version($a, $b) {
    foreach ($k in 'Major', 'Minor', 'Patch') { if ($a.$k -ne $b.$k) { return [Math]::Sign($a.$k - $b.$k) } }
    if ($a.Pre -eq $b.Pre) { return 0 }
    if (-not $a.Pre) { return 1 }
    if (-not $b.Pre) { return -1 }
    $pa = $a.Pre.Split('.'); $pb = $b.Pre.Split('.')
    for ($i = 0; $i -lt [Math]::Min($pa.Length, $pb.Length); $i++) {
        $na = $pa[$i] -match '^\d+$'; $nb = $pb[$i] -match '^\d+$'
        if ($na -and $nb) { $d = [long]$pa[$i] - [long]$pb[$i]; if ($d -ne 0) { return [Math]::Sign($d) } }
        elseif ($na) { return -1 } elseif ($nb) { return 1 }
        else { $c = [string]::CompareOrdinal($pa[$i], $pb[$i]); if ($c -ne 0) { return [Math]::Sign($c) } }
    }
    return [Math]::Sign($pa.Length - $pb.Length)
}

Push-Location $Root
try {
    if (-not (Test-Path .git)) { Fail "$Root is not a git repository" }
    $dirty = git status --porcelain
    if ($dirty) { Fail "working tree has uncommitted changes; commit or stash them first" }

    $cargoPath = Join-Path $Root 'Cargo.toml'
    $cargo = [IO.File]::ReadAllText($cargoPath, $utf8)
    $m = [regex]::Match($cargo, '(?ms)^\[package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $m.Success) { Fail "no [package] version in Cargo.toml" }
    $current = Parse-Version $m.Groups[1].Value
    if (-not $current) { Fail "current version '$($m.Groups[1].Value)' is not valid SemVer" }

    switch ($Bump) {
        'major' { $next = Parse-Version ("{0}.0.0" -f ($current.Major + 1)) }
        'minor' { $next = Parse-Version ("{0}.{1}.0" -f $current.Major, ($current.Minor + 1)) }
        'patch' {
            # 1.2.0-beta.1 + patch => 1.2.0 (finish the pre-release); otherwise bump the patch.
            if ($current.Pre) { $next = Parse-Version ("{0}.{1}.{2}" -f $current.Major, $current.Minor, $current.Patch) }
            else { $next = Parse-Version ("{0}.{1}.{2}" -f $current.Major, $current.Minor, ($current.Patch + 1)) }
        }
        default {
            $next = Parse-Version $Bump
            if (-not $next) { Fail "'$Bump' is not major|minor|patch or a valid SemVer version (X.Y.Z or X.Y.Z-pre)" }
        }
    }
    if ((Compare-Version $next $current) -le 0) { Fail "new version $($next.Text) must be greater than $($current.Text)" }
    $tag = "v$($next.Text)"
    if (git tag --list $tag) { Fail "tag $tag already exists" }

    $changelogPath = Join-Path $Root 'CHANGELOG.md'
    $changelog = [IO.File]::ReadAllText($changelogPath, $utf8)
    $u = [regex]::Match($changelog, '(?ms)^## \[Unreleased\]\s*\r?\n(.*?)(?=^## \[|\z)')
    if (-not $u.Success) { Fail "CHANGELOG.md has no '## [Unreleased]' section" }
    if (-not $u.Groups[1].Value.Trim()) { Write-Host "warning: the Unreleased section is empty" -ForegroundColor Yellow }

    $date = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')
    Write-Host "climinal $($current.Text) -> $($next.Text) ($tag, $date)"
    if ($DryRun) { Write-Host "dry run: nothing changed"; exit 0 }

    $cargo = $cargo.Substring(0, $m.Groups[1].Index) + $next.Text + $cargo.Substring($m.Groups[1].Index + $m.Groups[1].Length)
    [IO.File]::WriteAllText($cargoPath, $cargo, $utf8)

    $changelog = [regex]::Replace($changelog, '(?m)^## \[Unreleased\][ \t]*\r?$', "## [Unreleased]`n`n## [$($next.Text)] - $date", 1)
    [IO.File]::WriteAllText($changelogPath, $changelog, $utf8)

    # Refresh Cargo.lock's entry for climinal without touching other dependencies.
    cargo update --workspace --offline --quiet
    if ($LASTEXITCODE -ne 0) { Fail "cargo update failed" }

    git add Cargo.toml Cargo.lock CHANGELOG.md
    git commit --quiet -m "release: $tag"
    if ($LASTEXITCODE -ne 0) { Fail "git commit failed" }
    git tag -a $tag -m "climinal $($next.Text)"
    if ($LASTEXITCODE -ne 0) { Fail "git tag failed" }
    Write-Host "created commit 'release: $tag' and tag $tag. Push with: git push --follow-tags"
}
finally {
    Pop-Location
}
