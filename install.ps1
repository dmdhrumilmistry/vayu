# Installs the latest vayu release on Windows.
#
#   irm https://raw.githubusercontent.com/dmdhrumilmistry/vayu/main/install.ps1 | iex
#
# Environment:
#   VAYU_VERSION      release tag to install (default: latest)
#   VAYU_INSTALL_DIR  where to put the binary (default: %LOCALAPPDATA%\vayu\bin)

$ErrorActionPreference = 'Stop'

function Install-Vayu {
    $repo = 'dmdhrumilmistry/vayu'
    if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
        throw "Unsupported architecture $env:PROCESSOR_ARCHITECTURE. Build from source with: cargo install --git https://github.com/$repo"
    }
    $version = if ($env:VAYU_VERSION) { $env:VAYU_VERSION } else { 'latest' }
    $installDir = if ($env:VAYU_INSTALL_DIR) { $env:VAYU_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'vayu\bin' }
    $asset = 'vayu-x86_64-pc-windows-msvc.zip'
    $base = if ($version -eq 'latest') {
        "https://github.com/$repo/releases/latest/download"
    } else {
        "https://github.com/$repo/releases/download/$version"
    }

    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("vayu-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        Write-Host "Downloading $asset ($version)..."
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile (Join-Path $tmp $asset)
        Invoke-WebRequest -UseBasicParsing -Uri "$base/SHA256SUMS" -OutFile (Join-Path $tmp 'SHA256SUMS')

        $line = Get-Content (Join-Path $tmp 'SHA256SUMS') | Where-Object { $_ -match "\s\*?$([regex]::Escape($asset))$" } | Select-Object -First 1
        if (-not $line) { throw "No checksum published for $asset" }
        $expected = ($line -split '\s+')[0].ToLower()
        $actual = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $asset)).Hash.ToLower()
        if ($expected -ne $actual) { throw "Checksum mismatch for $asset; refusing to install" }

        Expand-Archive -Path (Join-Path $tmp $asset) -DestinationPath $tmp -Force
        New-Item -ItemType Directory -Force -Path $installDir | Out-Null
        Move-Item -Force (Join-Path $tmp 'vayu.exe') (Join-Path $installDir 'vayu.exe')
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }

    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $installDir) {
        [Environment]::SetEnvironmentVariable('Path', "$userPath;$installDir", 'User')
        Write-Host "Added $installDir to your PATH. Open a new terminal to use 'vayu'."
    }
    Write-Host "Installed $(& (Join-Path $installDir 'vayu.exe') --version) to $installDir"
}

Install-Vayu
