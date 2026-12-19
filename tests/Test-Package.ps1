[CmdletBinding()]
param([string]$Directory = 'dist')
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath $Directory).Path
$archive = Join-Path $root 'OpenGCC-windows-x64.zip'
$hash = (Get-FileHash $archive -Algorithm SHA256).Hash
if ((Get-Content (Join-Path $root 'SHA256SUMS.txt') -Raw).Trim() -ne "$hash  OpenGCC-windows-x64.zip") {
    throw 'Archive and checksum do not match.'
}
$project = cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
if ($LASTEXITCODE) {throw 'Cannot determine Cargo version'}
$version = ($project.packages | Where-Object name -eq 'opengcc').version
if (!$version) {throw 'Missing package version'}
$zip = [IO.Compression.ZipFile]::OpenRead($archive)
try {
    $names = @{}
    foreach ($entry in $zip.Entries) {
        $path = $entry.FullName.Replace('\','/')
        if ($names.ContainsKey($path) -or $path -match '(^/|:|(^|/)\.\.(/|$)|(^|/)(\.git|target|vendor|\.codex|backup|private)(/|$)|\.(pdb|log|reg|pem|key|pfx|csv|zip|7z|il|sys|cat)$|(^|/)(GBT_|GCC_|ucNotebook|CPUOC|acpimof|NvFunc|CoreFrame|KeyboardModel|OpenGCC-Codex))') {
            throw 'Unexpected path or prohibited material in ZIP.'
        }
        $names[$path] = $true
    }
} finally { $zip.Dispose() }
$dir = Join-Path $root ('test-' + [guid]::NewGuid().ToString('N'))
[IO.Compression.ZipFile]::ExtractToDirectory($archive,$dir)
foreach ($file in 'OpenGCC.exe','OpenGCC.Backend.exe','OpenGCC.Hardware.msi','App.xbf','OpenGCC.pri','OpenGCC.runtimeconfig.json','hostfxr.dll','coreclr.dll','Microsoft.UI.Xaml.dll','tools/7zip/License.txt','scripts/Install-OpenGCC.ps1','scripts/Get-GccDiagnostics.ps1','scripts/Test-OpenGccIdentity.ps1','scripts/Import-GccComponents.ps1','docs/preview.md','LICENSE') {
    if (!(Test-Path -LiteralPath (Join-Path $dir $file) -PathType Leaf)) {throw "Missing $file"}
}
$runtime = (Get-Content "$dir\OpenGCC.runtimeconfig.json" -Raw | ConvertFrom-Json).runtimeOptions
if ($runtime.tfm -ne 'net10.0' -or 'Microsoft.NETCore.App' -notin $runtime.includedFrameworks.name) {throw 'Runtime not self-contained'}
$ui = [Diagnostics.FileVersionInfo]::GetVersionInfo("$dir\OpenGCC.exe").ProductVersion.Split('+')[0]
$backend = & "$dir\OpenGCC.Backend.exe" --version | Out-String
if ($LASTEXITCODE -or $backend.Trim() -ne $version -or $ui -ne $version) {throw "Version mismatch ($version UI=$ui backend=$backend)"}
if ((Get-FileHash "$dir\OpenGCC.Backend.exe").Hash -ne (Get-FileHash target/release/OpenGCC.exe).Hash) {throw 'Backend hash mismatch'}
$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.OpenDatabase("$dir\OpenGCC.Hardware.msi",0)
$view = $db.OpenView("SELECT Value FROM Property WHERE Property='ProductVersion'")
$view.Execute()
$msiVersion = $view.Fetch().StringData(1)
$view.Close()
if ($msiVersion -ne $version) {throw "MSI version mismatch ($msiVersion)"}
$smoke = Start-Process -FilePath "$dir\OpenGCC.exe" -WorkingDirectory $root -ArgumentList '--smoke-test' -PassThru -WindowStyle Hidden
if (!$smoke.WaitForExit(45000)) {
    Stop-Process -Id $smoke.Id -Force
    throw 'Extracted smoke timed out.'
}
if ($smoke.ExitCode) {throw "Extracted smoke failed ($($smoke.ExitCode))."}
"Verified $($names.Count) entries, UI/backend/MSI $version, self-contained $($runtime.tfm), extracted smoke, SHA256 $hash"
