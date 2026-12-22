# Builds the parts of FFmpeg that Riffle uses, as static libraries, with vcpkg.
$ErrorActionPreference = "Stop"

$root = if ($env:VCPKG_INSTALLATION_ROOT) { $env:VCPKG_INSTALLATION_ROOT } else { $env:VCPKG_ROOT }
if (-not $root) { throw "Install vcpkg and set VCPKG_ROOT first." }
if ($env:VCPKG_DEFAULT_BINARY_CACHE) {
    New-Item -ItemType Directory -Force $env:VCPKG_DEFAULT_BINARY_CACHE | Out-Null
}

$features = "avcodec,avdevice,avfilter,avformat,swresample,swscale,gpl,x264,opus,dav1d,nvcodec,amf,qsv"
& "$root\vcpkg.exe" install "ffmpeg[core,$features]" --triplet x64-windows-static-md-release --clean-after-build
if ($LASTEXITCODE) { exit $LASTEXITCODE }

if ($env:GITHUB_ENV) { "VCPKG_ROOT=$root" | Out-File -Append $env:GITHUB_ENV }
