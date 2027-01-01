@echo off
rem OneiOS USB check: where the connection between this PC and iOS on the phone stops.
rem It only looks. It changes nothing on the PC or on the phone, and sends nothing anywhere.
title OneiOS USB check
set "ONEIOS_CHECK=%~f0"
"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -Command "$t = [IO.File]::ReadAllText($env:ONEIOS_CHECK); & ([ScriptBlock]::Create($t.Substring($t.LastIndexOf('#== PowerShell =='))))"
echo.
pause
exit /b
#== PowerShell ==
$ErrorActionPreference = 'Stop'
$report = New-Object System.Collections.Generic.List[string]

function Say([string]$text, [string]$color = 'Gray') {
    $report.Add($text)
    Write-Host $text -ForegroundColor $color
}
function Good([string]$text) { Say "   OK       $text" 'Green' }
function Bad([string]$text) { Say "   PROBLEM  $text" 'Yellow' }
function Note([string]$text) { Say "            $text" }
# The phone's ID is long and its own. Its two ends are enough to tell phones apart.
function Hide([string]$id) { if ($id.Length -gt 14) { $id.Substring(0, 8) + '...' + $id.Substring($id.Length - 4) } else { $id } }

# What Windows says about a device that does not work, in plain words.
function Explain([int]$code) {
    switch ($code) {
        10 { 'the device could not start (code 10)' }
        28 { 'no driver is installed for it (code 28)' }
        31 { 'its driver does not load (code 31)' }
        43 { 'Windows stopped it because it answered wrongly (code 43)' }
        default { "code $code" }
    }
}

function Get-Driver([string]$id) {
    $about = @{}
    foreach ($name in 'DriverProvider', 'DriverVersion', 'DriverInfPath') {
        try { $about[$name] = (Get-PnpDeviceProperty -InstanceId $id -KeyName "DEVPKEY_Device_$name").Data } catch { }
    }
    $about
}

function Read-Exactly($stream, [int]$count) {
    $buffer = New-Object byte[] $count
    $at = 0
    while ($at -lt $count) {
        $n = $stream.Read($buffer, $at, $count - $at)
        if ($n -le 0) { throw 'the other side hung up' }
        $at += $n
    }
    , $buffer
}

function ConvertTo-Plist([System.Collections.IDictionary]$values) {
    $body = ''
    foreach ($key in $values.Keys) {
        $kind = if ($values[$key] -is [int]) { 'integer' } else { 'string' }
        $body += "<key>$key</key><$kind>$($values[$key])</$kind>"
    }
    '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>' + $body + '</dict></plist>'
}

function ConvertFrom-Node($node) {
    switch ($node.LocalName) {
        'dict' {
            $table = @{}
            $key = ''
            foreach ($child in $node.ChildNodes) {
                if ($child.LocalName -eq 'key') { $key = $child.InnerText }
                elseif ($child.NodeType -eq 'Element') { $table[$key] = ConvertFrom-Node $child }
            }
            return $table
        }
        'array' {
            $items = New-Object System.Collections.ArrayList
            foreach ($child in $node.ChildNodes) {
                if ($child.NodeType -eq 'Element') { [void]$items.Add((ConvertFrom-Node $child)) }
            }
            return , $items.ToArray()
        }
        'true' { return $true }
        'false' { return $false }
        default { return $node.InnerText }
    }
}

function Get-Number([byte[]]$bytes, [int]$at, [int]$count) {
    $number = [long]0
    foreach ($byte in $bytes[$at..($at + $count - 1)]) { $number = $number * 256 + $byte }
    $number
}

