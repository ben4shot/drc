#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#include <wayland-client.h>
#include <drm/drm_fourcc.h>
#include <gbm.h>
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <GLES2/gl2ext.h>

#include "wlr-screencopy-unstable-v1-client-protocol.h"
#include "linux-dmabuf-v1-client-protocol.h"

#define DRC_W 854
#define DRC_H 480
#define DRC_UV_W (DRC_W / 2)
#define DRC_UV_H (DRC_H / 2)
#define DRC_YUV_SIZE (DRC_W * DRC_H + 2 * DRC_UV_W * DRC_UV_H)

typedef struct {
    struct wl_output* output;
    uint32_t name_id;
    char name[64];
} OutputInfo;

typedef struct {
    int drm_fd;
    struct gbm_device* gbm;
    EGLDisplay egl_dpy;
    EGLContext egl_ctx;
    PFNEGLCREATEIMAGEKHRPROC create_image;
    PFNEGLDESTROYIMAGEKHRPROC destroy_image;
    PFNGLEGLIMAGETARGETTEXTURE2DOESPROC image_target_tex;

    GLuint prog_y, prog_u, prog_v;
    GLint loc_y_yinv, loc_y_swap;
    GLint loc_u_yinv, loc_u_swap;
    GLint loc_v_yinv, loc_v_swap;
    GLuint fbo_y, fbo_u, fbo_v;
    GLuint tex_y, tex_u, tex_v;
    GLuint tex_src;
    EGLImageKHR cached_img;
    int cached_fd;
    bool ready;
} GpuConv;

typedef struct {
    struct wl_display* display;
    struct wl_registry* registry;
    struct wl_shm* shm;
    struct zwlr_screencopy_manager_v1* screencopy;
    struct zwp_linux_dmabuf_v1* dmabuf;

    OutputInfo outputs[16];
    int output_count;
    struct wl_output* target_output;
    char target_name[64];
    bool use_damage;
    bool prefer_gpu;

    // Frame state
    bool has_shm;
    uint32_t shm_fmt, shm_w, shm_h, shm_stride;
    bool has_dmabuf;
    uint32_t dma_fmt, dma_w, dma_h;
    bool buffer_done;
    uint32_t flags;
    int frame_state; // 0=pending, 1=ready, -1=failed

    // Reusable SHM buffer
    struct wl_buffer* shm_buf;
    void* shm_data;
    size_t shm_size;
    int shm_fd;

    // Reusable DMABUF buffer
    struct gbm_bo* bo;
    struct wl_buffer* dma_buf;
    int dma_fd;
    uint32_t dma_stride;
    uint32_t dma_alloc_w, dma_alloc_h, dma_alloc_fmt;

    GpuConv gpu;
} WlCapture;

static const char* kVertSrc =
    "#version 300 es\n"
    "uniform int u_y_invert;\n"
    "out vec2 v_uv;\n"
    "void main() {\n"
    "  vec2 p = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);\n"
    "  vec2 uv = 0.5 * (p + 1.0);\n"
    "  if (u_y_invert != 0) uv.y = 1.0 - uv.y;\n"
    "  v_uv = uv;\n"
    "  gl_Position = vec4(p, 0.0, 1.0);\n"
    "}\n";

static const char* kFragY =
    "#version 300 es\n"
    "#extension GL_OES_EGL_image_external_essl3 : require\n"
    "precision mediump float;\n"
    "uniform samplerExternalOES u_tex;\n"
    "uniform int u_swap_rb;\n"
    "in vec2 v_uv;\n"
    "out float o_y;\n"
    "void main() {\n"
    "  vec3 c = texture(u_tex, v_uv).rgb;\n"
    "  if (u_swap_rb != 0) c = c.bgr;\n"
    "  o_y = (16.0 + 65.481 * c.r + 128.553 * c.g + 24.966 * c.b) / 255.0;\n"
    "}\n";

static const char* kFragU =
    "#version 300 es\n"
    "#extension GL_OES_EGL_image_external_essl3 : require\n"
    "precision mediump float;\n"
    "uniform samplerExternalOES u_tex;\n"
    "uniform int u_swap_rb;\n"
    "in vec2 v_uv;\n"
    "out float o_u;\n"
    "void main() {\n"
    "  vec3 c = texture(u_tex, v_uv).rgb;\n"
    "  if (u_swap_rb != 0) c = c.bgr;\n"
    "  o_u = (128.0 - 37.797 * c.r - 74.203 * c.g + 112.000 * c.b) / 255.0;\n"
    "}\n";

