# The verification gate for mdfile: formatting, clippy, and tests. CI runs this same script.
# -TestLog keeps a copy of the test output, with what passing tests printed, and runs every
# test binary even after one fails.
param([string]$TestLog)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Invoke-Step {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][scriptblock]$Action
    )
    Write-Host "==> $Label"
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "$Label failed with exit code $LASTEXITCODE"
    }
}

Push-Location $PSScriptRoot
try {
    Invoke-Step 'cargo fmt --all -- --check' {
        cargo fmt --all -- --check
    }
    Invoke-Step 'cargo clippy --locked --workspace --all-targets -- -D warnings' {
        cargo clippy --locked --workspace --all-targets -- -D warnings
    }
    Invoke-Step 'cargo check --locked -p mdfile --no-default-features' {
        cargo check --locked -p mdfile --no-default-features
    }
    Invoke-Step 'cargo test --locked --workspace' {
        if ($TestLog) {
            cargo test --locked --workspace --no-fail-fast -- --show-output |
                Tee-Object -FilePath $TestLog
        } else {
            cargo test --locked --workspace
        }
    }
    Write-Host 'All checks passed.'
} finally {
    Pop-Location
}
