# Packs target\release\riffle.exe as installer and .zip into dist\.
$ErrorActionPreference = "Stop"
$version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"').Matches[0].Groups[1].Value
New-Item -ItemType Directory -Force dist, stage | Out-Null
Copy-Item target\release\riffle.exe, LICENSE, README.md stage
Compress-Archive -Force stage\* "dist\Riffle-$version-windows-x64-portable.zip"
Remove-Item -Recurse stage

$iscc = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
if (-not (Test-Path $iscc)) { choco install innosetup -y --no-progress | Out-Null }
& $iscc /Q "/DVersion=$version" "/DProgram=$PWD\target\release\riffle.exe" packaging\windows\riffle.iss
if ($LASTEXITCODE) { exit $LASTEXITCODE }
Get-ChildItem dist