static const char* kFragV =
    "#version 300 es\n"
    "#extension GL_OES_EGL_image_external_essl3 : require\n"
    "precision mediump float;\n"
    "uniform samplerExternalOES u_tex;\n"
    "uniform int u_swap_rb;\n"
    "in vec2 v_uv;\n"
    "out float o_v;\n"
    "void main() {\n"
    "  vec3 c = texture(u_tex, v_uv).rgb;\n"
    "  if (u_swap_rb != 0) c = c.bgr;\n"
    "  o_v = (128.0 + 112.000 * c.r - 93.786 * c.g - 18.214 * c.b) / 255.0;\n"
    "}\n";

static GLuint compile_shader(GLenum type, const char* src) {
    GLuint s = glCreateShader(type);
    glShaderSource(s, 1, &src, NULL);
    glCompileShader(s);
    GLint ok = 0;
    glGetShaderiv(s, GL_COMPILE_STATUS, &ok);
    if (!ok) {
        char log[512];
        glGetShaderInfoLog(s, sizeof(log), NULL, log);
        fprintf(stderr, "[drcd/gpu] shader error: %s\n", log);
        glDeleteShader(s);
        return 0;
    }
    return s;
}

static GLuint link_program(const char* vsrc, const char* fsrc) {
    GLuint vs = compile_shader(GL_VERTEX_SHADER, vsrc);
    GLuint fs = compile_shader(GL_FRAGMENT_SHADER, fsrc);
    if (!vs || !fs) {
        if (vs) glDeleteShader(vs);
        if (fs) glDeleteShader(fs);
        return 0;
    }
    GLuint p = glCreateProgram();
    glAttachShader(p, vs);
    glAttachShader(p, fs);
    glLinkProgram(p);
    glDeleteShader(vs);
    glDeleteShader(fs);
    GLint ok = 0;
    glGetProgramiv(p, GL_LINK_STATUS, &ok);
    if (!ok) {
        glDeleteProgram(p);
        return 0;
    }
    return p;
}

static bool make_r8_fbo(int w, int h, GLuint* fbo, GLuint* tex) {
    glGenTextures(1, tex);
    glBindTexture(GL_TEXTURE_2D, *tex);
    glTexImage2D(GL_TEXTURE_2D, 0, GL_R8, w, h, 0, GL_RED, GL_UNSIGNED_BYTE, NULL);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);

    glGenFramebuffers(1, fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, *fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, *tex, 0);
    bool ok = (glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE);
    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    return ok;
}

