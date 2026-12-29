param([string] $OutputDirectory = 'artifacts')

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$target = 'x86_64-pc-windows-msvc'
Push-Location $root
try {
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "([0-9]+\.[0-9]+\.[0-9]+)"\s*$').Groups[1].Value
    if (!$version) { throw 'Cargo.toml debe tener una versión estable X.Y.Z.' }
    $tag = "v$version"
    if ($env:GITHUB_REF_TYPE -eq 'tag' -and $env:GITHUB_REF_NAME -ne $tag) {
        throw "La etiqueta $env:GITHUB_REF_NAME debe coincidir con $tag."
    }

    cargo build --locked --release --target $target
    if ($LASTEXITCODE -ne 0) { throw 'La compilación de Windows falló.' }

    $metadata = cargo metadata --locked --format-version 1 --filter-platform $target | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'No se pudieron resolver las licencias de las dependencias.' }

    $output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
    New-Item -ItemType Directory -Force $output | Out-Null
    $temp = Join-Path $root ('target/package-'+[Guid]::NewGuid().ToString('N'))
    $licenses = Join-Path $temp 'Licencias'
    New-Item -ItemType Directory -Force $licenses | Out-Null
    Copy-Item -LiteralPath (Join-Path $metadata.target_directory "$target/release/vrising-server-manager.exe") -Destination "$temp/VRising Server Manager.exe"
    Copy-Item -LiteralPath README.md -Destination $temp

    $names = foreach ($package in $metadata.packages | Where-Object source) {
        $name = "$($package.name)-$($package.version)"
        $files = @(Get-ChildItem -LiteralPath (Split-Path $package.manifest_path) -File | Where-Object Name -Match '^(license|copying|notice)')
        if ($files.Count) {
            $directory = Join-Path $licenses $name
            New-Item -ItemType Directory -Force $directory | Out-Null
            $files | Copy-Item -Destination $directory
        }
        "$name | $($package.license)"
    }
    $names | Sort-Object | Set-Content -LiteralPath (Join-Path $licenses 'Dependencias.txt') -Encoding utf8NoBOM
    Copy-Item -LiteralPath (Join-Path $root 'ui/licenses.txt') -Destination (Join-Path $licenses 'Interfaz-Fuentes-e-Iconos.txt')

    $filename = "vrising-server-manager-$tag-windows-x64.zip"
    $zip = Join-Path $output $filename
    Get-ChildItem -LiteralPath $temp | Compress-Archive -DestinationPath $zip -Force
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    "$hash *$filename" | Set-Content -LiteralPath "$zip.sha256" -Encoding ascii
    Get-Item -LiteralPath $zip, "$zip.sha256"
} finally {
    Pop-Location
}
