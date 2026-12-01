//! Bounded multipart and ZIP inspection shared by theme/plugin uploads.
//! Nothing is ever extracted to disk: the central directory is validated (entry count, sizes,
//! path safety, no symlinks/encryption) and individual small entries can be read into memory.
use super::*;

pub(crate) const PACKAGE_MAX_BYTES: usize = 10 * 1024 * 1024;
pub(crate) const PACKAGE_MAX_ENTRIES: usize = 2000;
const UNCOMPRESSED_TOTAL_MAX: u64 = 64 * 1024 * 1024;
const ENTRY_READ_MAX: usize = 256 * 1024;

pub(crate) struct UploadedFile {
    pub filename: String,
    pub data: Vec<u8>,
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Extracts the `field` part of a `multipart/form-data` body.
pub(crate) fn multipart_file(
    headers: &HeaderMap,
    body: &[u8],
    field: &str,
) -> Result<UploadedFile, &'static str> {
    let ct = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        return Err("请使用 multipart/form-data 上传文件");
    }
    let boundary = ct
        .split(';')
        .filter_map(|p| p.trim().strip_prefix("boundary="))
        .next()
        .map(|b| b.trim_matches('"'))
        .filter(|b| !b.is_empty() && b.len() <= 200)
        .ok_or("缺少 multipart boundary")?;
    let delim = format!("--{boundary}").into_bytes();
    let mut pos = find(body, &delim, 0).ok_or("请选择文件")?;
    loop {
        let start = pos + delim.len();
        if body.get(start..start + 2) == Some(b"--") {
            break;
        }
        let head_end = find(body, b"\r\n\r\n", start).ok_or("请求格式不正确")?;
        let head = String::from_utf8_lossy(&body[start..head_end]).to_string();
        let next = find(body, &delim, head_end + 4).ok_or("请求格式不正确")?;
        let data_end = next
            .checked_sub(2)
            .filter(|&e| e >= head_end + 4)
            .ok_or("请求格式不正确")?;
        let disp = head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("content-disposition:"))
            .unwrap_or("");
        let param = |key: &str| {
            disp.split(';')
                .filter_map(|p| p.trim().strip_prefix(key))
                .next()
                .map(|v| v.trim_matches('"').to_owned())
        };
        if param("name=").as_deref() == Some(field) {
            let filename = param("filename=").ok_or("请选择文件")?;
            return Ok(UploadedFile {
                filename,
                data: body[head_end + 4..data_end].to_vec(),
            });
        }
        pos = next;
    }
    Err("请选择文件")
}

pub(crate) struct ZipEntry {
    pub name: String,
    method: u16,
    compressed: u64,
    uncompressed: u64,
    local_offset: u64,
}

fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn safe_path(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.contains(':')
        && name.split('/').all(|seg| seg != ".." && seg != ".")
}

/// Parses and validates the central directory; returns entries (directories included).
pub(crate) fn zip_entries(data: &[u8]) -> Result<Vec<ZipEntry>, &'static str> {
    const BAD: &str = "无效的 ZIP 包";
    if data.len() < 22 || data.len() > PACKAGE_MAX_BYTES || u32_at(data, 0) != Some(0x0403_4b50) {
        return Err(BAD);
    }
    let search_from = data.len().saturating_sub(22 + 65_535);
    let eocd = (search_from..=data.len() - 22)
        .rev()
        .find(|&i| u32_at(data, i) == Some(0x0605_4b50))
        .ok_or(BAD)?;
    let count = u16_at(data, eocd + 10).ok_or(BAD)? as usize;
    let cd_offset = u32_at(data, eocd + 16).ok_or(BAD)? as usize;
    if count == 0 || count > PACKAGE_MAX_ENTRIES || count == 0xffff || cd_offset >= eocd {
        return Err("ZIP 条目数量超出限制");
    }
    let mut out = Vec::with_capacity(count);
    let mut p = cd_offset;
    let mut total = 0u64;
    for _ in 0..count {
        if u32_at(data, p) != Some(0x0201_4b50) {
            return Err(BAD);
        }
        let flags = u16_at(data, p + 8).ok_or(BAD)?;
        let method = u16_at(data, p + 10).ok_or(BAD)?;
        let compressed = u32_at(data, p + 20).ok_or(BAD)? as u64;
        let uncompressed = u32_at(data, p + 24).ok_or(BAD)? as u64;
        let name_len = u16_at(data, p + 28).ok_or(BAD)? as usize;
        let extra_len = u16_at(data, p + 30).ok_or(BAD)? as usize;
        let comment_len = u16_at(data, p + 32).ok_or(BAD)? as usize;
        let ext_attr = u32_at(data, p + 38).ok_or(BAD)?;
        let local_offset = u32_at(data, p + 42).ok_or(BAD)? as u64;
        let name = std::str::from_utf8(data.get(p + 46..p + 46 + name_len).ok_or(BAD)?)
            .map_err(|_| BAD)?
            .to_owned();
        if flags & 1 != 0 {
            return Err("不支持加密的 ZIP 包");
        }
        if !matches!(method, 0 | 8) || compressed == 0xffff_ffff || uncompressed == 0xffff_ffff {
            return Err(BAD);
        }
        if (ext_attr >> 16) & 0o170000 == 0o120000 {
            return Err("ZIP 包不能包含符号链接");
        }
        if !safe_path(&name) {
            return Err("ZIP 包含不安全的路径");
        }
        total += uncompressed;
        if total > UNCOMPRESSED_TOTAL_MAX || local_offset as usize >= cd_offset {
            return Err("ZIP 解压后大小超出限制");
        }
        out.push(ZipEntry {
            name,
            method,
            compressed,
            uncompressed,
            local_offset,
        });
        p += 46 + name_len + extra_len + comment_len;
    }
    Ok(out)
}