static bool gpu_init(GpuConv* g) {
    memset(g, 0, sizeof(*g));
    g->drm_fd = -1;
    const char* nodes[] = {"/dev/dri/renderD128", "/dev/dri/renderD129", NULL};
    for (int i = 0; nodes[i]; ++i) {
        int fd = open(nodes[i], O_RDWR | O_CLOEXEC);
        if (fd >= 0) {
            g->drm_fd = fd;
            break;
        }
    }
    if (g->drm_fd < 0) return false;

    g->gbm = gbm_create_device(g->drm_fd);
    if (!g->gbm) goto fail;

    PFNEGLGETPLATFORMDISPLAYEXTPROC get_dpy =
        (PFNEGLGETPLATFORMDISPLAYEXTPROC)eglGetProcAddress("eglGetPlatformDisplayEXT");
    if (get_dpy) {
        g->egl_dpy = get_dpy(EGL_PLATFORM_GBM_KHR, g->gbm, NULL);
    } else {
        g->egl_dpy = eglGetDisplay((EGLNativeDisplayType)g->gbm);
    }
    if (g->egl_dpy == EGL_NO_DISPLAY) goto fail;
    if (!eglInitialize(g->egl_dpy, NULL, NULL)) goto fail;
    if (!eglBindAPI(EGL_OPENGL_ES_API)) goto fail;

    static const EGLint cfg_attr[] = {
        EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
        EGL_NONE
    };
    EGLConfig cfg;
    EGLint ncfg = 0;
    if (!eglChooseConfig(g->egl_dpy, cfg_attr, &cfg, 1, &ncfg) || ncfg < 1) {
        // surfaceless configless fallback
        cfg = NULL;
    }
    static const EGLint ctx_attr[] = {
        EGL_CONTEXT_CLIENT_VERSION, 3,
        EGL_NONE
    };
    g->egl_ctx = eglCreateContext(g->egl_dpy, cfg, EGL_NO_CONTEXT, ctx_attr);
    if (g->egl_ctx == EGL_NO_CONTEXT) goto fail;
    if (!eglMakeCurrent(g->egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, g->egl_ctx)) goto fail;

    g->create_image = (PFNEGLCREATEIMAGEKHRPROC)eglGetProcAddress("eglCreateImageKHR");
    g->destroy_image = (PFNEGLDESTROYIMAGEKHRPROC)eglGetProcAddress("eglDestroyImageKHR");
    g->image_target_tex = (PFNGLEGLIMAGETARGETTEXTURE2DOESPROC)eglGetProcAddress("glEGLImageTargetTexture2DOES");
    if (!g->create_image || !g->destroy_image || !g->image_target_tex) goto fail;

    g->prog_y = link_program(kVertSrc, kFragY);
    g->prog_u = link_program(kVertSrc, kFragU);
    g->prog_v = link_program(kVertSrc, kFragV);
    if (!g->prog_y || !g->prog_u || !g->prog_v) goto fail;

    glUseProgram(g->prog_y);
    glUniform1i(glGetUniformLocation(g->prog_y, "u_tex"), 0);
    g->loc_y_yinv = glGetUniformLocation(g->prog_y, "u_y_invert");
    g->loc_y_swap = glGetUniformLocation(g->prog_y, "u_swap_rb");

    glUseProgram(g->prog_u);
    glUniform1i(glGetUniformLocation(g->prog_u, "u_tex"), 0);
    g->loc_u_yinv = glGetUniformLocation(g->prog_u, "u_y_invert");
    g->loc_u_swap = glGetUniformLocation(g->prog_u, "u_swap_rb");

    glUseProgram(g->prog_v);
    glUniform1i(glGetUniformLocation(g->prog_v, "u_tex"), 0);
    g->loc_v_yinv = glGetUniformLocation(g->prog_v, "u_y_invert");
    g->loc_v_swap = glGetUniformLocation(g->prog_v, "u_swap_rb");

    g->cached_img = EGL_NO_IMAGE_KHR;
    g->cached_fd = -1;

    if (!make_r8_fbo(DRC_W, DRC_H, &g->fbo_y, &g->tex_y)) goto fail;
    if (!make_r8_fbo(DRC_UV_W, DRC_UV_H, &g->fbo_u, &g->tex_u)) goto fail;
    if (!make_r8_fbo(DRC_UV_W, DRC_UV_H, &g->fbo_v, &g->tex_v)) goto fail;

    glGenTextures(1, &g->tex_src);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, g->tex_src);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
    glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
    glPixelStorei(GL_PACK_ALIGNMENT, 1);

    g->ready = true;
    fprintf(stderr, "[drcd/gpu] EGL/GLES3 dmabuf->YUV420p listo en GPU\n");
    return true;

fail:
    if (g->egl_dpy && g->egl_ctx) eglDestroyContext(g->egl_dpy, g->egl_ctx);
    if (g->egl_dpy) eglTerminate(g->egl_dpy);
    if (g->gbm) gbm_device_destroy(g->gbm);
    if (g->drm_fd >= 0) close(g->drm_fd);
    memset(g, 0, sizeof(*g));
    g->drm_fd = -1;
    return false;
}

static void gpu_invalidate_img(GpuConv* g) {
    if (g->ready && g->cached_img != EGL_NO_IMAGE_KHR) {
        g->destroy_image(g->egl_dpy, g->cached_img);
        g->cached_img = EGL_NO_IMAGE_KHR;
    }
    g->cached_fd = -1;
}

