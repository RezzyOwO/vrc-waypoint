# Deploy the production Worker (waypoint.rezzyowo.net) from your PC, from a clean checkout of main:
#   powershell -ExecutionPolicy Bypass -File .\server\deploy-prod.ps1
# -AnyBranch allows another branch.
param([switch]$AnyBranch)
& "$PSScriptRoot\deploy.ps1" -Target production -AnyBranch:$AnyBranch
exit $LASTEXITCODE
