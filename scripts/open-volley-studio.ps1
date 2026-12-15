$ErrorActionPreference="Stop"
$deploymentRoot=$env:VOLLEY_STUDIO_DEPLOY_ROOT
if(-not $deploymentRoot){
    $deploymentRoot=[Environment]::GetEnvironmentVariable("VOLLEY_STUDIO_DEPLOY_ROOT","User")
}
if(-not $deploymentRoot){
    throw "Set VOLLEY_STUDIO_DEPLOY_ROOT to the independent clean develop deployment clone before starting Studio."
}
$bind="127.0.0.1:8875"
& (Join-Path $PSScriptRoot "deploy-volley-queue.ps1") -DeploymentRoot $deploymentRoot -Bind $bind
Start-Process "http://$bind/studio"
