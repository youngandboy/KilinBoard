[CmdletBinding()]
param(
    [string]$ComPort = "COM3",
    [int]$BaudRate = 115200,
    [string]$StLinkCli = "C:\Program Files (x86)\STMicroelectronics\STM32 ST-LINK Utility\ST-LINK Utility\ST-LINK_CLI.exe",
    [string]$OtaVersion = "0x00000019",
    [string]$TcpTestHost = "",
    [int]$TcpTestPort = 19001,
    [switch]$SkipNetTcp,
    [switch]$SkipOtaNegative,
    [switch]$TestTelemetryRx,
    [int]$TelemetryTestPort = 19003,
    [double]$SoakMinutes = 0,
    [int]$SoakIntervalSeconds = 10,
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

$tcpCs = @'
using System;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;

public static class KylinTcpResponder
{
    private static TcpListener listener;
    private static Thread worker;
    private static volatile bool done;
    private static string received = "";
    private static string failure = "";
    private static string replyText = "";
    private static int chunkCount = 1;

    public static void Start(int port, string reply, int chunks)
    {
        replyText = reply;
        chunkCount = chunks < 1 ? 1 : chunks;
        done = false;
        received = "";
        failure = "";
        listener = new TcpListener(IPAddress.Any, port);
        listener.Start();
        worker = new Thread(Run);
        worker.IsBackground = true;
        worker.Start();
    }

    private static void Run()
    {
        try
        {
            using (TcpClient client = listener.AcceptTcpClient())
            {
                client.ReceiveTimeout = 5000;
                using (NetworkStream stream = client.GetStream())
                {
                    byte[] buf = new byte[256];
                    int n = stream.Read(buf, 0, buf.Length);
                    received = Encoding.ASCII.GetString(buf, 0, n);
                    byte[] reply = Encoding.ASCII.GetBytes(replyText);
                    int part = (reply.Length + chunkCount - 1) / chunkCount;
                    if (part < 1)
                    {
                        part = 1;
                    }
                    for (int off = 0; off < reply.Length; off += part)
                    {
                        int nwrite = Math.Min(part, reply.Length - off);
                        stream.Write(reply, off, nwrite);
                        stream.Flush();
                        Thread.Sleep(5);
                    }
                    Thread.Sleep(100);
                }
            }
        }
        catch (Exception ex)
        {
            failure = ex.Message;
        }
        finally
        {
            done = true;
            try { listener.Stop(); } catch { }
        }
    }

    public static string Wait(int timeoutMs)
    {
        if (worker != null)
        {
            worker.Join(timeoutMs);
        }
        if (!done)
        {
            Stop();
            throw new Exception("TCP responder timed out waiting for board");
        }
        if (failure.Length > 0)
        {
            throw new Exception("TCP responder failed: " + failure);
        }
        return received;
    }

    public static void Stop()
    {
        try
        {
            if (listener != null)
            {
                listener.Stop();
            }
        }
        catch
        {
        }
    }
}
'@

$telemetryCs = @'
using System;
using System.Diagnostics;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;

public static class KylinTelemetryServer
{
    private static TcpListener listener;
    private static Thread worker;
    private static TcpClient activeClient;
    private static volatile bool stopFlag;
    private static volatile bool ready;
    private static volatile bool sendRequested;
    private static volatile bool sentDone;
    private static volatile bool errorFlag;
    private static string failure = "";

    public static void Start(int port)
    {
        stopFlag = false;
        ready = false;
        sendRequested = false;
        sentDone = false;
        errorFlag = false;
        failure = "";
        listener = new TcpListener(IPAddress.Any, port);
        listener.Start();
        worker = new Thread(Run);
        worker.IsBackground = true;
        worker.Start();
    }

    private static void SendAll(NetworkStream stream, string text)
    {
        byte[] bytes = Encoding.ASCII.GetBytes(text);
        stream.Write(bytes, 0, bytes.Length);
        stream.Flush();
    }

    private static void Run()
    {
        try
        {
            using (TcpClient client = listener.AcceptTcpClient())
            {
                activeClient = client;
                client.ReceiveTimeout = 200;
                using (NetworkStream stream = client.GetStream())
                {
                    byte[] buf = new byte[512];
                    StringBuilder rx = new StringBuilder();
                    Stopwatch sw = Stopwatch.StartNew();
                    while (!stopFlag && sw.ElapsedMilliseconds < 12000)
                    {
                        try
                        {
                            int n = stream.Read(buf, 0, buf.Length);
                            if (n <= 0)
                            {
                                break;
                            }
                            rx.Append(Encoding.ASCII.GetString(buf, 0, n));
                            if (rx.ToString().IndexOf("\n", StringComparison.Ordinal) >= 0)
                            {
                                break;
                            }
                        }
                        catch (IOException)
                        {
                        }
                    }
                    if (stopFlag)
                    {
                        return;
                    }
                    if (rx.ToString().IndexOf("\n", StringComparison.Ordinal) < 0)
                    {
                        failure = "no telemetry line received from board";
                        errorFlag = true;
                        return;
                    }
                    ready = true;
                    while (!stopFlag && !sendRequested)
                    {
                        Thread.Sleep(10);
                    }
                    if (stopFlag)
                    {
                        return;
                    }
                    Thread.Sleep(100);

                    string frag = "{\"t\":\"c\",\"led\":0,\"on\":0}\n";
                    int part = frag.Length / 3;
                    SendAll(stream, frag.Substring(0, part));
                    Thread.Sleep(40);
                    SendAll(stream, frag.Substring(part, part));
                    Thread.Sleep(40);
                    SendAll(stream, frag.Substring(part * 2));
                    Thread.Sleep(150);

                    SendAll(stream, "{\"t\":\"c\",\"led\":0,\"on\":0}\n{\"t\":\"c\",\"led\":1,\"on\":0}\n");
                    Thread.Sleep(150);

                    SendAll(stream, new string('A', 600) + "\n");
                    Thread.Sleep(100);

                    SendAll(stream, "{\"t\":\"c\",\"led\":2,\"on\":0}\n");
                    sentDone = true;

                    while (!stopFlag)
                    {
                        try
                        {
                            int n = stream.Read(buf, 0, buf.Length);
                            if (n <= 0)
                            {
                                break;
                            }
                        }
                        catch (IOException)
                        {
                        }
                    }
                }
            }
        }
        catch (Exception ex)
        {
            if (!stopFlag)
            {
                failure = ex.Message;
                errorFlag = true;
            }
        }
        finally
        {
            try { listener.Stop(); } catch { }
            try { if (activeClient != null) activeClient.Close(); } catch { }
        }
    }

    public static void WaitReady(int timeoutMs)
    {
        Stopwatch sw = Stopwatch.StartNew();
        while (sw.ElapsedMilliseconds < timeoutMs)
        {
            if (errorFlag)
            {
                throw new Exception("telemetry server failed: " + failure);
            }
            if (ready)
            {
                return;
            }
            Thread.Sleep(20);
        }
        throw new Exception("telemetry server timeout waiting for board connection");
    }

    public static void SendAndWait(int timeoutMs)
    {
        sendRequested = true;
        Stopwatch sw = Stopwatch.StartNew();
        while (sw.ElapsedMilliseconds < timeoutMs)
        {
            if (errorFlag)
            {
                throw new Exception("telemetry server failed: " + failure);
            }
            if (sentDone)
            {
                return;
            }
            Thread.Sleep(20);
        }
        throw new Exception("telemetry server timeout sending commands");
    }

    public static void Stop()
    {
        stopFlag = true;
        try { if (listener != null) listener.Stop(); } catch { }
        try { if (activeClient != null) activeClient.Close(); } catch { }
    }
}
'@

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
        Start-Sleep -Milliseconds 700
        $banner = $sp.ReadExisting()
        if ($banner -notmatch '\[rtos\].*firmware' -or $banner -notmatch 'msh > ') {
            $banner += Read-SerialUntil -Port $sp -Pattern 'msh > ' -TimeoutMs 3000
        }
        $sp.DiscardInBuffer()
        $sp.Write("selftest`r`n")
        $selftest = Read-SerialUntil -Port $sp -Pattern 'msh > ' -TimeoutMs 20000
        $full = $banner + $selftest
        Set-Content -Path (Join-Path $LogDir "serial-selftest.log") -Value $full -Encoding UTF8
        if ($full -notmatch '\[rtos\].*firmware') {
            throw "selftest: missing RTOS banner"
        }
        if ($full -notmatch 'selftest: PASS \(primitives=1 ipc=1 priority_inherit=1 time_slice=1 timeouts=1 mutex_timeout=1 pi_chain=1 guard=1') {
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
    Start-Sleep -Milliseconds 400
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

function Invoke-BoardOtaNegative {
    param(
        [string]$OtaPath,
        [string]$ExpectedVersionHex
    )
    if ($SkipOtaNegative) {
        Write-Stage "skip OTA negative test (-SkipOtaNegative)"
        return
    }
    Write-Stage "OTA negative test (corrupted payload)"
    if (-not ('KylinOta' -as [type])) {
        Add-Type -TypeDefinition $otaCs
    }
    $bytes = [System.IO.File]::ReadAllBytes($OtaPath)
    if ($bytes.Length -lt 64) {
        throw "negative OTA: image unexpectedly small"
    }
    $bad = New-Object byte[] $bytes.Length
    [Array]::Copy($bytes, $bad, $bytes.Length)
    $bad[$bad.Length - 1] = $bad[$bad.Length - 1] -bxor 0x5A
    $badPath = Join-Path $LogDir "corrupt-test.ota"
    [System.IO.File]::WriteAllBytes($badPath, $bad)

    $otaLog = [KylinOta]::Send($ComPort, $BaudRate, $bad, 25000)
    Start-Sleep -Milliseconds 400
    Set-Content -Path (Join-Path $LogDir "serial-ota-negative.log") -Value $otaLog -Encoding UTF8
    if ($otaLog -notmatch '\[boot\].*image validation failed') {
        throw "negative OTA: bootloader did not report image validation failure"
    }
    if ($otaLog -match 'copying to app|update OK') {
        throw "negative OTA: corrupted image was applied"
    }
    if ($otaLog -notmatch '\[rtos\].*firmware' -or $otaLog -notmatch 'msh > ') {
        throw "negative OTA: existing application did not restart"
    }
    $otaOut = Invoke-SerialCommand -Command "ota status" -TimeoutMs 3000
    if ($otaOut -notmatch ("ota: state=0 version=0x" + $ExpectedVersionHex)) {
        throw "negative OTA: metadata/version changed after rejected update"
    }
    $rejectLine = ($otaLog -split "`r?`n" | Where-Object { $_ -match 'image validation failed' } | Select-Object -First 1)
    Write-Host "  $($rejectLine.Trim()); old app continues"
}

function Get-LocalLanIPv4 {
    $routes = Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue |
        Sort-Object { $_.RouteMetric + $_.InterfaceMetric }
    foreach ($route in $routes) {
        $addr = Get-NetIPAddress -AddressFamily IPv4 -InterfaceIndex $route.InterfaceIndex -ErrorAction SilentlyContinue |
            Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } |
            Select-Object -First 1
        if ($addr) {
            return $addr.IPAddress
        }
    }
    $addr = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } |
        Select-Object -First 1
    if ($addr) {
        return $addr.IPAddress
    }
    throw "unable to determine local IPv4 address; pass -TcpTestHost"
}

