// ABI de videodev2. El descriptor pertenece al File de Rust.
#include <errno.h>
#include <linux/videodev2.h>
#include <string.h>
#include <sys/ioctl.h>

// V4L2_EVENT_PRI_CLIENT_USAGE de v4l2loopback 0.15.
#define CLIENT_USAGE 0x10e00001

int vano_camera_init(int fd) {
    struct v4l2_capability caps = {0};
    if (ioctl(fd, VIDIOC_QUERYCAP, &caps) < 0) return -1;
    if (strcmp((char *)caps.card, "Vano") ||
        !(caps.device_caps & V4L2_CAP_VIDEO_OUTPUT) ||
        (caps.device_caps & V4L2_CAP_VIDEO_CAPTURE)) {
        errno = ENODEV;
        return -1;
    }
    struct v4l2_event_subscription usage = {
        .type = CLIENT_USAGE, .flags = V4L2_EVENT_SUB_FL_SEND_INITIAL
    };
    if (ioctl(fd, VIDIOC_SUBSCRIBE_EVENT, &usage) < 0) return -1;
    struct v4l2_format fmt = {
        .type = V4L2_BUF_TYPE_VIDEO_OUTPUT,
        .fmt.pix = {
            .width = 640, .height = 480, .pixelformat = V4L2_PIX_FMT_YUV420,
            .field = V4L2_FIELD_NONE, .colorspace = V4L2_COLORSPACE_SMPTE170M
        }
    };
    if (ioctl(fd, VIDIOC_S_FMT, &fmt) < 0) return -1;
    if (fmt.fmt.pix.width != 640 || fmt.fmt.pix.height != 480 ||
        fmt.fmt.pix.pixelformat != V4L2_PIX_FMT_YUV420 ||
        fmt.fmt.pix.sizeimage != 640 * 480 * 3 / 2) {
        errno = EINVAL;
        return -1;
    }
    return 0;
}

int vano_camera_event(int fd) {
    struct v4l2_event event = {0};
    if (ioctl(fd, VIDIOC_DQEVENT, &event) < 0)
        return (errno == EAGAIN || errno == ENOENT) ? 0 : -1;
    return event.u.data[0] ? 1 : 2;
}
