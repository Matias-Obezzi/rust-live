# Arma dist\rust-obs: la carpeta lista para usar o para pasar a otra PC.
# Necesita Rust y Node.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
Set-Location $PSScriptRoot
function Test-Last($what) { if ($LASTEXITCODE) { throw "Falló: $what" } }

$env:RUSTFLAGS = '-C target-feature=+crt-static' # sin depender del Visual C++ de la PC
# el panel va adentro del .exe: se arma antes
npm --prefix stream-kit\ui ci; Test-Last 'npm ci'
npm --prefix stream-kit\ui run build; Test-Last 'npm run build'
cargo build --release; Test-Last 'cargo build'

$out = 'dist\rust-obs'
if (Test-Path $out) { Remove-Item $out -Recurse -Force }
New-Item $out -ItemType Directory -Force | Out-Null
Copy-Item target\release\rust-obs.exe $out
Copy-Item stream-kit\LICENSE "$out\LICENCIA-STREAM-KIT.txt"
Copy-Item README.md "$out\LEEME.md"
Copy-Item llms.txt $out
Write-Host "Listo: $PSScriptRoot\$out"
