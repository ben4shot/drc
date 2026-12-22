#define _GNU_SOURCE
#include <linux/input-event-codes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <errno.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>

#include "wlr-virtual-pointer-unstable-v1-client-protocol.h"

#define MAX_VP_OUTPUTS 16

typedef struct {
    struct wl_display* dpy;
    struct wl_registry* reg;
    struct zwlr_virtual_pointer_manager_v1* mgr;
    uint32_t mgr_ver;
    struct zwlr_virtual_pointer_v1* ptr;
    struct {
        struct wl_output* out;
        char name[64];
    } outputs[MAX_VP_OUTPUTS];
    int n_outputs;
    bool down;
    bool dead;
} WlPointer;

static uint32_t now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint32_t)(ts.tv_sec * 1000u + ts.tv_nsec / 1000000u);
}

static void vp_out_geom(void* d, struct wl_output* o, int32_t x, int32_t y, int32_t pw, int32_t ph,
                        int32_t sp, const char* mk, const char* md, int32_t tr) {
    (void)d; (void)o; (void)x; (void)y; (void)pw; (void)ph; (void)sp; (void)mk; (void)md; (void)tr;
}
static void vp_out_mode(void* d, struct wl_output* o, uint32_t f, int32_t w, int32_t h, int32_t r) {
    (void)d; (void)o; (void)f; (void)w; (void)h; (void)r;
}
static void vp_out_done(void* d, struct wl_output* o) { (void)d; (void)o; }
static void vp_out_scale(void* d, struct wl_output* o, int32_t s) { (void)d; (void)o; (void)s; }
static void vp_out_name(void* d, struct wl_output* o, const char* name) {
    WlPointer* p = (WlPointer*)d;
    for (int i = 0; i < p->n_outputs; ++i) {
        if (p->outputs[i].out == o) {
            snprintf(p->outputs[i].name, sizeof(p->outputs[i].name), "%s", name ? name : "");
        }
    }
}
static void vp_out_desc(void* d, struct wl_output* o, const char* desc) { (void)d; (void)o; (void)desc; }

static const struct wl_output_listener kVpOutListener = {
    .geometry = vp_out_geom,
    .mode = vp_out_mode,
    .done = vp_out_done,
    .scale = vp_out_scale,
    .name = vp_out_name,
    .description = vp_out_desc,
};

static void vp_reg_global(void* d, struct wl_registry* reg, uint32_t id, const char* iface, uint32_t ver) {
    WlPointer* p = (WlPointer*)d;
    if (strcmp(iface, zwlr_virtual_pointer_manager_v1_interface.name) == 0) {
        p->mgr_ver = ver < 2 ? ver : 2;
        p->mgr = wl_registry_bind(reg, id, &zwlr_virtual_pointer_manager_v1_interface, p->mgr_ver);
    } else if (strcmp(iface, wl_output_interface.name) == 0 && ver >= 4 && p->n_outputs < MAX_VP_OUTPUTS) {
        p->outputs[p->n_outputs].out = wl_registry_bind(reg, id, &wl_output_interface, 4);
        p->outputs[p->n_outputs].name[0] = '\0';
        wl_output_add_listener(p->outputs[p->n_outputs].out, &kVpOutListener, p);
        p->n_outputs++;
    }
}
static void vp_reg_remove(void* d, struct wl_registry* r, uint32_t id) { (void)d; (void)r; (void)id; }

static const struct wl_registry_listener kVpRegListener = {
    .global = vp_reg_global,
    .global_remove = vp_reg_remove,
};

WlPointer* wl_pointer_open(const char* output_name) {
    WlPointer* p = (WlPointer*)calloc(1, sizeof(WlPointer));
    if (!p) return NULL;
    p->dpy = wl_display_connect(getenv("DRC_PUNTERO_DISPLAY"));   // sin definir: el de WAYLAND_DISPLAY
    if (!p->dpy) { free(p); return NULL; }

    p->reg = wl_display_get_registry(p->dpy);
    wl_registry_add_listener(p->reg, &kVpRegListener, p);
    wl_display_roundtrip(p->dpy);
    if (!p->mgr) {
        wl_registry_destroy(p->reg);
        wl_display_disconnect(p->dpy);
        free(p);
        return NULL;
    }
    wl_display_roundtrip(p->dpy);

    struct wl_output* target = NULL;
    if (output_name && output_name[0]) {
        for (int i = 0; i < p->n_outputs; ++i) {
            if (strcmp(p->outputs[i].name, output_name) == 0) {
                target = p->outputs[i].out;
                break;
            }
        }
    }
    if (target && p->mgr_ver >= 2) {
        p->ptr = zwlr_virtual_pointer_manager_v1_create_virtual_pointer_with_output(p->mgr, NULL, target);
    } else {
        p->ptr = zwlr_virtual_pointer_manager_v1_create_virtual_pointer(p->mgr, NULL);
    }
    wl_display_roundtrip(p->dpy);
    return p;
}

// wl_display_flush no marca error en la conexión con EPIPE: se anota aquí.
static void vp_flush(WlPointer* p) {
    if (wl_display_flush(p->dpy) < 0 && errno != EAGAIN) p->dead = true;
}

int wl_pointer_dead(WlPointer* p) {
    if (!p || !p->dpy) return 1;
    return p->dead || wl_display_get_error(p->dpy) != 0;
}

void wl_pointer_update(WlPointer* p, int pressed, uint32_t x, uint32_t y, uint32_t extent_x, uint32_t extent_y) {
    if (!p || !p->ptr || p->dead) return;
    bool want_down = pressed != 0;
    uint32_t t = now_ms();
    if (want_down) {
        zwlr_virtual_pointer_v1_motion_absolute(p->ptr, t, x, y, extent_x, extent_y);
        zwlr_virtual_pointer_v1_frame(p->ptr);
        if (!p->down) {
            // Dejar que el compositor mueva el foco antes del clic (como touch2pointer.c)
            if (wl_display_roundtrip(p->dpy) < 0) { p->dead = true; return; }
            usleep(12000);
            zwlr_virtual_pointer_v1_button(p->ptr, now_ms(), BTN_LEFT, WL_POINTER_BUTTON_STATE_PRESSED);
            zwlr_virtual_pointer_v1_frame(p->ptr);
            p->down = true;
        }
        vp_flush(p);
    } else if (p->down) {
        zwlr_virtual_pointer_v1_button(p->ptr, t, BTN_LEFT, WL_POINTER_BUTTON_STATE_RELEASED);
        zwlr_virtual_pointer_v1_frame(p->ptr);
        vp_flush(p);
        p->down = false;
    }
}

void wl_pointer_close(WlPointer* p) {
    if (!p) return;
    if (p->ptr && p->down && !p->dead) {
        zwlr_virtual_pointer_v1_button(p->ptr, now_ms(), BTN_LEFT, WL_POINTER_BUTTON_STATE_RELEASED);
        zwlr_virtual_pointer_v1_frame(p->ptr);
        wl_display_flush(p->dpy);
    }
    if (p->ptr) zwlr_virtual_pointer_v1_destroy(p->ptr);
    if (p->mgr) zwlr_virtual_pointer_manager_v1_destroy(p->mgr);
    if (p->reg) wl_registry_destroy(p->reg);
    if (p->dpy) wl_display_disconnect(p->dpy);
    free(p);
}
