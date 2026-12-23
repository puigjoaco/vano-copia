// Puente entre las ABI de EGL, CUDA y los AVFrame del codificador.
// El visor debe seguir arrancando aunque no haya controlador NVIDIA.
#include <stdint.h>
#ifdef VANO_CUDA_EGL
#include <cudaEGL.h>
#include <EGL/eglext.h>
#include <gbm.h>
#include <libavutil/frame.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_cuda.h>
#include <dlfcn.h>
#include <stdlib.h>

struct Import {
    void *driver;
    struct gbm_device *gbm;
    EGLDisplay display;
    __typeof__(&cuCtxPushCurrent) push;
    __typeof__(&cuCtxPopCurrent) pop;
    __typeof__(&cuGraphicsEGLRegisterImage) bind;
    __typeof__(&cuGraphicsResourceGetMappedEglFrame) get;
    __typeof__(&cuMemcpy2D) copy;
    __typeof__(&cuCtxSynchronize) wait;
    __typeof__(&cuGraphicsUnregisterResource) unbind;
};

void vano_dma_close(struct Import *i) {
    if (i->display) eglTerminate(i->display);
    if (i->gbm) gbm_device_destroy(i->gbm);
    if (i->driver) dlclose(i->driver);
    free(i);
}

// El FD de render y el vector de 64 modificadores pertenecen al llamante.
struct Import *vano_dma_open(int fd, uint64_t *modifiers) {
    struct Import *i = calloc(1, sizeof(*i));
    if (!i) return NULL;
    if (!(i->driver = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL))) goto fail;
#define LOAD(field, symbol) if (!(i->field = dlsym(i->driver, #symbol))) goto fail
    LOAD(push, cuCtxPushCurrent_v2);
    LOAD(pop, cuCtxPopCurrent_v2);
    LOAD(bind, cuGraphicsEGLRegisterImage);
    LOAD(get, cuGraphicsResourceGetMappedEglFrame);
    LOAD(copy, cuMemcpy2D_v2);
    LOAD(wait, cuCtxSynchronize);
    LOAD(unbind, cuGraphicsUnregisterResource);
    if (!(i->gbm = gbm_create_device(fd))) goto fail;
    i->display = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, i->gbm, NULL);
    if (!i->display || !eglInitialize(i->display, NULL, NULL)) goto fail;
    PFNEGLQUERYDMABUFMODIFIERSEXTPROC query = (void *)eglGetProcAddress("eglQueryDmaBufModifiersEXT");
    EGLuint64KHR mods[64];
    EGLBoolean external[64];
    int count = 0, used = 0;
    if (!query || !query(i->display, GBM_FORMAT_ARGB8888, 64, mods, external, &count)) goto fail;
    for (int n = 0; n < count && n < 64; n++)
        if (!external[n] && mods[n] >> 56 == 3) modifiers[used++] = mods[n];
    if (used) return i;
fail:
    vano_dma_close(i);
    return NULL;
}

// El cuarto byte de BGRx y BGRA se ignora al convertir BGR0 en NVENC.
// CUDA admite el plano como ARGB8888 y rechaza XRGB8888 en este controlador.
int vano_dma_copy(struct Import *i, int fd, int pitch, uint64_t mod, AVFrame *dst) {
    if (dst->format != AV_PIX_FMT_CUDA || !dst->hw_frames_ctx || !dst->data[0] ||
        dst->linesize[0] < dst->width * 4 || pitch < dst->width * 4) return -7;
    AVHWFramesContext *frames = (void *)dst->hw_frames_ctx->data;
    if (frames->sw_format != AV_PIX_FMT_BGR0 || frames->device_ctx->type != AV_HWDEVICE_TYPE_CUDA) return -8;
    AVCUDADeviceContext *cuda = frames->device_ctx->hwctx;
    EGLAttrib attrs[] = {
        EGL_WIDTH, dst->width, EGL_HEIGHT, dst->height, EGL_LINUX_DRM_FOURCC_EXT, GBM_FORMAT_ARGB8888,
        EGL_DMA_BUF_PLANE0_FD_EXT, fd, EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0, EGL_DMA_BUF_PLANE0_PITCH_EXT, pitch,
        EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (uint32_t)mod, EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, mod >> 32, EGL_NONE
    };
    EGLImage img = eglCreateImage(i->display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attrs);
    if (!img) return -1;
    CUgraphicsResource resource;
    CUcontext previous;
    CUeglFrame f;
    int error = i->push(cuda->cuda_ctx);
    if (!error) {
        error = i->bind(&resource, img, CU_GRAPHICS_MAP_RESOURCE_FLAGS_READ_ONLY);
        if (!error) {
            error = i->get(&f, resource, 0, 0);
            if (!error && (f.frameType != CU_EGL_FRAME_TYPE_ARRAY || f.planeCount != 1 ||
                f.numChannels != 4 || f.eglColorFormat != CU_EGL_COLOR_FORMAT_ARGB ||
                f.width != (unsigned)dst->width || f.height != (unsigned)dst->height)) error = -2;
            if (!error) {
                CUDA_MEMCPY2D op = {
                    .srcMemoryType = CU_MEMORYTYPE_ARRAY, .srcArray = f.frame.pArray[0],
                    .dstMemoryType = CU_MEMORYTYPE_DEVICE, .dstDevice = (CUdeviceptr)dst->data[0],
                    .dstPitch = dst->linesize[0], .WidthInBytes = f.width * 4, .Height = f.height
                };
                error = i->copy(&op);
                if (i->wait()) error = -3;
            }
            if (i->unbind(resource)) error = -4;
        }
        if (i->pop(&previous)) error = -5;
    }
    if (!eglDestroyImage(i->display, img)) error = -6;
    return error;
}
#else
// Compilación en equipos sin el SDK. No se anuncian modificadores NVIDIA.
void *vano_dma_open(int fd, uint64_t *mods) { (void)fd; (void)mods; return 0; }
void vano_dma_close(void *i) { (void)i; }
int vano_dma_copy(void *i, int fd, int pitch, uint64_t mod, void *dst) {
    (void)i; (void)fd; (void)pitch; (void)mod; (void)dst;
    return -1;
}
#endif
