[CmdletBinding()]
param(
    [string]$Workspace = ".",
    [string]$Output = "benchmarks/eval/baseline-v1.8.2.json",
    [string]$ScipPath = "index.scip",
    [switch]$DebugBuild,
    [switch]$KeepScip
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$WorkspacePath = (Resolve-Path $Workspace).Path
$ScipFullPath = if ([System.IO.Path]::IsPathRooted($ScipPath)) {
    $ScipPath
} else {
    Join-Path $WorkspacePath $ScipPath
}

Write-Host "[1/2] Generating SCIP index via rust-analyzer in $WorkspacePath ..."
$prevErrorActionPreference = $ErrorActionPreference
try {
    $ErrorActionPreference = "Continue"
    & rust-analyzer scip $WorkspacePath --output $ScipFullPath
} finally {
    $ErrorActionPreference = $prevErrorActionPreference
}
if ($LASTEXITCODE -ne 0) {
    throw "rust-analyzer scip failed with exit code $LASTEXITCODE"
}

Write-Host "[2/2] Evaluating CHRONOS call graph against $ScipFullPath ..."
$cargoArgs = @("run", "--bin", "chronos-eval")
if (-not $DebugBuild) {
    $cargoArgs += "--release"
}
$cargoArgs += @("--", "--workspace", $WorkspacePath, "--scip", $ScipFullPath, "--json", $Output)

$prevErrorActionPreference = $ErrorActionPreference
try {
    $ErrorActionPreference = "Continue"
    & cargo @cargoArgs
} finally {
    $ErrorActionPreference = $prevErrorActionPreference
}
if ($LASTEXITCODE -ne 0) {
    throw "chronos-eval failed with exit code $LASTEXITCODE"
}

if (-not $KeepScip -and (Test-Path $ScipFullPath)) {
    Remove-Item -LiteralPath $ScipFullPath -Force
}

Write-Host "Wrote SCIP evaluation report to $Output"
