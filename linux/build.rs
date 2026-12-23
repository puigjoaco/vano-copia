use std::{env, fs, path::PathBuf};

fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn version() -> Option<String> {
    // HEAD también puede pertenecer a un worktree y apuntar a una rama compartida.
    for name in ["HEAD".into(), "packed-refs".into()]
        .into_iter()
        .chain(git(&["symbolic-ref", "-q", "HEAD"]))
    {
        let path = git(&["rev-parse", "--git-path", &name])?;
        if name != "packed-refs" || std::path::Path::new(&path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    // Cargo debe recalcular la versión al ensuciar o limpiar el árbol, incluso
    // si HEAD no cambia. Vigilar también altas en las fuentes del binario.
    for path in git(&["ls-files", "-z", "--", ":/"])?
        .split_terminator('\0')
        .chain([".", "../media", "../protocol", "../session", "../transport"])
    {
        println!("cargo:rerun-if-changed={path}");
    }
    git(&["diff", "--quiet", "HEAD"])?;
    if !git(&["ls-files", "--others", "--exclude-standard", "--", ":/"])?.is_empty()
        || git(&["rev-parse", "--is-shallow-repository"])? != "false"
    {
        return None;
    }
    let commit = git(&["rev-parse", "HEAD"])?;
    let count = git(&["rev-list", "--count", &commit])?
        .parse::<u64>()
        .ok()?;
    Some(format!("{count:020} {commit}"))
}

fn main() {
    println!(
        "cargo:rustc-env=VANO_VERSION={}",
        version().as_deref().unwrap_or("sin versión")
    );
    // Servidor EIS aislado de las pruebas. El ejecutable solo enlaza libei.
    bindgen::Builder::default()
        .header_contents("server.h", "#include <libei-1.0/libeis.h>")
        .allowlist_function("eis_.*")
        .prepend_enum_name(false)
        .layout_tests(false)
        .derive_debug(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("cabeceras de libeis")
        .write_to_file(PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("server.rs"))
        .unwrap();

    // La adaptación AVFrame de libplacebo es una API de cabecera. Compilar
    // su implementación instalada una sola vez, sin duplicar estructuras ABI.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    bindgen::Builder::default()
        .header_contents("va.h", "#include <va/va.h>\n#include <va/va_drm.h>")
        .allowlist_function(
            "va(GetDisplayDRM|Initialize|Terminate|MaxNumEntrypoints|QueryConfigEntrypoints)",
        )
        .prepend_enum_name(false)
        .layout_tests(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("cabeceras de libva")
        .write_to_file(out.join("va.rs"))
        .unwrap();
    println!("cargo:rustc-link-lib=va-drm");
    println!("cargo:rustc-link-lib=va");

    let header = "#include <libplacebo/utils/libav.h>\n#include <libplacebo/vulkan.h>\n";
    let adapter = out.join("placebo_av.c");
    fs::write(
        &adapter,
        format!("#define PL_LIBAV_IMPLEMENTATION 1\n{header}"),
    )
    .unwrap();
    cc::Build::new().file(adapter).compile("placebo_av");
    for lib in ["placebo", "vulkan", "avformat", "avcodec", "avutil", "m"] {
        println!("cargo:rustc-link-lib={lib}");
    }
    bindgen::Builder::default()
        .header_contents("display.h",&format!("#define VK_USE_PLATFORM_WAYLAND_KHR\n#define PL_LIBAV_IMPLEMENTATION 0\n{header}"))
        .allowlist_function("pl_(map_avframe|unmap_avframe|vk_inst_create|vk_inst_destroy|vulkan_create|vulkan_destroy|vulkan_create_swapchain|renderer_create|renderer_destroy|tex_(destroy|recreate|blit|download)|frame_from_swapchain|render_image|gpu_finish|swapchain_(resize|start_frame|submit_frame|swap_buffers|destroy))")
        .allowlist_function("vk(CreateWaylandSurfaceKHR|DestroySurfaceKHR|EnumeratePhysicalDevices|GetPhysicalDeviceProperties2)")
        .allowlist_type("VkPhysicalDeviceDrmPropertiesEXT")
        .allowlist_var("pl_(vk_inst_default_params|vulkan_default_params|render_default_params)")
        .blocklist_type("AVFrame").raw_line("pub type AVFrame = ::std::ffi::c_void;")
        .layout_tests(false).derive_debug(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate().expect("cabeceras Vulkan y libplacebo")
        .write_to_file(out.join("display.rs")).unwrap();
}
