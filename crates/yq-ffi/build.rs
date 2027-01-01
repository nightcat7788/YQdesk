use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/macos_desktop.m");
    println!("cargo:rerun-if-changed=src/macos_decoder.m");
    println!("cargo:rerun-if-changed=src/macos_utun.m");
    println!("cargo:rerun-if-changed=src/macos_utun.applescript");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => panic!("unsupported macOS architecture {other}"),
    };
    let helper = out.join("yq-utun");
    let status = Command::new("xcrun")
        .args([
            "--sdk",
            "macosx",
            "clang",
            "-arch",
            arch,
            "-mmacosx-version-min=12.0",
            "-O2",
            "-DYQ_UTUN_HELPER",
            "src/macos_utun.m",
            "-o",
        ])
        .arg(&helper)
        .status()
        .expect("macOS utun requires Xcode command line tools");
    assert!(status.success(), "cannot compile utun helper");
    let status = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&helper)
        .status()
        .expect("macOS codesign");
    assert!(status.success(), "cannot sign utun helper");
    let lib = out.join("libyqdesktop.a");
    let objects = ["macos_desktop", "macos_decoder", "macos_utun"].map(|name| {
        let obj = out.join(format!("{name}.o"));
        let status = Command::new("xcrun")
            .args([
                "--sdk",
                "macosx",
                "clang",
                "-arch",
                arch,
                "-mmacosx-version-min=12.0",
                "-O2",
                "-fobjc-arc",
                "-fblocks",
                "-c",
            ])
            .arg(format!("src/{name}.m"))
            .arg("-o")
            .arg(&obj)
            .status()
            .expect("macOS desktop requires Xcode command line tools");
        assert!(status.success(), "cannot compile {name} bridge");
        obj
    });
    let status = Command::new("xcrun")
        .args(["--sdk", "macosx", "ar", "rcs"])
        .arg(lib)
        .args(objects)
        .status()
        .expect("macOS ar");
    assert!(status.success(), "cannot archive macOS desktop bridge");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=yqdesktop");
    println!("cargo:rustc-link-lib=objc");
    for framework in [
        "Foundation",
        "ApplicationServices",
        "CoreGraphics",
        "CoreFoundation",
        "CoreVideo",
        "CoreMedia",
        "VideoToolbox",
    ] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
    // Runner also supports 12.0–12.2 for file and terminal access.
    println!("cargo:rustc-link-arg=-Wl,-weak_framework,ScreenCaptureKit");
}