function Set-BoardServerTarget {
    param(
        [string]$ServerHost,
        [int]$ServerPort
    )
    $r1 = Invoke-SerialCommand -Command "cfg set srv_host $ServerHost" -TimeoutMs 3000
    if ($r1 -notmatch 'cfg set srv_host =') {
        throw "cfg set srv_host failed"
    }
    $r2 = Invoke-SerialCommand -Command "cfg set srv_port $ServerPort" -TimeoutMs 3000
    if ($r2 -notmatch 'cfg set srv_port =') {
        throw "cfg set srv_port failed"
    }
    $r3 = Invoke-SerialCommand -Command "cfg save" -TimeoutMs 5000
    if ($r3 -notmatch 'cfg saved') {
        throw "cfg save failed"
    }
}

function Invoke-BoardTelemetryRxTest {
    if (-not $TestTelemetryRx) {
        Write-Stage "skip telemetry RX fragmentation test (use -TestTelemetryRx)"
        return
    }
    $hostAddr = $TcpTestHost
    if ([string]::IsNullOrWhiteSpace($hostAddr)) {
        $hostAddr = Get-LocalLanIPv4
    }
    $testPort = $TelemetryTestPort
    Write-Stage "telemetry RX fragmentation test via ${hostAddr}:$testPort"
    if (-not ('KylinTelemetryServer' -as [type])) {
        Add-Type -TypeDefinition $telemetryCs
    }

    $cfgOut = Invoke-SerialCommand -Command "cfg" -TimeoutMs 3000
    $hostMatch = [regex]::Match($cfgOut, '(?m)^srv_host\s+:\s*(.+?)\r?$')
    $portMatch = [regex]::Match($cfgOut, '(?m)^srv_port\s+:\s*(\d+)\r?$')
    if (-not $hostMatch.Success -or -not $portMatch.Success) {
        throw "telemetry RX test: failed to read current server target"
    }
    $origHost = $hostMatch.Groups[1].Value.Trim()
    $origPort = [int]$portMatch.Groups[1].Value
    $before = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
    $origConnected = $before -match 'socket=connected'

    $restored = $false
    $logLines = @(
        "original_target=${origHost}:$origPort",
        "test_target=${hostAddr}:$testPort"
    )
    try {
        [KylinTelemetryServer]::Start($testPort)
        Set-BoardServerTarget -ServerHost $hostAddr -ServerPort $testPort
        [KylinTelemetryServer]::WaitReady(30000)

        $statBefore = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
        $mBefore = [regex]::Match($statBefore, 'rx: packets=(\d+) commands=(\d+) errors=(\d+)')
        if (-not $mBefore.Success) {
            throw "telemetry RX test: malformed baseline net stat"
        }
        $p0 = [int]$mBefore.Groups[1].Value
        $c0 = [int]$mBefore.Groups[2].Value
        $e0 = [int]$mBefore.Groups[3].Value

        [KylinTelemetryServer]::SendAndWait(5000)
        Start-Sleep -Milliseconds 500

        $statAfter = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
        $mAfter = [regex]::Match($statAfter, 'rx: packets=(\d+) commands=(\d+) errors=(\d+)')
        if (-not $mAfter.Success) {
            throw "telemetry RX test: malformed final net stat"
        }
        $p1 = [int]$mAfter.Groups[1].Value
        $c1 = [int]$mAfter.Groups[2].Value
        $e1 = [int]$mAfter.Groups[3].Value

        $logLines += "--- baseline net stat ---"
        $logLines += ($statBefore -split "`r?`n")
        $logLines += "--- after fragmented/coalesced/oversize commands ---"
        $logLines += ($statAfter -split "`r?`n")
        $logLines += "delta_packets=$($p1 - $p0) delta_commands=$($c1 - $c0) delta_errors=$($e1 - $e0)"
        if (($p1 - $p0) -lt 1) {
            throw "telemetry RX test: no inbound IPD packets observed"
        }
        if (($c1 - $c0) -ne 4) {
            throw "telemetry RX test: expected 4 commands, got $($c1 - $c0)"
        }
        if (($e1 - $e0) -ne 1) {
            throw "telemetry RX test: expected 1 error from oversized line, got $($e1 - $e0)"
        }
        Write-Host "  fragmented=1 coalesced=2 oversized_line=1 valid=1 -> commands +4, errors +1"
    } finally {
        [KylinTelemetryServer]::Stop()
        try {
            Set-BoardServerTarget -ServerHost $origHost -ServerPort $origPort
            $restored = $true
        } catch {
            Write-Host "  WARN: failed to restore server target: $($_.Exception.Message)"
        }
        Set-Content -Path (Join-Path $LogDir "serial-telemetry-rx.log") -Value ($logLines -join "`r`n") -Encoding UTF8
    }
    if (-not $restored) {
        throw "telemetry RX test: original server target restore failed"
    }
    $null = Invoke-SerialCommand -Command "led auto" -TimeoutMs 3000
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $statOut = ""
    do {
        $statOut = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
        if ($statOut -match 'net stat: link=up' -and (-not $origConnected -or $statOut -match 'socket=connected')) {
            break
        }
        Start-Sleep -Milliseconds 500
    } while ($sw.ElapsedMilliseconds -lt 15000)
    if ($statOut -notmatch 'net stat: link=up') {
        throw "telemetry RX test: WiFi link did not recover after restore"
    }
    if ($origConnected -and $statOut -notmatch 'socket=connected') {
        throw "telemetry RX test: reconnect to original server failed"
    }
    Write-Host "  server target restored and telemetry reconnected"
}

