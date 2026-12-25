//! Build-time Windows icon resource embedding without any external resource
//! compiler (no rc.exe / windres needed on either the GNU or MSVC toolchain).
//!
//! `assets/yak-icon.ico` is converted into a standard COFF `.rsrc` object in
//! `OUT_DIR` and passed to the linker as a normal link input. Both GNU ld /
//! rust-lld and MSVC link.exe accept this COFF object; non-Windows targets skip
//! the step entirely.

use std::path::PathBuf;

const ICON_PATH: &str = "assets/yak-icon.ico";

fn push_u16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

struct IcoEntry {
    width: u8,
    height: u8,
    colors: u8,
    reserved: u8,
    planes: u16,
    bit_count: u16,
    data: Vec<u8>,
}

fn parse_ico(bytes: &[u8]) -> Result<Vec<IcoEntry>, String> {
    if bytes.len() < 6 {
        return Err("ico too short".into());
    }
    let reserved = u16::from_le_bytes([bytes[0], bytes[1]]);
    let kind = u16::from_le_bytes([bytes[2], bytes[3]]);
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    if reserved != 0 || kind != 1 || count == 0 {
        return Err("invalid ico header".into());
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let at = 6 + i * 16;
        if at + 16 > bytes.len() {
            return Err("truncated ico directory".into());
        }
        let e = &bytes[at..at + 16];
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let offset = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        if size == 0 || offset.checked_add(size).is_none_or(|end| end > bytes.len()) {
            return Err("invalid ico entry bounds".into());
        }
        let planes = u16::from_le_bytes([e[4], e[5]]);
        let bit_count = u16::from_le_bytes([e[6], e[7]]);
        entries.push(IcoEntry {
            width: e[0],
            height: e[1],
            colors: e[2],
            reserved: e[3],
            planes: if planes == 0 { 1 } else { planes },
            bit_count: if bit_count == 0 { 32 } else { bit_count },
            data: bytes[offset..offset + size].to_vec(),
        });
    }
    Ok(entries)
}

fn align4(data: &mut Vec<u8>) {
    while !data.len().is_multiple_of(4) {
        data.push(0);
    }
}

fn push_dir(out: &mut Vec<u8>, entries: &[(u32, u32)]) {
    // Characteristics, TimeDateStamp, Major/Minor, named count, id count.
    push_u32(out, 0);
    push_u32(out, 0);
    push_u16(out, 0);
    push_u16(out, 0);
    push_u16(out, 0);
    push_u16(out, entries.len() as u16);
    for (id, target) in entries {
        push_u32(out, *id);
        push_u32(out, *target);
    }
}

fn build_resource_section(entries: &[IcoEntry]) -> (Vec<u8>, Vec<u32>) {
    let n = entries.len();
    let root_off = 0usize;
    let root_size = 16 + 2 * 8;
    let icon_type_off = root_size;
    let icon_type_size = 16 + n * 8;
    let group_type_off = icon_type_off + icon_type_size;
    let group_type_size = 16 + 8;
    let lang_start = group_type_off + group_type_size;
    let lang_size = 24usize;
    let lang_offs: Vec<usize> = (0..n + 1).map(|i| lang_start + i * lang_size).collect();
    let data_entry_start = lang_start + (n + 1) * lang_size;
    let data_entry_offs: Vec<usize> = (0..n + 1).map(|i| data_entry_start + i * 16).collect();

    let mut cursor = data_entry_start + (n + 1) * 16;
    cursor = (cursor + 3) & !3;
    let mut blob_offs = Vec::with_capacity(n + 1);
    let mut blobs: Vec<Vec<u8>> = Vec::with_capacity(n + 1);
    for entry in entries {
        blob_offs.push(cursor);
        blobs.push(entry.data.clone());
        cursor += entry.data.len();
        cursor = (cursor + 3) & !3;
    }
    let mut group = Vec::new();
    push_u16(&mut group, 0);
    push_u16(&mut group, 1);
    push_u16(&mut group, n as u16);
    for (i, entry) in entries.iter().enumerate() {
        group.push(entry.width);
        group.push(entry.height);
        group.push(entry.colors);
        group.push(entry.reserved);
        push_u16(&mut group, entry.planes);
        push_u16(&mut group, entry.bit_count);
        push_u32(&mut group, entry.data.len() as u32);
        push_u16(&mut group, (i + 1) as u16);
    }
    let group_blob_off = cursor;
    blobs.push(group);

    let mut sec = Vec::new();
    debug_assert_eq!(sec.len(), root_off);
    push_dir(
        &mut sec,
        &[
            (3, (icon_type_off | 0x8000_0000) as u32),
            (14, (group_type_off | 0x8000_0000) as u32),
        ],
    );
    debug_assert_eq!(sec.len(), icon_type_off);
    let icon_children: Vec<(u32, u32)> = (0..n)
        .map(|i| ((i + 1) as u32, (lang_offs[i] | 0x8000_0000) as u32))
        .collect();
    push_dir(&mut sec, &icon_children);
    debug_assert_eq!(sec.len(), group_type_off);
    push_dir(&mut sec, &[(1, (lang_offs[n] | 0x8000_0000) as u32)]);
    for (i, &lang_off) in lang_offs.iter().enumerate() {
        debug_assert_eq!(sec.len(), lang_off);
        push_dir(&mut sec, &[(0x0409, data_entry_offs[i] as u32)]);
    }
    let mut reloc_fields = Vec::with_capacity(n + 1);
    for i in 0..n {
        debug_assert_eq!(sec.len(), data_entry_offs[i]);
        reloc_fields.push(sec.len() as u32);
        push_u32(&mut sec, blob_offs[i] as u32);
        push_u32(&mut sec, blobs[i].len() as u32);
        push_u32(&mut sec, 0);
        push_u32(&mut sec, 0);
    }
    debug_assert_eq!(sec.len(), data_entry_offs[n]);
    reloc_fields.push(sec.len() as u32);
    push_u32(&mut sec, group_blob_off as u32);
    push_u32(&mut sec, blobs[n].len() as u32);
    push_u32(&mut sec, 0);
    push_u32(&mut sec, 0);
    while sec.len() < blob_offs[0] {
        sec.push(0);
    }
    for (i, blob) in blobs.iter().enumerate() {
        let expect = if i < n { blob_offs[i] } else { group_blob_off };
        while sec.len() < expect {
            sec.push(0);
        }
        sec.extend_from_slice(blob);
        align4(&mut sec);
    }
    (sec, reloc_fields)
}

