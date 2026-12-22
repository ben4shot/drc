#include <algorithm>
#include <chrono>
#include <condition_variable>
#include <memory>
#include <mutex>
#include <atomic>
#include <cstdint>
#include <cstring>
#include <sstream>
#include <string>
#include <vector>

#include <drc/input.h>
#include <drc/streamer.h>
#include <drc/video-frame-rate.h>

#include "ctl_fifo.h"
#include "pad_status.h"

extern "C" {

struct DrcBridge {
    drc::Streamer streamer;
    std::atomic<bool> running{true};

    DrcBridge(const char* vid_dst, const char* aud_dst, const char* cmd_dst,
              const char* msg_bind, const char* input_bind, const char* cmd_bind)
        : streamer(vid_dst, aud_dst, cmd_dst, msg_bind, input_bind, cmd_bind) {}
};

struct DrcInputC {
    uint8_t valid;
    uint32_t buttons;
    float left_stick_x;
    float left_stick_y;
    float right_stick_x;
    float right_stick_y;
    uint8_t ts_pressed;
    float ts_x;
    float ts_y;
    float ts_pressure;
    int32_t ts_raw_x;
    int32_t ts_raw_y;
    uint8_t battery_charge;
    uint8_t audio_volume;
    uint8_t power_status;
    int32_t acc[3];    /* orden del paquete; 8192 = 1 g */
    int32_t gyro[3];   /* orden del paquete; ~250 por grado/s */
};

DrcBridge* drc_bridge_new(const char* bind_ip, const char* dest_ip) {
    std::string b = bind_ip ? bind_ip : "0.0.0.0";
    std::string d = dest_ip ? dest_ip : "192.168.1.11";
    return new DrcBridge(
        (d + ":50120").c_str(),
        (d + ":50121").c_str(),
        (d + ":50123").c_str(),
        (b + ":50010").c_str(),
        (b + ":50022").c_str(),
        (b + ":50023").c_str()
    );
}

void drc_bridge_free(DrcBridge* h) {
    delete h;
}

int drc_bridge_start(DrcBridge* h, int fps) {
    if (!h) return 0;
    if (!h->streamer.Start()) return 0;
    if (fps <= 30) {
        h->streamer.SetFrameRate(drc::VideoFrameRate::k29_97Hz);
    } else {
        h->streamer.SetFrameRate(drc::VideoFrameRate::k59_94Hz);
    }
    // Asegurar audio del GamePad activo
    h->streamer.SendPadCommand(5, 0x0a, {0x01}, nullptr);
    drc_stream::LoadVolume();
    return 1;
}

void drc_bridge_stop(DrcBridge* h) {
    if (!h) return;
    h->running.store(false);
    h->streamer.Stop();
}

void drc_bridge_shutdown_pad(DrcBridge* h) {
    if (h) h->streamer.ShutdownPad();
}

void drc_bridge_push_yuv420p(DrcBridge* h, const uint8_t* data, size_t len) {
    if (!h || !data || len == 0) return;
    std::vector<drc::u8> frame(data, data + len);
    h->streamer.PushNativeVidFrame(&frame);
}

void drc_bridge_push_audio(DrcBridge* h, const int16_t* samples, size_t count) {
    if (!h || !samples || count == 0) return;
    std::vector<drc::s16> buf(samples, samples + count);
    drc_stream::ApplyVolume(buf, drc_stream::Volume().load());
    h->streamer.PushAudSamples(buf);
}

void drc_bridge_poll_input(DrcBridge* h, DrcInputC* out) {
    if (!h || !out) return;
    drc::InputData inp;
    h->streamer.PollInput(&inp);
    out->valid = inp.valid ? 1 : 0;
    out->buttons = static_cast<uint32_t>(inp.buttons);
    out->left_stick_x = inp.left_stick_x;
    out->left_stick_y = inp.left_stick_y;
    out->right_stick_x = inp.right_stick_x;
    out->right_stick_y = inp.right_stick_y;
    out->ts_pressed = inp.ts_pressed ? 1 : 0;
    out->ts_x = inp.ts_x;
    out->ts_y = inp.ts_y;
    out->ts_pressure = inp.ts_pressure;
    out->ts_raw_x = inp.ts_raw_x;
    out->ts_raw_y = inp.ts_raw_y;
    out->battery_charge = inp.battery_charge;
    out->audio_volume = inp.audio_volume;
    out->power_status = static_cast<uint8_t>(inp.power_status);
    int acc[3], gyro[3];
    drc::GetMotion(acc, gyro);
    for (int i = 0; i < 3; ++i) { out->acc[i] = acc[i]; out->gyro[i] = gyro[i]; }
}

int drc_bridge_get_volume(void) {
    return drc_stream::Volume().load();
}

void drc_bridge_ctl_loop(DrcBridge* h) {
    if (!h) return;
    drc_stream::CtlLoop(h->streamer, h->running);
}

// Una orden del canal de control (las mismas que /tmp/drc_ctl), p. ej. "set lcd_on 0".
void drc_bridge_ctl_line(DrcBridge* h, const char* line) {
    if (h && line) drc_stream::CtlHandleLine(h->streamer, line);
}

// Comando al mando y su respuesta. Devuelve los bytes copiados en `out`, o -1 si falla o no contesta a tiempo.
int drc_bridge_command(DrcBridge* h, int service, int method, const uint8_t* payload, size_t len, uint8_t* out,
                       size_t cap, int timeout_ms) {
    if (!h) return -1;
    struct Reply { std::mutex m; std::condition_variable cv; bool done = false, ok = false; std::vector<drc::byte> data; };
    auto r = std::make_shared<Reply>();   // compartida: la respuesta puede llegar tras el plazo
    h->streamer.SendPadCommand(service, method, std::vector<drc::byte>(payload, payload + len),
                               [r](bool success, const std::vector<drc::byte>& reply) {
        std::lock_guard<std::mutex> lock(r->m);
        r->ok = success; r->data = reply; r->done = true;
        r->cv.notify_all();
    });
    std::unique_lock<std::mutex> lock(r->m);
    if (!r->cv.wait_for(lock, std::chrono::milliseconds(timeout_ms), [&] { return r->done; }) || !r->ok) return -1;
    const size_t n = std::min(cap, r->data.size());
    std::copy_n(r->data.begin(), n, out);
    return static_cast<int>(n);
}

void drc_bridge_ctl_stop(DrcBridge* h) {
    if (h) h->running.store(false);
}

}  // extern "C"
