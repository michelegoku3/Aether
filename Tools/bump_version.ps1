param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('Desk', 'Dll')]
    [string]$Component,

    [Parameter(Mandatory = $true)]
    [string]$Version,

    # Reports the planned changes and stops: no file is written, no git command runs.
    [switch]$DryRun,

    # Commits the version files without pushing or tagging.
    [switch]$Commit,

    # Commits, pushes main, tags the release and pushes the tag. The tag push is
    # what starts .github/workflows/build.yml.
    [switch]$Push,

    # Tags the test channel (tdesk-/tdll-) instead of the stable one. Implies -Push.
    [switch]$Test,

    # Answers the prompts with yes, so a scripted run needs no console.
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (-not (Test-Path -LiteralPath (Join-Path $root 'AetherDesk'))) {
    throw "Repository root not found from $PSScriptRoot"
}

if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Invalid version '$Version': expected X.Y.Z (for example 1.5.0)."
}

$utf8 = New-Object System.Text.UTF8Encoding($false)
$label = if ($Component -eq 'Desk') { 'AetherDesk' } else { 'AetherDLL' }
$prefix = if ($Component -eq 'Desk') { 'desk' } else { 'dll' }
$testChannel = [bool]$Test
$tag = if ($testChannel) { "t$prefix-$Version" } else { "$prefix-$Version" }
$cmakeVersionPrefix = 'project(AetherDLL LANGUAGES C CXX RC VERSION '
$cmakeVersionRegex = [regex]::Escape($cmakeVersionPrefix) + '([0-9]+\.[0-9]+\.[0-9]+)\)'
$cmakeVersionPlanPattern = '(?m)^(' + [regex]::Escape($cmakeVersionPrefix) + ')[0-9]+\.[0-9]+\.[0-9]+(\))'

# Replaces exactly the captured fields, never every "version" occurrence in the
# file: package-lock.json contains hundreds of dependency versions.
function Set-VersionInText {
    param(
        [string]$Text,
        [string]$Pattern,
        [string]$NewVersion,
        [int]$Expected,
        [string]$Label
    )

    $regex = [regex]::new($Pattern, [System.Text.RegularExpressions.RegexOptions]::Multiline)
    $count = $regex.Matches($Text).Count
    if ($count -ne $Expected) {
        throw "${Label}: expected $Expected version field(s), found $count. Nothing was written."
    }
    $replacement = '${1}' + $NewVersion + '${2}'
    return $regex.Replace($Text, $replacement)
}

function New-Plan {
    param(
        [string]$RelativePath,
        [string]$Pattern,
        [int]$Expected,
        [string]$Label
    )

    $path = Join-Path $root $RelativePath
    if (-not (Test-Path -LiteralPath $path)) {
        throw "File not found: $RelativePath"
    }
    $text = [System.IO.File]::ReadAllText($path)
    $updated = Set-VersionInText -Text $text -Pattern $Pattern -NewVersion $Version -Expected $Expected -Label $Label
    return [pscustomobject]@{ Path = $path; Relative = $RelativePath; OriginalText = $text; Text = $updated }
}

function Get-CurrentVersion {
    if ($Component -eq 'Desk') {
        $text = [System.IO.File]::ReadAllText((Join-Path $root 'AetherDesk/src-tauri/Cargo.toml'))
        $match = [regex]::Match($text, '(?m)^version\s*=\s*"([^"]+)"')
    } else {
        $text = [System.IO.File]::ReadAllText((Join-Path $root 'AetherDLL/CMakeLists.txt'))
        $match = [regex]::Match($text, $cmakeVersionRegex)
    }
    if ($match.Success) {
        return $match.Groups[1].Value
    }
    return 'unknown'
}

function Get-Git {
    param([string[]]$Arguments)

    $output = & git -C $root @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "git $($Arguments -join ' ') failed (exit code $LASTEXITCODE)."
    }
    return (($output | Out-String).Trim())
}

