# RostOS-Flasher: schreibt rostos.img auf einen USB-Stick (Windows 10/11).
# Start per Doppelklick auf "RostOS-Flasher.bat" (fragt nach Administratorrechten).
#
# Sicherheit: Es werden NUR USB-Laufwerke angeboten, nie die Windows-Platte.
# Vor dem Schreiben muss man die Nummer des Sticks und "JA" eintippen.

$ErrorActionPreference = 'Stop'
$Host.UI.RawUI.WindowTitle = 'RostOS-Flasher'

function Write-Title($t) { Write-Host ""; Write-Host "  $t" -ForegroundColor Cyan; Write-Host "  $('-' * $t.Length)" -ForegroundColor DarkCyan }
function Fail($t) { Write-Host ""; Write-Host "  FEHLER: $t" -ForegroundColor Red; Write-Host ""; Read-Host "  Enter zum Beenden"; exit 1 }

# --- Administratorrechte ---
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { Fail "Bitte ueber RostOS-Flasher.bat starten (braucht Administratorrechte)." }

Write-Title "RostOS-Flasher"

# --- Image suchen: rostos.img neben dem Skript, sonst aus RostOS-Image.zip entpacken ---
$dir = Split-Path -Parent $MyInvocation.MyCommand.Path
$img = Join-Path $dir 'rostos.img'
if (-not (Test-Path $img)) {
    $zip = Join-Path $dir 'RostOS-Image.zip'
    if (Test-Path $zip) {
        Write-Host "  Entpacke RostOS-Image.zip ..."
        Expand-Archive -Path $zip -DestinationPath $dir -Force
    }
}
if (-not (Test-Path $img)) { Fail "rostos.img nicht gefunden. Lege rostos.img oder RostOS-Image.zip in diesen Ordner:`n  $dir" }
$imgSize = (Get-Item $img).Length
Write-Host ("  Image: rostos.img ({0:N1} MB)" -f ($imgSize / 1MB))

# --- Nur USB-Laufwerke anbieten ---
$disks = @(Get-Disk | Where-Object { $_.BusType -eq 'USB' -and -not $_.IsBoot -and -not $_.IsSystem })
if ($disks.Count -eq 0) { Fail "Kein USB-Stick gefunden. Stick einstecken und neu starten." }

Write-Title "Gefundene USB-Laufwerke"
foreach ($d in $disks) {
    Write-Host ("  [{0}]  {1}  ({2:N1} GB)" -f $d.Number, $d.FriendlyName, ($d.Size / 1GB)) -ForegroundColor Yellow
}
Write-Host ""
$num = Read-Host "  Nummer des Sticks eingeben (oder Enter zum Abbrechen)"
if ([string]::IsNullOrWhiteSpace($num)) { exit 0 }
$disk = $disks | Where-Object { $_.Number -eq [int]$num }
if (-not $disk) { Fail "Diese Nummer ist kein angebotener USB-Stick." }
if ($disk.Size -lt $imgSize) { Fail "Der Stick ist zu klein." }

Write-Host ""
Write-Host ("  ACHTUNG: Alles auf '{0}' ({1:N1} GB) wird geloescht!" -f $disk.FriendlyName, ($disk.Size / 1GB)) -ForegroundColor Red
$ok = Read-Host "  Zum Fortfahren JA eintippen"
if ($ok -cne 'JA') { Write-Host "  Abgebrochen."; exit 0 }

# --- Direkter Zugriff auf das Laufwerk (FileStream allein darf keine Geraete oeffnen) ---
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public static class RawDisk {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern SafeFileHandle CreateFile(string name, uint access, uint share, IntPtr sec, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool DeviceIoControl(SafeFileHandle h, uint code, IntPtr inBuf, uint inSize, IntPtr outBuf, uint outSize, out uint ret, IntPtr ov);
}
'@

try {
    Write-Host ""
    Write-Host "  Stick vorbereiten (alte Partitionen entfernen) ..."
    if ($disk.IsOffline) { Set-Disk -Number $disk.Number -IsOffline $false }
    if ($disk.IsReadOnly) { Set-Disk -Number $disk.Number -IsReadOnly $false }
    Clear-Disk -Number $disk.Number -RemoveData -RemoveOEM -Confirm:$false -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 1

    $path = "\\.\PhysicalDrive$($disk.Number)"
    # GENERIC_READ|GENERIC_WRITE, FILE_SHARE_READ|WRITE, OPEN_EXISTING, WRITE_THROUGH
    $h = [RawDisk]::CreateFile($path, 0xC0000000, 3, [IntPtr]::Zero, 3, 0x80000000, [IntPtr]::Zero)
    if ($h.IsInvalid) { throw "Laufwerk kann nicht geoeffnet werden (Fehler $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))." }
    $ret = 0
    [void][RawDisk]::DeviceIoControl($h, 0x00090018, [IntPtr]::Zero, 0, [IntPtr]::Zero, 0, [ref]$ret, [IntPtr]::Zero) # FSCTL_LOCK_VOLUME
    $out = New-Object System.IO.FileStream($h, [System.IO.FileAccess]::ReadWrite, 4096, $false)
    $in = [System.IO.File]::OpenRead($img)
    $buf = New-Object byte[] (1MB)
    $done = 0L
    while (($n = $in.Read($buf, 0, $buf.Length)) -gt 0) {
        if ($n % 512 -ne 0) { $n += 512 - ($n % 512) }  # auf ganze Sektoren auffuellen
        $out.Write($buf, 0, $n)
        $done += $n
        Write-Progress -Activity "RostOS wird geschrieben" -Status ("{0:N0} von {1:N0} MB" -f ($done / 1MB), ($imgSize / 1MB)) -PercentComplete ([Math]::Min(100, $done * 100 / $imgSize))
    }
    $out.Flush()
    $in.Close()

    # --- Pruefen: zuruecklesen und vergleichen ---
    Write-Progress -Activity "RostOS wird geschrieben" -Completed
    Write-Host "  Pruefe das Geschriebene ..."
    $out.Seek(0, [System.IO.SeekOrigin]::Begin) | Out-Null
    $in = [System.IO.File]::OpenRead($img)
    $a = New-Object byte[] (1MB); $b = New-Object byte[] (1MB)
    $pos = 0L; $bad = $false
    while (($n = $in.Read($a, 0, $a.Length)) -gt 0) {
        $m = $n; if ($m % 512 -ne 0) { $m += 512 - ($m % 512) }
        $got = 0
        while ($got -lt $m) { $r = $out.Read($b, $got, $m - $got); if ($r -le 0) { break }; $got += $r }
        for ($i = 0; $i -lt $n; $i++) { if ($a[$i] -ne $b[$i]) { $bad = $true; break } }
        if ($bad) { break }
        $pos += $n
    }
    $in.Close(); $out.Close(); $h.Close()
    if ($bad) { throw "Pruefung fehlgeschlagen bei Byte $pos. Bitte nochmal versuchen oder anderen Stick nehmen." }
    Update-Disk -Number $disk.Number -ErrorAction SilentlyContinue

    Write-Host ""
    Write-Host "  FERTIG! RostOS ist auf dem Stick." -ForegroundColor Green
    Write-Host "  Am Laptop: Secure Boot aus, beim Start Boot-Menue (F12/F9/Esc) und den Stick waehlen."
    Write-Host ""
    Read-Host "  Enter zum Beenden"
}
catch {
    Fail $_.Exception.Message
}
