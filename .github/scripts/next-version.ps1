# Computes the next version from Conventional Commits since the last tag.
#
#   feat: ...      -> minor
#   fix: ...       -> patch
#   anything else  -> patch, so every commit to main ships
#   ! or BREAKING CHANGE -> major
#   [skip release] -> no release
#
# Writes version= and bump= to $GITHUB_OUTPUT when it is set, otherwise prints them.

param([string]$OutputFile = $env:GITHUB_OUTPUT)

# Native commands write warnings to stderr; do not turn those into terminating errors.
$ErrorActionPreference = 'Continue'

function Emit([string]$line) {
    if ($OutputFile) {
        Add-Content -Path $OutputFile -Value $line -Encoding ascii
    }
    Write-Host $line
}

$last = git describe --tags --abbrev=0 2>$null
if ($LASTEXITCODE -ne 0 -or -not $last) {
    $last = 'v0.0.0'
    $range = 'HEAD'
} else {
    $range = "$last..HEAD"
}

$subjects = @(git log $range --pretty=format:'%s')
$bodies = @(git log $range --pretty=format:'%B')

if ($subjects.Count -eq 0) {
    Emit 'bump=none'
    Write-Host "no commits since $last"
    exit 0
}

if ($subjects -match '\[skip release\]') {
    Emit 'bump=none'
    Write-Host 'skip release requested'
    exit 0
}

if (($bodies -join "`n") -match 'BREAKING[ -]CHANGE' -or $subjects -match '^\w+(\(.+\))?!:') {
    $bump = 'major'
} elseif ($subjects -match '^feat(\(.+\))?:') {
    $bump = 'minor'
} else {
    $bump = 'patch'
}

# The first release of a project starts at 0.1.0, not 0.0.1.
if ($range -eq 'HEAD' -and $bump -eq 'patch') { $bump = 'minor' }

$parts = @($last.TrimStart('v').Split('.'))
while ($parts.Count -lt 3) { $parts += '0' }
$major = [int]$parts[0]
$minor = [int]$parts[1]
$patch = [int]$parts[2]

switch ($bump) {
    'major' { $major++; $minor = 0; $patch = 0 }
    'minor' { $minor++; $patch = 0 }
    'patch' { $patch++ }
}

$next = "v$major.$minor.$patch"
Write-Host "last=$last bump=$bump next=$next"
Emit "version=$next"
Emit "bump=$bump"
