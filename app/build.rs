//! Embeds the exe icon, the Common-Controls v6 manifest and version info. The resources are
//! written as a compiled `.res` file, which the MSVC linker takes directly: no resource compiler and no extra crate.
use std::{env, fs, iter::once, path::PathBuf};

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icons/icon.ico");
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let ico = fs::read("icons/icon.ico").expect("icons/icon.ico");
    assert!(ico.len() > 6 && ico[2..4] == [1, 0], "icons/icon.ico is not an .ico file");
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut res = Vec::new();
    entry(&mut res, 0, 0, &[]); // every .res starts with an empty entry
    // RT_ICON per image, then the RT_GROUP_ICON directory pointing at them (ICONDIRENTRY with the offset replaced by the id).
    let mut group = [0u16, 1, count].iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    for i in 0..count as usize {
        let e = &ico[6 + 16 * i..6 + 16 * (i + 1)];
        let size = u32::from_le_bytes(e[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(e[12..16].try_into().unwrap()) as usize;
        let id = i as u16 + 1;
        entry(&mut res, 3, id, &ico[offset..offset + size]);
        group.extend_from_slice(&e[..12]);
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, 14, 1, &group);
    entry(&mut res, 24, 1, MANIFEST.as_bytes()); // RT_MANIFEST, CREATEPROCESS_MANIFEST_RESOURCE_ID
    entry(&mut res, 16, 1, &version_info()); // RT_VERSION
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("pebl.res");
    fs::write(&out, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
    // The program's DLLs load from System32 only (it may run elevated from a folder others can write to).
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
}

/// One resource: RESOURCEHEADER with ordinal type and name, en-US, then the data padded to 4 bytes.
fn entry(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    let (flags, lang): (u16, u16) = if kind == 0 { (0, 0) } else { (0x1030, 0x0409) };
    for word in [data.len() as u32, 32] {
        res.extend(word.to_le_bytes());
    }
    for half in [0xffff, kind, 0xffff, id] {
        res.extend(half.to_le_bytes());
    }
    res.extend(0u32.to_le_bytes()); // DataVersion
    res.extend(flags.to_le_bytes());
    res.extend(lang.to_le_bytes());
    res.extend([0u8; 8]); // Version, Characteristics
    res.extend_from_slice(data);
    pad(res);
}

fn pad(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain(once(0)).flat_map(u16::to_le_bytes).collect()
}

/// A VS_VERSIONINFO node: wLength, wValueLength, wType, key, padding, value, padded children.
fn node(key: &str, value: &[u8], value_len: u16, text: bool, children: Vec<Vec<u8>>) -> Vec<u8> {
    let mut v = vec![0, 0];
    v.extend(value_len.to_le_bytes());
    v.extend(u16::from(text).to_le_bytes());
    v.extend(utf16z(key));
    pad(&mut v);
    v.extend_from_slice(value);
    for child in children {
        pad(&mut v);
        v.extend(child);
    }
    let len = (v.len() as u16).to_le_bytes();
    v[..2].copy_from_slice(&len);
    v
}

fn version_info() -> Vec<u8> {
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let mut parts = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).chain(once(0)).take(4).collect::<Vec<u32>>();
    parts.resize(4, 0);
    let (ms, ls) = (parts[0] << 16 | parts[1], parts[2] << 16 | parts[3]);
    // VS_FIXEDFILEINFO: signature, struct version, file and product versions, flags mask, flags, VOS_NT_WINDOWS32, VFT_APP.
    let fixed: Vec<u8> = [0xFEEF04BD, 0x00010000, ms, ls, ms, ls, 0x3F, 0, 0x40004, 1, 0, 0, 0].iter().flat_map(|v: &u32| v.to_le_bytes()).collect();
    let string = |key: &str, value: &str| node(key, &utf16z(value), value.encode_utf16().count() as u16 + 1, true, vec![]);
    let strings = vec![
        string("FileDescription", "pebl"),
        string("FileVersion", &version),
        string("InternalName", "pebl"),
        string("OriginalFilename", "pebl.exe"),
        string("ProductName", "pebl"),
        string("ProductVersion", &version),
    ];
    let table = node("040904b0", &[], 0, true, strings);
    let string_info = node("StringFileInfo", &[], 0, true, vec![table]);
    let translation = node("Translation", &[0x09, 0x04, 0xb0, 0x04], 4, false, vec![]);
    let var_info = node("VarFileInfo", &[], 0, true, vec![translation]);
    node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, vec![string_info, var_info])
}
