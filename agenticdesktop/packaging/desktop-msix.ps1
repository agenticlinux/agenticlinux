# Builds and verifies the Windows MSIX with MakeAppx (Windows SDK). Subcommands (version is MAJOR.MINOR.PATCH):
#   icons <agenticdesktop.exe> <icons-dir> | pack <x64|arm64> <version> <dir> <icons-dir> <out.msix>
#   bundle <version> <dir> <out.msixbundle> | verify <version> <bundle>;  env: MSIX_PUBLISHER, MSIX_UNSIGNED=true, MAKEAPPX

param(
    [Parameter(Mandatory)][string]$Command,
    [Parameter(ValueFromRemainingArguments)][string[]]$Rest
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Find-MakeAppx {
    if ($env:MAKEAPPX) { return $env:MAKEAPPX }
    $bin = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
    $exe = Get-ChildItem $bin -Directory |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName 'x64\makeappx.exe' } |
        Where-Object { Test-Path -LiteralPath $_ } |
        Select-Object -First 1
    if (-not $exe) { throw "makeappx.exe not found under $bin" }
    $exe
}

function Invoke-MakeAppx {
    & (Find-MakeAppx) @args
    if ($LASTEXITCODE -ne 0) { throw "makeappx $($args[0]) failed ($LASTEXITCODE)" }
}