function Invoke-BoardNetTcpTest {
    if ($SkipNetTcp) {
        Write-Stage "skip net tcp loopback (-SkipNetTcp)"
        return
    }
    $hostAddr = $TcpTestHost
    if ([string]::IsNullOrWhiteSpace($hostAddr)) {
        $hostAddr = Get-LocalLanIPv4
    }
    Write-Stage "net tcp loopback via ${hostAddr}:$TcpTestPort"
    if (-not ('KylinTcpResponder' -as [type])) {
        Add-Type -TypeDefinition $tcpCs
    }

    $waitSw = [System.Diagnostics.Stopwatch]::StartNew()
    $before = ""
    do {
        $before = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
        if ($before -match 'net stat: link=up' -and $before -match 'socket=connected') {
            break
        }
        if ($waitSw.ElapsedMilliseconds -ge 15000) {
            break
        }
        Start-Sleep -Milliseconds 500
    } while ($true)
    if ($before -notmatch 'net stat: link=up') {
        throw "net tcp requires WiFi link up (check 'net stat' and board config)"
    }
    $wasConnected = $before -match 'socket=connected'

    $logText = ""
    $bigPayload = ("0123456789" * 40)
    $trials = @(
        @{
            Name = "small-chunked"
            Reply = "pong from host`r`n"
            Chunks = 2
            Expect = 'net: recv 16 bytes: pong from host'
        },
        @{
            Name = "large-multi-chunk"
            Reply = ($bigPayload + "`r`n")
            Chunks = 4
            Expect = ('net: recv ' + ($bigPayload.Length + 2) + ' bytes: ' + [regex]::Escape($bigPayload))
        }
    )
    foreach ($trial in $trials) {
        $trialPort = $TcpTestPort
        $reply = $trial.Reply
        Write-Host "  case $($trial.Name): $($reply.Length) reply bytes in $($trial.Chunks) chunks"
        [KylinTcpResponder]::Start($trialPort, $reply, $trial.Chunks)
        try {
            $out = Invoke-SerialCommand -Command "net tcp $hostAddr $trialPort" -TimeoutMs 15000
            if ($out -notmatch 'msh > ') {
                throw "net tcp $($trial.Name): shell did not return a prompt"
            }
            if ($out -notmatch ("net: connected " + [regex]::Escape($hostAddr) + ":" + $trialPort)) {
                throw "net tcp $($trial.Name): missing connected line"
            }
            if ($out -notmatch 'net: send 18 bytes') {
                throw "net tcp $($trial.Name): missing send 18 bytes line"
            }
            if ($out -notmatch $trial.Expect) {
                throw "net tcp $($trial.Name): response mismatch"
            }
            $received = [KylinTcpResponder]::Wait(5000)
            if ($received.Trim() -ne "hello from kylin") {
                throw "net tcp $($trial.Name): server received '$($received.Trim())' instead of greeting"
            }
            $logText += "--- $($trial.Name) board ---`r`n$out`r`n--- server received ---`r`n$received`r`n"
            $replyLine = ($out -split "`r?`n" | Where-Object { $_ -match 'net: recv ' } | Select-Object -First 1)
            Write-Host "    server RX: $($received.Trim())"
            Write-Host "    $($replyLine.Trim())"
        } finally {
            [KylinTcpResponder]::Stop()
        }
        Start-Sleep -Milliseconds 200
    }

    $badPort = $TcpTestPort + 1
    $outFail = Invoke-SerialCommand -Command "net tcp $hostAddr $badPort" -TimeoutMs 15000
    if ($outFail -notmatch 'msh > ') {
        throw "net tcp connect-failed: shell did not return a prompt"
    }
    if ($outFail -notmatch ("net: connect " + [regex]::Escape($hostAddr) + ":" + $badPort + " failed")) {
        throw "net tcp connect-failed: expected connect failure for port $badPort"
    }
    $logText += "--- connect-failed case ---`r`n$outFail`r`n"
    Write-Host "  connect failure handled: ${hostAddr}:$badPort rejected"
    Set-Content -Path (Join-Path $LogDir "serial-net-tcp.log") -Value $logText -Encoding UTF8

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $statOut = ""
    do {
        $statOut = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
        if ($statOut -match 'net stat: link=up' -and (-not $wasConnected -or $statOut -match 'socket=connected')) {
            break
        }
        Start-Sleep -Milliseconds 500
    } while ($sw.ElapsedMilliseconds -lt 10000)
    Add-Content -Path (Join-Path $LogDir "serial-net-tcp.log") -Value "--- post net stat ---`r`n$statOut"
    if ($statOut -notmatch 'net stat: link=up') {
        throw "net tcp: WiFi link did not recover"
    }
    if ($wasConnected -and $statOut -notmatch 'socket=connected') {
        throw "net tcp: telemetry socket did not reconnect"
    }
}