static void gpu_destroy(GpuConv* g) {
    if (!g->ready) return;
    eglMakeCurrent(g->egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, g->egl_ctx);
    gpu_invalidate_img(g);
    if (g->prog_y) glDeleteProgram(g->prog_y);
    if (g->prog_u) glDeleteProgram(g->prog_u);
    if (g->prog_v) glDeleteProgram(g->prog_v);
    if (g->fbo_y) glDeleteFramebuffers(1, &g->fbo_y);
    if (g->fbo_u) glDeleteFramebuffers(1, &g->fbo_u);
    if (g->fbo_v) glDeleteFramebuffers(1, &g->fbo_v);
    if (g->tex_y) glDeleteTextures(1, &g->tex_y);
    if (g->tex_u) glDeleteTextures(1, &g->tex_u);
    if (g->tex_v) glDeleteTextures(1, &g->tex_v);
    if (g->tex_src) glDeleteTextures(1, &g->tex_src);
    eglMakeCurrent(g->egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    eglDestroyContext(g->egl_dpy, g->egl_ctx);
    eglTerminate(g->egl_dpy);
    gbm_device_destroy(g->gbm);
    close(g->drm_fd);
    g->ready = false;
}

static bool gpu_convert_dmabuf(GpuConv* g, int fd, uint32_t fmt, uint32_t w, uint32_t h,
                               uint32_t stride, bool y_invert, uint8_t* out_yuv) {
    if (!g->ready) return false;
    if (g->cached_img == EGL_NO_IMAGE_KHR || g->cached_fd != fd) {
        gpu_invalidate_img(g);
        EGLint attrs[] = {
            EGL_WIDTH, (EGLint)w,
            EGL_HEIGHT, (EGLint)h,
            EGL_LINUX_DRM_FOURCC_EXT, (EGLint)fmt,
            EGL_DMA_BUF_PLANE0_FD_EXT, fd,
            EGL_DMA_BUF_PLANE0_OFFSET_EXT, 0,
            EGL_DMA_BUF_PLANE0_PITCH_EXT, (EGLint)stride,
            EGL_NONE
        };
        g->cached_img = g->create_image(g->egl_dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attrs);
        if (g->cached_img == EGL_NO_IMAGE_KHR) return false;
        g->cached_fd = fd;
    }

    glActiveTexture(GL_TEXTURE0);
    glBindTexture(GL_TEXTURE_EXTERNAL_OES, g->tex_src);
    g->image_target_tex(GL_TEXTURE_EXTERNAL_OES, g->cached_img);

    int swap_rb = 0; // EGL dmabuf import already maps XRGB8888/XBGR8888 to RGB channels correctly
    int yinv = y_invert ? 1 : 0;

    // Y plane
    glBindFramebuffer(GL_FRAMEBUFFER, g->fbo_y);
    glViewport(0, 0, DRC_W, DRC_H);
    glUseProgram(g->prog_y);
    glUniform1i(g->loc_y_yinv, yinv);
    glUniform1i(g->loc_y_swap, swap_rb);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    glReadPixels(0, 0, DRC_W, DRC_H, GL_RED, GL_UNSIGNED_BYTE, out_yuv);

    // U plane
    glBindFramebuffer(GL_FRAMEBUFFER, g->fbo_u);
    glViewport(0, 0, DRC_UV_W, DRC_UV_H);
    glUseProgram(g->prog_u);
    glUniform1i(g->loc_u_yinv, yinv);
    glUniform1i(g->loc_u_swap, swap_rb);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    glReadPixels(0, 0, DRC_UV_W, DRC_UV_H, GL_RED, GL_UNSIGNED_BYTE, out_yuv + DRC_W * DRC_H);

    // V plane
    glBindFramebuffer(GL_FRAMEBUFFER, g->fbo_v);
    glViewport(0, 0, DRC_UV_W, DRC_UV_H);
    glUseProgram(g->prog_v);
    glUniform1i(g->loc_v_yinv, yinv);
    glUniform1i(g->loc_v_swap, swap_rb);
    glDrawArrays(GL_TRIANGLES, 0, 3);
    glReadPixels(0, 0, DRC_UV_W, DRC_UV_H, GL_RED, GL_UNSIGNED_BYTE,
                 out_yuv + DRC_W * DRC_H + DRC_UV_W * DRC_UV_H);

    glBindFramebuffer(GL_FRAMEBUFFER, 0);
    return true;
}

// --- Wayland output & registry listeners ---
static void out_geometry(void* d, struct wl_output* o, int32_t x, int32_t y, int32_t pw, int32_t ph,
                         int32_t sub, const char* make, const char* model, int32_t tr) {
    (void)d; (void)o; (void)x; (void)y; (void)pw; (void)ph; (void)sub; (void)make; (void)model; (void)tr;
}
static void out_mode(void* d, struct wl_output* o, uint32_t f, int32_t w, int32_t h, int32_t r) {
    (void)d; (void)o; (void)f; (void)w; (void)h; (void)r;
}
static void out_done(void* d, struct wl_output* o) { (void)d; (void)o; }
static void out_scale(void* d, struct wl_output* o, int32_t f) { (void)d; (void)o; (void)f; }
static void out_name(void* d, struct wl_output* o, const char* name) {
    WlCapture* c = (WlCapture*)d;
    for (int i = 0; i < c->output_count; ++i) {
        if (c->outputs[i].output == o) {
            snprintf(c->outputs[i].name, sizeof(c->outputs[i].name), "%s", name ? name : "");
            if (c->target_name[0] && strcmp(c->outputs[i].name, c->target_name) == 0) {
                c->target_output = o;
            }
        }
    }
}
static void out_desc(void* d, struct wl_output* o, const char* desc) { (void)d; (void)o; (void)desc; }

static const struct wl_output_listener kOutListener = {
    .geometry = out_geometry,
    .mode = out_mode,
    .done = out_done,
    .scale = out_scale,
    .name = out_name,
    .description = out_desc,
};

static void reg_global(void* d, struct wl_registry* reg, uint32_t id, const char* iface, uint32_t ver) {
    WlCapture* c = (WlCapture*)d;
    if (strcmp(iface, wl_shm_interface.name) == 0) {
        c->shm = wl_registry_bind(reg, id, &wl_shm_interface, 1);
    } else if (strcmp(iface, zwlr_screencopy_manager_v1_interface.name) == 0) {
        uint32_t v = ver < 3 ? ver : 3;
        c->screencopy = wl_registry_bind(reg, id, &zwlr_screencopy_manager_v1_interface, v);
    } else if (strcmp(iface, zwp_linux_dmabuf_v1_interface.name) == 0) {
        uint32_t v = ver < 3 ? ver : 3;
        c->dmabuf = wl_registry_bind(reg, id, &zwp_linux_dmabuf_v1_interface, v);
    } else if (strcmp(iface, wl_output_interface.name) == 0 && c->output_count < 16) {
        uint32_t v = ver < 4 ? ver : 4;
        struct wl_output* o = wl_registry_bind(reg, id, &wl_output_interface, v);
        OutputInfo* info = &c->outputs[c->output_count++];
        memset(info, 0, sizeof(*info));
        info->output = o;
        info->name_id = id;
        wl_output_add_listener(o, &kOutListener, c);
    }
}
static void reg_remove(void* d, struct wl_registry* r, uint32_t id) { (void)d; (void)r; (void)id; }

static const struct wl_registry_listener kRegListener = {
    .global = reg_global,
    .global_remove = reg_remove,
};

// --- Screencopy frame listener ---
static void sc_buffer(void* d, struct zwlr_screencopy_frame_v1* f, uint32_t fmt, uint32_t w, uint32_t h, uint32_t stride) {
    (void)f;
    WlCapture* c = (WlCapture*)d;
    c->has_shm = true;
    c->shm_fmt = fmt;
    c->shm_w = w;
    c->shm_h = h;
    c->shm_stride = stride;
}
static void sc_flags(void* d, struct zwlr_screencopy_frame_v1* f, uint32_t flags) {
    (void)f;
    ((WlCapture*)d)->flags = flags;
}
static void sc_ready(void* d, struct zwlr_screencopy_frame_v1* f, uint32_t hi, uint32_t lo, uint32_t ns) {
    (void)f; (void)hi; (void)lo; (void)ns;
    ((WlCapture*)d)->frame_state = 1;
}
static void sc_failed(void* d, struct zwlr_screencopy_frame_v1* f) {
    (void)f;
    ((WlCapture*)d)->frame_state = -1;
}
static void sc_damage(void* d, struct zwlr_screencopy_frame_v1* f, uint32_t x, uint32_t y, uint32_t w, uint32_t h) {
    (void)d; (void)f; (void)x; (void)y; (void)w; (void)h;
}
static void sc_linux_dmabuf(void* d, struct zwlr_screencopy_frame_v1* f, uint32_t fmt, uint32_t w, uint32_t h) {
    (void)f;
    WlCapture* c = (WlCapture*)d;
    c->has_dmabuf = true;
    c->dma_fmt = fmt;
    c->dma_w = w;
    c->dma_h = h;
}
static void sc_buffer_done(void* d, struct zwlr_screencopy_frame_v1* f) {
    (void)f;
    ((WlCapture*)d)->buffer_done = true;
}

static const struct zwlr_screencopy_frame_v1_listener kScListener = {
    .buffer = sc_buffer,
    .flags = sc_flags,
    .ready = sc_ready,
    .failed = sc_failed,
    .damage = sc_damage,
    .linux_dmabuf = sc_linux_dmabuf,
    .buffer_done = sc_buffer_done,
};

static bool ensure_shm_buffer(WlCapture* c, uint32_t w, uint32_t h, uint32_t stride, uint32_t fmt) {
    size_t size = (size_t)stride * h;
    if (c->shm_buf && c->shm_size == size) return true;
    if (c->shm_buf) { wl_buffer_destroy(c->shm_buf); c->shm_buf = NULL; }
    if (c->shm_data) { munmap(c->shm_data, c->shm_size); c->shm_data = NULL; }
    if (c->shm_fd >= 0) { close(c->shm_fd); c->shm_fd = -1; }

    int fd = memfd_create("drcd-shm", MFD_CLOEXEC);
    if (fd < 0) return false;
    if (ftruncate(fd, (off_t)size) < 0) { close(fd); return false; }
    void* map = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (map == MAP_FAILED) { close(fd); return false; }

    struct wl_shm_pool* pool = wl_shm_create_pool(c->shm, fd, (int32_t)size);
    c->shm_buf = wl_shm_pool_create_buffer(pool, 0, (int32_t)w, (int32_t)h, (int32_t)stride, fmt);
    wl_shm_pool_destroy(pool);
    c->shm_fd = fd;
    c->shm_data = map;
    c->shm_size = size;
    return c->shm_buf != NULL;
}

static bool ensure_dmabuf(WlCapture* c, uint32_t w, uint32_t h, uint32_t fmt) {
    if (!c->gpu.ready || !c->dmabuf) return false;
    if (c->dma_buf && c->dma_alloc_w == w && c->dma_alloc_h == h && c->dma_alloc_fmt == fmt) {
        return true;
    }
    if (c->dma_buf) { wl_buffer_destroy(c->dma_buf); c->dma_buf = NULL; }
    gpu_invalidate_img(&c->gpu);
    if (c->dma_fd >= 0) { close(c->dma_fd); c->dma_fd = -1; }
    if (c->bo) { gbm_bo_destroy(c->bo); c->bo = NULL; }

    c->bo = gbm_bo_create(c->gpu.gbm, w, h, fmt, GBM_BO_USE_RENDERING | GBM_BO_USE_LINEAR);
    if (!c->bo) {
        c->bo = gbm_bo_create(c->gpu.gbm, w, h, fmt, GBM_BO_USE_RENDERING);
    }
    if (!c->bo) return false;

    c->dma_fd = gbm_bo_get_fd(c->bo);
    c->dma_stride = gbm_bo_get_stride(c->bo);
    if (c->dma_fd < 0) { gbm_bo_destroy(c->bo); c->bo = NULL; return false; }

    struct zwp_linux_buffer_params_v1* params = zwp_linux_dmabuf_v1_create_params(c->dmabuf);
    uint64_t mod = gbm_bo_get_modifier(c->bo);
    zwp_linux_buffer_params_v1_add(params, c->dma_fd, 0, 0, c->dma_stride,
                                   (uint32_t)(mod >> 32), (uint32_t)(mod & 0xffffffffu));
    c->dma_buf = zwp_linux_buffer_params_v1_create_immed(params, (int32_t)w, (int32_t)h, fmt, 0);
    zwp_linux_buffer_params_v1_destroy(params);
    c->dma_alloc_w = w;
    c->dma_alloc_h = h;
    c->dma_alloc_fmt = fmt;
    return c->dma_buf != NULL;
}

WlCapture* wl_capture_open(const char* output_name, int use_damage, int prefer_gpu) {
    WlCapture* c = (WlCapture*)calloc(1, sizeof(WlCapture));
    if (!c) return NULL;
    c->shm_fd = -1;
    c->dma_fd = -1;
    c->gpu.drm_fd = -1;
    c->use_damage = use_damage != 0;
    c->prefer_gpu = prefer_gpu != 0;
    if (output_name) snprintf(c->target_name, sizeof(c->target_name), "%s", output_name);

    c->display = wl_display_connect(NULL);
    if (!c->display) {
        free(c);
        return NULL;
    }
    c->registry = wl_display_get_registry(c->display);
    wl_registry_add_listener(c->registry, &kRegListener, c);
    wl_display_roundtrip(c->display);
    wl_display_roundtrip(c->display);

    if (!c->target_output && c->output_count > 0 && !c->target_name[0]) {
        c->target_output = c->outputs[0].output;
    }
    if (!c->screencopy || !c->target_output) {
        wl_display_disconnect(c->display);
        free(c);
        return NULL;
    }
    if (c->prefer_gpu && c->dmabuf) {
        gpu_init(&c->gpu);
    }
    return c;
}

void wl_capture_close(WlCapture* c) {
    if (!c) return;
    if (c->dma_buf) wl_buffer_destroy(c->dma_buf);
    if (c->dma_fd >= 0) close(c->dma_fd);
    if (c->bo) gbm_bo_destroy(c->bo);
    if (c->shm_buf) wl_buffer_destroy(c->shm_buf);
    if (c->shm_data) munmap(c->shm_data, c->shm_size);
    if (c->shm_fd >= 0) close(c->shm_fd);
    gpu_destroy(&c->gpu);
    if (c->screencopy) zwlr_screencopy_manager_v1_destroy(c->screencopy);
    if (c->dmabuf) zwp_linux_dmabuf_v1_destroy(c->dmabuf);
    if (c->shm) wl_shm_destroy(c->shm);
    if (c->registry) wl_registry_destroy(c->registry);
    if (c->display) wl_display_disconnect(c->display);
    free(c);
}

// Returns:
//   1 = GPU converted directly into out_yuv (DRC_YUV_SIZE bytes)
//   2 = SHM raw buffer ready (out_raw, out_w, out_h, out_stride, out_fmt, out_yinv filled)
//   0 = failed/interrupted
int wl_capture_grab(WlCapture* c, uint8_t* out_yuv,
                    const uint8_t** out_raw, uint32_t* out_w, uint32_t* out_h,
                    uint32_t* out_stride, uint32_t* out_fmt, int* out_yinv) {
    if (!c) return 0;
    c->has_shm = false;
    c->has_dmabuf = false;
    c->buffer_done = false;
    c->flags = 0;
    c->frame_state = 0;

    struct zwlr_screencopy_frame_v1* frame =
        zwlr_screencopy_manager_v1_capture_output(c->screencopy, 1, c->target_output);
    zwlr_screencopy_frame_v1_add_listener(frame, &kScListener, c);

    while (!c->buffer_done && c->frame_state == 0) {
        if (wl_display_dispatch(c->display) < 0) {
            zwlr_screencopy_frame_v1_destroy(frame);
            return 0;
        }
    }
    if (c->frame_state < 0) {
        zwlr_screencopy_frame_v1_destroy(frame);
        return 0;
    }

    bool using_dma = false;
    struct wl_buffer* target_buf = NULL;
    if (c->has_dmabuf && c->gpu.ready && ensure_dmabuf(c, c->dma_w, c->dma_h, c->dma_fmt)) {
        target_buf = c->dma_buf;
        using_dma = true;
    } else if (c->has_shm && ensure_shm_buffer(c, c->shm_w, c->shm_h, c->shm_stride, c->shm_fmt)) {
        target_buf = c->shm_buf;
    } else {
        zwlr_screencopy_frame_v1_destroy(frame);
        return 0;
    }

    if (c->use_damage) {
        zwlr_screencopy_frame_v1_copy_with_damage(frame, target_buf);
    } else {
        zwlr_screencopy_frame_v1_copy(frame, target_buf);
    }

    while (c->frame_state == 0) {
        if (wl_display_dispatch(c->display) < 0) {
            zwlr_screencopy_frame_v1_destroy(frame);
            return 0;
        }
    }
    zwlr_screencopy_frame_v1_destroy(frame);
    if (c->frame_state != 1) return 0;

    int yinv = (c->flags & ZWLR_SCREENCOPY_FRAME_V1_FLAGS_Y_INVERT) ? 1 : 0;
    if (using_dma) {
        if (gpu_convert_dmabuf(&c->gpu, c->dma_fd, c->dma_fmt, c->dma_w, c->dma_h,
                               c->dma_stride, yinv != 0, out_yuv)) {
            return 1;
        }
        return 0;
    }

    *out_raw = (const uint8_t*)c->shm_data;
    *out_w = c->shm_w;
    *out_h = c->shm_h;
    *out_stride = c->shm_stride;
    *out_fmt = c->shm_fmt;
    *out_yinv = yinv;
    return 2;
}
