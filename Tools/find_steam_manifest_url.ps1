param(
    # Target Steam client build ID (the "version" field inside steam_client_win64).
    # Omit to list recent builds and their commit-pinned manifest URLs.
    [Parameter(Position = 0)]
    [ValidatePattern('^\d+$')]
    [string]$Build,

    # Print a table of the most recent builds instead of searching for one.
    [switch]$List,

    # Maximum number of commits to inspect (for -List, number of rows to show;
    # for -Build, maximum history depth to search).
    [ValidateRange(1, 300)]
    [int]$Limit = 10,

    # Steam client manifest channel in SteamDatabase/SteamTracking.
    [ValidateSet('stable', 'beta')]
    [string]$Channel = 'stable',

    # Print only the raw manifest URL (for piping to clip / Set-Clipboard).
    [switch]$Raw,

    # Print a ready-to-paste JSON fragment with approved_build and manifest_url.
    [switch]$Json,

    # Optional GitHub token to raise the commits API rate limit.
    [string]$Token = $(if ($env:GITHUB_TOKEN) { $env:GITHUB_TOKEN } elseif ($env:GH_TOKEN) { $env:GH_TOKEN } else { '' })
)

$ErrorActionPreference = 'Stop'

# Ensure TLS 1.2 on Windows PowerShell 5.1 before calling GitHub endpoints.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$repo = 'SteamDatabase/SteamTracking'
$manifestPath = if ($Channel -eq 'beta') {
    'ClientManifest/steam_client_publicbeta_win64'
} else {
    'ClientManifest/steam_client_win64'
}

$apiHeaders = @{
    'User-Agent' = 'Aether-SteamManifestTool'
    'Accept'     = 'application/vnd.github+json'
}
if (-not [string]::IsNullOrWhiteSpace($Token)) {
    $apiHeaders['Authorization'] = "Bearer $Token"
}

$rawHeaders = @{
    'User-Agent' = 'Aether-SteamManifestTool'
}

function Get-ManifestVersion {
    param([Parameter(Mandatory = $true)][string]$Sha)

    $url = "https://raw.githubusercontent.com/$repo/$Sha/$manifestPath"
    try {
        $content = Invoke-RestMethod -Uri $url -Headers $rawHeaders -TimeoutSec 15
    } catch {
        Write-Warning "Skipping commit ${Sha}: $($_.Exception.Message)"
        return $null
    }
    if ($content -match '"version"\s+"(\d+)"') {
        return [PSCustomObject]@{
            Build = $Matches[1]
            Url   = $url
        }
    }
    return $null
}

function Get-ManifestCommits {
    param([Parameter(Mandatory = $true)][int]$MaxCount)

    $results = New-Object System.Collections.Generic.List[object]
    $page = 1
    while ($results.Count -lt $MaxCount) {
        $perPage = [Math]::Min(100, $MaxCount - $results.Count)
        $uri = "https://api.github.com/repos/$repo/commits?path=$manifestPath&per_page=$perPage&page=$page"
        $batch = Invoke-RestMethod -Uri $uri -Headers $apiHeaders -TimeoutSec 20
        if (-not $batch -or $batch.Count -eq 0) {
            break
        }
        foreach ($commit in $batch) {
            $results.Add($commit)
        }
        if ($batch.Count -lt $perPage) {
            break
        }
        $page++
    }
    return $results
}

$searchMode = (-not [string]::IsNullOrWhiteSpace($Build)) -and (-not $List)

if ($searchMode) {
    # Default -Limit is 10 for listing; bump the search depth unless the caller
    # passed an explicit -Limit.
    $maxCommits = if ($PSBoundParameters.ContainsKey('Limit')) { $Limit } else { 50 }
    $commits = Get-ManifestCommits -MaxCount $maxCommits

    foreach ($commit in $commits) {
        $sha = $commit.sha
        $info = Get-ManifestVersion -Sha $sha
        if ($info -and $info.Build -eq $Build) {
            $date = $commit.commit.committer.date
            if ($Raw) {
                Write-Output $info.Url
                exit 0
            }
            if ($Json) {
                $snippet = [ordered]@{
                    approved_build = [uint64]$info.Build
                    manifest_url   = $info.Url
                } | ConvertTo-Json
                Write-Output $snippet
                exit 0
            }

            Write-Host "Build:        $($info.Build)" -ForegroundColor Green
            Write-Host "Channel:      $Channel"
            Write-Host "Date (UTC):   $date"
            Write-Host "Commit:       $sha"
            Write-Host "manifest_url: $($info.Url)" -ForegroundColor Cyan
            exit 0
        }
    }

    Write-Error "Build '$Build' not found in the last $($commits.Count) commits of $manifestPath. Retry with a larger -Limit (up to 300)."
    exit 1
}

# List mode: show recent distinct builds with their latest commit-pinned URL.
$commits = Get-ManifestCommits -MaxCount $Limit
$seenBuilds = New-Object System.Collections.Generic.HashSet[string]
$rows = New-Object System.Collections.Generic.List[object]

foreach ($commit in $commits) {
    $sha = $commit.sha
    $info = Get-ManifestVersion -Sha $sha
    if (-not $info) {
        continue
    }
    if (-not $seenBuilds.Add($info.Build)) {
        continue
    }
    $rows.Add([PSCustomObject]@{
        Build       = $info.Build
        DateUtc     = $commit.commit.committer.date
        ManifestUrl = $info.Url
    })
}

if ($Json) {
    $rows | ConvertTo-Json
} else {
    $rows | Format-Table -AutoSize -Wrap
}
