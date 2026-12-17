//! Embeds assets/qdisplay.ico into both executables.
//!
//! Full MinGW-w64 (with a C preprocessor and windres) is not required: this
//! script packs the icon into a PE `.rsrc` section and writes a tiny COFF
//! object by hand, then asks the linker to include it. That works with the
//! GNU Rust target and keeps the PC build dependencies at ~16 MB.

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;
const LANG_EN_US: u16 = 0x0409;

fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn le32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

struct IconImage {
    width: u8,
    height: u8,
    colors: u8,
    planes: u16,
    bits: u16,
    data: Vec<u8>,
}

fn parse_ico(ico: &[u8]) -> Option<Vec<IconImage>> {
    if ico.len() < 6 || le16(ico, 0) != 0 || le16(ico, 2) != 1 {
        return None;
    }
    let count = le16(ico, 4) as usize;
    if count == 0 || ico.len() < 6 + count * 16 {
        return None;
    }
    let mut images = Vec::with_capacity(count);
    for index in 0..count {
        let entry = 6 + index * 16;
        let size = le32(ico, entry + 8) as usize;
        let offset = le32(ico, entry + 12) as usize;
        if offset.checked_add(size)? > ico.len() || size == 0 {
            return None;
        }
        images.push(IconImage {
            width: ico[entry],
            height: ico[entry + 1],
            colors: ico[entry + 2],
            planes: le16(ico, entry + 4),
            bits: le16(ico, entry + 6),
            data: ico[offset..offset + size].to_vec(),
        });
    }
    Some(images)
}

/// One (type, name) resource with raw payload.
struct Resource {
    res_type: u32,
    name: u32,
    data: Vec<u8>,
}

