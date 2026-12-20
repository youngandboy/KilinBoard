use std::env;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};

const MAGIC: &[u8; 8] = b"KYOTA1\0\0";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn pack(input: &Path, output: &Path, version: u32) -> std::io::Result<()> {
    let payload = fs::read(input)?;
    let image_crc = crc32(&payload);
    let mut header = [0u8; 32];
    header[0..8].copy_from_slice(MAGIC);
    header[8..12].copy_from_slice(&version.to_le_bytes());
    header[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    header[16..20].copy_from_slice(&image_crc.to_le_bytes());
    let header_crc = crc32(&header[..20]);
    header[20..24].copy_from_slice(&header_crc.to_le_bytes());
    let mut out = Vec::with_capacity(header.len() + payload.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&payload);
    fs::write(output, &out)?;
    println!("OTA image: {}", output.display());
    println!("  version  : 0x{version:08x}");
    println!("  payload  : {} bytes", payload.len());
    println!("  image CRC: 0x{image_crc:08x}");
    println!("  header CRC: 0x{header_crc:08x}");
    println!("  file size: {} bytes", out.len());
    Ok(())
}

fn verify(path: &Path) -> Result<(), String> {
    let data = fs::read(path).map_err(|e| e.to_string())?;
    if data.len() < 32 {
        return Err("file too small".into());
    }
    if &data[0..8] != MAGIC {
        return Err("bad magic".into());
    }
    let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
    let image_size = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    let image_crc = u32::from_le_bytes(data[16..20].try_into().unwrap());
    let header_crc = u32::from_le_bytes(data[20..24].try_into().unwrap());
    if crc32(&data[..20]) != header_crc {
        return Err("header CRC mismatch".into());
    }
    if data.len() < 32 + image_size {
        return Err("truncated payload".into());
    }
    if crc32(&data[32..32 + image_size]) != image_crc {
        return Err("image CRC mismatch".into());
    }
    println!("OTA OK: version=0x{version:08x} payload={image_size} image_crc=0x{image_crc:08x}");
    Ok(())
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn wait_byte(
    port: &mut Box<dyn serialport::SerialPort>,
    wanted: u8,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut b = [0u8; 1];
    while Instant::now() < deadline {
        match port.read(&mut b) {
            Ok(1) if b[0] == wanted => return Ok(()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => {}
        }
    }
    Err(format!("timeout waiting for 0x{wanted:02x}"))
}

fn read_ack(port: &mut Box<dyn serialport::SerialPort>, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    let mut b = [0u8; 1];
    while Instant::now() < deadline {
        if let Ok(1) = port.read(&mut b) {
            match b[0] {
                0x06 => return Ok(()),
                0x15 => return Err("NAK".into()),
                0x18 => return Err("CAN".into()),
                _ => {}
            }
        }
    }
    Err("ACK timeout".into())
}

fn send_packet(
    port: &mut Box<dyn serialport::SerialPort>,
    seq: u8,
    data: &[u8],
) -> Result<(), String> {
    let mut packet = Vec::with_capacity(3 + data.len() + 2);
    packet.push(if data.len() == 1024 { 0x02 } else { 0x01 });
    packet.push(seq);
    packet.push(!seq);
    packet.extend_from_slice(data);
    let crc = crc16(data);
    packet.push((crc >> 8) as u8);
    packet.push(crc as u8);
    for attempt in 0..10 {
        port.write_all(&packet).map_err(|e| e.to_string())?;
        port.flush().ok();
        match read_ack(port, Duration::from_secs(5)) {
            Ok(()) => return Ok(()),
            Err(e) if e == "CAN" => return Err("receiver cancelled".into()),
            Err(_) if attempt < 9 => continue,
            Err(e) => return Err(e),
        }
    }
    Err("packet failed".into())
}

fn send(port_name: &str, image: &Path, no_trigger: bool) -> Result<(), String> {
    let mut port = serialport::new(port_name, 115_200)
        .timeout(Duration::from_millis(250))
        .open()
        .map_err(|e| e.to_string())?;
    port.clear(serialport::ClearBuffer::All).ok();
    let data = fs::read(image).map_err(|e| e.to_string())?;
    if !no_trigger {
        port.write_all(b"ota\r\n").map_err(|e| e.to_string())?;
    }
    wait_byte(&mut port, 0x43, Duration::from_secs(20))?;
    let mut header = [0u8; 128];
    let name = b"kylin-fw.ota";
    header[..name.len()].copy_from_slice(name);
    let size = data.len().to_string();
    header[name.len() + 1..name.len() + 1 + size.len()].copy_from_slice(size.as_bytes());
    send_packet(&mut port, 0, &header)?;
    let _ = wait_byte(&mut port, 0x43, Duration::from_secs(3));
    let mut seq = 1u8;
    for chunk in data.chunks(1024) {
        let mut block = [0u8; 1024];
        block[..chunk.len()].copy_from_slice(chunk);
        if chunk.len() < block.len() {
            for b in &mut block[chunk.len()..] {
                *b = 0x1A;
            }
        }
        send_packet(&mut port, seq, &block)?;
        seq = seq.wrapping_add(1);
        if seq == 0 {
            seq = 1;
        }
    }
    port.write_all(&[0x04]).map_err(|e| e.to_string())?;
    read_ack(&mut port, Duration::from_secs(5))?;
    wait_byte(&mut port, 0x43, Duration::from_secs(3)).ok();
    send_packet(&mut port, 0, &[0u8; 128])?;
    println!("sent {} bytes to {}", data.len(), port_name);
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: kylin-ota pack <input.bin> -o <output.ota> [--version 0x1234]");
        eprintln!("       kylin-ota verify <image.ota>");
        eprintln!("       kylin-ota send <port> <image.ota> [--no-trigger]");
        std::process::exit(2);
    }
    match args[1].as_str() {
        "pack" => {
            let input = Path::new(&args[2]);
            let mut output = input.with_extension("ota");
            let mut version = 1u32;
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "-o" | "--out" if i + 1 < args.len() => {
                        output = Path::new(&args[i + 1]).to_path_buf();
                        i += 2;
                    }
                    "--version" if i + 1 < args.len() => {
                        let s = args[i + 1].trim_start_matches("0x");
                        version = u32::from_str_radix(s, 16).unwrap_or(1);
                        i += 2;
                    }
                    _ => break,
                }
            }
            if let Err(e) = pack(input, &output, version) {
                eprintln!("pack failed: {e}");
                std::process::exit(1);
            }
        }
        "verify" => {
            if let Err(e) = verify(Path::new(&args[2])) {
                eprintln!("verify failed: {e}");
                std::process::exit(1);
            }
        }
        "send" => {
            if args.len() < 4 {
                eprintln!("usage: kylin-ota send <port> <image.ota> [--no-trigger]");
                std::process::exit(2);
            }
            let no_trigger = args.iter().any(|a| a == "--no-trigger");
            if let Err(e) = send(&args[2], Path::new(&args[3]), no_trigger) {
                eprintln!("send failed: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("unknown command");
            std::process::exit(2);
        }
    }
}
