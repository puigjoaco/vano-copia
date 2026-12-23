//! Identidad PCI. Los números de nodo DRM y los ordinales CUDA son locales.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::CString,
    path::{Path, PathBuf},
};

pub fn render_node(vendor: &str) -> Result<PathBuf> {
    for candidate in std::fs::read_dir("/sys/class/drm")? {
        let candidate = candidate?;
        let name = candidate.file_name();
        if name.as_encoded_bytes().starts_with(b"renderD")
            && std::fs::read_to_string(candidate.path().join("device/vendor"))
                .unwrap_or_default()
                .trim()
                == vendor
        {
            let node = Path::new("/dev/dri").join(name);
            if node.exists() {
                return Ok(node);
            }
        }
    }
    anyhow::bail!("no se encontró GPU DRM con fabricante {vendor}")
}

/// En un portátil híbrido la NVIDIA puede ser secundaria. Elegir la GPU
/// de arranque entre los nodos de render visibles en este proceso.
pub fn prefers_nvidia() -> bool {
    let Ok(node) = render_node("0x10de") else {
        return false;
    };
    let boot = Path::new("/sys/class/drm")
        .join(node.file_name().unwrap())
        .join("device/boot_vga");
    std::fs::read_to_string(boot).is_ok_and(|flag| flag.trim() == "1")
        || render_node("0x8086").is_err()
}

pub fn cuda_device() -> Result<i32> {
    let node = render_node("0x10de")?;
    let dev = Path::new("/sys/class/drm")
        .join(node.file_name().unwrap())
        .join("device")
        .canonicalize()?;
    let pci = CString::new(
        dev.file_name()
            .context("falta identidad PCI")?
            .as_encoded_bytes(),
    )?;
    let mut index = -1;
    // SAFETY: ABI de libcuda. La biblioteca, la cadena y la salida siguen
    // vivas durante las llamadas. No se conserva ningún puntero del driver.
    unsafe {
        let cuda = libloading::Library::new("libcuda.so.1")?;
        let init = cuda.get::<unsafe extern "C" fn(u32) -> i32>(b"cuInit\0")?;
        let lookup = cuda.get::<unsafe extern "C" fn(*mut i32, *const std::ffi::c_char) -> i32>(
            b"cuDeviceGetByPCIBusId\0",
        )?;
        ensure!(
            init(0) == 0 && lookup(&mut index, pci.as_ptr()) == 0 && index >= 0,
            "CUDA no reconoce la GPU seleccionada"
        );
    }
    eprintln!(
        "NVIDIA {} PCI {} CUDA {index}",
        node.display(),
        pci.to_string_lossy()
    );
    Ok(index)
}
