# End-to-end test of the Windows installer against a virtual disk (run as administrator).
# Leaves the disk image behind in $Vhd: a fixed VHD is a raw image, so QEMU can boot it.
param(
    [Parameter(Mandatory)] [string]$Exe,
    [Parameter(Mandatory)] [string]$Iso,
    [string]$Vhd = "$PWD\rustyboot-test.vhd"
)
$ErrorActionPreference = 'Stop'

function Invoke-DiskPart($lines) {
    $lines | Set-Content -Encoding ascii diskpart.txt
    diskpart.exe /s diskpart.txt | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "diskpart failed" }
}

function Installer($arguments) {
    Write-Host "> rustyboot-installer $arguments"
    $p = Start-Process -FilePath $Exe -ArgumentList $arguments -Wait -PassThru -NoNewWindow -RedirectStandardOutput out.txt
    Get-Content out.txt | Out-Host
    if ($p.ExitCode -ne 0) { throw "installer exited with $($p.ExitCode)" }
}

function DataLetter($disk) {
    for ($i = 0; $i -lt 30; $i++) {
        $v = Get-Partition -DiskNumber $disk -ErrorAction SilentlyContinue | Get-Volume -ErrorAction SilentlyContinue |
            Where-Object { $_.FileSystemLabel -eq 'RustyBoot' }
        if ($v -and $v.DriveLetter) { return $v.DriveLetter }
        if ($v) { Get-Partition -DiskNumber $disk | Where-Object Type -eq 'Basic' | Add-PartitionAccessPath -AssignDriveLetter -ErrorAction SilentlyContinue }
        Start-Sleep 1
    }
    throw "Windows never mounted the data partition"
}

# Printed before the first write through Windows, to explain a refusal.
function Show-Disk($disk, $letter) {
    Get-Disk -Number $disk | Format-List Number, IsReadOnly, IsOffline, OperationalStatus, PartitionStyle | Out-Host
    Get-Partition -DiskNumber $disk | Format-List PartitionNumber, DriveLetter, Offset, Size, IsReadOnly, IsHidden, GptType | Out-Host
    "attributes disk", "attributes volume" | ForEach-Object { Invoke-DiskPart @("select volume $letter", $_) }
    fsutil.exe fsinfo volumeinfo "${letter}:" | Out-Host
}

function CheckFileSystem($letter) {
    chkdsk "${letter}:" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "chkdsk reported problems ($LASTEXITCODE)" }
}

Invoke-DiskPart @("create vdisk file=`"$Vhd`" maximum=1536 type=fixed", "select vdisk file=`"$Vhd`"", "attach vdisk")
try {
    $disk = (Get-DiskImage -ImagePath $Vhd | Get-Disk).Number
    # Start like a used stick, so there is a mounted volume to lock and dismount.
    Initialize-Disk -Number $disk -PartitionStyle MBR
    New-Partition -DiskNumber $disk -UseMaximumSize -AssignDriveLetter | Format-Volume -FileSystem NTFS -Confirm:$false | Out-Null
    $device = "\\.\PhysicalDrive$disk"

    Installer "--list"
    Installer "--worker install --device $device"
    $letter = DataLetter $disk
    if (-not (Test-Path "${letter}:\rustyboot.cfg")) { throw "rustyboot.cfg is missing" }
    if (-not (Test-Path "${letter}:\rustyboot\rbmount.exe")) { throw "the Windows helper is missing" }
    CheckFileSystem $letter

    Show-Disk $disk $letter
    try { Copy-Item $Iso "${letter}:\" }
    catch {
        # Does it clear up after unplugging and plugging in again? Either way this is a failure.
        Write-Host "write refused: $_"
        Invoke-DiskPart @("select vdisk file=`"$Vhd`"", "detach vdisk")
        Invoke-DiskPart @("select vdisk file=`"$Vhd`"", "attach vdisk")
        $disk = (Get-DiskImage -ImagePath $Vhd | Get-Disk).Number
        $letter = DataLetter $disk
        fsutil.exe fsinfo volumeinfo "${letter}:" | Out-Host
        Copy-Item $Iso "${letter}:\"
        throw "the new volume was read-only until the disk was re-attached"
    }
    Installer "--worker put --device $device --file `"$Iso`" --as /second.iso"
    $letter = DataLetter $disk
    CheckFileSystem $letter

    Installer "--worker update --device $device"
    $letter = DataLetter $disk
    $want = (Get-FileHash $Iso).Hash
    foreach ($f in @((Split-Path $Iso -Leaf), 'second.iso')) {
        if ((Get-FileHash "${letter}:\$f").Hash -ne $want) { throw "$f was damaged" }
    }
    CheckFileSystem $letter
    Write-Host "PASS"
}
finally {
    Invoke-DiskPart @("select vdisk file=`"$Vhd`"", "detach vdisk")
}
