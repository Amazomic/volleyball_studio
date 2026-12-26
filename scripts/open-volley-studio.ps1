$ErrorActionPreference="Stop"
$repo=Split-Path -Parent $PSScriptRoot
$deploymentRoot=Join-Path $repo '.studio\deploy'
if((Split-Path $repo -Leaf) -eq 'deploy' -and (Split-Path (Split-Path $repo -Parent) -Leaf) -eq '.studio'){$deploymentRoot=$repo}
$bind="127.0.0.1:8875"
& (Join-Path $PSScriptRoot "deploy-volley-queue.ps1") -DeploymentRoot $deploymentRoot -Bind $bind
Start-Process "http://$bind/studio"
