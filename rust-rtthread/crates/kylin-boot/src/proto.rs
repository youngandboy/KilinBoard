//! Pure Ymodem and OTA image validation logic.
//!
//! This module has no hardware dependencies so the same parsing code can be
//! tested on the host and reused by the bootloader.

pub const OTA_HEADER_SIZE: usize = 32;
pub const OTA_HEADER_MAGIC: &[u8; 8] = b"KYOTA1\0\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OtaImage {
    pub version: u32,
    pub image_size: u32,
    pub image_crc: u32,
}

pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

pub fn ym_crc16(data: &[u8]) -> u16 {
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

pub fn ym_parse_size(packet: &[u8]) -> u32 {
    let mut name_len = 0usize;
    while name_len < packet.len() && packet[name_len] != 0 {
        name_len += 1;
    }
    if name_len + 1 >= packet.len() {
        return 0;
    }
    let mut value = 0u32;
    for &b in &packet[name_len + 1..] {
        if b.is_ascii_digit() {
            value = value.saturating_mul(10).saturating_add((b - b'0') as u32);
        } else {
            break;
        }
    }
    value
}

fn read_le_u32(bytes: &[u8]) -> u32 {
    (bytes[0] as u32)
        | ((bytes[1] as u32) << 8)
        | ((bytes[2] as u32) << 16)
        | ((bytes[3] as u32) << 24)
}

pub fn validate_image(file: &[u8], max_image_size: u32) -> Option<OtaImage> {
    if file.len() < OTA_HEADER_SIZE || &file[..8] != OTA_HEADER_MAGIC {
        return None;
    }
    let version = read_le_u32(&file[8..12]);
    let image_size = read_le_u32(&file[12..16]);
    let image_crc = read_le_u32(&file[16..20]);
    let header_crc = read_le_u32(&file[20..24]);
    if crc32(&file[..20]) != header_crc {
        return None;
    }
    if image_size == 0 || image_size > max_image_size {
        return None;
    }
    let end = OTA_HEADER_SIZE.checked_add(image_size as usize)?;
    if file.len() < end {
        return None;
    }
    if crc32(&file[OTA_HEADER_SIZE..end]) != image_crc {
        return None;
    }
    Some(OtaImage {
        version,
        image_size,
        image_crc,
    })
}
