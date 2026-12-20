[CmdletBinding()]
param(
    [string]$ComPort = "COM3",
    [int]$BaudRate = 115200,
    [string]$StLinkCli = "C:\Program Files (x86)\STMicroelectronics\STM32 ST-LINK Utility\ST-LINK Utility\ST-LINK_CLI.exe",
    [string]$OtaVersion = "0x00000016",
    [switch]$HostOnly,
    [string]$LogDir = ""
)

$ErrorActionPreference = "Stop"

$ProjectRoot = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($LogDir)) {
    $LogDir = Join-Path $ProjectRoot ("logs\regression-" + (Get-Date -Format "yyyyMMdd-HHmmss"))
}
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$LogDir = (Resolve-Path -LiteralPath $LogDir).Path

function Write-Stage([string]$Message) {
    Write-Host "==> $Message"
}

$otaCs = @'
using System;
using System.Diagnostics;
using System.IO.Ports;
using System.Text;

public static class KylinOta
{
    private static ushort Crc16(byte[] data, int offset, int count)
    {
        ushort crc = 0;
        for (int i = 0; i < count; i++)
        {
            crc ^= (ushort)(data[offset + i] << 8);
            for (int bit = 0; bit < 8; bit++)
            {
                crc = (crc & 0x8000) != 0
                    ? (ushort)((crc << 1) ^ 0x1021)
                    : (ushort)(crc << 1);
            }
        }
        return crc;
    }

    private static void WriteAll(SerialPort port, byte[] data)
    {
        port.Write(data, 0, data.Length);
    }

    private static bool WaitForByte(SerialPort port, byte wanted, int timeoutMs, StringBuilder log)
    {
        Stopwatch sw = Stopwatch.StartNew();
        while (sw.ElapsedMilliseconds < timeoutMs)
        {
            try
            {
                int v = port.ReadByte();
                if (v < 0)
                {
                    continue;
                }
                byte b = (byte)v;
                if (b == wanted)
                {
                    return true;
                }
                if (log != null && ((b >= 32 && b < 127) || b == 13 || b == 10))
                {
                    log.Append((char)b);
                }
            }
            catch (TimeoutException)
            {
            }
        }
        return false;
    }

    private static void ReadAck(SerialPort port, int timeoutMs)
    {
        Stopwatch sw = Stopwatch.StartNew();
        while (sw.ElapsedMilliseconds < timeoutMs)
        {
            try
            {
                int v = port.ReadByte();
                if (v < 0)
                {
                    continue;
                }
                byte b = (byte)v;
                if (b == 0x06)
                {
                    return;
                }
                if (b == 0x15)
                {
                    throw new Exception("NAK");
                }
                if (b == 0x18)
                {
                    throw new Exception("receiver cancelled");
                }
            }
            catch (TimeoutException)
            {
            }
        }
        throw new Exception("ACK timeout");
    }

    private static void SendPacket(SerialPort port, byte seq, byte[] data)
    {
        byte[] packet = new byte[3 + data.Length + 2];
        packet[0] = (byte)(data.Length == 1024 ? 0x02 : 0x01);
        packet[1] = seq;
        packet[2] = (byte)(~seq);
        Array.Copy(data, 0, packet, 3, data.Length);
        ushort crc = Crc16(data, 0, data.Length);
        packet[3 + data.Length] = (byte)(crc >> 8);
        packet[4 + data.Length] = (byte)crc;
        for (int attempt = 0; attempt < 10; attempt++)
        {
            WriteAll(port, packet);
            try
            {
                ReadAck(port, 5000);
                return;
            }
            catch (Exception ex)
            {
                if (ex.Message == "receiver cancelled" || attempt == 9)
                {
                    throw new Exception("packet failed: " + ex.Message);
                }
            }
        }
    }

