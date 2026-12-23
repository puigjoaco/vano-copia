//! Wayland → Vulkan. libplacebo importa VA-API mediante DRM PRIME directo.
use crate::input::Viewport;
use anyhow::{Context, Result, bail, ensure};
use media::decoder::{Backend, Picture};
use std::{
    mem::zeroed,
    ptr::{null, null_mut},
};
use winit::{
    raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle},
    window::Window,
};

#[allow(
    non_upper_case_globals,
    non_snake_case,
    non_camel_case_types,
    dead_code,
    clippy::all
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/display.rs"));
}
use sys::*;

// SAFETY: gpu y textures deben pertenecer al mismo dispositivo activo.
// pl_map_avframe conserva su propia referencia hasta pl_unmap_avframe.
unsafe fn map(gpu: pl_gpu, textures: &mut [pl_tex; 4], picture: &Picture<'_>) -> Result<pl_frame> {
    let view = picture.surface()?;
    let mut src = unsafe { zeroed() };
    ensure!(
        unsafe { pl_map_avframe(gpu, &mut src, textures.as_mut_ptr(), view.as_ptr().cast()) },
        "no se pudo importar el cuadro en Vulkan"
    );
    if view.vuyx() {
        src.planes[0].component_mapping = [2, 1, 0, -1]; // V, U, Y, sin alfa
    }
    Ok(src)
}

#[derive(Debug)]
pub struct HardwareError;

impl std::fmt::Display for HardwareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("falló el vídeo por hardware, prueba --cpu")
    }
}

fn matches_drm(
    drm: &VkPhysicalDeviceDrmPropertiesEXT,
    render: &str,
    primary: Option<&str>,
) -> bool {
    (drm.hasRender != 0 && format!("{}:{}", drm.renderMajor, drm.renderMinor) == render)
        || (drm.hasPrimary != 0
            && primary.is_some_and(|p| format!("{}:{}", drm.primaryMajor, drm.primaryMinor) == p))
}

// La numeración cardN no tiene relación con el ordinal de Vulkan. Buscar
// ambos nodos en el dispositivo PCI del renderD* que también abre FFmpeg.
fn video_device(instance: VkInstance, vendor: &str) -> Option<VkPhysicalDevice> {
    let node = media::gpu::render_node(vendor).ok()?;
    let path = std::path::Path::new("/sys/class/drm").join(node.file_name()?);
    let render = std::fs::read_to_string(path.join("dev")).ok()?;
    let primary = std::fs::read_dir(path.join("device/drm"))
        .ok()
        .and_then(|entries| {
            entries
                .flatten()
                .find(|entry| entry.file_name().as_encoded_bytes().starts_with(b"card"))
                .and_then(|entry| std::fs::read_to_string(entry.path().join("dev")).ok())
        });
    // SAFETY: la instancia de libplacebo sigue viva al crear el dispositivo.
    // El segundo recuento no excede la capacidad. Un controlador que ignore
    // VK_EXT_physical_device_drm deja ambos indicadores en cero.
    unsafe {
        let mut count = 0;
        if vkEnumeratePhysicalDevices(instance, &mut count, null_mut()) != 0 || count == 0 {
            return None;
        }
        let mut list = vec![null_mut(); count as usize];
        if vkEnumeratePhysicalDevices(instance, &mut count, list.as_mut_ptr()) != 0 {
            return None;
        }
        for device in list.into_iter().take(count as usize) {
            let mut drm = VkPhysicalDeviceDrmPropertiesEXT {
                sType: VkStructureType_VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT,
                ..zeroed()
            };
            let mut props = VkPhysicalDeviceProperties2 {
                sType: VkStructureType_VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                pNext: std::ptr::from_mut(&mut drm).cast(),
                ..zeroed()
            };
            vkGetPhysicalDeviceProperties2(device, &mut props);
            if matches_drm(&drm, render.trim(), primary.as_deref().map(str::trim)) {
                eprintln!("Vulkan: {} ({})", node.display(), render.trim());
                return Some(device);
            }
        }
    }
    None
}

