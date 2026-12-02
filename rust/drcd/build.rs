use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn pkg_cflags(pkgs: &[&str]) -> Vec<String> {
    let out = Command::new("pkg-config")
        .arg("--cflags")
        .args(pkgs)
        .output()
        .expect("pkg-config --cflags failed");
    assert!(
        out.status.success(),
        "pkg-config --cflags {:?} failed: {}",
        pkgs,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(String::from)
        .collect()
}

fn pkg_libs(pkgs: &[&str]) {
    let out = Command::new("pkg-config")
        .arg("--libs")
        .args(pkgs)
        .output()
        .expect("pkg-config --libs failed");
    assert!(
        out.status.success(),
        "pkg-config --libs {:?} failed: {}",
        pkgs,
        String::from_utf8_lossy(&out.stderr)
    );
    for tok in String::from_utf8_lossy(&out.stdout).split_whitespace() {
        if let Some(lib) = tok.strip_prefix("-l") {
            println!("cargo:rustc-link-lib={lib}");
        } else if let Some(dir) = tok.strip_prefix("-L") {
            println!("cargo:rustc-link-search=native={dir}");
        }
    }
}

fn run_cmd(cmd: &mut Command, label: &str) {
    let status = cmd.status().unwrap_or_else(|e| panic!("{label}: {e}"));
    assert!(status.success(), "{label} failed with {status}");
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir.parent().unwrap().parent().unwrap();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let prefix = env::var("DRC_PREFIX")
        .map(PathBuf::from)
        .unwrap_or_else(|_| repo_root.join("build_local/prefix"));
    let libdrc_inc = repo_root.join("libdrc/include");
    let drc_stream_inc = repo_root.join("src/drc_stream");

    println!("cargo:rerun-if-changed=csrc/drc_bridge.cpp");
    println!("cargo:rerun-if-changed=csrc/wl_capture.c");
    println!("cargo:rerun-if-changed=csrc/wl_pointer.c");
    println!("cargo:rerun-if-changed=csrc/pw_capture.c");
    println!("cargo:rerun-if-changed=csrc/protocols/wlr-screencopy-unstable-v1.xml");
    println!("cargo:rerun-if-env-changed=DRC_PREFIX");

    // 1. Generate Wayland protocol headers/sources with wayland-scanner
    let sc_xml = manifest_dir.join("csrc/protocols/wlr-screencopy-unstable-v1.xml");
    let vp_xml = repo_root.join("tools/touch2pointer/wlr-virtual-pointer-unstable-v1.xml");
    let dmabuf_xml = [
        "/usr/share/wayland-protocols/stable/linux-dmabuf/linux-dmabuf-v1.xml",
        "/usr/share/wayland-protocols/unstable/linux-dmabuf/linux-dmabuf-unstable-v1.xml",
    ]
    .iter()
    .map(Path::new)
    .find(|p| p.exists())
    .expect("linux-dmabuf protocol XML not found in /usr/share/wayland-protocols")
    .to_path_buf();

    let sc_h = out_dir.join("wlr-screencopy-unstable-v1-client-protocol.h");
    let sc_c = out_dir.join("wlr-screencopy-unstable-v1-protocol.c");
    let vp_h = out_dir.join("wlr-virtual-pointer-unstable-v1-client-protocol.h");
    let vp_c = out_dir.join("wlr-virtual-pointer-unstable-v1-protocol.c");
    let dma_h = out_dir.join("linux-dmabuf-v1-client-protocol.h");
    let dma_c = out_dir.join("linux-dmabuf-v1-protocol.c");

    run_cmd(
        Command::new("wayland-scanner")
            .arg("client-header")
            .arg(&sc_xml)
            .arg(&sc_h),
        "wayland-scanner screencopy header",
    );
    run_cmd(
        Command::new("wayland-scanner")
            .arg("private-code")
            .arg(&sc_xml)
            .arg(&sc_c),
        "wayland-scanner screencopy code",
    );
    run_cmd(
        Command::new("wayland-scanner")
            .arg("client-header")
            .arg(&vp_xml)
            .arg(&vp_h),
        "wayland-scanner virtual-pointer header",
    );
    run_cmd(
        Command::new("wayland-scanner")
            .arg("private-code")
            .arg(&vp_xml)
            .arg(&vp_c),
        "wayland-scanner virtual-pointer code",
    );
    run_cmd(
        Command::new("wayland-scanner")
            .arg("client-header")
            .arg(&dmabuf_xml)
            .arg(&dma_h),
        "wayland-scanner dmabuf header",
    );
    run_cmd(
        Command::new("wayland-scanner")
            .arg("private-code")
            .arg(&dmabuf_xml)
            .arg(&dma_c),
        "wayland-scanner dmabuf code",
    );

    let cc = env::var("CC").unwrap_or_else(|_| "cc".into());
    let cxx = env::var("CXX").unwrap_or_else(|_| "c++".into());

    // 2. Compile C/C++ shims
    let wl_cflags = pkg_cflags(&["wayland-client", "egl", "glesv2", "gbm", "libdrm"]);
    let pw_cflags = pkg_cflags(&["libpipewire-0.3"]);

    let objs = [
        out_dir.join("drc_bridge.o"),
        out_dir.join("wl_capture.o"),
        out_dir.join("wl_pointer.o"),
        out_dir.join("pw_capture.o"),
        out_dir.join("wlr_sc.o"),
        out_dir.join("wlr_vp.o"),
        out_dir.join("linux_dmabuf.o"),
    ];

    run_cmd(
        Command::new(&cxx)
            .args(["-O3", "-std=c++17", "-fPIC", "-c"])
            .arg(format!("-I{}", libdrc_inc.display()))
            .arg(format!("-I{}", drc_stream_inc.display()))
            .arg(format!("-I{}", prefix.join("include").display()))
            .arg(manifest_dir.join("csrc/drc_bridge.cpp"))
            .arg("-o")
            .arg(&objs[0]),
        "compile drc_bridge.cpp",
    );

    run_cmd(
        Command::new(&cc)
            .args(["-O3", "-fPIC", "-c"])
            .arg(format!("-I{}", out_dir.display()))
            .args(&wl_cflags)
            .arg(manifest_dir.join("csrc/wl_capture.c"))
            .arg("-o")
            .arg(&objs[1]),
        "compile wl_capture.c",
    );

    run_cmd(
        Command::new(&cc)
            .args(["-O3", "-fPIC", "-c"])
            .arg(format!("-I{}", out_dir.display()))
            .args(&wl_cflags)
            .arg(manifest_dir.join("csrc/wl_pointer.c"))
            .arg("-o")
            .arg(&objs[2]),
        "compile wl_pointer.c",
    );

    run_cmd(
        Command::new(&cc)
            .args(["-O3", "-fPIC", "-c"])
            .args(&pw_cflags)
            .arg(manifest_dir.join("csrc/pw_capture.c"))
            .arg("-o")
            .arg(&objs[3]),
        "compile pw_capture.c",
    );

    run_cmd(
        Command::new(&cc)
            .args(["-O3", "-fPIC", "-c"])
            .args(&wl_cflags)
            .arg(&sc_c)
            .arg("-o")
            .arg(&objs[4]),
        "compile wlr-screencopy protocol",
    );

    run_cmd(
        Command::new(&cc)
            .args(["-O3", "-fPIC", "-c"])
            .args(&wl_cflags)
            .arg(&vp_c)
            .arg("-o")
            .arg(&objs[5]),
        "compile wlr-virtual-pointer protocol",
    );

    run_cmd(
        Command::new(&cc)
            .args(["-O3", "-fPIC", "-c"])
            .args(&wl_cflags)
            .arg(&dma_c)
            .arg("-o")
            .arg(&objs[6]),
        "compile linux-dmabuf protocol",
    );

    // 3. Archive shims into libdrcd_shims.a
    let shim_lib = out_dir.join("libdrcd_shims.a");
    run_cmd(
        Command::new("ar")
            .arg("rcs")
            .arg(&shim_lib)
            .args(&objs),
        "ar libdrcd_shims.a",
    );

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-search=native={}", prefix.join("lib").display());
    println!("cargo:rustc-link-lib=static=drcd_shims");
    println!("cargo:rustc-link-lib=static=drc");
    println!("cargo:rustc-link-lib=static=x264");

    pkg_libs(&[
        "wayland-client",
        "egl",
        "glesv2",
        "gbm",
        "libpipewire-0.3",
        "libswscale",
        "libavutil",
    ]);
    println!("cargo:rustc-link-lib=stdc++");
    println!("cargo:rustc-link-lib=m");
    println!("cargo:rustc-link-lib=pthread");
}
