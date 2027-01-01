param(
    [string]$Version = $env:LANPIPE_VERSION,
    [string]$InstallDir = $env:LANPIPE_INSTALL_DIR,
    [switch]$NoModifyPath
)

& {
    param(
        [string]$Version,
        [string]$InstallDir,
        [bool]$NoModifyPath,
        [bool]$HasExplicitNoModifyPath
    )

    $prevErrorAction = $ErrorActionPreference
    $prevProgress = $ProgressPreference
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'

    try {
        # Enforce TLS 1.2 on Windows PowerShell 5.1.
        try {
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
        } catch {
            # Ignore if runtime manages TLS protocols automatically.
        }

        if (-not $HasExplicitNoModifyPath -and -not [string]::IsNullOrWhiteSpace($env:LANPIPE_NO_MODIFY_PATH)) {
            if ($env:LANPIPE_NO_MODIFY_PATH.Trim() -match '^(?i:1|true|yes)$') {
                $NoModifyPath = $true
            }
        }

        if ([string]::IsNullOrWhiteSpace($InstallDir)) {
            if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
                throw "LOCALAPPDATA is not set. Specify an installation directory with -InstallDir or LANPIPE_INSTALL_DIR."
            }
            $InstallDir = Join-Path $env:LOCALAPPDATA 'lanpipe\bin'
        }
        $InstallDir = $InstallDir.Trim()
        # Resolve relative paths against PowerShell's $PWD and expand '~' BEFORE validating semicolons.
        $InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
        if ($InstallDir.Contains(';')) {
            throw "InstallDir must not contain semicolons (';')."
        }
        $normalizedInstall = if ($InstallDir.Length -gt 3) { $InstallDir.TrimEnd('\') } else { $InstallDir }

        $rawArch = if (-not [string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) {
            $env:PROCESSOR_ARCHITEW6432
        } else {
            $env:PROCESSOR_ARCHITECTURE
        }

        if ([string]::IsNullOrWhiteSpace($rawArch)) {
            throw "Could not determine Windows processor architecture (PROCESSOR_ARCHITECTURE is unset)."
        }

        switch ($rawArch.Trim().ToUpperInvariant()) {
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
        $headers = @{ 'User-Agent' = 'lanpipe-installer' }

        if (-not [string]::IsNullOrWhiteSpace($Version)) {
            $ver = $Version.Trim() -replace '^v', ''
            $tag = "v$ver"
        } else {
            $tag = $null
            for ($attempt = 1; $attempt -le 3 -and -not $tag; $attempt++) {
                try {
                    $req = [System.Net.HttpWebRequest]::Create("https://github.com/$repo/releases/latest")
                    $req.Method = 'HEAD'
                    $req.AllowAutoRedirect = $false
                    $req.Timeout = 15000
                    $req.ReadWriteTimeout = 15000
                    $req.UserAgent = 'lanpipe-installer'
                    $resp = $req.GetResponse()
                    try {
                        $location = $resp.Headers['Location']
                        if ($location -and $location -match '^https://github\.com/.+/releases/tag/(v[^\s/]+)$') {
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
                            if ($location -and $location -match '^https://github\.com/.+/releases/tag/(v[^\s/]+)$') {
                                $tag = $Matches[1]
                            }
                        } finally {
                            $resp.Close()
                        }
                    }
                }
                if (-not $tag -and $attempt -lt 3) {
                    Start-Sleep -Seconds $attempt
                }
            }

            if (-not $tag) {
                try {
                    $apiResp = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/latest" -Headers $headers -TimeoutSec 30
                    if ($apiResp -and $apiResp.tag_name) {
                        $tag = [string]$apiResp.tag_name
                    }
                } catch {
                    # Fall through to the explicit version error message below.
                }
            }
        }

        if (-not $tag -or $tag -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$') {
            throw "Could not determine a valid lanpipe release tag (got '$tag'). Set LANPIPE_VERSION or pass -Version explicitly."
        }

        $ver = $tag -replace '^v', ''
        $archiveName = "lanpipe-$ver-$target.zip"
        $baseUrl = "https://github.com/$repo/releases/download/$tag"

        $tempDir = Join-Path ([IO.Path]::GetTempPath()) ("lanpipe-install-" + [Guid]::NewGuid().ToString('N'))
        [void][System.IO.Directory]::CreateDirectory($tempDir)

        try {
            $archivePath = Join-Path $tempDir $archiveName
            $sumsPath = Join-Path $tempDir 'SHA256SUMS.txt'
            $extractDir = Join-Path $tempDir 'extract'

            function Invoke-DownloadWithRetry {
                param(
                    [string]$Uri,
                    [string]$OutFile,
                    [int]$TimeoutSec
                )
                if ($Uri -notmatch '^https://') {
                    throw "Refusing non-HTTPS download URL: '$Uri'."
                }
                $attempt = 0
                while ($true) {
                    $attempt += 1
                    try {
                        $resp = Invoke-WebRequest -Uri $Uri -OutFile $OutFile -Headers $headers -TimeoutSec $TimeoutSec -UseBasicParsing -PassThru
                        $finalUri = $null
                        if ($resp -and $resp.BaseResponse) {
                            if ($resp.BaseResponse.PSObject.Properties['ResponseUri'] -and $resp.BaseResponse.ResponseUri) {
                                $finalUri = $resp.BaseResponse.ResponseUri.AbsoluteUri
                            } elseif ($resp.BaseResponse.PSObject.Properties['RequestMessage'] -and $resp.BaseResponse.RequestMessage -and $resp.BaseResponse.RequestMessage.RequestUri) {
                                $finalUri = $resp.BaseResponse.RequestMessage.RequestUri.AbsoluteUri
                            }
                        }
                        if ($finalUri -and $finalUri -notmatch '^https://') {
                            if (Test-Path -LiteralPath $OutFile) {
                                Remove-Item -LiteralPath $OutFile -Force -ErrorAction SilentlyContinue
                            }
                            throw "Refusing non-HTTPS redirect target: '$finalUri'."
                        }
                        return
                    } catch {
                        if ($_.Exception.Message -match '^Refusing non-HTTPS' -or $attempt -ge 3) { throw }
                        Start-Sleep -Seconds $attempt
                    }
                }
            }

            Write-Host "Downloading $archiveName ($tag)..."
            Invoke-DownloadWithRetry -Uri "$baseUrl/$archiveName" -OutFile $archivePath -TimeoutSec 120
            Invoke-DownloadWithRetry -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -TimeoutSec 30

            $expectedHash = $null
            foreach ($line in Get-Content -LiteralPath $sumsPath -Encoding UTF8) {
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

            $actualHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($actualHash -ne $expectedHash) {
                throw "SHA-256 verification failed for '$archiveName'. Expected $expectedHash, got $actualHash."
            }

            Write-Host "SHA-256 verified."

            Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir -Force

            $sourceExe = Join-Path $extractDir "lanpipe-$ver-$target\lanpipe.exe"
            if (-not (Test-Path -LiteralPath $sourceExe -PathType Leaf)) {
                throw "Expected binary not found inside archive at '$sourceExe'."
            }

            if (-not (Test-Path -LiteralPath $InstallDir -PathType Container)) {
                [void][System.IO.Directory]::CreateDirectory($InstallDir)
            }

            # Best-effort sweep of stale backups left behind by previous upgrades of a running lanpipe.exe.
            Get-ChildItem -LiteralPath $InstallDir -Filter 'lanpipe.exe.old.*' -File -ErrorAction SilentlyContinue | ForEach-Object {
                Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
            }

            $destExe = Join-Path $InstallDir 'lanpipe.exe'
            $stagingExe = Join-Path $InstallDir ("lanpipe.new." + [Guid]::NewGuid().ToString('N') + ".exe")
            $backupExe = Join-Path $InstallDir ("lanpipe.exe.old." + [Guid]::NewGuid().ToString('N'))

            try {
                Copy-Item -LiteralPath $sourceExe -Destination $stagingExe -Force
                # Smoke-test staged binary BEFORE replacing any existing install or modifying PATH.
                $global:LASTEXITCODE = $null
                $versionOutput = & $stagingExe --version
                if ($null -eq $LASTEXITCODE -or $LASTEXITCODE -ne 0) {
                    throw "Downloaded binary failed '--version' check (exit code $LASTEXITCODE); existing installation was left untouched."
                }
                $movedOld = $false
                if (Test-Path -LiteralPath $destExe -PathType Leaf) {
                    Move-Item -LiteralPath $destExe -Destination $backupExe -Force
                    $movedOld = $true
                }
                try {
                    Move-Item -LiteralPath $stagingExe -Destination $destExe -Force
                } catch {
                    if ($movedOld -and (Test-Path -LiteralPath $backupExe -PathType Leaf)) {
                        Move-Item -LiteralPath $backupExe -Destination $destExe -Force -ErrorAction SilentlyContinue
                    }
                    throw
                }
                if ($movedOld) {
                    try {
                        Remove-Item -LiteralPath $backupExe -Force -ErrorAction Stop
                    } catch {
                        Write-Host "Note: Previous binary backup '$backupExe' is still in use; it will be cleaned up after it exits or on the next install."
                    }
                }
            } finally {
                if (Test-Path -LiteralPath $stagingExe -PathType Leaf) {
                    Remove-Item -LiteralPath $stagingExe -Force -ErrorAction SilentlyContinue
                }
            }

            if (-not $NoModifyPath) {
                $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
                if ($envKey) {
                    try {
                        $rawUserPath = $envKey.GetValue(
                            'Path',
                            '',
                            [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames
                        )
                        $userPath = if ($null -eq $rawUserPath) { '' } else { [string]$rawUserPath }
                        $userEntries = @()
                        if (-not [string]::IsNullOrEmpty($userPath)) {
                            $userEntries = $userPath -split ';' | Where-Object { $_ -ne '' }
                        }

                        $inUserPath = $false
                        foreach ($entry in $userEntries) {
                            $expanded = [Environment]::ExpandEnvironmentVariables($entry.Trim().Trim('"').Replace('/', '\'))
                            $normEntry = if ($expanded.Length -gt 3) { $expanded.TrimEnd('\') } else { $expanded }
                            if ($normEntry.Equals($normalizedInstall, [StringComparison]::OrdinalIgnoreCase)) {
                                $inUserPath = $true
                                break
                            }
                        }

                        if (-not $inUserPath) {
                            $newUserPath = if ([string]::IsNullOrEmpty($userPath.Trim(';'))) {
                                $normalizedInstall
                            } else {
                                ($userPath.TrimEnd(';') + ';' + $normalizedInstall)
                            }
                            $envKey.SetValue(
                                'Path',
                                $newUserPath,
                                [Microsoft.Win32.RegistryValueKind]::ExpandString
                            )
                            try {
                                if (-not ('Win32.LanpipeEnvNotify' -as [type])) {
                                    $sig = '[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Auto)] public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);'
                                    [void](Add-Type -MemberDefinition $sig -Name 'LanpipeEnvNotify' -Namespace 'Win32' -ErrorAction Stop)
                                }
                                $result = [UIntPtr]::Zero
                                [void][Win32.LanpipeEnvNotify]::SendMessageTimeout([IntPtr]0xffff, 0x001A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result)
                            } catch {
                                # Ignore if restricted policy blocks Add-Type broadcast; new terminals still read HKCU\Environment.
                            }
                            Write-Host "Added '$normalizedInstall' to your user PATH (open a new terminal if needed)."
                        }
                    } finally {
                        $envKey.Dispose()
                    }
                }

                $procEntries = @()
                if (-not [string]::IsNullOrEmpty($env:Path)) {
                    $procEntries = $env:Path -split ';' | Where-Object { $_ -ne '' }
                }

                $inProcPath = $false
                foreach ($entry in $procEntries) {
                    $expanded = [Environment]::ExpandEnvironmentVariables($entry.Trim().Trim('"').Replace('/', '\'))
                    $normEntry = if ($expanded.Length -gt 3) { $expanded.TrimEnd('\') } else { $expanded }
                    if ($normEntry.Equals($normalizedInstall, [StringComparison]::OrdinalIgnoreCase)) {
                        $inProcPath = $true
                        break
                    }
                }

                if (-not $inProcPath) {
                    $env:Path = if ([string]::IsNullOrEmpty(([string]$env:Path).Trim(';'))) {
                        $normalizedInstall
                    } else {
                        ($env:Path.TrimEnd(';') + ';' + $normalizedInstall)
                    }
                }
            }

            Write-Host "Installed lanpipe to $destExe"
            if ($versionOutput) {
                Write-Host $versionOutput
            }
            Write-Host "Run 'lanpipe' to start a session, or 'lanpipe --help' for options."
        } finally {
            if (Test-Path -LiteralPath $tempDir) {
                Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
    } finally {
        $ErrorActionPreference = $prevErrorAction
        $ProgressPreference = $prevProgress
    }
} $Version $InstallDir ([bool]$NoModifyPath) ($PSBoundParameters.ContainsKey('NoModifyPath'))
