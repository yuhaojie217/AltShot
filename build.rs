// Pure-Rust Windows resource compiler for AltShot:
// embeds assets/altshot.ico (RT_ICON + RT_GROUP_ICON) and VS_VERSIONINFO
// (RT_VERSION) directly into a COFF .rsrc object file with zero external tools
// (works on windows-gnu without windres as well as windows-msvc).

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const RT_VERSION: u32 = 16;
const LANG_EN_US: u32 = 0x0409;

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_le_bytes());
}

fn align4(buf: &mut Vec<u8>) {
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

fn push_utf16_nul(buf: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        push_u16(buf, u);
    }
    push_u16(buf, 0);
}

// Parse a Windows .ico file into (individual icon blobs, RT_GROUP_ICON blob).
fn parse_ico(bytes: &[u8]) -> (Vec<(u32, Vec<u8>)>, Vec<u8>) {
    assert!(bytes.len() >= 6, "altshot.ico too small");
    let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
    assert!(count > 0, "altshot.ico has no icon entries");
    assert!(bytes.len() >= 6 + count * 16, "altshot.ico directory truncated");

    let mut icons = Vec::with_capacity(count);
    let mut grp = Vec::with_capacity(6 + count * 14);
    grp.extend_from_slice(&bytes[0..6]); // ICONDIR header (0, 1, count)

    for i in 0..count {
        let off = 6 + i * 16;
        let entry = &bytes[off..off + 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let img_off = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        assert!(
            img_off + size <= bytes.len(),
            "altshot.ico entry {i} out of bounds"
        );
        let id = (i + 1) as u16;
        icons.push((id as u32, bytes[img_off..img_off + size].to_vec()));

        // GRPICONDIRENTRY: first 12 bytes identical to ICONDIRENTRY + 2-byte nID.
        grp.extend_from_slice(&entry[0..12]);
        push_u16(&mut grp, id);
    }

    (icons, grp)
}

fn build_version_block(key: &str, value_type: u16, value_len_units: u16, write_body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut out = Vec::new();
    push_u16(&mut out, 0); // wLength placeholder
    push_u16(&mut out, value_len_units);
    push_u16(&mut out, value_type);
    push_utf16_nul(&mut out, key);
    align4(&mut out);
    write_body(&mut out);
    let len = out.len() as u16;
    out[0..2].copy_from_slice(&len.to_le_bytes());
    out
}

fn build_string_entry(key: &str, value: &str) -> Vec<u8> {
    let val_units = value.encode_utf16().count() as u16 + 1;
    build_version_block(key, 1, val_units, |b| {
        push_utf16_nul(b, value);
    })
}

fn parse_version_quad(ver: &str) -> (u16, u16, u16, u16) {
    let mut parts = ver
        .split('.')
        .map(|s| s.split('-').next().unwrap_or("0").parse::<u16>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn build_version_info(version: &str) -> Vec<u8> {
    let (major, minor, patch, build) = parse_version_quad(version);
    let ver_ms = ((major as u32) << 16) | (minor as u32);
    let ver_ls = ((patch as u32) << 16) | (build as u32);
    let ver_quad_str = format!("{major}.{minor}.{patch}.{build}");

    let string_entries = [
        ("CompanyName", "AltShot"),
        ("FileDescription", "AltShot Screen Capture & Pin"),
        ("FileVersion", version),
        ("InternalName", "altshot"),
        ("OriginalFilename", "altshot.exe"),
        ("ProductName", "AltShot"),
        ("ProductVersion", version),
    ];

    let string_table = build_version_block("040904b0", 1, 0, |b| {
        for (idx, (k, v)) in string_entries.iter().enumerate() {
            let entry = build_string_entry(k, v);
            b.extend_from_slice(&entry);
            if idx + 1 < string_entries.len() {
                align4(b);
            }
        }
    });

    let string_file_info = build_version_block("StringFileInfo", 1, 0, |b| {
        b.extend_from_slice(&string_table);
    });

    let var_translation = build_version_block("Translation", 0, 4, |b| {
        push_u16(b, LANG_EN_US as u16);
        push_u16(b, 0x04B0); // Unicode codepage 1200
    });

    let var_file_info = build_version_block("VarFileInfo", 1, 0, |b| {
        b.extend_from_slice(&var_translation);
    });

    let _ = ver_quad_str;
    build_version_block("VS_VERSION_INFO", 0, 52, |b| {
        // VS_FIXEDFILEINFO (13 * u32 = 52 bytes)
        push_u32(b, 0xFEEF_04BD); // dwSignature
        push_u32(b, 0x0001_0000); // dwStrucVersion
        push_u32(b, ver_ms);      // dwFileVersionMS
        push_u32(b, ver_ls);      // dwFileVersionLS
        push_u32(b, ver_ms);      // dwProductVersionMS
        push_u32(b, ver_ls);      // dwProductVersionLS
        push_u32(b, 0x0000_003F); // dwFileFlagsMask
        push_u32(b, 0);           // dwFileFlags
        push_u32(b, 0x0004_0004); // dwFileOS (VOS_NT_WINDOWS32)
        push_u32(b, 0x0000_0001); // dwFileType (VFT_APP)
        push_u32(b, 0);           // dwFileSubtype
        push_u32(b, 0);           // dwFileDateMS
        push_u32(b, 0);           // dwFileDateLS
        align4(b);
        b.extend_from_slice(&string_file_info);
        align4(b);
        b.extend_from_slice(&var_file_info);
    })
}

// Build .rsrc section payload and list of DataEntry offsets requiring ADDR32NB relocations.
fn build_rsrc_section(groups: &[(u32, Vec<(u32, Vec<u8>)>)]) -> (Vec<u8>, Vec<u32>) {
    // 3-level resource directory tree: Type -> Name ID -> Language (LANG_EN_US).
    let mut rsrc = Vec::new();
    let num_types = groups.len();
    let total_items: usize = groups.iter().map(|(_, items)| items.len()).sum();

    let dir_hdr = |buf: &mut Vec<u8>, id_entries: u16| {
        push_u32(buf, 0); // Characteristics
        push_u32(buf, 0); // TimeDateStamp
        push_u16(buf, 0); // MajorVersion
        push_u16(buf, 0); // MinorVersion
        push_u16(buf, 0); // NumberOfNamedEntries
        push_u16(buf, id_entries);
    };

    // Pre-calculate directory offsets.
    let type_dir_size = 16 + num_types * 8;
    let mut name_dir_offsets = Vec::with_capacity(num_types);
    let mut cursor = type_dir_size;
    for (_, items) in groups {
        name_dir_offsets.push(cursor);
        cursor += 16 + items.len() * 8;
    }

    let mut lang_dir_offsets = Vec::with_capacity(total_items);
    for (_, items) in groups {
        for _ in items {
            lang_dir_offsets.push(cursor);
            cursor += 16 + 8; // 1 language entry per resource item
        }
    }

    let data_entries_start = cursor;
    cursor += total_items * 16; // IMAGE_RESOURCE_DATA_ENTRY = 16 bytes each

    // Compute payload offsets (4-byte aligned).
    let mut payload_offsets = Vec::with_capacity(total_items);
    for (_, items) in groups {
        for (_, data) in items {
            while cursor % 4 != 0 {
                cursor += 1;
            }
            payload_offsets.push((cursor, data.len()));
            cursor += data.len();
        }
    }

    // Emit Level 1: Type directory
    dir_hdr(&mut rsrc, num_types as u16);
    for (i, (rtype, _)) in groups.iter().enumerate() {
        push_u32(&mut rsrc, *rtype);
        push_u32(&mut rsrc, 0x8000_0000 | (name_dir_offsets[i] as u32));
    }

    // Emit Level 2: Name ID directories
    let mut flat_idx = 0usize;
    for (_, items) in groups {
        dir_hdr(&mut rsrc, items.len() as u16);
        for (id, _) in items {
            push_u32(&mut rsrc, *id);
            push_u32(&mut rsrc, 0x8000_0000 | (lang_dir_offsets[flat_idx] as u32));
            flat_idx += 1;
        }
    }

    // Emit Level 3: Language directories
    for i in 0..total_items {
        dir_hdr(&mut rsrc, 1);
        push_u32(&mut rsrc, LANG_EN_US);
        push_u32(&mut rsrc, (data_entries_start + i * 16) as u32);
    }

    // Emit IMAGE_RESOURCE_DATA_ENTRY table and record relocation sites.
    let mut reloc_offsets = Vec::with_capacity(total_items);
    for (off, size) in &payload_offsets {
        reloc_offsets.push(rsrc.len() as u32);
        push_u32(&mut rsrc, *off as u32); // OffsetToData (relocated via ADDR32NB)
        push_u32(&mut rsrc, *size as u32); // Size
        push_u32(&mut rsrc, 0);            // CodePage
        push_u32(&mut rsrc, 0);            // Reserved
    }

    // Emit resource payloads.
    for (_, items) in groups {
        for (_, data) in items {
            align4(&mut rsrc);
            rsrc.extend_from_slice(data);
        }
    }
    align4(&mut rsrc);

    (rsrc, reloc_offsets)
}

fn build_coff_object(rsrc: &[u8], reloc_offsets: &[u32], arch: &str) -> Vec<u8> {
    let (machine, reloc_type): (u16, u16) = match arch {
        "x86" => (0x014C, 0x0007),     // IMAGE_FILE_MACHINE_I386, IMAGE_REL_I386_DIR32NB
        "aarch64" => (0xAA64, 0x0002), // IMAGE_FILE_MACHINE_ARM64, IMAGE_REL_ARM64_ADDR32NB
        _ => (0x8664, 0x0003),         // IMAGE_FILE_MACHINE_AMD64, IMAGE_REL_AMD64_ADDR32NB
    };

    let raw_data_ptr = 20u32 + 40u32; // COFF header (20) + 1 section header (40)
    let reloc_ptr = raw_data_ptr + rsrc.len() as u32;
    let symtab_ptr = reloc_ptr + (reloc_offsets.len() as u32) * 10;

    let mut obj = Vec::with_capacity(symtab_ptr as usize + 18 + 4);

    // COFF File Header (20 bytes)
    push_u16(&mut obj, machine);
    push_u16(&mut obj, 1);          // NumberOfSections
    push_u32(&mut obj, 0);          // TimeDateStamp
    push_u32(&mut obj, symtab_ptr); // PointerToSymbolTable
    push_u32(&mut obj, 1);          // NumberOfSymbols
    push_u16(&mut obj, 0);          // SizeOfOptionalHeader
    push_u16(&mut obj, 0);          // Characteristics

    // Section Header ".rsrc" (40 bytes)
    obj.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut obj, 0);                         // VirtualSize
    push_u32(&mut obj, 0);                         // VirtualAddress
    push_u32(&mut obj, rsrc.len() as u32);         // SizeOfRawData
    push_u32(&mut obj, raw_data_ptr);              // PointerToRawData
    push_u32(&mut obj, reloc_ptr);                 // PointerToRelocations
    push_u32(&mut obj, 0);                         // PointerToLinenumbers
    push_u16(&mut obj, reloc_offsets.len() as u16); // NumberOfRelocations
    push_u16(&mut obj, 0);                         // NumberOfLinenumbers
    push_u32(&mut obj, 0x4000_0040);               // CNT_INITIALIZED_DATA | MEM_READ

    // Section Raw Data
    obj.extend_from_slice(rsrc);

    // Relocation entries (10 bytes each)
    for &va in reloc_offsets {
        push_u32(&mut obj, va);         // VirtualAddress within .rsrc
        push_u32(&mut obj, 0);          // SymbolTableIndex (0 = ".rsrc")
        push_u16(&mut obj, reloc_type); // Type (ADDR32NB)
    }

    // Symbol Table (1 symbol = 18 bytes): ".rsrc" section symbol
    obj.extend_from_slice(b".rsrc\0\0\0");
    push_u32(&mut obj, 0); // Value
    push_u16(&mut obj, 1); // SectionNumber (1-based)
    push_u16(&mut obj, 0); // Type
    obj.push(3);           // StorageClass = IMAGE_SYM_CLASS_STATIC
    obj.push(0);           // NumberOfAuxSymbols

    // Empty String Table (4-byte size field = 4)
    push_u32(&mut obj, 4);

    obj
}

fn main() {
    println!("cargo:rerun-if-changed=assets/altshot.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.3.0".into());
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| "x86_64".into());

    let ico_bytes = fs::read(manifest_dir.join("assets").join("altshot.ico"))
        .expect("failed to read assets/altshot.ico");
    let (icons, group_icon) = parse_ico(&ico_bytes);
    let version_info = build_version_info(&version);

    // Resource types MUST be sorted by ascending numeric ID (3 < 14 < 16).
    let groups = vec![
        (RT_ICON, icons),
        (RT_GROUP_ICON, vec![(1, group_icon)]),
        (RT_VERSION, vec![(1, version_info)]),
    ];

    let (rsrc, relocs) = build_rsrc_section(&groups);
    let obj = build_coff_object(&rsrc, &relocs, &arch);

    let obj_path = out_dir.join("altshot_res.o");
    fs::write(&obj_path, obj).expect("failed to write COFF resource object");
    println!("cargo:rustc-link-arg-bin=altshot={}", obj_path.display());
}
