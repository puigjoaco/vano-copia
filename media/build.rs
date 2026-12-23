use std::{env, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=src/dma.c");
    println!("cargo:rerun-if-changed=src/v4l2.c");
    cc::Build::new().file("src/v4l2.c").compile("vano_camera");
    println!("cargo:rerun-if-changed=src/vaapi.c");
    println!("cargo:rerun-if-env-changed=FFMPEG_DIR");
    println!("cargo:rerun-if-env-changed=CUDA_HOME");
    let include =
        PathBuf::from(env::var_os("CUDA_HOME").unwrap_or_else(|| "/usr/local/cuda".into()))
            .join("include");
    let mut build = cc::Build::new();
    if let Some(prefix) = env::var_os("FFMPEG_DIR") {
        build.include(PathBuf::from(prefix).join("include"));
    } else {
        let av = pkg_config::Config::new()
            .cargo_metadata(false)
            .probe("libavfilter")
            .expect("cabeceras de FFmpeg");
        build.includes(av.include_paths);
    }
    let va = pkg_config::probe_library("libva").expect("cabeceras de VA-API");
    build.includes(va.include_paths).file("src/vaapi.c");
    let header = include.join("cudaEGL.h");
    println!("cargo:rerun-if-changed={}", header.display());
    if header.is_file() {
        build.include(include).define("VANO_CUDA_EGL", None);
        println!("cargo:rustc-link-lib=EGL");
        println!("cargo:rustc-link-lib=gbm");
    } else {
        println!("cargo:warning=Sin cudaEGL.h, se usará DMA lineal o memoria compartida");
    }
    build.file("src/dma.c").compile("vano_dma");
}
