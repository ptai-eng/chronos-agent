[CmdletBinding()]
param(
    [string]$Workspace = ".",
    [string]$Output = "benchmarks/eval/eval-report.json",
    [string]$ScipPath = "index.scip",
    [ValidateSet("auto", "rust-analyzer", "scip-typescript", "scip-python")]
    [string]$Indexer = "auto",
    [switch]$WithScip,
    [string]$ProjectRootPrefix = "",
    [switch]$DebugBuild,
    [switch]$KeepScip
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Continue"

$WorkspacePath = (Resolve-Path $Workspace).Path
$ScipFullPath = if ([System.IO.Path]::IsPathRooted($ScipPath)) {
    $ScipPath
} else {
    Join-Path $WorkspacePath $ScipPath
}

function Resolve-ScipIndexer([string]$Root, [string]$Requested) {
    if ($Requested -ne "auto") {
        return $Requested
    }
    if (Test-Path (Join-Path $Root "Cargo.toml")) {
        return "rust-analyzer"
    }
    if ((Test-Path (Join-Path $Root "tsconfig.json")) -or (Test-Path (Join-Path $Root "package.json"))) {
        return "scip-typescript"
    }
    if ((Test-Path (Join-Path $Root "pyproject.toml")) -or (Test-Path (Join-Path $Root "setup.py")) -or (Test-Path (Join-Path $Root "requirements.txt"))) {
        return "scip-python"
    }
    throw "Unable to auto-detect SCIP indexer for '$Root'. Specify -Indexer rust-analyzer|scip-typescript|scip-python."
}

function Invoke-ScipIndexer([string]$SelectedIndexer, [string]$Root, [string]$OutFile) {
    Write-Host "[1/2] Generating SCIP index via $SelectedIndexer in $Root ..."
    switch ($SelectedIndexer) {
        "rust-analyzer" {
            & rust-analyzer scip $Root --output $OutFile
            if ($LASTEXITCODE -ne 0) {
                throw "rust-analyzer scip failed with exit code $LASTEXITCODE"
            }
        }
        "scip-typescript" {
            Push-Location $Root
            try {
                $argsList = @("index", "--output", $OutFile)
                if (-not (Test-Path (Join-Path $Root "tsconfig.json"))) {
                    $argsList += "--infer-tsconfig"
                }
                if (Get-Command "scip-typescript" -ErrorAction SilentlyContinue) {
                    & scip-typescript @argsList
                } else {
                    & npx --yes @sourcegraph/scip-typescript @argsList
                }
                if ($LASTEXITCODE -ne 0) {
                    throw "scip-typescript failed with exit code $LASTEXITCODE"
                }
            } finally {
                Pop-Location
            }
        }
        "scip-python" {
            Push-Location $Root
            try {
                if (Get-Command "scip-python" -ErrorAction SilentlyContinue) {
                    & scip-python index . --output $OutFile
                } else {
                    & npx --yes @sourcegraph/scip-python index . --output $OutFile
                }
                if ($LASTEXITCODE -ne 0) {
                    throw "scip-python failed with exit code $LASTEXITCODE"
                }
            } finally {
                Pop-Location
            }
        }
    }
}

function Invoke-ChronosEval([string]$Root, [string]$ScipFile, [string]$JsonOut, [bool]$IngestScip, [string]$Prefix, [bool]$UseDebug) {
    $cargoArgs = @("run", "--bin", "chronos-eval")
    if (-not $UseDebug) {
        $cargoArgs += "--release"
    }
    $cargoArgs += @("--", "--workspace", $Root, "--scip", $ScipFile, "--json", $JsonOut)
    if ($IngestScip) {
        $cargoArgs += "--with-scip"
    }
    if (-not [string]::IsNullOrWhiteSpace($Prefix)) {
        $cargoArgs += @("--project-root-prefix", $Prefix)
    }
    & cargo @cargoArgs
    if ($LASTEXITCODE -ne 0) {
        throw "chronos-eval failed with exit code $LASTEXITCODE"
    }
}

$SelectedIndexer = Resolve-ScipIndexer $WorkspacePath $Indexer
Invoke-ScipIndexer $SelectedIndexer $WorkspacePath $ScipFullPath

Write-Host "[2/2] Evaluating CHRONOS call graph (AST-only) against $ScipFullPath ..."
Invoke-ChronosEval $WorkspacePath $ScipFullPath $Output $false $ProjectRootPrefix $DebugBuild.IsPresent
Write-Host "Wrote AST-only SCIP evaluation report to $Output"

if ($WithScip) {
    $outDir = Split-Path -Path $Output -Parent
    $outStem = [System.IO.Path]::GetFileNameWithoutExtension($Output)
    $outExt = [System.IO.Path]::GetExtension($Output)
    if ([string]::IsNullOrEmpty($outExt)) { $outExt = ".json" }
    $scipOut = if ([string]::IsNullOrEmpty($outDir)) {
        "$outStem-with-scip$outExt"
    } else {
        Join-Path $outDir "$outStem-with-scip$outExt"
    }

    Write-Host "[2b/2] Evaluating CHRONOS call graph (AST+SCIP) against $ScipFullPath ..."
    Invoke-ChronosEval $WorkspacePath $ScipFullPath $scipOut $true $ProjectRootPrefix $DebugBuild.IsPresent
    Write-Host "Wrote AST+SCIP evaluation report to $scipOut"

    $astJson = Get-Content -LiteralPath $Output -Raw | ConvertFrom-Json
    $scipJson = Get-Content -LiteralPath $scipOut -Raw | ConvertFrom-Json
    Write-Host ("Comparison [{0} | {1}]: AST-only Precision={2:N2}% Recall={3:N2}% -> AST+SCIP Precision={4:N2}% Recall={5:N2}%" -f `
        $astJson.workspace, `
        $astJson.dialect, `
        ($astJson.metrics.precision * 100.0), `
        ($astJson.metrics.internal_recall * 100.0), `
        ($scipJson.metrics.precision * 100.0), `
        ($scipJson.metrics.internal_recall * 100.0))
}

if (-not $KeepScip -and (Test-Path $ScipFullPath)) {
    Remove-Item -LiteralPath $ScipFullPath -Force
}