pub struct Display {
    pub backend: Backend,
    pub window: std::sync::Arc<Window>,
    instance: pl_vk_inst,
    surface: VkSurfaceKHR,
    vk: pl_vulkan,
    chain: pl_swapchain,
    renderer: pl_renderer,
    textures: [pl_tex; 4],
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: orden inverso de creación, incluida la inicialización parcial.
        // La superficie de winit existe hasta después de Drop.
        unsafe {
            if !self.vk.is_null() {
                let gpu = (*self.vk).gpu;
                pl_gpu_finish(gpu);
                for tex in &mut self.textures {
                    if !tex.is_null() {
                        pl_tex_destroy(gpu, tex)
                    }
                }
                if !self.renderer.is_null() {
                    pl_renderer_destroy(&mut self.renderer)
                }
                if !self.chain.is_null() {
                    pl_swapchain_destroy(&mut self.chain)
                }
                pl_vulkan_destroy(&mut self.vk);
            }
            if !self.surface.is_null() {
                vkDestroySurfaceKHR((*self.instance).instance, self.surface, null())
            }
            if !self.instance.is_null() {
                pl_vk_inst_destroy(&mut self.instance)
            }
        }
    }
}

impl Display {
    pub fn new(window: Window) -> Result<Self> {
        let mut d = Self {
            window: window.into(),
            backend: Backend::Cpu,
            instance: null(),
            surface: null_mut(),
            vk: null(),
            chain: null_mut(),
            renderer: null_mut(),
            textures: [null(); 4],
        };
        let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) = (
            d.window.display_handle()?.as_raw(),
            d.window.window_handle()?.as_raw(),
        ) else {
            bail!("se requiere Wayland")
        };
        // SAFETY: los handles pertenecen a d.window. libplacebo conserva la
        // instancia, el dispositivo y su GPU hasta la destrucción explícita.
        unsafe {
            let extensions = [
                c"VK_KHR_surface".as_ptr(),
                c"VK_KHR_wayland_surface".as_ptr(),
            ];
            let ip = pl_vk_inst_params {
                extensions: extensions.as_ptr(),
                num_extensions: 2,
                ..pl_vk_inst_default_params
            };
            d.instance = pl_vk_inst_create(null_mut(), &ip);
            ensure!(!d.instance.is_null(), "no hay instancia Vulkan");
            let instance = (*d.instance).instance;
            let surface = VkWaylandSurfaceCreateInfoKHR {
                sType: VkStructureType_VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
                pNext: null(),
                flags: 0,
                display: display.display.as_ptr().cast(),
                surface: window.surface.as_ptr().cast(),
            };
            let mut created = null_mut();
            ensure!(
                vkCreateWaylandSurfaceKHR(instance, &surface, null(), &mut created) == 0,
                "superficie Vulkan no disponible"
            );
            d.surface = created;
            let mut params = pl_vulkan_params {
                instance,
                surface: d.surface,
                ..pl_vulkan_default_params
            };
            let (vendor, backend) = if media::gpu::prefers_nvidia() {
                ("0x10de", Backend::Nvdec)
            } else {
                ("0x8086", Backend::Vaapi)
            };
            if let Some(device) = video_device(instance, vendor) {
                params.device = device;
                d.vk = pl_vulkan_create(null_mut(), &params);
                if !d.vk.is_null() {
                    d.backend = backend;
                }
            }
            if d.vk.is_null() {
                eprintln!("Vulkan sin coincidencia DRM, se usará CPU");
                params.device = null_mut();
                params.allow_software = true;
                d.vk = pl_vulkan_create(null_mut(), &params);
            }
            ensure!(!d.vk.is_null(), "no hay GPU para esta superficie");
            let options = pl_vulkan_swapchain_params {
                surface: d.surface,
                present_mode: VkPresentModeKHR_VK_PRESENT_MODE_FIFO_KHR,
                swapchain_depth: 2,
                disable_10bit_sdr: true,
                ..zeroed()
            };
            d.chain = pl_vulkan_create_swapchain(d.vk, &options);
            ensure!(
                !d.chain.is_null(),
                "no se pudo crear la cadena de presentación"
            );
            d.renderer = pl_renderer_create(null_mut(), (*d.vk).gpu);
            ensure!(!d.renderer.is_null(), "no se pudo crear el renderizador");
        }
        Ok(d)
    }

    pub fn draw(&mut self, picture: Option<&Picture<'_>>) -> Result<Option<Viewport>> {
        let mut size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(None);
        }
        // Wayland redondea la geometría lógica a enteros. A pantalla completa
        // el búfer debe coincidir con el modo físico que anunciamos a la torre.
        if self.window.fullscreen().is_some()
            && let Some(monitor) = self.window.current_monitor()
        {
            size = monitor.size();
        }
        let (mut w, mut h) = (i32::try_from(size.width)?, i32::try_from(size.height)?);
        // SAFETY: el AVFrame sigue prestado durante la importación. Cada
        // adquisición correcta tiene su submit y cada mapa su unmap.
        unsafe {
            let gpu = (*self.vk).gpu;
            ensure!(
                pl_swapchain_resize(self.chain, &mut w, &mut h),
                "cambio de tamaño fallido"
            );
            if w <= 0 || h <= 0 {
                return Ok(None);
            }
            let mut src = picture
                .map(|p| {
                    let mapped = map(gpu, &mut self.textures, p);
                    if p.va {
                        mapped.context(HardwareError)
                    } else {
                        mapped
                    }
                })
                .transpose()?;
            let mut frame = zeroed();
            if !pl_swapchain_start_frame(self.chain, &mut frame) {
                if let Some(src) = src.as_mut() {
                    pl_unmap_avframe(gpu, src);
                }
                return Ok(None);
            }
            let mut dst = zeroed();
            pl_frame_from_swapchain(&mut dst, &frame);
            let size = (w as u32, h as u32);
            let view = Viewport::new(size, picture.map_or(size, Picture::size));
            let [x0, y0, x1, y1] = view.bounds;
            dst.crop = pl_rect2df { x0, y0, x1, y1 };
            let image = src.as_ref().map_or(null(), std::ptr::from_ref);
            let rendered = pl_render_image(self.renderer, image, &dst, &pl_render_default_params);
            self.window.pre_present_notify();
            let submitted = pl_swapchain_submit_frame(self.chain);
            // No devolver la superficie al decodificador mientras se muestrea.
            pl_gpu_finish(gpu);
            if let Some(src) = src.as_mut() {
                pl_unmap_avframe(gpu, src);
            }
            ensure!(rendered && submitted, "falló la presentación Vulkan");
            pl_swapchain_swap_buffers(self.chain);
            Ok(Some(view))
        }
    }
}