function Invoke-BoardSoak {
    if ($SoakMinutes -le 0) {
        return
    }
    if ($SoakIntervalSeconds -lt 1) {
        $SoakIntervalSeconds = 1
    }
    $durationMs = [int]($SoakMinutes * 60000)
    $intervalMs = $SoakIntervalSeconds * 1000
    Write-Stage "soak test for $SoakMinutes min (interval $SoakIntervalSeconds s)"
    $minStacks = @{}
    $samples = 0
    $maxDisconnects = 0
    $maxAttempts = 0
    $maxTx = 0
    $csvPath = Join-Path $LogDir "soak.csv"
    Set-Content -Path $csvPath -Value "elapsed_s,link,socket,tx_frames,tx_errors,dropped,connect_attempts,connect_ok,disconnects,min_stack_free,overflow" -Encoding UTF8
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $durationMs) {
        $elapsed = [Math]::Round($sw.Elapsed.TotalSeconds, 1)
        $psOut = Invoke-SerialCommand -Command "ps" -TimeoutMs 3000
        $netOut = Invoke-SerialCommand -Command "net stat" -TimeoutMs 3000
        if ($psOut -notmatch 'msh > ' -or $netOut -notmatch 'msh > ') {
            throw "soak: board shell unresponsive at ${elapsed}s"
        }
        if ($psOut -match 'OVERFLOW') {
            throw "soak: stack OVERFLOW detected at ${elapsed}s"
        }
        $tasks = [regex]::Matches($psOut, '(?m)^\s+([a-z]+)\s+prio=\d+\s+base=\d+\s+slice=\d+\s+stack_free=(\d+)\s+used=\d+(\s+OVERFLOW)?\s+state=')
        if ($tasks.Count -ne 6) {
            throw "soak: expected 6 default tasks, got $($tasks.Count) at ${elapsed}s"
        }
        $sampleMin = [int]::MaxValue
        foreach ($match in $tasks) {
            $name = $match.Groups[1].Value
            $free = [int]$match.Groups[2].Value
            if ($match.Groups[3].Value -match 'OVERFLOW') {
                throw "soak: stack OVERFLOW on $name at ${elapsed}s"
            }
            if ($free -lt $sampleMin) {
                $sampleMin = $free
            }
            if (-not $minStacks.ContainsKey($name) -or $free -lt $minStacks[$name]) {
                $minStacks[$name] = $free
            }
        }
        $net = [regex]::Match($netOut, 'net stat: link=(\w+) socket=(\w+) backoff=(\d+) ms last_error=(-?\d+)')
        $conn = [regex]::Match($netOut, 'connect: attempts=(\d+) ok=(\d+) disconnects=(\d+)')
        $tx = [regex]::Match($netOut, 'tx: frames=(\d+) errors=(\d+) dropped=(\d+)')
        if (-not $net.Success -or -not $conn.Success -or -not $tx.Success) {
            throw "soak: malformed net stat output at ${elapsed}s"
        }
        $attempts = [int]$conn.Groups[1].Value
        $ok = [int]$conn.Groups[2].Value
        $disc = [int]$conn.Groups[3].Value
        $frames = [int]$tx.Groups[1].Value
        $errors = [int]$tx.Groups[2].Value
        $dropped = [int]$tx.Groups[3].Value
        if ($disc -gt $maxDisconnects) { $maxDisconnects = $disc }
        if ($attempts -gt $maxAttempts) { $maxAttempts = $attempts }
        if ($frames -gt $maxTx) { $maxTx = $frames }
        $line = "$elapsed,$($net.Groups[1].Value),$($net.Groups[2].Value),$frames,$errors,$dropped,$attempts,$ok,$disc,$sampleMin,0"
        Add-Content -Path $csvPath -Value $line -Encoding UTF8
        $samples++
        Write-Host "  t=${elapsed}s link=$($net.Groups[1].Value) socket=$($net.Groups[2].Value) tx=$frames disc=$disc min_stack_free=$sampleMin"
        $remaining = $durationMs - $sw.ElapsedMilliseconds
        if ($remaining -le 0) {
            break
        }
        Start-Sleep -Milliseconds ([int][Math]::Min($intervalMs, $remaining))
    }
    $minOverall = ($minStacks.Values | Measure-Object -Minimum).Minimum
    $stackSummary = ($minStacks.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' '
    Set-Content -Path (Join-Path $LogDir "soak-summary.txt") -Value @(
        "soak_samples=$samples",
        "soak_min_stack_free=$minOverall",
        "soak_max_connect_attempts=$maxAttempts",
        "soak_max_disconnects=$maxDisconnects",
        "soak_max_tx_frames=$maxTx",
        "min_stack_by_task=$stackSummary"
    ) -Encoding UTF8
    Write-Host "  samples=$samples min_stack_free=$minOverall max_disconnects=$maxDisconnects max_tx_frames=$maxTx"
    Write-Host "  stack: $stackSummary"
}

