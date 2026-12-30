# 一键构建 Pictures 安装包：编译 release 版本，并调用 NSIS 生成安装程序
# 依赖：Rust 工具链（cargo）、NSIS 3（makensis，位于 PATH 或默认安装目录）
# 用法：powershell -ExecutionPolicy Bypass -File .\build_installer.ps1

$ErrorActionPreference = 'Stop'

$root = $PSScriptRoot
$nsi = Join-Path $root 'installer\Pictures.nsi'
$dist = Join-Path $root 'dist'

# 从 Cargo.toml 读取版本号，安装包版本与程序保持一致
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
if (-not $version) { throw '无法从 Cargo.toml 读取版本号' }
# VIProductVersion 要求四段数字，不足补 0
$version4 = (($version.Split('.') + '0', '0', '0', '0') | Select-Object -First 4) -join '.'

# 强制产物落在项目 target 目录，不受外部 CARGO_TARGET_DIR 影响
$env:CARGO_TARGET_DIR = Join-Path $root 'target'
$exe = Join-Path $root 'target\release\Pictures.exe'

Write-Host "==> [1/2] 编译 Pictures $version (release)..."
& cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build 失败，退出码 $LASTEXITCODE" }
if (-not (Test-Path $exe)) { throw "未找到编译产物: $exe" }

$makensis = (Get-Command makensis -ErrorAction SilentlyContinue).Source
if (-not $makensis) {
    foreach ($candidate in @("${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:ProgramFiles\NSIS\makensis.exe")) {
        if (Test-Path $candidate) { $makensis = $candidate; break }
    }
}
if (-not $makensis) { throw '未找到 makensis.exe，请安装 NSIS 3 并加入 PATH' }

New-Item -ItemType Directory -Force -Path $dist | Out-Null
$outFile = Join-Path $dist "Pictures-Setup-$version.exe"

Write-Host "==> [2/2] 生成安装包 $outFile ..."
& $makensis /V3 "/DVERSION=$version" "/DVERSION4=$version4" "/DSRC_EXE=$exe" "/DOUTFILE=$outFile" "/DICON=$(Join-Path $root 'Pictures.ico')" $nsi
if ($LASTEXITCODE -ne 0) { throw "makensis 失败，退出码 $LASTEXITCODE" }

$size = '{0:N1} MB' -f ((Get-Item $outFile).Length / 1MB)
Write-Host "==> 完成: $outFile ($size)"