    public static string Send(string portName, int baud, byte[] data, int captureMs)
    {
        StringBuilder log = new StringBuilder();
        SerialPort port = new SerialPort(portName, baud, Parity.None, 8, StopBits.One);
        port.ReadTimeout = 50;
        port.WriteTimeout = 2000;
        port.Open();
        try
        {
            port.DiscardInBuffer();
            port.Write("ota\r\n");
            if (!WaitForByte(port, 0x43, 20000, log))
            {
                throw new Exception("timeout waiting for bootloader C");
            }

            byte[] header = new byte[128];
            byte[] name = Encoding.ASCII.GetBytes("kylin-fw.ota");
            Array.Copy(name, 0, header, 0, name.Length);
            byte[] size = Encoding.ASCII.GetBytes(data.Length.ToString());
            Array.Copy(size, 0, header, name.Length + 1, size.Length);
            SendPacket(port, 0, header);
            WaitForByte(port, 0x43, 3000, null);

            byte seq = 1;
            for (int off = 0; off < data.Length; off += 1024)
            {
                byte[] block = new byte[1024];
                for (int i = 0; i < block.Length; i++)
                {
                    block[i] = 0x1A;
                }
                int n = Math.Min(1024, data.Length - off);
                Array.Copy(data, off, block, 0, n);
                SendPacket(port, seq, block);
                seq = (byte)(seq + 1);
                if (seq == 0)
                {
                    seq = 1;
                }
            }

            WriteAll(port, new byte[] { 0x04 });
            ReadAck(port, 5000);
            WaitForByte(port, 0x43, 3000, null);
            SendPacket(port, 0, new byte[128]);

            Stopwatch sw = Stopwatch.StartNew();
            while (sw.ElapsedMilliseconds < captureMs)
            {
                int avail = port.BytesToRead;
                if (avail > 0)
                {
                    byte[] buf = new byte[Math.Min(avail, 4096)];
                    int got = port.Read(buf, 0, buf.Length);
                    if (got > 0)
                    {
                        log.Append(Encoding.ASCII.GetString(buf, 0, got));
                    }
                }
                else
                {
                    System.Threading.Thread.Sleep(20);
                }
                string text = log.ToString();
                if (text.IndexOf("[rtos]", StringComparison.Ordinal) >= 0 &&
                    text.IndexOf("msh >", StringComparison.Ordinal) >= 0)
                {
                    break;
                }
            }
        }
        finally
        {
            if (port.IsOpen)
            {
                port.Close();
            }
        }
        return log.ToString();
    }
}
'@

function Convert-ToWslPath([string]$WindowsPath) {
    $normalized = $WindowsPath -replace '\\', '/'
    $result = & wsl.exe wslpath -a $normalized
    if ($LASTEXITCODE -ne 0) {
        throw "wslpath failed for $WindowsPath"
    }
    return ($result | Out-String).Trim()
}

function Invoke-WslStep {
    param(
        [string]$Name,
        [string]$Command
    )
    Write-Stage $Name
    $logPath = Join-Path $LogDir ($Name + ".log")
    $full = "source ~/.cargo/env; cd '$wslProject'; set -e; { $Command; } 2>&1"
    $out = & wsl.exe -e bash -lc $full
    $code = $LASTEXITCODE
    $text = ($out | Out-String)
    Set-Content -Path $logPath -Value $text -Encoding UTF8
    if ($code -ne 0) {
        $tail = ($text -split "`r?`n" | Select-Object -Last 30) -join "`n"
        throw "step '$Name' failed (exit $code). See $logPath`n$tail"
    }
}

function Invoke-StLinkFlash {
    param(
        [string]$HexPath,
        [string]$LogName
    )
    Write-Stage ("flash " + (Split-Path -Leaf $HexPath))
    $oldEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $out = & $StLinkCli -c SWD -P $HexPath -V while_programming -Rst -Run -Q -NoPrompt 2>&1
        $code = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $oldEap
    }
    $text = ($out | Out-String)
    Set-Content -Path (Join-Path $LogDir $LogName) -Value $text -Encoding UTF8
    if ($code -ne 0 -or $text -notmatch 'Verification\.\.\.OK') {
        throw "ST-LINK flash failed for $HexPath (see $LogName)"
    }
}

function New-BoardSerialPort {
    $sp = New-Object System.IO.Ports.SerialPort
    $sp.PortName = $ComPort
    $sp.BaudRate = $BaudRate
    $sp.Parity = [System.IO.Ports.Parity]::None
    $sp.DataBits = 8
    $sp.StopBits = [System.IO.Ports.StopBits]::One
    $sp.ReadTimeout = 50
    $sp.WriteTimeout = 1000
    $sp.Open()
    return $sp
}

function Read-SerialUntil {
    param(
        [System.IO.Ports.SerialPort]$Port,
        [string]$Pattern,
        [int]$TimeoutMs = 5000
    )
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $sb = New-Object System.Text.StringBuilder
    while ($sw.ElapsedMilliseconds -lt $TimeoutMs) {
        $chunk = $Port.ReadExisting()
        if ($chunk.Length -gt 0) {
            [void]$sb.Append($chunk)
            if ($sb.ToString() -match $Pattern) {
                break
            }
        } else {
            Start-Sleep -Milliseconds 20
        }
    }
    $more = $Port.ReadExisting()
    if ($more.Length -gt 0) {
        [void]$sb.Append($more)
    }
    return $sb.ToString()
}

function Invoke-SerialCommand {
    param(
        [string]$Command,
        [int]$TimeoutMs = 3000
    )
    $sp = New-BoardSerialPort
    try {
        $sp.DiscardInBuffer()
        $sp.Write("$Command`r`n")
        return Read-SerialUntil -Port $sp -Pattern 'msh > ' -TimeoutMs $TimeoutMs
    } finally {
        if ($sp.IsOpen) {
            $sp.Close()
        }
    }
}

