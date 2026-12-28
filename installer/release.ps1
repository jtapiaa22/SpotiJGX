# Prueba, compila y arma el instalador. Con -Publish, además crea la versión en GitHub.
#   .\installer\release.ps1             -> deja dist\SpotyJGX-Setup.exe
#   .\installer\release.ps1 -Publish    -> también la publica (usa GH_TK_SPOTYJGX)
param([switch]$Publish, [string]$Notes = '')
$ErrorActionPreference = 'Stop'
Set-Location (Split-Path $PSScriptRoot)

function Invoke-Step([string]$Name, [scriptblock]$Action) {
    Write-Host "== $Name"
    & $Action
    if ($LASTEXITCODE -ne 0) { throw "Falló: $Name" }
}

$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
if (!$version) { throw 'No encontré la versión en Cargo.toml' }
$tag = "v$version"

if ($Publish) {
    # Lo publicado tiene que coincidir con un commit que ya está en GitHub.
    if (git status --porcelain) { throw 'Hay cambios sin commitear.' }
    git fetch -q origin
    if ((git rev-parse HEAD) -ne (git rev-parse origin/main)) { throw 'El commit actual no está subido a main.' }
    $token = [Environment]::GetEnvironmentVariable('GH_TK_SPOTYJGX', 'User')
    if (!$token) { throw 'Falta la variable de entorno GH_TK_SPOTYJGX.' }
}

$makensis = @(
    (Get-Command makensis -ErrorAction SilentlyContinue).Source
    'C:\Program Files (x86)\NSIS\makensis.exe'
    (Get-ChildItem "$env:LOCALAPPDATA\electron-builder\Cache\nsis" -Recurse -Filter makensis.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.Directory.Name -ne 'Bin' }).FullName
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (!$makensis) { throw 'Falta NSIS: instalalo con  winget install NSIS.NSIS' }

Invoke-Step 'Pruebas' { cargo test --quiet }
# Carpeta propia: la app abierta bloquea target\release.
Invoke-Step 'Compilación' { cargo build --release --target-dir target\dist }
New-Item -ItemType Directory -Force dist | Out-Null
$setup = Join-Path (Get-Location) 'dist\SpotyJGX-Setup.exe'
$exe = Join-Path (Get-Location) 'target\dist\release\spotyjgx.exe'
Invoke-Step 'Instalador' { & $makensis /V2 /INPUTCHARSET UTF8 "/DVERSION=$version" "/DEXE=$exe" "/DOUT=$setup" installer\spotyjgx.nsi }
$defender = "$env:ProgramFiles\Windows Defender\MpCmdRun.exe"
if (Test-Path $defender) {
    # Si Defender lo marca, a quien lo descargue también: no se publica.
    Invoke-Step 'Análisis de Windows Defender' { & $defender -Scan -ScanType 3 -File $setup -DisableRemediation }
}
# La app compara esta suma antes de instalar una actualización.
$sum = "$setup.sha256"
Set-Content $sum ("{0}  SpotyJGX-Setup.exe" -f (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()) -Encoding ascii
Write-Host ("Listo: {0} ({1:N1} MB)" -f $setup, ((Get-Item $setup).Length / 1MB))

if ($Publish) {
    if (!$Notes) { $Notes = "SpotyJGX $version" }
    # Desde un archivo: PowerShell corta los argumentos que tienen comillas.
    $notesFile = Join-Path $env:TEMP "spotyjgx-$tag.md"
    [IO.File]::WriteAllText($notesFile, $Notes, (New-Object Text.UTF8Encoding $false))
    $env:GH_TOKEN = $token
    try {
        Invoke-Step "Publicar $tag" {
            gh release create $tag $setup $sum --repo jtapiaa22/SpotiJGX --target (git rev-parse HEAD) --title "SpotyJGX $version" --notes-file $notesFile
        }
    } finally { Remove-Item Env:GH_TOKEN, $notesFile }
}
