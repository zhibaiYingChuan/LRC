# LRC LongMemEval-S fast 232 复现脚本（Windows 别名）
#
# 唯一实现是 run_fast_232.py（跨平台，纯标准库）。本脚本只做参数透传，
# 保留给习惯 powershell.exe -File 的 Windows 用户。
#
# 用法（在仓库根目录）：
#   powershell -ExecutionPolicy Bypass -File eval/longmemeval/scripts/run_fast_232.ps1 `
#     -Exe target/release/code-memory-server.exe
#
# 重要：fast 模式必须使用**非 ML 构建**（cargo build --release --features server）。
param(
    [string]$Exe = "",
    [string]$Data = "",
    [string]$OutDir = "",
    [string]$DataDir = "",
    [string]$Python = "",
    [int]$NShards = 3,
    [int]$Max = 250,
    [int]$TopK = 10,
    [double]$MaxInjectSeconds = 30
)

$ErrorActionPreference = 'Stop'

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$argList = @((Join-Path $ScriptDir 'run_fast_232.py'))

if ($Exe) { $argList += @('--exe', $Exe) }
if ($Data) { $argList += @('--data', $Data) }
if ($OutDir) { $argList += @('--out-dir', $OutDir) }
if ($DataDir) { $argList += @('--data-dir', $DataDir) }
if ($Python) { $argList += @('--python', $Python) }
$argList += @(
    '--n-shards', "$NShards",
    '--max', "$Max",
    '--top-k', "$TopK",
    '--max-inject-seconds', "$MaxInjectSeconds"
)

$pythonExe = if ($Python) { $Python } else { 'python' }
& $pythonExe @argList
exit $LASTEXITCODE
