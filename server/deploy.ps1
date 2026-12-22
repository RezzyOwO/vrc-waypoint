# Deploys one of the two Workers from your PC (no GitHub Actions). Don't start this one; use
#   powershell -ExecutionPolicy Bypass -File .\server\deploy-dev.ps1
#   powershell -ExecutionPolicy Bypass -File .\server\deploy-prod.ps1
# Works in Windows PowerShell 5.1 and in pwsh.
# Needs: Rust, Node (only so `npx wrangler` works) and a C++ build toolchain (you have these for the app).
# First run opens a browser to log in to Cloudflare. Safe to run again: migrations that are
# already applied are skipped and an existing CHALLENGE_KEY secret is kept.
param(
  [Parameter(Mandatory = $true)][ValidateSet('dev', 'production')][string]$Target,
  [switch]$AnyBranch
)

# Native tools write progress to stderr; in PowerShell 5.1 "Stop" would turn that into errors,
# so check exit codes by hand instead.
$ErrorActionPreference = 'Continue'
Set-Location $PSScriptRoot

$prod = $Target -eq 'production'
$site = if ($prod) { 'https://waypoint.rezzyowo.net' } else { 'https://waypoint-dev.rezzyowo.net' }
# extra arguments that make wrangler use [env.production]
$envArgs = if ($prod) { @('--env', 'production') } else { @() }

function Step($what, [scriptblock]$cmd) {
  Write-Host ''
  Write-Host "== $what" -ForegroundColor Cyan
  & $cmd
  if ($LASTEXITCODE -ne 0) { Write-Host "FAILED: $what (exit code $LASTEXITCODE)" -ForegroundColor Red; exit 1 }
}

foreach ($tool in 'cargo', 'rustup', 'node', 'npx') {
  if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
    Write-Host "Missing: $tool. Install it first (Node: https://nodejs.org, Rust: https://rustup.rs)." -ForegroundColor Red
    exit 1
  }
}

if ($prod) {
  # what runs in production must be a commit everybody can look up
  $changes = git status --porcelain
  if ($LASTEXITCODE -ne 0 -or $changes) {
    Write-Host 'Production is only deployed from a clean git checkout. Commit or undo your changes first.' -ForegroundColor Red
    exit 1
  }
  $branch = git rev-parse --abbrev-ref HEAD
  if ($branch -ne 'main' -and -not $AnyBranch) {
    Write-Host "Production is deployed from main; this is '$branch'. Switch to main, or add -AnyBranch if you are sure." -ForegroundColor Red
    exit 1
  }
  Write-Host "Deploying $branch $(git rev-parse --short HEAD) to $site"
}

Step 'Rust wasm target' { rustup target add wasm32-unknown-unknown }
if (-not (Get-Command worker-build -ErrorAction SilentlyContinue)) {
  Step 'Install worker-build (a few minutes, once)' { cargo install worker-build --locked }
}
Step 'Log in to Cloudflare (browser opens if needed)' { npx --yes wrangler@4 login }
if ($prod) {
  Step 'Database restore point (keep this bookmark until you know the deploy is good)' { npx --yes wrangler@4 d1 time-travel info DB @envArgs }
}
Step 'Database migrations' { npx --yes wrangler@4 d1 migrations apply DB --remote @envArgs }
Step 'Build and deploy the Worker' { npx --yes wrangler@4 deploy @envArgs }

# A failed list must not look like "no secrets": a new CHALLENGE_KEY would break logins under way.
$list = npx --yes wrangler@4 secret list --format json @envArgs 2>$null | Out-String
if ($LASTEXITCODE -ne 0) { Write-Host 'FAILED: could not list the secrets. Run the script again.' -ForegroundColor Red; exit 1 }
$have = @($list | ConvertFrom-Json | ForEach-Object { $_ } | ForEach-Object { $_.name })
if ($have -notcontains 'CHALLENGE_KEY') {
  $bytes = New-Object byte[] 48
  $rng = New-Object System.Security.Cryptography.RNGCryptoServiceProvider
  $rng.GetBytes($bytes)
  $key = [Convert]::ToBase64String($bytes)
  Step 'Create the CHALLENGE_KEY secret' { $key | npx --yes wrangler@4 secret put CHALLENGE_KEY @envArgs }
}

Write-Host ''
foreach ($name in 'DISCORD_CLIENT_SECRET', 'DEVELOPER_DISCORD_IDS', 'GLOBAL_HUB_OWNER') {
  if ($have -notcontains $name) {
    Write-Host "Still to set in the Cloudflare dashboard (see server/README.md): $name" -ForegroundColor Yellow
  }
}
Write-Host "Done. Open $site/v1/bootstrap : you should see JSON with `"api`":1." -ForegroundColor Green