# One object of a binary property list.
function ConvertFrom-Object([byte[]]$bytes, [long]$index, [long]$table, [int]$offsetSize, [int]$refSize) {
    $at = [int](Get-Number $bytes ($table + $index * $offsetSize) $offsetSize)
    $kind = $bytes[$at] -shr 4
    $count = $bytes[$at] -band 15
    $at++
    if ($kind -eq 0) { return $count -eq 9 }
    if ($kind -eq 1) { return [string](Get-Number $bytes $at (1 -shl $count)) }
    if ($count -eq 15) {
        $size = 1 -shl ($bytes[$at] -band 15)
        $count = [int](Get-Number $bytes ($at + 1) $size)
        $at += 1 + $size
    }
    if ($kind -eq 5) { return [Text.Encoding]::ASCII.GetString($bytes, $at, $count) }
    if ($kind -eq 6) { return [Text.Encoding]::BigEndianUnicode.GetString($bytes, $at, 2 * $count) }
    if ($kind -ne 13) { return '(not read)' }
    $values = @{}
    for ($i = 0; $i -lt $count; $i++) {
        $key = Get-Number $bytes ($at + $i * $refSize) $refSize
        $value = Get-Number $bytes ($at + ($count + $i) * $refSize) $refSize
        $values[(ConvertFrom-Object $bytes $key $table $offsetSize $refSize)] =
            ConvertFrom-Object $bytes $value $table $offsetSize $refSize
    }
    $values
}

function ConvertFrom-Plist([byte[]]$bytes) {
    if ($bytes.Length -gt 40 -and [Text.Encoding]::ASCII.GetString($bytes, 0, 6) -eq 'bplist') {
        $end = $bytes.Length
        return ConvertFrom-Object $bytes (Get-Number $bytes ($end - 16) 8) (Get-Number $bytes ($end - 8) 8) $bytes[$end - 26] $bytes[$end - 25]
    }
    # Without its DOCTYPE, or Windows looks for that on Apple's site first.
    $text = [Text.Encoding]::UTF8.GetString($bytes) -replace '<!DOCTYPE[^>]*>', ''
    $xml = New-Object System.Xml.XmlDocument
    $xml.LoadXml($text.Trim([char]0, [char]10, [char]13, [char]32))
    $root = $xml.DocumentElement.ChildNodes | Where-Object { $_.NodeType -eq 'Element' } | Select-Object -First 1
    ConvertFrom-Node $root
}

function Open-Service {
    $client = New-Object System.Net.Sockets.TcpClient
    try {
        $wait = $client.BeginConnect('127.0.0.1', 27015, $null, $null)
        if (-not $wait.AsyncWaitHandle.WaitOne(3000)) { throw 'no answer' }
        $client.EndConnect($wait)
        $client.ReceiveTimeout = 15000
        $client.SendTimeout = 15000
        return $client
    } catch {
        $client.Close()
        return $null
    }
}

# A question to Apple's connection service.
function Ask-Service($stream, [System.Collections.IDictionary]$question) {
    $question['ClientVersionString'] = 'OneiOS USB check'
    $question['ProgName'] = 'OneiOS USB check'
    $text = [Text.Encoding]::UTF8.GetBytes((ConvertTo-Plist $question))
    $message = New-Object System.Collections.Generic.List[byte]
    foreach ($number in (16 + $text.Length), 1, 8, 1) { $message.AddRange([BitConverter]::GetBytes([uint32]$number)) }
    $message.AddRange([byte[]]$text)
    $stream.Write($message.ToArray(), 0, $message.Count)
    $size = [BitConverter]::ToUInt32((Read-Exactly $stream 16), 0)
    ConvertFrom-Plist (Read-Exactly $stream ($size - 16))
}

# A question to iOS itself, through that service.
function Ask-Phone($stream, [System.Collections.IDictionary]$question) {
    $question['Label'] = 'OneiOS USB check'
    $text = [Text.Encoding]::UTF8.GetBytes((ConvertTo-Plist $question))
    $size = [BitConverter]::GetBytes([uint32]$text.Length)
    [Array]::Reverse($size)
    $stream.Write($size, 0, 4)
    $stream.Write($text, 0, $text.Length)
    $size = Read-Exactly $stream 4
    [Array]::Reverse($size)
    ConvertFrom-Plist (Read-Exactly $stream ([BitConverter]::ToUInt32($size, 0)))
}