function Invoke-BoardSelftest {
    Write-Stage "reset and run selftest"
    $sp = New-BoardSerialPort
    try {
        $sp.DiscardInBuffer()
        $oldEap = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try {
            $resetOut = & $StLinkCli -c SWD -Rst -Run -Q -NoPrompt 2>&1
            $resetCode = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = $oldEap
        }
        Set-Content -Path (Join-Path $LogDir "reset-selftest.log") -Value ($resetOut | Out-String) -Encoding UTF8
        if ($resetCode -ne 0) {
            throw "ST-LINK reset failed before selftest"
        }
        $banner = Read-SerialUntil -Port $sp -Pattern 'msh > ' -TimeoutMs 6000
        $sp.Write("selftest`r`n")
        $selftest = Read-SerialUntil -Port $sp -Pattern 'selftest: (PASS|FAIL)' -TimeoutMs 20000
        $full = $banner + $selftest
        Set-Content -Path (Join-Path $LogDir "serial-selftest.log") -Value $full -Encoding UTF8
        if ($full -notmatch '\[rtos\].*firmware') {
            throw "selftest: missing RTOS banner"
        }
        if ($full -notmatch 'selftest: PASS \(primitives=1 ipc=1 priority_inherit=1 time_slice=1') {
            throw "selftest did not pass (see serial-selftest.log)"
        }
        $line = ($full -split "`r?`n" | Where-Object { $_ -match 'selftest: PASS' } | Select-Object -First 1)
        Write-Host "  $line"
    } finally {
        if ($sp.IsOpen) {
            $sp.Close()
        }
    }
}

function Invoke-BoardOta {
    param(
        [string]$OtaPath
    )
    Write-Stage "OTA $OtaVersionArg via Ymodem"
    if (-not ('KylinOta' -as [type])) {
        Add-Type -TypeDefinition $otaCs
    }
    $image = [System.IO.File]::ReadAllBytes($OtaPath)
    $otaLog = [KylinOta]::Send($ComPort, $BaudRate, $image, 25000)
    Set-Content -Path (Join-Path $LogDir "serial-ota.log") -Value $otaLog -Encoding UTF8
    if ($otaLog -notmatch '\[boot\].*copying to app') {
        throw "OTA: missing bootloader copy message (see serial-ota.log)"
    }
    if ($otaLog -notmatch ("update OK, version=0x" + $verHex)) {
        throw "OTA: missing/incorrect update confirmation (expected 0x$verHex, see serial-ota.log)"
    }
    if ($otaLog -notmatch '\[rtos\].*firmware' -or $otaLog -notmatch 'msh > ') {
        throw "OTA: application did not restart to shell (see serial-ota.log)"
    }
    $line = ($otaLog -split "`r?`n" | Where-Object { $_ -match 'update OK, version=' } | Select-Object -First 1)
    Write-Host "  $line"
}