fn build_coff(section: &[u8], reloc_fields: &[u32]) -> Vec<u8> {
    const MACHINE_AMD64: u16 = 0x8664;
    const REL_AMD64_ADDR32NB: u16 = 0x0003;
    const SECTION_CHARACTERISTICS: u32 = 0x4000_0040;
    let nrel = reloc_fields.len();
    let nsyms = 2u32;
    let raw_off = 20 + 40;
    let reloc_off = (raw_off + section.len() + 3) & !3;
    let sym_off = (reloc_off + nrel * 10 + 3) & !3;
    let mut out = Vec::new();
    // IMAGE_FILE_HEADER
    push_u16(&mut out, MACHINE_AMD64);
    push_u16(&mut out, 1);
    push_u32(&mut out, 0);
    push_u32(&mut out, sym_off as u32);
    push_u32(&mut out, nsyms);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    // IMAGE_SECTION_HEADER ".rsrc"
    out.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut out, 0);
    push_u32(&mut out, 0);
    push_u32(&mut out, section.len() as u32);
    push_u32(&mut out, raw_off as u32);
    push_u32(&mut out, reloc_off as u32);
    push_u32(&mut out, 0);
    push_u16(&mut out, nrel as u16);
    push_u16(&mut out, 0);
    push_u32(&mut out, SECTION_CHARACTERISTICS);
    debug_assert_eq!(out.len(), raw_off);
    out.extend_from_slice(section);
    while out.len() < reloc_off {
        out.push(0);
    }
    for field in reloc_fields {
        push_u32(&mut out, *field);
        push_u32(&mut out, 0);
        push_u16(&mut out, REL_AMD64_ADDR32NB);
    }
    while out.len() < sym_off {
        out.push(0);
    }
    // Section symbol for .rsrc + one auxiliary section definition.
    out.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut out, 0);
    push_u16(&mut out, 1);
    push_u16(&mut out, 0);
    out.push(3);
    out.push(1);
    push_u32(&mut out, section.len() as u32);
    push_u16(&mut out, nrel as u16);
    push_u16(&mut out, 0);
    push_u32(&mut out, 0);
    push_u16(&mut out, 0);
    out.push(0);
    out.push(0);
    out.extend_from_slice(&[0u8; 2]);
    debug_assert_eq!(out.len(), sym_off + 36);
    // Empty COFF string table (just its 4-byte length).
    push_u32(&mut out, 0);
    out
}

fn main() {
    println!("cargo:rerun-if-changed={ICON_PATH}");
    println!("cargo:rerun-if-changed=build.rs");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    if target_arch != "x86_64" {
        println!(
            "cargo:warning=icon embedding currently supports x86_64 Windows targets only; skipped for {target_arch}"
        );
        return;
    }
    let icon = std::fs::read(ICON_PATH).expect("read assets/yak-icon.ico");
    let entries = parse_ico(&icon).expect("parse assets/yak-icon.ico");
    let (section, reloc_fields) = build_resource_section(&entries);
    let coff = build_coff(&section, &reloc_fields);
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let obj = out_dir.join("yak-icon-res.obj");
    std::fs::write(&obj, &coff).expect("write icon resource object");
    println!("cargo:rustc-link-arg={}", obj.display());
}