function Test-VersionGreater {
    param([string]$Candidate, [string]$Current)

    if ($Current -notmatch '^\d+\.\d+\.\d+$') {
        throw "Cannot compare versions: current version '$Current' is not X.Y.Z."
    }
    $left = $Candidate -split '\.'
    $right = $Current -split '\.'
    for ($i = 0; $i -lt 3; $i++) {
        if ([int]$left[$i] -ne [int]$right[$i]) {
            return ([int]$left[$i] -gt [int]$right[$i])
        }
    }
    return $false
}

function Test-TagExists {
    param([string]$Name)

    # -q keeps rev-parse silent when the ref is missing; the exit code is the answer.
    & git -C $root rev-parse -q --verify "refs/tags/$Name" | Out-Null
    if ($LASTEXITCODE -eq 0) {
        return $true
    }
    $remote = & git -C $root ls-remote --tags origin "refs/tags/$Name"
    if ($LASTEXITCODE -ne 0) {
        throw "git ls-remote failed while checking tag $Name."
    }
    return [bool]$remote
}

# A tag must point at a commit that anyone can rebuild, so every check runs
# before a single byte is written: a dirty tree, a branch other than main, a
# stale remote ref or an existing tag would otherwise leave a half-cut release.
function Assert-ReleaseReady {
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        throw 'git was not found on PATH.'
    }

    $status = Get-Git @('status', '--porcelain')
    if ($status) {
        throw "The working tree is not clean; commit or stash first:`n$status"
    }

    $branch = Get-Git @('rev-parse', '--abbrev-ref', 'HEAD')
    if ($branch -ne 'main') {
        throw "Releases are cut from 'main' (current branch: $branch)."
    }

    # The push below lands on origin/main, so the remote ref must be current:
    # comparing against a stale ref would let the tag name a commit that is not
    # on the branch.
    Get-Git @('fetch', 'origin', '--tags', '--prune') | Out-Null
    $local = Get-Git @('rev-parse', 'HEAD')
    $remote = Get-Git @('rev-parse', 'refs/remotes/origin/main')
    if ($local -ne $remote) {
        throw 'Local main is not at origin/main; push or pull first.'
    }

    if (Test-TagExists $tag) {
        throw "Tag $tag already exists locally or on origin."
    }
}

$currentVersion = Get-CurrentVersion
$planned = @()

if ($Component -eq 'Desk') {
    $planned += New-Plan 'AetherDesk/package.json' '(?m)^(\s*"version"\s*:\s*")[^"]+(")' 1 'package.json'
    $planned += New-Plan 'AetherDesk/src-tauri/tauri.conf.json' '(?m)^(\s*"version"\s*:\s*")[^"]+(")' 1 'tauri.conf.json'
    $planned += New-Plan 'AetherDesk/src-tauri/Cargo.toml' '(?m)^(version\s*=\s*")[^"]+(")' 1 'Cargo.toml'
    $planned += New-Plan 'AetherDesk/src-tauri/Cargo.lock' '(?ms)(\[\[package\]\]\r?\nname = "aether_desk"\r?\nversion = ")[^"]+(")' 1 'Cargo.lock'

    $lockPath = Join-Path $root 'AetherDesk/package-lock.json'
    $lockOriginal = [System.IO.File]::ReadAllText($lockPath)
    $lockText = Set-VersionInText -Text $lockOriginal -Pattern '(?m)\A(\{\r?\n  "name": "aetherdesk-ui",\r?\n  "version": ")[^"]+(")' -NewVersion $Version -Expected 1 -Label 'package-lock.json root'
    $lockText = Set-VersionInText -Text $lockText -Pattern '(?m)("packages": \{\r?\n    "": \{\r?\n      "name": "aetherdesk-ui",\r?\n      "version": ")[^"]+(")' -NewVersion $Version -Expected 1 -Label 'package-lock.json package'
    $planned += [pscustomobject]@{ Path = $lockPath; Relative = 'AetherDesk/package-lock.json'; OriginalText = $lockOriginal; Text = $lockText }
} else {
    $planned += New-Plan 'AetherDLL/CMakeLists.txt' $cmakeVersionPlanPattern 1 'AetherDLL/CMakeLists.txt'
}

