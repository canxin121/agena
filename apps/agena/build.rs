use std::{fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/server/macos_permission_host.c");
    println!("cargo:rerun-if-changed=../../packages/agena-web/public/agena-icon-1024.png");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());

    // Embed a tiny native supervisor so installing a release never requires
    // Xcode/clang. Its installed copy is deliberately preserved across upgrades:
    // macOS TCC grants belong to this stable code identity, not the changing
    // Rust server executable.
    let output = out_dir.join("agena-permission-host");
    let compiler = cc::Build::new()
        .cargo_metadata(false)
        .opt_level(2)
        .debug(false)
        .get_compiler();
    let status = compiler
        .to_command()
        .args(["-std=c11", "-Wall", "-Wextra", "-Werror"])
        .arg("src/server/macos_permission_host.c")
        .arg("-o")
        .arg(output)
        .status()
        .expect("failed to compile the macOS permission host");
    assert!(status.success(), "macOS permission host compilation failed");

    build_macos_app_icon(&out_dir);
}

fn build_macos_app_icon(out_dir: &std::path::Path) {
    let source = PathBuf::from("../../packages/agena-web/public/agena-icon-1024.png");
    assert!(
        source.is_file(),
        "missing macOS app icon source at {}",
        source.display()
    );

    let iconset_dir = out_dir.join("AppIcon.iconset");
    if iconset_dir.exists() {
        fs::remove_dir_all(&iconset_dir).expect("failed to clean stale AppIcon.iconset");
    }
    fs::create_dir_all(&iconset_dir).expect("failed to create AppIcon.iconset");

    for (size, filename) in [
        ("16", "icon_16x16.png"),
        ("32", "icon_16x16@2x.png"),
        ("32", "icon_32x32.png"),
        ("64", "icon_32x32@2x.png"),
        ("128", "icon_128x128.png"),
        ("256", "icon_128x128@2x.png"),
        ("256", "icon_256x256.png"),
        ("512", "icon_256x256@2x.png"),
        ("512", "icon_512x512.png"),
    ] {
        let output = Command::new("/usr/bin/sips")
            .args(["-z", size, size])
            .arg(&source)
            .arg("--out")
            .arg(iconset_dir.join(filename))
            .output()
            .expect("failed to run /usr/bin/sips for macOS AppIcon");
        assert!(
            output.status.success(),
            "sips failed for {filename}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fs::copy(&source, iconset_dir.join("icon_512x512@2x.png"))
        .expect("failed to copy 1024px AppIcon png");

    let icns_path = out_dir.join("AppIcon.icns");
    let output = Command::new("/usr/bin/iconutil")
        .args(["--convert", "icns", "--output"])
        .arg(&icns_path)
        .arg(&iconset_dir)
        .output()
        .expect("failed to run /usr/bin/iconutil for macOS AppIcon");
    assert!(
        output.status.success(),
        "iconutil failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = fs::remove_dir_all(&iconset_dir);
}
