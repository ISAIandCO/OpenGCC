function Test-OpenGccIdentity {
    param($Computer, $Board, $Bios, [string[]]$Cpu)
    if (@($Computer).Count -ne 1 -or @($Board).Count -ne 1 -or @($Bios).Count -ne 1 -or $Cpu.Count -ne 1) { return $false }
    $model = (([string]$Computer.Model) -replace '[\x09-\x0D ]+', ' ').Trim()
    return (([string]$Computer.Manufacturer).Trim() -in @('GIGABYTE', 'GIGABYTE Technology Co., Ltd.') -and
        $model -in @('AORUS 5 SE','AORUS 5 SE4') -and ([string]$Computer.SystemSKUNumber).Trim() -eq 'RX5MSE' -and
        ([string]$Board.Manufacturer).Trim() -eq 'GIGABYTE' -and ([string]$Board.Product).Trim() -eq 'AORUS 5 SE' -and
        ([string]$Bios.SMBIOSBIOSVersion).Trim() -eq 'FB0F' -and
        $Bios.EmbeddedControllerMajorVersion -eq 3 -and $Bios.EmbeddedControllerMinorVersion -eq 11 -and
        $Cpu[0] -match '(?<![A-Za-z0-9-])i7-12700H(?![A-Za-z0-9-])')
}