# Goes from Windows to iOS, step by step. Returns what to do next.
function Test-Link {
    Say ''
    Say '1. Does Windows see an iPhone on the cable?' 'White'
    $usb = @(Get-CimInstance Win32_PnPEntity | Where-Object { $_.PNPDeviceID -like 'USB\*' })
    $iphone = @($usb | Where-Object { $_.PNPDeviceID -like 'USB\VID_05AC&PID_12A8*' })
    foreach ($device in $usb) {
        if ($device.PNPDeviceID -match '^USB\\(VID_(05AC|04E8|18D1|0000)[^\\]*)') {
            $driver = Get-Driver $device.PNPDeviceID
            Note ("[{0}] {1}, service '{2}', code {3}, driver {4} {5} {6}" -f $Matches[1], $device.Name, $device.Service,
                $device.ConfigManagerErrorCode, $driver['DriverProvider'], $driver['DriverVersion'], $driver['DriverInfPath'])
        }
    }
    if ($iphone | Where-Object { $_.PNPDeviceID -like '*&MI_00*' -and $_.ConfigManagerErrorCode }) {
        Note '(MI_00 is the camera of an iPhone. OneiOS has no photos behind it, so its error is normal.)'
    }
    $phone = $iphone | Where-Object { $_.PNPDeviceID -notlike '*&MI_*' } | Select-Object -First 1
    if (-not $phone) {
        if ($usb | Where-Object { $_.PNPDeviceID -like 'USB\VID_04E8*' -or $_.PNPDeviceID -like 'USB\VID_18D1*' }) {
            Bad 'No. It still sees Android.'
            return 'Start iOS on the phone, wait until its Home Screen has been there for a minute, and run this check again. ' +
                'If it says the same: on the phone, OneiOS > Switches > Session > "USB cable to a PC" must be "iphone".'
        }
        if ($usb | Where-Object { $_.PNPDeviceID -like 'USB\VID_0000*' }) {
            Bad 'No. Something is on the cable, but it does not answer Windows.'
            return 'Use another cable and a USB port of the PC itself (no hub), then run this check again.'
        }
        Bad 'No, and no Android phone either.'
        return 'Many cables only charge: use one that carries data, in a USB port of the PC itself. Then run this check again.'
    }
    if ($phone.ConfigManagerErrorCode) {
        Bad "Yes, but $(Explain $phone.ConfigManagerErrorCode)."
    } else {
        Good 'Yes.'
    }

    Say ''
    Say "2. Is Apple's driver on it?" 'White'
    $mux = $iphone | Where-Object { $_.PNPDeviceID -like '*&MI_01*' } | Select-Object -First 1
    $install = "Install iTunes from apple.com/itunes (or the Apple Devices app from the Microsoft Store). Apple's USB driver comes " +
        'through Windows Update: with the phone plugged in, open Settings > Windows Update and check for updates, then look at ' +
        'Advanced options > Optional updates > Driver updates and install what is from Apple. Restart the PC, plug the phone in ' +
        'again and run this check again.'
    if (-not $mux) {
        Bad "No. Windows uses a driver of its own ('$($phone.Service)'), which does not know iPhones."
        return $install
    }
    if ($mux.ConfigManagerErrorCode) {
        Bad "Its part of the connection has a problem: $(Explain $mux.ConfigManagerErrorCode)."
        return $install
    }
    Good "Yes: $($mux.Name)."

    Say ''
    Say "3. Does Apple's connection service run?" 'White'
    $service = Get-CimInstance Win32_Service | Where-Object { $_.Name -eq 'Apple Mobile Device Service' }
    if ($service) {
        $version = ''
        try {
            $about = (Get-Item -LiteralPath $service.PathName.Trim('"')).VersionInfo
            if ($about.FileMajorPart) {
                $version = $about.FileMajorPart, $about.FileMinorPart, $about.FileBuildPart, $about.FilePrivatePart -join '.'
            }
        } catch { }
        Note "$("$($service.Name) $version".Trim()): $($service.State)"
    }
    $client = Open-Service
    if (-not $client) {
        Bad 'No.'
        return 'Open iTunes or Apple Devices once, leave it open and run this check again. Still no: restart the PC.'
    }
    Good 'Yes.'
    $client.Close()

    Say ''
    Say '4. Does it list the iPhone?' 'White'
    $listed = $null
    $began = Get-Date
    while ($true) {
        $client = Open-Service
        if (-not $client) { throw "Apple's connection service has stopped" }
        try { $answer = Ask-Service $client.GetStream() @{ MessageType = 'ListDevices' } } finally { $client.Close() }
        $listed = $answer['DeviceList'] | ForEach-Object { $_['Properties'] } | Where-Object { $_['ConnectionType'] -eq 'USB' } |
            Select-Object -First 1
        $waited = [int]((Get-Date) - $began).TotalSeconds
        if ($listed -or $waited -ge 20) { break }
        Start-Sleep -Seconds 2
    }
    foreach ($device in $answer['DeviceList']) {
        $about = $device['Properties']
        Note "$(Hide $about['SerialNumber']) by $($about['ConnectionType'])"
    }
    if (-not $listed) {
        Bad "No, not in $waited seconds."
        return 'The phone needs the OneiOS runtime 0.1.129.1-s25.5 or a newer one of that build. Older ones did not answer ' +
            "Apple's service on Windows. If it has one: unplug the phone, wait ten seconds, plug it in again and run this check " +
            'again. Still no: restart the PC with the phone unplugged, then once more. Still no: send the report.'
    }
    Good "Yes, after $waited seconds."

    Say ''
    Say '5. Does iOS answer?' 'White'
    $client = Open-Service
    if (-not $client) { throw "Apple's connection service has stopped" }
    try {
        $stream = $client.GetStream()
        # Port 62078, the two bytes of the number swapped.
        $answer = Ask-Service $stream @{ MessageType = 'Connect'; DeviceID = [int]$listed['DeviceID']; PortNumber = 32498 }
        if ($answer['Number'] -ne '0') {
            Bad "No: it refuses the connection (answer $($answer['Number']))."
            return 'Wait until the Home Screen has been there for a minute and run this check again.'
        }
        $answer = Ask-Phone $stream @{ Request = 'QueryType' }
        if ($answer['Type'] -ne 'com.apple.mobile.lockdown') { throw "iOS answered '$($answer['Type'])'" }
        $about = @{}
        foreach ($key in 'DeviceName', 'ProductType', 'ProductVersion', 'BuildVersion') {
            $about[$key] = (Ask-Phone $stream @{ Request = 'GetValue'; Key = $key })['Value']
        }
        Good "Yes: '$($about['DeviceName'])', $($about['ProductType']), iOS $($about['ProductVersion']) ($($about['BuildVersion']))."
    } catch {
        Bad "No: $($_.Exception.Message)"
        return 'The cable and the driver work, but iOS says nothing. Send the report.'
    } finally { $client.Close() }

    Say ''
    Say '6. Does the phone trust this PC?' 'White'
    $client = Open-Service
    try {
        $answer = Ask-Service $client.GetStream() @{ MessageType = 'ReadPairRecord'; PairRecordID = $listed['SerialNumber'] }
    } finally { $client.Close() }
    if (-not $answer.ContainsKey('PairRecordData')) {
        Note 'Not yet.'
        return 'The connection works. Open iTunes, Apple Devices or 3uTools, unlock the phone and tap "Trust" on it.'
    }
    Good 'They know each other.'
    'Everything that this check can see works.'
}

Say 'OneiOS USB check' 'Cyan'
Say "$(Get-Date -Format 'yyyy-MM-dd HH:mm'), $([Environment]::OSVersion.VersionString), PowerShell $($PSVersionTable.PSVersion)"
try { $next = Test-Link } catch {
    Bad "The check itself failed: $($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))"
    $next = 'Send the report.'
}
Say ''
Say 'WHAT TO DO NOW' 'Cyan'
Say "   $next"
$file = Join-Path ([Environment]::GetFolderPath('Desktop')) 'OneiOS-USB-check.txt'
try {
    [IO.File]::WriteAllLines($file, $report)
    Write-Host ''
    Write-Host "The report is on your desktop: OneiOS-USB-check.txt" -ForegroundColor Cyan
} catch { Write-Host "The report could not be saved: $($_.Exception.Message)" -ForegroundColor Yellow }
