# Builds the MSIX package of WebWallpaper (run on Windows, needs the Windows SDK).
#
#   tools/make_msix.ps1 -Exe target/release/webwallpaper.exe -OutDir msix
#
# The package uses the Partner Center identity from windows/msix/identity.json.
#
# With -CertPath (a .pfx file) it makes webwallpaper.msix, signed with that
# certificate: installable straight from a download, and fine for the Store
# too when the certificate's subject is the Partner Center publisher.
# Without one it makes webwallpaper-store.msix, unsigned, for uploading to the
# Store only (the Store signs it).
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $OutDir,
    [string] $Themes = "themes",
    [string] $Version = "",
    [string] $CertPath = "",
    [string] $CertPassword = ""
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

function Find-SdkTool([string] $name) {
    # On PATH (e.g. a Developer PowerShell), then the newest SDK's bin folder
    # for this PC's architecture, then the App Certification Kit folder.
    $onPath = Get-Command $name -ErrorAction SilentlyContinue
    if ($onPath) { return $onPath.Source }
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10"
    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x64" }
    $tool = Get-ChildItem "$kits\bin\*\$arch\$name", "$kits\bin\*\x86\$name" -ErrorAction SilentlyContinue |
        Sort-Object { [version]$_.Directory.Parent.Name }, { $_.Directory.Name -eq $arch } -Descending |
        Select-Object -First 1
    if ($tool) { return $tool.FullName }
    if (Test-Path "$kits\App Certification Kit\$name") { return "$kits\App Certification Kit\$name" }
    throw "$name not found. Install the Windows SDK, e.g. winget install Microsoft.WindowsSDK.10.0.26100"
}

if (-not $Version) {
    $line = Select-String -Path "$root/Cargo.toml" -Pattern '^version = "(.+)"' | Select-Object -First 1
    $Version = $line.Matches[0].Groups[1].Value
}
# MSIX wants four numbers, and the Store wants the last one to be 0.
$core = ($Version -split '[-+]')[0]
$parts = @($core -split '\.') + @('0', '0', '0')
$msixVersion = ($parts[0..2] -join '.') + '.0'

$id = Get-Content "$root/windows/msix/identity.json" -Raw | ConvertFrom-Json
$name = if ($id.name) { $id.name } else { "WebWallpaper.Test" }
$publisher = if ($id.publisher) { $id.publisher } else { "CN=WebWallpaper Test" }
$publisherName = if ($id.publisher_display_name) { $id.publisher_display_name } else { "WebWallpaper" }
if (-not $id.name) {
    Write-Warning "windows/msix/identity.json is empty, so the Store package uses test identity values"
}

$makeappx = Find-SdkTool "makeappx.exe"
New-Item -ItemType Directory -Force $OutDir | Out-Null

function New-Package([string] $publisherValue, [string] $outFile) {
    $stage = Join-Path ([System.IO.Path]::GetTempPath()) ("webwallpaper-msix-" + [guid]::NewGuid())
    New-Item -ItemType Directory $stage | Out-Null
    try {
        Copy-Item $Exe "$stage/webwallpaper.exe"
        if (Test-Path $Themes) { Copy-Item -Recurse $Themes "$stage/themes" }
        Copy-Item -Recurse "$root/windows/msix/Assets" "$stage/Assets"
        $manifest = (Get-Content "$root/windows/msix/AppxManifest.xml" -Raw)
        $values = @{
            '@NAME@' = $name; '@PUBLISHER@' = $publisherValue; '@VERSION@' = $msixVersion
            '@DISPLAY_NAME@' = $id.display_name; '@PUBLISHER_DISPLAY_NAME@' = $publisherName
        }
        foreach ($k in $values.Keys) {
            $manifest = $manifest.Replace($k, [System.Security.SecurityElement]::Escape($values[$k]))
        }
        Set-Content -Path "$stage/AppxManifest.xml" -Value $manifest -Encoding UTF8
        & $makeappx pack /o /d $stage /p $outFile | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "makeappx failed for $outFile" }
    } finally {
        Remove-Item -Recurse -Force $stage
    }
}

if ($CertPath) {
    $flags = [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet
    $cert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2($CertPath, $CertPassword, $flags)
    if ($id.publisher -and $cert.Subject -ne $id.publisher) {
        Write-Warning "The certificate's subject ($($cert.Subject)) isn't the Partner Center publisher ($($id.publisher)); this package won't be accepted by the Store"
    }
    $signed = Join-Path $OutDir "webwallpaper.msix"
    New-Package $cert.Subject $signed
    $signtool = Find-SdkTool "signtool.exe"
    & $signtool sign /fd SHA256 /f $CertPath /p $CertPassword /tr http://timestamp.digicert.com /td SHA256 $signed | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "signtool failed" }
    Write-Host "Signed package: version $msixVersion, $name, $($cert.Subject), certificate expires $($cert.NotAfter)"
} else {
    New-Package $publisher (Join-Path $OutDir "webwallpaper-store.msix")
    Write-Host "Unsigned Store package: version $msixVersion, $name, $publisher"
}
