// Entrada BGRA de VA-API. El DMA-BUF de KWin solo se presta hasta completar
// la conversión de color en la GPU. El codificador conserva la salida de VPP.
#include <errno.h>
#include <poll.h>
#include <unistd.h>
#include <libavfilter/buffersrc.h>
#include <libavfilter/buffersink.h>
#include <libavutil/mem.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>
#include <libavutil/hwcontext_vaapi.h>

int vano_va_source(AVFilterGraph *graph, AVFilterContext **src, AVBufferRef **frames,
                   const char *node, int width, int height, int fps) {
    AVBufferRef *device = NULL;
    int rc = av_hwdevice_ctx_create(&device, AV_HWDEVICE_TYPE_VAAPI, node, NULL, 0);
    if (rc < 0) return rc;
    *frames = av_hwframe_ctx_alloc(device);
    av_buffer_unref(&device);
    if (!*frames) return AVERROR(ENOMEM);
    AVHWFramesContext *ctx = (void *)(*frames)->data;
    ctx->format = AV_PIX_FMT_VAAPI;
    ctx->sw_format = AV_PIX_FMT_BGRA;
    ctx->width = width;
    ctx->height = height;
    rc = av_hwframe_ctx_init(*frames);
    if (rc < 0) return rc;

    const AVFilter *filter = avfilter_get_by_name("buffer");
    if (!filter) return AVERROR_FILTER_NOT_FOUND;
    *src = avfilter_graph_alloc_filter(graph, filter, "buffer");
    if (!*src) return AVERROR(ENOMEM);
    AVBufferSrcParameters *p = av_buffersrc_parameters_alloc();
    if (!p) return AVERROR(ENOMEM);
    p->format = ctx->format;
    p->width = width;
    p->height = height;
    p->time_base = (AVRational){1, fps};
    p->sample_aspect_ratio = (AVRational){1, 1};
    p->hw_frames_ctx = *frames;
    rc = av_buffersrc_parameters_set(*src, p);
    av_free(p);
    return rc < 0 ? rc : avfilter_init_str(*src, NULL);
}

// El cuarto byte de AR24 (BGRA en memoria) se descarta al convertir a YUV.
// Solo se acepta un plano lineal sin desplazamiento. PipeWire conserva el FD.
static int import_dma(AVFrame *va, AVBufferRef *frames, int fd, int pitch) {
    AVHWFramesContext *ctx = (void *)frames->data;
    off_t size = lseek(fd, 0, SEEK_END);
    if (size < 0 || lseek(fd, 0, SEEK_SET) < 0 || pitch < ctx->width * 4 ||
        size < (off_t)pitch * ctx->height || size > UINT32_MAX) return AVERROR(EINVAL);
    struct pollfd fence = { .fd = fd, .events = POLLIN };
    if (poll(&fence, 1, 50) != 1 || fence.revents != POLLIN) return AVERROR(EAGAIN);
    AVFrame *drm = av_frame_alloc();
    if (!drm) return AVERROR(ENOMEM);
    drm->format = AV_PIX_FMT_DRM_PRIME;
    drm->width = ctx->width;
    drm->height = ctx->height;
    drm->buf[0] = av_buffer_allocz(sizeof(AVDRMFrameDescriptor));
    va->format = AV_PIX_FMT_VAAPI;
    va->hw_frames_ctx = av_buffer_ref(frames);
    int rc = AVERROR(ENOMEM);
    if (drm->buf[0] && va->hw_frames_ctx) {
        drm->data[0] = drm->buf[0]->data;
        AVDRMFrameDescriptor *desc = (void *)drm->data[0];
        desc->nb_objects = desc->nb_layers = desc->layers[0].nb_planes = 1;
        desc->objects[0].fd = fd;
        desc->objects[0].size = size;
        desc->layers[0].format = MKTAG('A', 'R', '2', '4');
        desc->layers[0].planes[0].pitch = pitch;
        rc = av_hwframe_map(va, drm, AV_HWFRAME_MAP_READ | AV_HWFRAME_MAP_DIRECT);
    }
    av_frame_free(&drm);
    return rc;
}

int vano_va_convert(AVBufferRef *frames, AVFilterContext *src, AVFilterContext *sink,
                    AVFrame *dst, const AVFrame *pixels, int fd, int pitch) {
    AVFrame *va = av_frame_alloc();
    if (!va) return AVERROR(ENOMEM);
    int rc;
    if (pixels) {
        rc = av_hwframe_get_buffer(frames, va, 0);
        if (rc >= 0) rc = av_hwframe_transfer_data(va, pixels, 0);
    } else {
        rc = import_dma(va, frames, fd, pitch);
    }
    if (rc >= 0) rc = av_buffersrc_write_frame(src, va);
    if (rc >= 0) {
        av_frame_unref(dst);
        rc = av_buffersink_get_frame(sink, dst);
    }
    if (rc >= 0 && !pixels) {
        AVHWFramesContext *ctx = (void *)frames->data;
        AVVAAPIDeviceContext *dev = ctx->device_ctx->hwctx;
        if (vaSyncSurface(dev->display, (VASurfaceID)(uintptr_t)dst->data[3]))
            rc = AVERROR(EIO);
    }
    av_frame_free(&va);
    return rc;
}
