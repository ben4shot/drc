#include <pipewire/pipewire.h>
#include <spa/param/audio/format-utils.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef void (*PwAudioCb)(const int16_t* samples, size_t count, void* user_data);

typedef struct {
    struct pw_main_loop* loop;
    struct pw_stream* stream;
    struct spa_hook listener;
    PwAudioCb cb;
    void* user_data;
} PwCapture;

static void on_process(void* userdata) {
    PwCapture* cap = (PwCapture*)userdata;
    struct pw_buffer* b = pw_stream_dequeue_buffer(cap->stream);
    if (!b) return;

    struct spa_buffer* buf = b->buffer;
    if (buf->n_datas > 0 && buf->datas[0].data && buf->datas[0].chunk) {
        uint32_t offset = buf->datas[0].chunk->offset;
        uint32_t size = buf->datas[0].chunk->size;
        if (size >= 2) {
            const int16_t* pcm = (const int16_t*)((const uint8_t*)buf->datas[0].data + offset);
            cap->cb(pcm, size / sizeof(int16_t), cap->user_data);
        }
    }
    pw_stream_queue_buffer(cap->stream, b);
}

static const struct pw_stream_events kStreamEvents = {
    PW_VERSION_STREAM_EVENTS,
    .process = on_process,
};

PwCapture* pw_capture_start(const char* target, PwAudioCb cb, void* user_data) {
    if (!cb) return NULL;
    pw_init(NULL, NULL);

    PwCapture* cap = (PwCapture*)calloc(1, sizeof(PwCapture));
    if (!cap) return NULL;
    cap->cb = cb;
    cap->user_data = user_data;

    cap->loop = pw_main_loop_new(NULL);
    if (!cap->loop) {
        free(cap);
        return NULL;
    }

    struct pw_properties* props = pw_properties_new(
        PW_KEY_MEDIA_TYPE, "Audio",
        PW_KEY_MEDIA_CATEGORY, "Capture",
        PW_KEY_MEDIA_ROLE, "Music",
        PW_KEY_STREAM_CAPTURE_SINK, "true",
        PW_KEY_NODE_DONT_RECONNECT, "true",
        PW_KEY_NODE_LATENCY, "480/48000",
        PW_KEY_APP_NAME, "drcd",
        NULL
    );
    if (target && target[0]) {
        pw_properties_set(props, PW_KEY_TARGET_OBJECT, target);
    }

    cap->stream = pw_stream_new_simple(
        pw_main_loop_get_loop(cap->loop),
        "drcd-audio",
        props,
        &kStreamEvents,
        cap
    );
    if (!cap->stream) {
        pw_main_loop_destroy(cap->loop);
        free(cap);
        return NULL;
    }

    uint8_t pod_buf[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod_buf, sizeof(pod_buf));
    struct spa_audio_info_raw info = SPA_AUDIO_INFO_RAW_INIT(
        .format = SPA_AUDIO_FORMAT_S16_LE,
        .channels = 2,
        .rate = 48000
    );
    const struct spa_pod* params[1];
    params[0] = spa_format_audio_raw_build(&b, SPA_PARAM_EnumFormat, &info);

    int res = pw_stream_connect(
        cap->stream,
        PW_DIRECTION_INPUT,
        PW_ID_ANY,
        PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_RT_PROCESS,
        params, 1
    );
    if (res < 0) {
        fprintf(stderr, "[drcd/pw] pw_stream_connect failed: %d\n", res);
        pw_stream_destroy(cap->stream);
        pw_main_loop_destroy(cap->loop);
        free(cap);
        return NULL;
    }
    return cap;
}

void pw_capture_run(PwCapture* cap) {
    if (cap && cap->loop) {
        pw_main_loop_run(cap->loop);
    }
}

void pw_capture_stop(PwCapture* cap) {
    if (cap && cap->loop) {
        pw_main_loop_quit(cap->loop);
    }
}

void pw_capture_free(PwCapture* cap) {
    if (!cap) return;
    if (cap->stream) pw_stream_destroy(cap->stream);
    if (cap->loop) pw_main_loop_destroy(cap->loop);
    free(cap);
}
