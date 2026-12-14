use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    // Delay-load winfsp-x64.dll so winfsp_wrs::init() can LoadLibraryW it from WinFsp\bin
    println!("cargo:rustc-link-lib=delayimp");
    println!("cargo:rustc-link-arg=/DELAYLOAD:winfsp-x64.dll");

    let winfsp_dir = PathBuf::from(r"C:\Program Files (x86)\WinFsp");
    let lib_in_sdk = winfsp_dir.join("lib").join("winfsp-x64.lib");
    if lib_in_sdk.exists() {
        return;
    }

    let dll_path = winfsp_dir.join("bin").join("winfsp-x64.dll");
    if !dll_path.exists() {
        panic!("WinFsp runtime DLL not found at {}", dll_path.display());
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let out_lib = out_dir.join("winfsp-x64.lib");
    if !out_lib.exists() {
        generate_import_lib(&dll_path, &out_dir, &out_lib);
    }
    println!("cargo:rustc-link-search=native={}", out_dir.display());
}

fn generate_import_lib(dll_path: &Path, out_dir: &Path, out_lib: &Path) {
    let dump = Command::new("dumpbin.exe")
        .arg("/EXPORTS")
        .arg(dll_path)
        .output()
        .expect("failed to invoke dumpbin.exe (ensure MSVC environment is loaded)");
    if !dump.status.success() {
        panic!(
            "dumpbin /EXPORTS failed: {}",
            String::from_utf8_lossy(&dump.stderr)
        );
    }
    let text = String::from_utf8_lossy(&dump.stdout);
    let mut exports = Vec::new();
    let mut in_table = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("ordinal") && trimmed.contains("name") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        if trimmed.starts_with("Summary") {
            break;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        // Format: <ordinal> <hint> <RVA> <name> [forwarded...]
        if cols.len() >= 4 && cols[0].chars().all(|c| c.is_ascii_digit()) {
            let name = cols[3];
            if !name.is_empty() && name != "[NONAME]" {
                exports.push(name.to_string());
            }
        }
    }
    assert!(
        !exports.is_empty(),
        "no exports parsed from {}",
        dll_path.display()
    );

    let def_path = out_dir.join("winfsp-x64.def");
    let mut def = String::from("LIBRARY winfsp-x64.dll\nEXPORTS\n");
    for name in exports {
        def.push_str("    ");
        def.push_str(&name);
        def.push('\n');
    }
    fs::write(&def_path, def).expect("write winfsp-x64.def");

    let lib_out = Command::new("lib.exe")
        .arg("/NOLOGO")
        .arg("/MACHINE:X64")
        .arg(format!("/DEF:{}", def_path.display()))
        .arg(format!("/OUT:{}", out_lib.display()))
        .output()
        .expect("failed to invoke lib.exe");
    if !lib_out.status.success() {
        panic!(
            "lib.exe failed: {} {}",
            String::from_utf8_lossy(&lib_out.stdout),
            String::from_utf8_lossy(&lib_out.stderr)
        );
    }
}
