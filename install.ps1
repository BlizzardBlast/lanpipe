param(
    [string]$Version = $env:LANPIPE_VERSION,
    [string]$InstallDir = $env:LANPIPE_INSTALL_DIR,
    [switch]$NoModifyPath
)

$ErrorActionPreference = 'Stop'

# Enforce TLS 1.2 on Windows PowerShell 5.1.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # Ignore if runtime manages TLS protocols automatically.
}

if ($env:LANPIPE_NO_MODIFY_PATH -eq '1') {
    $NoModifyPath = $true
}

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw "LOCALAPPDATA is not set. Specify an installation directory with -InstallDir or LANPIPE_INSTALL_DIR."
    }
    $InstallDir = Join-Path $env:LOCALAPPDATA 'lanpipe\bin'
}

$rawArch = if (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) {
    $env:PROCESSOR_ARCHITEW6432
} else {
    $env:PROCESSOR_ARCHITECTURE
}

switch ($rawArch.ToUpperInvariant()) {
    'AMD64' { $target = 'x86_64-pc-windows-msvc' }
    'X64'   { $target = 'x86_64-pc-windows-msvc' }
    'ARM64' {
        Write-Host "Note: Native Windows ARM64 binary is not published yet; installing x86_64 build (runs via Windows ARM64 emulation)."
        $target = 'x86_64-pc-windows-msvc'
    }
    default {
        throw "Unsupported Windows architecture '$rawArch'. Prebuilt binaries are currently published for 64-bit Windows (x86_64)."
    }
}

$repo = 'BlizzardBlast/lanpipe'

if (-not [string]::IsNullOrWhiteSpace($Version)) {
    $ver = $Version.Trim().TrimStart('v')
    $tag = "v$ver"
} else {
    $tag = $null
    try {
        $req = [System.Net.HttpWebRequest]::Create("https://github.com/$repo/releases/latest")
        $req.Method = 'GET'
        $req.AllowAutoRedirect = $false
        $req.UserAgent = 'lanpipe-installer'
        $resp = $req.GetResponse()
        try {
            $location = $resp.Headers['Location']
            if ($location -and $location -match '/releases/tag/(v[^\s/]+)$') {
                $tag = $Matches[1]
            }
        } finally {
            $resp.Close()
        }
    } catch [System.Net.WebException] {
        $resp = $_.Exception.Response
        if ($resp) {
            try {
                $location = $resp.Headers['Location']
                if ($location -and $location -match '/releases/tag/(v[^\s/]+)$') {
                    $tag = $Matches[1]
                }
            } finally {
                $resp.Close()
            }
        }
    }

    if (-not $tag) {
        $apiResp = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers @{ 'User-Agent' = 'lanpipe-installer' }
        if ($apiResp -and $apiResp.tag_name) {
            $tag = [string]$apiResp.tag_name
        }
    }
}

if (-not $tag -or $tag -notmatch '^v\d+\.\d+\.\d+.*$') {
    throw "Could not determine a valid lanpipe release tag (got '$tag'). Set LANPIPE_VERSION or pass -Version explicitly."
}

$ver = $tag.TrimStart('v')
$archiveName = "lanpipe-$ver-$target.zip"
$baseUrl = "https://github.com/$repo/releases/download/$tag"

$tempDir = Join-Path ([IO.Path]::GetTempPath()) ("lanpipe-install-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

try {
    $archivePath = Join-Path $tempDir $archiveName
    $sumsPath = Join-Path $tempDir 'SHA256SUMS.txt'
    $extractDir = Join-Path $tempDir 'extract'

    Write-Host "Downloading $archiveName ($tag)..."
    Invoke-WebRequest -Uri "$baseUrl/$archiveName" -OutFile $archivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing

    $expectedHash = $null
    foreach ($line in Get-Content -Path $sumsPath) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $archiveName) {
                $expectedHash = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }

    if (-not $expectedHash) {
        throw "Could not find SHA-256 entry for '$archiveName' in SHA256SUMS.txt."
    }

    $actualHash = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectedHash) {
        throw "SHA-256 verification failed for '$archiveName'. Expected $expectedHash, got $actualHash."
    }

    Write-Host "SHA-256 verified."

    Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

    $sourceExe = Join-Path $extractDir "lanpipe-$ver-$target\lanpipe.exe"
    if (-not (Test-Path -Path $sourceExe -PathType Leaf)) {
        throw "Expected binary not found inside archive at '$sourceExe'."
    }

    if (-not (Test-Path -Path $InstallDir -PathType Container)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    }

    $destExe = Join-Path $InstallDir 'lanpipe.exe'
    Copy-Item -Path $sourceExe -Destination $destExe -Force

    if (-not $NoModifyPath) {
        $normalizedInstall = $InstallDir.Trim().TrimEnd('\')
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        $userEntries = @()
        if (-not [string]::IsNullOrEmpty($userPath)) {
            $userEntries = $userPath -split ';' | Where-Object { $_ -ne '' }
        }

        $inUserPath = $false
        foreach ($entry in $userEntries) {
            if ($entry.Trim().TrimEnd('\').Equals($normalizedInstall, [StringComparison]::OrdinalIgnoreCase)) {
                $inUserPath = $true
                break
            }
        }

        if (-not $inUserPath) {
            $newUserPath = if ([string]::IsNullOrEmpty($userPath)) {
                $InstallDir
            } else {
                ($userPath.TrimEnd(';') + ';' + $InstallDir)
            }
            [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
            Write-Host "Added '$InstallDir' to your user PATH (open a new terminal if needed)."
        }

        $procEntries = @()
        if (-not [string]::IsNullOrEmpty($env:Path)) {
            $procEntries = $env:Path -split ';' | Where-Object { $_ -ne '' }
        }

        $inProcPath = $false
        foreach ($entry in $procEntries) {
            if ($entry.Trim().TrimEnd('\').Equals($normalizedInstall, [StringComparison]::OrdinalIgnoreCase)) {
                $inProcPath = $true
                break
            }
        }

        if (-not $inProcPath) {
            $env:Path = if ([string]::IsNullOrEmpty($env:Path)) {
                $InstallDir
            } else {
                ($env:Path.TrimEnd(';') + ';' + $InstallDir)
            }
        }
    }

    Write-Host "Installed lanpipe to $destExe"
    & $destExe --version
    Write-Host "Run 'lanpipe' to start a session, or 'lanpipe --help' for options."
} finally {
    if (Test-Path -Path $tempDir) {
        Remove-Item -Path $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