fn put_u16(out: &mut [u8], offset: usize, value: u16) {
    out[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn reserve_dir(out: &mut Vec<u8>, entries: usize) -> usize {
    let offset = out.len();
    out.resize(offset + 16 + entries * 8, 0);
    put_u16(out, offset + 12, 0); // named entries
    put_u16(out, offset + 14, entries as u16); // id entries
    offset
}

fn reserve_data_entry(out: &mut Vec<u8>) -> usize {
    let offset = out.len();
    out.resize(offset + 16, 0);
    offset
}

fn set_dir_entry(out: &mut [u8], dir_offset: usize, index: usize, id: u32, target: usize, is_dir: bool) {
    let entry = dir_offset + 16 + index * 8;
    put_u32(out, entry, id);
    let value = if is_dir {
        0x8000_0000 | target as u32
    } else {
        target as u32
    };
    put_u32(out, entry + 4, value);
}

fn align4(out: &mut Vec<u8>) {
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// Build the contents of a `.rsrc` section (resource directory tree).
/// Returns the section bytes and the offsets of every IMAGE_RESOURCE_DATA_ENTRY
/// OffsetToData field, which the linker must relocate to a final RVA.
fn build_rsrc(resources: &[Resource]) -> (Vec<u8>, Vec<usize>) {
    let mut out = Vec::new();
    let mut rva_fields = Vec::new();
    // Group by resource type, sorted by type id and then by name id.
    let mut types: Vec<u32> = resources.iter().map(|r| r.res_type).collect();
    types.sort_unstable();
    types.dedup();

    let root = reserve_dir(&mut out, types.len());
    for (type_index, type_id) in types.iter().enumerate() {
        let group: Vec<&Resource> = resources
            .iter()
            .filter(|r| r.res_type == *type_id)
            .collect();
        let type_dir = reserve_dir(&mut out, group.len());
        set_dir_entry(&mut out, root, type_index, *type_id, type_dir, true);
        for (name_index, res) in group.iter().enumerate() {
            let lang_dir = reserve_dir(&mut out, 1);
            set_dir_entry(&mut out, type_dir, name_index, res.name, lang_dir, true);
            let data_entry = reserve_data_entry(&mut out);
            set_dir_entry(&mut out, lang_dir, 0, LANG_EN_US as u32, data_entry, false);
            align4(&mut out);
            let data_offset = out.len();
            out.extend_from_slice(&res.data);
            align4(&mut out);
            // IMAGE_RESOURCE_DATA_ENTRY.OffsetToData is an RVA, not an offset
            // inside .rsrc. Store the section-relative offset as the addend and
            // emit an ADDR32NB relocation so the linker turns it into an RVA.
            put_u32(&mut out, data_entry, data_offset as u32);
            rva_fields.push(data_entry);
            put_u32(&mut out, data_entry + 4, res.data.len() as u32); // Size
            put_u32(&mut out, data_entry + 8, 0); // CodePage
            put_u32(&mut out, data_entry + 12, 0); // Reserved
        }
    }
    (out, rva_fields)
}

fn build_resources(ico: &[u8]) -> Option<Vec<Resource>> {
    let images = parse_ico(ico)?;
    let mut resources = Vec::new();
    let mut ids = Vec::with_capacity(images.len());
    for (index, image) in images.iter().enumerate() {
        let id = (index + 1) as u32;
        ids.push(id);
        resources.push(Resource {
            res_type: RT_ICON,
            name: id,
            data: image.data.clone(),
        });
    }

    // RT_GROUP_ICON directory referencing the images above.
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // reserved
    group.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (image, id) in images.iter().zip(ids.iter()) {
        group.push(image.width);
        group.push(image.height);
        group.push(image.colors);
        group.push(0); // reserved
        let planes = if image.planes == 0 { 1 } else { image.planes };
        // Some .ico writers leave bitCount as 0 for DIB entries; Windows needs
        // the real value in RT_GROUP_ICON or LoadImage falls back to the
        // generic executable icon. Read it from BITMAPINFOHEADER if missing.
        let bits = if image.bits != 0 {
            image.bits
        } else if image.data.len() >= 16 && le32(&image.data, 0) >= 40 {
            let dib_bits = le16(&image.data, 14);
            if dib_bits == 0 { 32 } else { dib_bits }
        } else {
            32
        };
        group.extend_from_slice(&planes.to_le_bytes());
        group.extend_from_slice(&bits.to_le_bytes());
        group.extend_from_slice(&(image.data.len() as u32).to_le_bytes());
        group.extend_from_slice(&(*id as u16).to_le_bytes());
    }
    resources.push(Resource {
        res_type: RT_GROUP_ICON,
        name: 1,
        data: group,
    });
    Some(resources)
}

/// Wrap a `.rsrc` section in a minimal AMD64 COFF object file.
fn build_coff(rsrc: &[u8], rva_fields: &[usize]) -> Vec<u8> {
    const COFF_HEADER_SIZE: usize = 20;
    const SECTION_HEADER_SIZE: usize = 40;
    const RELOCATION_SIZE: usize = 10;
    const IMAGE_REL_AMD64_ADDR32NB: u16 = 0x0003;

    let raw_offset = COFF_HEADER_SIZE + SECTION_HEADER_SIZE;
    let reloc_offset = raw_offset + rsrc.len();
    let symbol_offset = reloc_offset + rva_fields.len() * RELOCATION_SIZE;
    let mut out = Vec::with_capacity(symbol_offset + 36 + 4);

    // COFF file header.
    out.extend_from_slice(&0x8664u16.to_le_bytes()); // Machine = AMD64
    out.extend_from_slice(&1u16.to_le_bytes()); // NumberOfSections
    out.extend_from_slice(&0u32.to_le_bytes()); // TimeDateStamp
    out.extend_from_slice(&(symbol_offset as u32).to_le_bytes()); // PointerToSymbolTable
    out.extend_from_slice(&2u32.to_le_bytes()); // NumberOfSymbols (section + aux)
    out.extend_from_slice(&0u16.to_le_bytes()); // SizeOfOptionalHeader
    out.extend_from_slice(&0u16.to_le_bytes()); // Characteristics
    debug_assert_eq!(out.len(), COFF_HEADER_SIZE);

    // Section header for .rsrc.
    out.extend_from_slice(b".rsrc\0\0\0");
    out.extend_from_slice(&0u32.to_le_bytes()); // VirtualSize
    out.extend_from_slice(&0u32.to_le_bytes()); // VirtualAddress
    out.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // SizeOfRawData
    out.extend_from_slice(&(raw_offset as u32).to_le_bytes()); // PointerToRawData
    out.extend_from_slice(&(reloc_offset as u32).to_le_bytes()); // PointerToRelocations
    out.extend_from_slice(&0u32.to_le_bytes()); // PointerToLinenumbers
    out.extend_from_slice(&(rva_fields.len() as u16).to_le_bytes()); // NumberOfRelocations
    out.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    out.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // INITIALIZED_DATA | MEM_READ
    debug_assert_eq!(out.len(), raw_offset);

    out.extend_from_slice(rsrc);
    debug_assert_eq!(out.len(), reloc_offset);

    // Relocations for every IMAGE_RESOURCE_DATA_ENTRY.OffsetToData field,
    // against the .rsrc section symbol (index 0).
    for &field in rva_fields {
        out.extend_from_slice(&(field as u32).to_le_bytes()); // VirtualAddress
        out.extend_from_slice(&0u32.to_le_bytes()); // SymbolTableIndex (section symbol)
        out.extend_from_slice(&IMAGE_REL_AMD64_ADDR32NB.to_le_bytes());
    }
    debug_assert_eq!(out.len(), symbol_offset);

    // Symbol 1: section symbol for section 1 (.rsrc).
    out.extend_from_slice(b".rsrc\0\0\0"); // Name
    out.extend_from_slice(&0u32.to_le_bytes()); // Value
    out.extend_from_slice(&1i16.to_le_bytes()); // SectionNumber
    out.extend_from_slice(&0u16.to_le_bytes()); // Type
    out.push(3); // StorageClass = IMAGE_SYM_CLASS_STATIC
    out.push(1); // NumberOfAuxSymbols
    // Auxiliary section definition (18 bytes).
    out.extend_from_slice(&(rsrc.len() as u32).to_le_bytes()); // Length
    out.extend_from_slice(&0u16.to_le_bytes()); // NumberOfRelocations
    out.extend_from_slice(&0u16.to_le_bytes()); // NumberOfLinenumbers
    out.extend_from_slice(&0u32.to_le_bytes()); // CheckSum
    out.extend_from_slice(&0i16.to_le_bytes()); // Number
    out.push(0); // Selection
    out.extend_from_slice(&[0u8; 3]); // padding

    // Empty string table.
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn main() {
    if env::var_os("CARGO_CFG_TARGET_OS").as_deref() != Some(std::ffi::OsStr::new("windows")) {
        return;
    }

    println!("cargo:rerun-if-changed=assets/qdisplay.ico");
    println!("cargo:rerun-if-changed=build.rs");

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into()));
    let icon_path = manifest.join("assets").join("qdisplay.ico");
    let Ok(ico) = fs::read(&icon_path) else {
        println!("cargo:warning=assets/qdisplay.ico is missing; building without an icon");
        return;
    };
    let Some(resources) = build_resources(&ico) else {
        println!("cargo:warning=assets/qdisplay.ico could not be parsed; building without an icon");
        return;
    };
    let (rsrc, rva_fields) = build_rsrc(&resources);
    let object = build_coff(&rsrc, &rva_fields);

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap_or_else(|_| ".".into()));
    let obj_path = out_dir.join("qdisplay-resource.o");
    if let Err(error) = fs::write(&obj_path, &object) {
        println!("cargo:warning=could not write qdisplay-resource.o: {error}");
        return;
    }
    println!("cargo:rustc-link-arg={}", obj_path.display());
}
