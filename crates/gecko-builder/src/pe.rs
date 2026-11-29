//! 读 PE 导入表。便携注入的原理是把 portable64.dll 加进某个模块的导入表，所以把
//! 那张表读回来就是「注入真的落上了」最直接的证据。
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};

fn u16_at(data: &[u8], offset: usize, label: &str) -> Result<u16> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or_else(|| anyhow::anyhow!("truncated PE image: {label}"))?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn u32_at(data: &[u8], offset: usize, label: &str) -> Result<u32> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow::anyhow!("truncated PE image: {label}"))?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

pub fn imported_dlls(path: &Path) -> Result<Vec<String>> {
    let data = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    parse_imports(&data, &path.display().to_string())
}

pub fn parse_imports(data: &[u8], label: &str) -> Result<Vec<String>> {
    if data.len() < 2 || &data[..2] != b"MZ" {
        bail!("Not a PE image: {label}");
    }

    let pe_offset = u32_at(data, 0x3C, label)? as usize;
    if data.get(pe_offset..pe_offset + 4) != Some(b"PE\0\0".as_slice()) {
        bail!("Missing PE signature: {label}");
    }

    let coff = pe_offset + 4;
    let section_count = u16_at(data, coff + 2, label)? as usize;
    let optional_size = u16_at(data, coff + 16, label)? as usize;
    let optional = coff + 20;

    let data_directories = match u16_at(data, optional, label)? {
        0x20B => optional + 112,
        0x10B => optional + 96,
        magic => bail!("Unknown optional header magic 0x{magic:x}: {label}"),
    };

    let import_rva = u32_at(data, data_directories + 8, label)?;
    if import_rva == 0 {
        return Ok(Vec::new());
    }

    let mut sections = Vec::with_capacity(section_count);
    let section_table = optional + optional_size;
    for index in 0..section_count {
        let entry = section_table + index * 40;
        let virtual_size = u32_at(data, entry + 8, label)?;
        let virtual_address = u32_at(data, entry + 12, label)?;
        let raw_size = u32_at(data, entry + 16, label)?;
        let raw_pointer = u32_at(data, entry + 20, label)?;
        sections.push((virtual_address, virtual_size.max(raw_size), raw_pointer));
    }

    let to_offset = |rva: u32| -> Option<usize> {
        for (virtual_address, span, raw_pointer) in &sections {
            if rva >= *virtual_address && rva - *virtual_address < *span {
                let offset = (rva - *virtual_address) as usize + *raw_pointer as usize;
                if offset < data.len() {
                    return Some(offset);
                }
            }
        }
        None
    };

    let read_cstring = |offset: usize| -> String {
        let end = data[offset..]
            .iter()
            .take(512)
            .position(|byte| *byte == 0)
            .map(|position| offset + position)
            .unwrap_or(offset);
        String::from_utf8_lossy(&data[offset..end]).into_owned()
    };

    let mut names = Vec::new();
    let mut cursor = to_offset(import_rva);
    while let Some(position) = cursor {
        if position + 20 > data.len() {
            break;
        }
        if data[position..position + 20].iter().all(|byte| *byte == 0) {
            break;
        }
        let name_rva = u32_at(data, position + 12, label)?;
        if name_rva != 0 {
            if let Some(name_offset) = to_offset(name_rva) {
                names.push(read_cstring(name_offset));
            }
        }
        cursor = Some(position + 20);
    }

    Ok(names)
}