try {
    $verRaw = $OtaVersion.Trim()
    if ($verRaw -notmatch '^(0x)?([0-9a-fA-F]{1,8})$') {
        throw "invalid -OtaVersion '$OtaVersion' (expected e.g. 0x00000019)"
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

    Invoke-BoardOtaNegative -OtaPath $otaPath -ExpectedVersionHex $verHex
    Invoke-BoardNetTcpTest
    Invoke-BoardTelemetryRxTest
    Invoke-BoardSoak
    $netTcpResult = if ($SkipNetTcp) { "skipped" } else { "pass" }
    $otaNegResult = if ($SkipOtaNegative) { "skipped" } else { "pass" }
    $telemetryRxResult = if ($TestTelemetryRx) { "pass" } else { "skipped" }
    $summaryLines = @(
        "result=PASS",
        "mode=board",
        "ota_version=$OtaVersionArg",
        "com_port=$ComPort",
        "default_tasks=$taskCount",
        "ota_negative=$otaNegResult",
        "net_tcp=$netTcpResult",
        "telemetry_rx=$telemetryRxResult",
        "soak_minutes=$SoakMinutes"
    )
    if ($SoakMinutes -gt 0) {
        $summaryLines += Get-Content -Path (Join-Path $LogDir "soak-summary.txt")
    }
    Set-Content -Path (Join-Path $LogDir "summary.txt") -Value $summaryLines -Encoding UTF8
    Write-Host "RESULT: PASS (logs: $LogDir)"
    exit 0
} catch {
    $message = $_.Exception.Message
    Write-Host "RESULT: FAIL: $message"
    Write-Host "logs: $LogDir"
    exit 1
}