$subject = "${prefix}: from $currentVersion to $Version"

Write-Host ("{0}: {1} -> {2}" -f $label, $currentVersion, $Version)

if ($DryRun) {
    foreach ($change in $planned) {
        Write-Host "  would update $($change.Relative)"
    }
    Write-Host "  would commit: $subject"
    Write-Host "  would tag and push: $tag"
    Write-Host 'Dry run: no file was written and no git command ran.'
    return
}

# The release step is opt-in: -Commit creates a local commit only, and
# -Push/-Test opt into tagging and pushing a release. -Yes skips prompts
# without escalating a local -Commit into a release push.
$commitMode = 'none'
if ($Push -or $Test) {
    $commitMode = 'release'
} elseif ($Commit) {
    $commitMode = 'commit'
}

if ($commitMode -eq 'none') {
    $answer = Read-Host 'Commit and push the release? (y/N)'
    if ($answer -match '^(y|yes)$') {
        $commitMode = 'release'
        if (-not $Test) {
            $testAnswer = Read-Host 'Tag the test channel (tdesk-/tdll-) instead of the stable one? (y/N)'
            if ($testAnswer -match '^(y|yes)$') {
                $testChannel = $true
                $tag = "t$prefix-$Version"
            }
        }
    }
}

if ($commitMode -ne 'none') {
    if ($Version -eq $currentVersion) {
        throw "Version $Version is already the current version."
    }
    if ($commitMode -eq 'release') {
        if (-not (Test-VersionGreater -Candidate $Version -Current $currentVersion)) {
            throw "Version $Version is not greater than the current $currentVersion."
        }
        Assert-ReleaseReady
    }
}

$written = @()
try {
    foreach ($change in $planned) {
        [System.IO.File]::WriteAllText($change.Path, $change.Text, $utf8)
        $written += $change
    }

    foreach ($change in $planned) {
        if ([System.IO.File]::ReadAllText($change.Path) -ne $change.Text) {
            throw "Write verification failed: $($change.Relative)"
        }
        Write-Host "  updated $($change.Relative)"
    }
} catch {
    $writeError = $_
    foreach ($change in $written) {
        try {
            [System.IO.File]::WriteAllText($change.Path, $change.OriginalText, $utf8)
        } catch {
            Write-Warning "Rollback failed for $($change.Relative): $($_.Exception.Message)"
        }
    }
    throw $writeError
}

if ($commitMode -eq 'none') {
    Write-Host 'Done.'
    return
}

Get-Git (@('add', '--') + @($planned | ForEach-Object { $_.Relative })) | Out-Null
Get-Git @('commit', '-m', $subject) | Out-Null

# The pre-commit hook formats whatever is staged and re-stages it. A leftover
# change means the tree no longer matches the commit, so the push would ship
# something nobody built: stop before the tag exists.
$status = Get-Git @('status', '--porcelain')
if ($status) {
    throw "The working tree changed while committing; nothing was pushed:`n$status"
}

Write-Host "  committed: $subject"

if ($commitMode -eq 'commit') {
    Write-Host 'Committed locally. To cut the release:'
    Write-Host '  git push origin main'
    Write-Host "  git tag $tag"
    Write-Host "  git push origin $tag"
    return
}

Get-Git @('push', 'origin', 'main') | Out-Null
Write-Host '  pushed main'

Get-Git @('tag', $tag) | Out-Null
try {
    Get-Git @('push', 'origin', $tag) | Out-Null
} catch {
    throw "$($_.Exception.Message)`nThe commit is on main but the tag is local only. Delete it with 'git tag -d $tag' and push it again."
}
Write-Host "  pushed tag $tag"

Write-Host ''
Write-Host "Released $label $Version under tag $tag."
if ($testChannel) {
    Write-Host 'Test channel: stable users never see this release; it is offered only with "Enable test updates" on.'
}
Write-Host "The workflow builds a draft release and parks on the release-$prefix approval gate; approving it publishes the release."
Write-Host 'Watch the run with: gh run list --workflow=build.yml'
