use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    // 构建产物里的 WebUI 是“构建期快照”：Tauri 的 frontendDist 资源，以及
    // server 通过 include_bytes! 内嵌的发行版兜底副本。显式监听 webui，
    // 确保重新构建时这两份快照都刷新。开发运行时 server 仍优先读磁盘
    // webui/，因此改前端只需重启进程，不必重建 exe。
    println!("cargo:rerun-if-changed=../webui");
    println!("cargo:rerun-if-changed=../webui/index.html");
    println!("cargo:rerun-if-changed=../webui/app.js");
    println!("cargo:rerun-if-changed=../webui/style.css");

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let windows_gnu = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu");
    if windows_gnu {
        prepare_windows_gnu_webview2(&out_dir);
    }

    tauri_build::build();

    if windows_gnu {
        copy_windows_gnu_webview2(&out_dir);
    }
}

fn windows_gnu_target_dir(out_dir: &Path) -> Option<PathBuf> {
    // OUT_DIR = target/{profile}/build/{crate}/{hash}/out，nth(4) 是 profile 目录。
    out_dir.ancestors().nth(4).map(Path::to_path_buf)
}

fn prepare_windows_gnu_webview2(out_dir: &Path) {
    let Some(target_dir) = windows_gnu_target_dir(out_dir) else {
        return;
    };
    // tauri-build 2.6.3 会读取 target/debug/build/build；先建空目录避免构建中止，
    // 真正的 WebView2Loader.dll 在 build 完成后由下方复制到 target/debug。
    if let Err(error) = fs::create_dir_all(target_dir.join("build").join("build")) {
        eprintln!("failed to prepare Windows GNU WebView2 directory: {error}");
    }
}

fn copy_windows_gnu_webview2(out_dir: &Path) {
    let Some(target_dir) = windows_gnu_target_dir(out_dir) else {
        return;
    };
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x64",
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => return,
    };
    let Ok(entries) = fs::read_dir(target_dir.join("build")) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.to_string_lossy().contains("webview2-com-sys") {
            continue;
        }
        let source = path.join("out").join(arch).join("WebView2Loader.dll");
        if source.exists() {
            if let Err(error) = fs::copy(&source, target_dir.join("WebView2Loader.dll")) {
                eprintln!("failed to copy WebView2Loader.dll: {error}");
            }
            break;
        }
    }
}