/// Diagnóstico sin ventana. Usar la misma importación del visor y descargar
/// solo los 64 píxeles de control, sin copiar 14 MiB por cuadro desde VA.
pub struct Probe {
    instance: pl_vk_inst,
    vk: pl_vulkan,
    strip: pl_tex,
}

impl Drop for Probe {
    fn drop(&mut self) {
        // SAFETY: la sonda posee la textura y la GPU durante toda la lectura.
        unsafe {
            if !self.vk.is_null() {
                pl_tex_destroy((*self.vk).gpu, &mut self.strip);
                pl_vulkan_destroy(&mut self.vk);
            }
            pl_vk_inst_destroy(&mut self.instance);
        }
    }
}

impl Probe {
    pub fn new() -> Result<Self> {
        // SAFETY: la sonda conserva la instancia mientras use el dispositivo.
        unsafe {
            let instance = pl_vk_inst_create(null_mut(), &pl_vk_inst_default_params);
            ensure!(!instance.is_null(), "no hay instancia Vulkan");
            let mut probe = Self {
                instance,
                vk: null(),
                strip: null(),
            };
            let instance = (*instance).instance;
            let device = video_device(instance, "0x8086")
                .context("Vulkan sin GPU de VA-API, prueba --cpu")?;
            let params = pl_vulkan_params {
                instance,
                device,
                ..pl_vulkan_default_params
            };
            probe.vk = pl_vulkan_create(null_mut(), &params);
            ensure!(!probe.vk.is_null(), "Vulkan sin dispositivo");
            Ok(probe)
        }
    }

