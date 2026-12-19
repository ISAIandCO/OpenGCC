[CmdletBinding()]
param([switch]$SmokeTest, [string]$SevenZipArchive, [string]$OutputDirectory)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
if (!$OutputDirectory) { $OutputDirectory = Join-Path $repo 'dist' }
$dist = (New-Item -ItemType Directory -Path $OutputDirectory -Force).FullName
$stage = Join-Path $dist ('.build-' + [guid]::NewGuid().ToString('N'))
$bundle = Join-Path $stage 'bundle'
$zipName = 'OpenGCC-windows-x64.zip'
$lockPath = Join-Path $dist '.build.lock'
$lock = [IO.File]::Open($lockPath, 'OpenOrCreate', 'Write', 'None')

Push-Location -LiteralPath $repo
try {
    $metadata = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
    if ($LASTEXITCODE) { throw "Cargo metadata failed ($LASTEXITCODE)." }
    $version = ($metadata.packages | Where-Object name -eq 'opengcc').version
    if (!$version) { throw 'Cargo package version is missing.' }
    cargo rustc --locked --release --bin OpenGCC -- -C link-arg=/DEBUG:NONE
    if ($LASTEXITCODE) { throw "Rust build failed ($LASTEXITCODE)." }

    dotnet restore ui/OpenGCC.csproj --runtime win-x64 --source https://api.nuget.org/v3/index.json "-p:Version=$version"
    if ($LASTEXITCODE) { throw "NuGet restore failed ($LASTEXITCODE)." }
    dotnet publish ui/OpenGCC.csproj --configuration Release --runtime win-x64 --no-restore --output $bundle "-p:Version=$version" -p:DebugType=None -p:DebugSymbols=false
    if ($LASTEXITCODE) { throw "WinUI publish failed ($LASTEXITCODE)." }

    # shortcut: Some WinUI builds omit compiled resources, remove when the pinned SDK publishes them.
    $targetDir = dotnet msbuild ui/OpenGCC.csproj -nologo -property:Configuration=Release -property:RuntimeIdentifier=win-x64 -getProperty:TargetDir
    if ($LASTEXITCODE) { throw "Could not locate compiled WinUI resources ($LASTEXITCODE)." }
    $targetDir = (Resolve-Path -LiteralPath $targetDir).Path.TrimEnd([IO.Path]::DirectorySeparatorChar)
    Get-ChildItem -LiteralPath $targetDir -File -Recurse |
        Where-Object { $_.Extension -eq '.xbf' -or ($_.Name -eq 'OpenGCC.pri' -and $_.DirectoryName -eq $targetDir) } |
        ForEach-Object {
            $relative = $_.FullName.Substring($targetDir.Length + 1)
            if (!$relative.StartsWith('publish\', [StringComparison]::OrdinalIgnoreCase)) {
                $destination = Join-Path $bundle $relative
                New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
                Copy-Item -LiteralPath $_.FullName -Destination $destination -Force
            }
        }
    foreach ($resource in 'App.xbf', 'OpenGCC.pri') {
        if (!(Test-Path -LiteralPath (Join-Path $bundle $resource) -PathType Leaf)) { throw "OpenGCC resource is missing: $resource" }
    }

    $cargoTarget = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    Copy-Item -LiteralPath (Join-Path $cargoTarget 'release\OpenGCC.exe') -Destination (Join-Path $bundle 'OpenGCC.Backend.exe')
    & (Join-Path $repo 'scripts/Build-HardwareMsi.ps1') -Backend (Join-Path $bundle 'OpenGCC.Backend.exe') -Destination (Join-Path $bundle 'OpenGCC.Hardware.msi') -Version $version
    Copy-Item -LiteralPath 'README.md', 'LICENSE' -Destination $bundle
    Copy-Item -LiteralPath 'docs' -Destination $bundle -Recurse
    $bundleScripts = (New-Item -ItemType Directory -Path (Join-Path $bundle 'scripts')).FullName
    Copy-Item -LiteralPath 'scripts/Test-OpenGccIdentity.ps1', 'scripts/Get-GccDiagnostics.ps1', 'scripts/Import-GccComponents.ps1', 'scripts/Install-OpenGCC.ps1' -Destination $bundleScripts

    $extractorVersion = '26.06'
    $extractorArchive = if ($SevenZipArchive) {
        (Resolve-Path -LiteralPath $SevenZipArchive).Path
    } else {
        $download = Join-Path $stage '7z2606-x64.exe'
        Invoke-WebRequest -UseBasicParsing -TimeoutSec 60 -Uri "https://github.com/ip7z/7zip/releases/download/$extractorVersion/7z2606-x64.exe" -OutFile $download
        $download
    }
    $extractor = (New-Item -ItemType Directory -Path (Join-Path $bundle 'tools\7zip')).FullName
    if ((Get-FileHash -LiteralPath $extractorArchive -Algorithm SHA256).Hash -ne '9B697F65ECC2D9B0152F5EE96D72DDE522A7827690349D9307935DACF40F42EC') {
        throw 'Unexpected SHA-256 for the 7-Zip distribution.'
    }
    $members = @('7z.exe', '7z.dll', 'License.txt')
    $sevenZip = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) '7-Zip\7z.exe'
    if (Test-Path -LiteralPath $sevenZip -PathType Leaf) {
        & $sevenZip e -y "-o$extractor" $extractorArchive @members | Out-Null
    } else {
        & (Join-Path ([Environment]::SystemDirectory) 'tar.exe') -xf $extractorArchive -C $extractor @members
    }
    if ($LASTEXITCODE) { throw "7-Zip extraction failed ($LASTEXITCODE)." }
    foreach ($name in $members) {
        if (!(Test-Path -LiteralPath (Join-Path $extractor $name) -PathType Leaf)) { throw "7-Zip resource is missing: $name" }
    }
    Set-Content -LiteralPath (Join-Path $extractor 'Source.txt') -Encoding ascii -Value "https://github.com/ip7z/7zip/releases/tag/$extractorVersion"

    $restored = Get-Content -Raw -LiteralPath 'ui/obj/project.assets.json' | ConvertFrom-Json
    $published = Get-Content -Raw -LiteralPath (Join-Path $bundle 'OpenGCC.deps.json') | ConvertFrom-Json
    $packages = @($restored.libraries.PSObject.Properties.Name | Where-Object { $_ -match '^Microsoft\.WindowsAppSDK[./]' }) +
        @($published.libraries.PSObject.Properties.Name | Where-Object { $_ -match '^runtimepack\.Microsoft\.NETCore\.App\.Runtime\.' } | ForEach-Object { $_ -replace '^runtimepack\.' })
    $notices = (New-Item -ItemType Directory -Path (Join-Path $bundle 'licenses')).FullName
    foreach ($package in $packages) {
        $name, $version = $package.ToLowerInvariant().Split('/')
        $folder = $restored.packageFolders.PSObject.Properties.Name |
            ForEach-Object { Join-Path $_ "$name\$version" } |
            Where-Object { Test-Path -LiteralPath $_ -PathType Container } | Select-Object -First 1
        if (!$folder) { throw "Restored package directory missing: $package" }
        foreach ($file in (Get-ChildItem -LiteralPath $folder -File | Where-Object Name -Match '^(license|notice|third-party-notices)\.txt$')) {
            Copy-Item -LiteralPath $file.FullName -Destination (Join-Path $notices "$name-$($file.Name.ToLowerInvariant())")
        }
    }

    if ($SmokeTest) {
        $app = Join-Path $bundle 'OpenGCC.exe'
        $started = Get-Date
        $smoke = Start-Process -FilePath $app -WorkingDirectory $bundle -ArgumentList '--smoke-test' -WindowStyle Hidden -PassThru
        if (!$smoke.WaitForExit(30000)) {
            Stop-Process -Id $smoke.Id -Force
            throw 'OpenGCC smoke test timed out.'
        }
        if ($smoke.ExitCode -ne 0) {
            $errorLog = Join-Path ([IO.Path]::GetTempPath()) 'OpenGCC-smoke-test-error.txt'
            $log = Get-Item -LiteralPath $errorLog -ErrorAction SilentlyContinue
            if ($log -and $log.LastWriteTime -ge $started) {
                Get-Content -LiteralPath $log.FullName -TotalCount 16 | Write-Host
            }
            throw "OpenGCC smoke test failed ($($smoke.ExitCode))."
        }
    }

    $fixedTime = [datetime]::new(2000, 1, 1, 0, 0, 0, [DateTimeKind]::Utc)
    Get-ChildItem -LiteralPath $bundle -Recurse -Force | ForEach-Object { $_.LastWriteTimeUtc = $fixedTime }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = Join-Path $stage $zipName
    [IO.Compression.ZipFile]::CreateFromDirectory($bundle, $zip, [IO.Compression.CompressionLevel]::Optimal, $false)
    $sha = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    $sums = Join-Path $stage 'SHA256SUMS.txt'
    Set-Content -LiteralPath $sums -Encoding ascii -Value "$sha  $zipName"
    Move-Item -LiteralPath $zip, $sums -Destination $dist -Force
    Get-Item -LiteralPath (Join-Path $dist $zipName), (Join-Path $dist 'SHA256SUMS.txt')
} finally {
    Pop-Location
    try {
        if (Test-Path -LiteralPath $stage) {
            $directory = Get-Item -LiteralPath $stage -Force
            if ($directory.Parent.FullName -eq $dist -and ($directory.Attributes -band [IO.FileAttributes]::ReparsePoint) -eq 0) {
                Remove-Item -LiteralPath $directory.FullName -Recurse -Force
            }
        }
    } finally {
        $lock.Dispose()
        Remove-Item -LiteralPath $lockPath -Force -ErrorAction SilentlyContinue
    }
}