try {
    $verRaw = $OtaVersion.Trim()
    if ($verRaw -notmatch '^(0x)?([0-9a-fA-F]{1,8})$') {
        throw "invalid -OtaVersion '$OtaVersion' (expected e.g. 0x00000016)"
    }
    $verHex = $Matches[2].ToLowerInvariant().PadLeft(8, '0')
    $OtaVersionArg = "0x$verHex"

    if (-not $HostOnly) {
        if (-not (Test-Path -LiteralPath $StLinkCli)) {
            throw "ST-LINK CLI not found: $StLinkCli"
        }
        $ports = [System.IO.Ports.SerialPort]::GetPortNames()
        if (-not ($ports | Where-Object { $_ -ieq $ComPort })) {
            throw "serial port $ComPort not found (available: $($ports -join ', '))"
        }
    }

    Write-Host "project : $ProjectRoot"
    Write-Host "logs    : $LogDir"
    Write-Host "mode    : $(if ($HostOnly) { 'host-only' } else { "board ($ComPort, OTA $OtaVersionArg)" })"

    $wslProject = Convert-ToWslPath $ProjectRoot
    Add-Type -TypeDefinition $otaCs

    Invoke-WslStep "01-fmt" "cargo fmt --all -- --check"
    Invoke-WslStep "02-clippy-rtos-fw" "cargo clippy --release -p kylin-rtos -p kylin-fw --target thumbv7m-none-eabi -- -D warnings"
    Invoke-WslStep "03-clippy-boot" "cargo clippy --release -p kylin-boot --target thumbv7m-none-eabi -- -D warnings"
    Invoke-WslStep "04-clippy-host-ota-tests" "cargo clippy --release -p kylin-host -p kylin-ota -p kylin-fw-tests --tests -- -D warnings"
    Invoke-WslStep "05-test-host" "cargo test -p kylin-fw-tests"
    Invoke-WslStep "06-build-boot" "cargo build --release -p kylin-boot --target thumbv7m-none-eabi && arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-boot target/kylin-boot.hex"
    Invoke-WslStep "07-build-host-ota" "cargo build --release -p kylin-host -p kylin-ota"
    Invoke-WslStep "08-build-selftest" "cargo build --release -p kylin-fw --target thumbv7m-none-eabi --features selftest && arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-fw target/kylin-fw-selftest.hex"
    Invoke-WslStep "09-build-default" "cargo build --release -p kylin-rtos -p kylin-fw --target thumbv7m-none-eabi"
    Invoke-WslStep "10-pack-ota" "arm-none-eabi-objcopy -O ihex target/thumbv7m-none-eabi/release/kylin-fw target/kylin-fw.hex && arm-none-eabi-objcopy -O binary target/thumbv7m-none-eabi/release/kylin-fw target/kylin-fw.bin && ./target/release/kylin-ota pack target/kylin-fw.bin -o target/kylin-fw-rtthread.ota --version $OtaVersionArg && ./target/release/kylin-ota verify target/kylin-fw-rtthread.ota && arm-none-eabi-size target/thumbv7m-none-eabi/release/kylin-fw target/thumbv7m-none-eabi/release/kylin-boot"

    if ($HostOnly) {
        Set-Content -Path (Join-Path $LogDir "summary.txt") -Value @(
            "result=PASS",
            "mode=host-only",
            "ota_version=$OtaVersionArg"
        ) -Encoding UTF8
        Write-Host "RESULT: PASS (host-only; logs: $LogDir)"
        exit 0
    }

    $selftestHex = Join-Path $ProjectRoot "target\kylin-fw-selftest.hex"
    $otaPath = Join-Path $ProjectRoot "target\kylin-fw-rtthread.ota"
    Invoke-StLinkFlash -HexPath $selftestHex -LogName "flash-selftest.log"
    Invoke-BoardSelftest
    Invoke-BoardOta -OtaPath $otaPath

    Write-Stage "verify default application after OTA"
    $versionOut = Invoke-SerialCommand -Command "version" -TimeoutMs 3000
    if ($versionOut -notmatch 'Rust RT-Thread firmware') {
        throw "post-OTA version command failed (see logs)"
    }
    $otaOut = Invoke-SerialCommand -Command "ota status" -TimeoutMs 3000
    if ($otaOut -notmatch ("ota: state=0 version=0x" + $verHex)) {
        throw "post-OTA ota status mismatch (see logs)"
    }
    $psOut = Invoke-SerialCommand -Command "ps" -TimeoutMs 3000
    $taskCount = [regex]::Matches($psOut, '(?m)^\s+[a-z]+\s+prio=\d+').Count
    if ($taskCount -ne 6) {
        throw "post-OTA ps expected 6 default tasks, got $taskCount"
    }
    foreach ($name in @("supervisor", "sensor", "desk", "net", "shell", "idle")) {
        if ($psOut -notmatch ("(?m)^\s+" + $name + "\s+prio=")) {
            throw "post-OTA ps missing task '$name'"
        }
    }
    $selftestOut = Invoke-SerialCommand -Command "selftest" -TimeoutMs 3000
    if ($selftestOut -notmatch 'selftest not built \(use --features selftest\)') {
        throw "post-OTA default build unexpectedly contains selftest command"
    }
    $netOut = Invoke-SerialCommand -Command "net tcp" -TimeoutMs 3000
    if ($netOut -notmatch 'usage: net tcp <host> <port>') {
        throw "post-OTA net tcp command check failed"
    }

    $postLog = @(
        "--- version ---",
        $versionOut,
        "--- ota status ---",
        $otaOut,
        "--- ps ---",
        $psOut,
        "--- selftest ---",
        $selftestOut,
        "--- net tcp ---",
        $netOut
    ) -join "`r`n"
    Set-Content -Path (Join-Path $LogDir "serial-post-ota.log") -Value $postLog -Encoding UTF8
    Set-Content -Path (Join-Path $LogDir "summary.txt") -Value @(
        "result=PASS",
        "mode=board",
        "ota_version=$OtaVersionArg",
        "com_port=$ComPort",
        "default_tasks=$taskCount"
    ) -Encoding UTF8
    Write-Host "RESULT: PASS (logs: $LogDir)"
    exit 0
} catch {
    $message = $_.Exception.Message
    Write-Host "RESULT: FAIL: $message"
    Write-Host "logs: $LogDir"
    exit 1
}