    pub fn light(&mut self, picture: &Picture<'_>) -> Result<bool> {
        ensure!(picture.va, "la sonda requiere VA-API");
        // SAFETY: la importación de VA no usa texturas de carga CPU. Terminar
        // cualquier transferencia antes de liberar el mapa, incluso ante error.
        unsafe {
            let gpu = (*self.vk).gpu;
            let mut src = map(gpu, &mut [null(); 4], picture)?;
            let result = self.read(&src.planes[0]);
            pl_gpu_finish(gpu);
            pl_unmap_avframe(gpu, &mut src);
            result
        }
    }

    unsafe fn read(&mut self, plane: &pl_plane) -> Result<bool> {
        // SAFETY: textura viva importada de VA. R8 contiene Y y RGBA8 contiene
        // VUYX. El área de salida mide como máximo 64 × 4 bytes contiguos.
        unsafe {
            let gpu = (*self.vk).gpu;
            let params = &(*plane.texture).params;
            let stride = (*params.format).texel_size;
            let offset = match (stride, plane.component_mapping) {
                (1, [0, ..]) => 0,
                (4, [2, 1, 0, -1]) => 2,
                _ => bail!("plano de luminancia desconocido"),
            };
            let strip = pl_tex_params {
                w: 64,
                h: 1,
                format: params.format,
                host_readable: true,
                blit_dst: true,
                ..zeroed()
            };
            ensure!(
                params.blit_src && pl_tex_recreate(gpu, &mut self.strip, &strip),
                "sin textura de prueba"
            );
            pl_tex_blit(
                gpu,
                &pl_tex_blit_params {
                    src: plane.texture,
                    dst: self.strip,
                    src_rc: pl_rect3d {
                        x0: 16,
                        x1: 80,
                        y0: 16,
                        y1: 17,
                        ..zeroed()
                    },
                    ..zeroed()
                },
            );
            let mut pixels = [0u8; 64 * 4];
            ensure!(
                pl_tex_download(
                    gpu,
                    &pl_tex_transfer_params {
                        tex: self.strip,
                        ptr: pixels.as_mut_ptr().cast(),
                        ..zeroed()
                    }
                ),
                "falló la lectura de prueba"
            );
            Ok((0..64)
                .map(|i| u32::from(pixels[i * stride + offset]))
                .sum::<u32>()
                > 128 * 64)
        }
    }
}

#[test]
fn gpu_is_identified_by_both_drm_numbers() {
    let mut drm = VkPhysicalDeviceDrmPropertiesEXT {
        sType: VkStructureType_VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_DRM_PROPERTIES_EXT,
        pNext: null_mut(),
        hasRender: 1,
        hasPrimary: 1,
        renderMajor: 226,
        renderMinor: 128,
        primaryMajor: 226,
        primaryMinor: 1,
    };
    assert!(matches_drm(&drm, "226:128", None));
    assert!(!matches_drm(&drm, "225:128", Some("225:1")));
    assert!(!matches_drm(&drm, "226:129", Some("226:2")));
    drm.hasRender = 0;
    assert!(matches_drm(&drm, "226:128", Some("226:1")));
    assert!(!matches_drm(&drm, "226:128", None));
    drm.hasPrimary = 0;
    assert!(!matches_drm(&drm, "226:128", Some("226:1")));
}
