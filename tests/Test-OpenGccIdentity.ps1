$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../scripts/Test-OpenGccIdentity.ps1')
$pc = @{Manufacturer='GIGABYTE'; Model=' AORUS  5 SE4 '; SystemSKUNumber='RX5MSE'}
$board = @{Manufacturer='GIGABYTE'; Product='AORUS 5 SE'}
$bios = @{SMBIOSBIOSVersion='FB0F'; EmbeddedControllerMajorVersion=3; EmbeddedControllerMinorVersion=11}
$cpu = '12th Gen Intel Core i7-12700H'
if (!(Test-OpenGccIdentity $pc $board $bios $cpu)) {throw 'Reference rejected'}
foreach ($model in 'AORUS 5 KE4','AORUS 5 XE4','AORUS 15 SE4','AORUS 5 SE4 rev2','G5','') {
    $pc.Model = $model
    if (Test-OpenGccIdentity $pc $board $bios $cpu) {throw 'Unqualified model accepted'}
}
$pc.Model = 'AORUS 5 SE'
foreach ($field in @(@($pc,'SystemSKUNumber',''),@($board,'Product','Unknown'),@($bios,'SMBIOSBIOSVersion','FB0E'),@($bios,'EmbeddedControllerMinorVersion',255))) {
    $row,$key,$invalid = $field
    $before = $row[$key]
    $row[$key] = $invalid
    if (Test-OpenGccIdentity $pc $board $bios $cpu) {throw "Accepted invalid $key"}
    $row[$key] = $before
}
if (Test-OpenGccIdentity $pc $board $bios @($cpu,$cpu)) {throw 'Ambiguous processor accepted'}
if (!(Test-OpenGccIdentity $pc $board $bios $cpu)) {throw 'Alias rejected'}
'13 identity checks passed.'
