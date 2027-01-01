<#
Prepara un release de BrowserSkynnet: compila el programa, lo firma y escribe
latest.json, el archivo que leen los programas ya instalados.

  .\release.ps1 -NewKey    Crea la clave de firma. Una sola vez.
  .\release.ps1            Deja los archivos del release en target\release-files.
  .\release.ps1 -Publish   Además lo publica en GitHub, como el último.

La versión es la de Cargo.toml, y sus notas, las de CHANGELOG.md.

La clave secreta está en %APPDATA%\BrowserSkynnet-release\release.key, con
contraseña, y nunca en el repositorio. Guarda una copia del archivo y la
contraseña: sin ellos, nadie que tenga el programa recibe más versiones. En
otro PC, copia el archivo a la misma carpeta, o pon su ruta en la variable
SKYNNET_RELEASE_KEY.
#>
param([switch]$NewKey, [switch]$Publish)

$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$repo = 'DevKAlpha/BrowserSkynnet_MCP'
$public = 'release.pub'
$secret = $env:SKYNNET_RELEASE_KEY
if (-not $secret) { $secret = Join-Path $env:APPDATA 'BrowserSkynnet-release\release.key' }

function Invoke-Checked([string]$program, [string[]]$arguments) {
    & $program @arguments
    if ($LASTEXITCODE -ne 0) { throw "Falló: $program $($arguments[0])" }
}

if ($NewKey) {
    if (Test-Path $secret) { throw "Ya hay una clave en $secret" }
    $folder = Split-Path $secret
    New-Item -ItemType Directory -Force $folder | Out-Null
    # Por si la carpeta está dentro de otro repositorio.
    Set-Content (Join-Path $folder '.gitignore') '*' -Encoding ascii
    Write-Host 'Elige una contraseña para la clave. Guárdala: no se puede recuperar.'
    Invoke-Checked cargo @('run', '--quiet', '--release', '--example', 'sign', '--', 'new', $secret, $public)
    Write-Host "Clave creada: $secret"
    Write-Host 'Guarda una copia fuera de este PC.'
    return
}

if (-not (Test-Path $secret)) { throw "No está la clave de firma: $secret" }
$found = Select-String -Path Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1
$version = $found.Matches[0].Groups[1].Value

# The notes of this version: from its title to the next one.
$notes = @()
$inside = $false
foreach ($line in Get-Content CHANGELOG.md -Encoding utf8) {
    if ($line -match '^## ') { $inside = $line -eq "## $version" } elseif ($inside) { $notes += $line }
}
$notes = ($notes -join "`n").Trim()
if (-not $notes) { throw "CHANGELOG.md no dice nada de la versión $version" }

if ($Publish) {
    if (git status --porcelain) { throw 'Hay cambios sin commit' }
    Invoke-Checked git @('fetch', '--quiet', 'origin', 'main')
    if ((git rev-parse HEAD) -ne (git rev-parse origin/main)) { throw 'Este commit no es el de main en GitHub' }
}

# The program needs nothing else installed, and says nothing of this computer:
# without this, it would carry the folders it was built in.
$target = 'target\release-build'
$flags = @('-C', 'target-feature=+crt-static', "--remap-path-prefix=$env:USERPROFILE=~", "--remap-path-prefix=$PSScriptRoot=.")
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
try {
    Invoke-Checked cargo @('build', '--release', '--locked', '--target-dir', $target)
} finally {
    Remove-Item Env:CARGO_ENCODED_RUSTFLAGS
}
$files = 'target\release-files'
if (Test-Path $files) { Remove-Item -Recurse -Force $files }
New-Item -ItemType Directory $files | Out-Null
$program = Join-Path $files 'browser-skynnet.exe'
Copy-Item (Join-Path $target 'release\browser-skynnet.exe') $program
$text = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($program))
if ($text.Contains($env:USERPROFILE)) { throw 'El programa lleva dentro carpetas de este PC' }

# Without a byte order mark: these files are for programs.
$plain = New-Object Text.UTF8Encoding $false
$notesFile = Join-Path (Resolve-Path 'target') 'release-notes.txt'
[IO.File]::WriteAllText($notesFile, $notes, $plain)
$url = "https://github.com/$repo/releases/download/v$version/browser-skynnet.exe"
$latest = Join-Path $files 'latest.json'
Write-Host "Firma de la versión $version"
Invoke-Checked cargo @('run', '--quiet', '--release', '--example', 'sign', '--', 'latest', $secret, $public, $program, $version, $notesFile, $url, $latest)
$hash = (Get-FileHash $program -Algorithm SHA256).Hash.ToLower()
$sums = Join-Path $files 'SHA256SUMS'
[IO.File]::WriteAllText((Join-Path (Resolve-Path $files) 'SHA256SUMS'), "$hash  browser-skynnet.exe`n", $plain)
Write-Host "Listo: $files"

if ($Publish) {
    Invoke-Checked gh @('release', 'create', "v$version", $program, $latest, $sums, '--repo', $repo, '--target', 'main', '--latest', '--title', "BrowserSkynnet $version", '--notes-file', $notesFile)
}
