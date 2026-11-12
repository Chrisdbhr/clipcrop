# Builds the release body from the commits since the previous tag.
#
# GitHub's own generator only lists merged pull requests, so a repository that pushes straight to
# main ends up with a body containing nothing but a bare changelog URL. This groups the commits by
# Conventional Commit type and links the comparison instead.

param(
    [Parameter(Mandatory = $true)][string]$Version,
    [string]$PreviousTag = "",
    [Parameter(Mandatory = $true)][string]$Repo,
    [string]$OutputFile = "notes.md"
)

$ErrorActionPreference = 'Continue'

$range = if ($PreviousTag) { "$PreviousTag..HEAD" } else { 'HEAD' }
$log = @(git log $range --pretty=format:'%h%x09%s')

$features = @()
$fixes = @()
$other = @()

foreach ($line in $log) {
    if (-not $line) { continue }
    $parts = $line -split "`t", 2
    if ($parts.Count -lt 2) { continue }
    $sha = $parts[0]
    $subject = $parts[1]

    $type = ''
    $text = $subject
    if ($subject -match '^(?<type>[a-zA-Z]+)(\([^)]*\))?!?:\s*(?<rest>.+)$') {
        $type = $Matches['type'].ToLowerInvariant()
        $text = $Matches['rest']
    }

    $entry = "- $text ($sha)"
    switch ($type) {
        'feat' { $features += $entry }
        'fix' { $fixes += $entry }
        default { $other += $entry }
    }
}

$builder = [System.Text.StringBuilder]::new()

function Add-Section([string]$title, $items) {
    if (-not $items -or $items.Count -eq 0) { return }
    [void]$builder.AppendLine("## $title")
    foreach ($item in $items) { [void]$builder.AppendLine($item) }
    [void]$builder.AppendLine()
}

Add-Section 'Features' $features
Add-Section 'Fixes' $fixes
Add-Section 'Other changes' $other

$link = if ($PreviousTag) {
    "https://github.com/$Repo/compare/$PreviousTag...$Version"
} else {
    "https://github.com/$Repo/commits/$Version"
}
[void]$builder.AppendLine("[Full changelog]($link)")

$body = $builder.ToString().TrimEnd()
Set-Content -Path $OutputFile -Value $body -Encoding utf8
Write-Host $body
