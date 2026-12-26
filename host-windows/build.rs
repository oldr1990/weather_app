use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/icon_64.png");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());

    // 1. On self-contained `x86_64-pc-windows-gnu`, `webbrowser` emits `-lshlwapi` while
    // `libwindows.0.52.0.a` already provides shlwapi.dll imports. Provide an empty stub archive.
    if target_env == "gnu" {
        let stub = out_dir.join("libshlwapi.a");
        std::fs::write(&stub, b"!<arch>\n").expect("failed to write libshlwapi.a stub");
        println!("cargo:rustc-link-search=native={}", out_dir.display());
    }

    // 2. Embed the Windows Explorer / Taskbar .ico resource into PixelAlexMonitorHost.exe
    let rc_path = manifest_dir.join("assets").join("app.rc");
    let ico_path = manifest_dir.join("assets").join("app.ico");
    if rc_path.is_file() && ico_path.is_file() {
        if let Some(windres) = find_windres() {
            let res_obj = out_dir.join("app_icon.o");
            let status = Command::new(&windres)
                .args([
                    "-O",
                    "coff",
                    "-i",
                    rc_path.to_str().unwrap(),
                    "-o",
                    res_obj.to_str().unwrap(),
                    "-I",
                    manifest_dir.join("assets").to_str().unwrap(),
                ])
                .status();

            if let Ok(s) = status {
                if s.success() && res_obj.is_file() {
                    println!("cargo:rustc-link-arg={}", res_obj.display());
                }
            }
        }
    }
}

fn find_windres() -> Option<PathBuf> {
    for candidate in ["windres", "x86_64-w64-mingw32-windres", "llvm-windres"] {
        if Command::new(candidate)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return Some(PathBuf::from(candidate));
        }
    }

    // Check Android NDK llvm-windres on Windows dev machines
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let ndk_dir = Path::new(&local).join("Android").join("Sdk").join("ndk");
        if let Ok(entries) = std::fs::read_dir(&ndk_dir) {
            let mut versions: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            versions.sort();
            for v in versions.into_iter().rev() {
                let p = v
                    .join("toolchains")
                    .join("llvm")
                    .join("prebuilt")
                    .join("windows-x86_64")
                    .join("bin")
                    .join("llvm-windres.exe");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    None
}
