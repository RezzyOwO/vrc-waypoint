# Deploy the dev Worker (waypoint-dev.rezzyowo.net) from your PC. Start it with:
#   powershell -ExecutionPolicy Bypass -File .\server\deploy-dev.ps1
& "$PSScriptRoot\deploy.ps1" -Target dev
exit $LASTEXITCODE
