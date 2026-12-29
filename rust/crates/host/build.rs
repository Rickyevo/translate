use std::path::PathBuf;
use std::process::Command;

fn main() {
    let icon = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../app/src-tauri/icons/icon.ico")
        .canonicalize()
        .expect("missing app/src-tauri/icons/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("app.res");
    let ico_escaped = icon.to_string_lossy().replace('\\', "\\\\");
    std::fs::write(&rc_path, format!("1 ICON \"{ico_escaped}\"\n")).expect("write app.rc");

    let rc_exe = find_rc_exe().expect("Windows SDK rc.exe not found");
    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .expect("run rc.exe");
    assert!(status.success(), "rc.exe failed with {status}");
    println!("cargo:rustc-link-arg-bin=Translate={}", res_path.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(p) = Command::new("where").arg("rc.exe").output() {
        if p.status.success() {
            if let Some(first) = String::from_utf8_lossy(&p.stdout).lines().next() {
                let pb = PathBuf::from(first.trim());
                if pb.is_file() {
                    return Some(pb);
                }
            }
        }
    }
    let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(kits)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path().join("x64").join("rc.exe")))
        .filter(|p| p.is_file())
        .collect();
    dirs.sort();
    dirs.pop()
}
