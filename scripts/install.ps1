# Install or update Nirmaan on Windows.
#
#   irm https://raw.githubusercontent.com/developerxjayu/Nirmaan/main/scripts/install.ps1 | iex
#
# Running it again updates. Settings, as environment variables:
#   NIRMAAN_VERSION       a release such as v0.2.0 instead of the latest
#   NIRMAAN_INSTALL_DIR   where to install
#
# It downloads a released binary and checks its SHA-256. When there is none yet,
# it builds from source with cargo, which takes a while.
function Install-Nirmaan {
    $ErrorActionPreference = 'Stop'
    $repo = if ($env:NIRMAAN_REPO) { $env:NIRMAAN_REPO } else { 'https://github.com/developerxjayu/Nirmaan' }
    $version = if ($env:NIRMAAN_VERSION) { $env:NIRMAAN_VERSION } else { 'latest' }
    $dir = if ($env:NIRMAAN_INSTALL_DIR) { $env:NIRMAAN_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\nirmaan' }
    # ARM64 Windows runs the x64 program through emulation.
    $name = 'nirmaan-x86_64-pc-windows-msvc.zip'
    # Where release files are; only changed to test this script.
    $base = if ($env:NIRMAAN_BASE_URL) { $env:NIRMAAN_BASE_URL }
    elseif ($version -eq 'latest') { "$repo/releases/latest/download" }
    else { "$repo/releases/download/$version" }

    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("nirmaan-" + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        $downloaded = $true
        Write-Host "Downloading $name ($version)..."
        try { Invoke-WebRequest -UseBasicParsing "$base/$name" -OutFile "$tmp\$name" }
        catch { $downloaded = $false }

        if ($downloaded) {
            Invoke-WebRequest -UseBasicParsing "$base/SHA256SUMS" -OutFile "$tmp\SHA256SUMS"
            $line = Get-Content "$tmp\SHA256SUMS" | Where-Object { ($_ -split '\s+')[1] -in @($name, "*$name") } | Select-Object -First 1
            $wanted = if ($line) { ($line -split '\s+')[0] } else { '' }
            $got = (Get-FileHash "$tmp\$name" -Algorithm SHA256).Hash
            if ($wanted -ne $got) { throw "The checksum of $name does not match; nothing was installed." }
            Expand-Archive "$tmp\$name" -DestinationPath "$tmp\unpacked"
            $built = "$tmp\unpacked\nirmaan.exe"
        }
        else {
            Write-Host 'No released binary could be downloaded. Building from source; this can take several minutes.'
            if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
                throw 'Building needs Rust with the MSVC build tools: install from https://rustup.rs, open a new terminal and run this again.'
            }
            $tag = if ($version -eq 'latest') { @() } else { @('--tag', $version) }
            cargo install --git $repo @tag --locked --root "$tmp\root" nirmaan-cli
            if ($LASTEXITCODE -ne 0) { throw 'The build failed.' }
            $built = "$tmp\root\bin\nirmaan.exe"
        }

        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $exe = Join-Path $dir 'nirmaan.exe'
        # A running program cannot be overwritten on Windows, but it can be renamed.
        $old = "$exe.old"
        Remove-Item $old -Force -ErrorAction SilentlyContinue
        if (Test-Path $exe) { Move-Item $exe $old -Force }
        Copy-Item $built $exe
        Remove-Item $old -Force -ErrorAction SilentlyContinue

        Write-Host ''
        Write-Host "Installed $(& $exe --version) to $exe"
        # An earlier install elsewhere, often by cargo, could keep being the one that runs.
        $other = Get-Command nirmaan -CommandType Application -All -ErrorAction SilentlyContinue |
            Where-Object { $_.Source -ne $exe } | Select-Object -First 1
        if ($other) {
            Write-Host "Another copy is at $($other.Source), and typing nirmaan may run that one."
            Write-Host 'Remove it (after cargo install: cargo uninstall nirmaan-cli), then check nirmaan --version.'
        }
        $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
        if (($userPath -split ';') -notcontains $dir) {
            $joined = if ($userPath) { "$($userPath.TrimEnd(';'));$dir" } else { $dir }
            [Environment]::SetEnvironmentVariable('Path', $joined, 'User')
            Write-Host "Added $dir to your PATH. Open a new terminal to use it."
        }
        Write-Host ''
        Write-Host 'Next:'
        Write-Host '  nirmaan keys set anthropic     (or openrouter, openai, gemini)'
        Write-Host '  cd your-project; nirmaan'
    }
    finally {
        Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Nirmaan