function Assert-Version([string]$Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "version `"$Version`" is not MAJOR.MINOR.PATCH" }
}

function Get-Publisher {
    $publisher = if ($env:MSIX_PUBLISHER) { $env:MSIX_PUBLISHER } else { 'CN=agenticlinux' }
    # Add-AppxPackage -AllowUnsigned refuses an unsigned package without this OID.
    if ($env:MSIX_UNSIGNED -eq 'true') { $publisher += ', OID.2.25.311729368913984317654407730594956997722=1' }
    $publisher
}

function New-TempDir {
    $dir = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid())
    New-Item -ItemType Directory -Path $dir | Out-Null
    $dir
}

$Programs = 'agenticdesktop.exe', 'agenticdesktop-tray.exe', 'vmmbox.exe'

# One alias extension (MakeAppx allows one); all three names start the CLI, which tells them apart by argv[0].
$AliasExe = 'agenticdesktop.exe'
$Aliases = 'agenticdesktop.exe', 'podman.exe', 'openshell.exe'

$Logos = [ordered]@{
    'Square44x44Logo.png'   = 44
    'Square150x150Logo.png' = 150
    'StoreLogo.png'         = 50
}

$IcoSizes = 16, 32, 48, 64, 128, 256

function New-Ico([string]$IconsDir, [string]$Out) {
    $images = foreach ($size in $IcoSizes) {
        , [IO.File]::ReadAllBytes((Join-Path $IconsDir "agenticdesktop-$size.png"))
    }
    $stream = [IO.MemoryStream]::new()
    $w = [IO.BinaryWriter]::new($stream)
    $w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$IcoSizes.Count)
    $offset = 6 + 16 * $IcoSizes.Count
    for ($i = 0; $i -lt $IcoSizes.Count; $i++) {
        $size = $IcoSizes[$i]
        $dim = if ($size -ge 256) { 0 } else { $size }
        $w.Write([byte]$dim); $w.Write([byte]$dim); $w.Write([byte]0); $w.Write([byte]0)
        $w.Write([uint16]1); $w.Write([uint16]32)
        $w.Write([uint32]$images[$i].Length); $w.Write([uint32]$offset)
        $offset += $images[$i].Length
    }
    foreach ($bytes in $images) { $w.Write($bytes) }
    $w.Flush()
    [IO.File]::WriteAllBytes($Out, $stream.ToArray())
}

function Invoke-Icons {
    param(
        [Parameter(Mandatory)][string]$Exe,
        [Parameter(Mandatory)][string]$Dir
    )
    & $Exe --write-icons $Dir | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "$Exe --write-icons failed ($LASTEXITCODE)" }
    foreach ($size in 16, 32, 44, 48, 50, 64, 128, 150, 256) {
        if (-not (Test-Path -LiteralPath (Join-Path $Dir "agenticdesktop-$size.png"))) { throw "$Dir has no agenticdesktop-$size.png" }
    }
}

function Invoke-Pack {
    param(
        [Parameter(Mandatory)][ValidateSet('x64', 'arm64')][string]$Arch,
        [Parameter(Mandatory)][string]$Version,
        [Parameter(Mandatory)][string]$Dir,
        [Parameter(Mandatory)][string]$Icons,
        [Parameter(Mandatory)][string]$Out
    )
    Assert-Version $Version
    foreach ($exe in $Programs) {
        if (-not (Test-Path -LiteralPath (Join-Path $Dir $exe))) { throw "$Dir has no $exe" }
    }
    $stage = New-TempDir
    try {
        $assets = Join-Path $stage 'Assets'
        New-Item -ItemType Directory -Path $assets | Out-Null
        foreach ($exe in $Programs) { Copy-Item (Join-Path $Dir $exe) $stage }
        foreach ($name in $Logos.Keys) {
            Copy-Item (Join-Path $Icons "agenticdesktop-$($Logos[$name]).png") (Join-Path $assets $name)
        }
        New-Ico $Icons (Join-Path $assets 'agenticdesktop.ico')
        $manifest = (Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'msix\AppxManifest.xml.in')).
            Replace('@VERSION@', "$Version.0").
            Replace('@ARCH@', $Arch).
            Replace('@PUBLISHER@', [Security.SecurityElement]::Escape((Get-Publisher)))
        [IO.File]::WriteAllText((Join-Path $stage 'AppxManifest.xml'), $manifest, [Text.UTF8Encoding]::new($false))
        Invoke-MakeAppx pack /d $stage /p $Out /o
    }
    finally {
        Remove-Item -LiteralPath $stage -Recurse -Force
    }
}

function Invoke-Bundle {
    param(
        [Parameter(Mandatory)][string]$Version,
        [Parameter(Mandatory)][string]$Dir,
        [Parameter(Mandatory)][string]$Out
    )
    Assert-Version $Version
    Invoke-MakeAppx bundle /d $Dir /p $Out /bv "$Version.0" /o
}

function Invoke-Verify {
    param(
        [Parameter(Mandatory)][string]$Version,
        [Parameter(Mandatory)][string]$Bundle
    )
    Assert-Version $Version
    $tmp = New-TempDir
    try {
        Invoke-MakeAppx unbundle /p $Bundle /d (Join-Path $tmp 'bundle') /o
        $seen = @()
        foreach ($package in Get-ChildItem (Join-Path $tmp 'bundle') -Recurse -File -Filter *.msix) {
            $dest = Join-Path $tmp $package.BaseName
            Invoke-MakeAppx unpack /p $package.FullName /d $dest /o
            foreach ($file in @('AppxManifest.xml') + $Programs) {
                if (-not (Test-Path -LiteralPath (Join-Path $dest $file))) { throw "$($package.Name) has no $file" }
            }
            $manifest = [xml](Get-Content -Raw -LiteralPath (Join-Path $dest 'AppxManifest.xml'))
            $ns = [Xml.XmlNamespaceManager]::new($manifest.NameTable)
            $ns.AddNamespace('f', 'http://schemas.microsoft.com/appx/manifest/foundation/windows10')
            $ns.AddNamespace('uap3', 'http://schemas.microsoft.com/appx/manifest/uap/windows10/3')
            $ns.AddNamespace('desktop', 'http://schemas.microsoft.com/appx/manifest/desktop/windows10')
            $app = $manifest.SelectSingleNode('/f:Package/f:Applications/f:Application', $ns)
            if (-not $app -or $app.GetAttribute('Executable') -ne 'agenticdesktop-tray.exe') {
                throw "$($package.Name): the application (what Start runs) is not agenticdesktop-tray.exe"
            }
            $extensions = @($manifest.SelectNodes("//uap3:Extension[@Category='windows.appExecutionAlias']", $ns))
            if ($extensions.Count -ne 1) {
                throw "$($package.Name) has $($extensions.Count) windows.appExecutionAlias extensions, expected exactly 1"
            }
            if ($extensions[0].GetAttribute('Executable') -ne $AliasExe) {
                throw "$($package.Name): the alias extension runs $($extensions[0].GetAttribute('Executable')), not $AliasExe"
            }
            $names = @($extensions[0].SelectNodes('uap3:AppExecutionAlias/desktop:ExecutionAlias', $ns) | ForEach-Object { $_.GetAttribute('Alias') })
            if ((($names | Sort-Object) -join ',') -ne (($Aliases | Sort-Object) -join ',')) {
                throw "$($package.Name) registers the aliases [$($names -join ', ')], expected [$($Aliases -join ', ')]"
            }
            $identity = $manifest.Package.Identity
            if ($identity.Version -ne "$Version.0") { throw "$($package.Name) is version $($identity.Version), not $Version.0" }
            if ($identity.Publisher -ne (Get-Publisher)) { throw "$($package.Name) has Publisher $($identity.Publisher), not $(Get-Publisher)" }
            $seen += $identity.ProcessorArchitecture
        }
        if ((($seen | Sort-Object) -join ',') -ne 'arm64,x64') {
            throw "the bundle holds [$($seen -join ', ')], expected one x64 and one arm64 package"
        }
        Write-Host "OK: $Bundle holds x64 and arm64 packages of $Version, each with agenticdesktop.exe (console), agenticdesktop-tray.exe (Start), vmmbox.exe, and one execution alias extension for agenticdesktop.exe with the three names $($Aliases -join ', ')"
    }
    finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}

switch ($Command) {
    'icons' { Invoke-Icons @Rest }
    'pack' { Invoke-Pack @Rest }
    'bundle' { Invoke-Bundle @Rest }
    'verify' { Invoke-Verify @Rest }
    default { throw "usage: desktop-msix.ps1 icons|pack|bundle|verify ... (see the header)" }
}