/// Reads one (small) entry into memory.
pub(crate) fn zip_read(data: &[u8], entry: &ZipEntry) -> Result<Vec<u8>, &'static str> {
    const BAD: &str = "无效的 ZIP 包";
    if entry.uncompressed as usize > ENTRY_READ_MAX {
        return Err("ZIP 条目过大");
    }
    let lo = entry.local_offset as usize;
    if u32_at(data, lo) != Some(0x0403_4b50) {
        return Err(BAD);
    }
    let start = lo
        + 30
        + u16_at(data, lo + 26).ok_or(BAD)? as usize
        + u16_at(data, lo + 28).ok_or(BAD)? as usize;
    let raw = data
        .get(start..start + entry.compressed as usize)
        .ok_or(BAD)?;
    let bytes = match entry.method {
        0 => raw.to_vec(),
        _ => miniz_oxide::inflate::decompress_to_vec_with_limit(raw, ENTRY_READ_MAX)
            .map_err(|_| BAD)?,
    };
    if bytes.len() as u64 != entry.uncompressed {
        return Err(BAD);
    }
    Ok(bytes)
}

/// Reads `file` located in the same directory as the entry named `anchor` (by basename).
pub(crate) fn zip_sibling<'a>(
    entries: &'a [ZipEntry],
    anchor_dir: &str,
    file: &str,
) -> Option<&'a ZipEntry> {
    entries
        .iter()
        .find(|e| e.name == format!("{anchor_dir}{file}"))
}

pub(crate) fn sha256_bytes(data: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).to_vec()
}

#[cfg(test)]
pub(crate) mod zip_fixture {
    /// Builds a STORED zip with the given (name, bytes) entries.
    pub(crate) fn build(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for (name, body) in files {
            let off = out.len() as u32;
            let crc = crc32(body);
            let mut h = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            h.extend(crc.to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend(0u16.to_le_bytes());
            out.extend(h);
            out.extend(name.as_bytes());
            out.extend(*body);
            let mut c = vec![0x50, 0x4b, 0x01, 0x02, 20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            c.extend(crc.to_le_bytes());
            c.extend((body.len() as u32).to_le_bytes());
            c.extend((body.len() as u32).to_le_bytes());
            c.extend((name.len() as u16).to_le_bytes());
            c.extend([0u8; 8]);
            c.extend((0o100644u32 << 16).to_le_bytes());
            c.extend(off.to_le_bytes());
            c.extend(name.as_bytes());
            cd.extend(c);
        }
        let cd_off = out.len() as u32;
        let n = files.len() as u16;
        out.extend(&cd);
        out.extend([0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
        out.extend(n.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(cd_off.to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out
    }
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    /// Wraps a file into a multipart body; returns (content-type, body).
    pub(crate) fn multipart(field: &str, filename: &str, data: &[u8]) -> (String, Vec<u8>) {
        let b = "XbBoundary7";
        let mut body = format!("--{b}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/zip\r\n\r\n").into_bytes();
        body.extend(data);
        body.extend(format!("\r\n--{b}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={b}"), body)
    }
}
