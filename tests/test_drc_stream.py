"""Cabeceras de src/drc_stream (lectores, mapeo de botones y táctil, estado del mando) y el clip de sincronía."""
import os
import shutil
import subprocess
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parent.parent
SRC_DIR = REPO / "src" / "drc_stream"
FRAME_BYTES = 854 * 480 * 3 // 2  # 614880


def test_frame_reader_handles_partial_reads_and_eof(tmp_path: Path):
    """Prueba 27: compila en el PC un test C++ que escribe en un pipe 2,5 frames
    en trozos irregulares y verifica que read_frame entrega exactamente 2 frames
    completos de 614880 bytes y luego devuelve false.
    """
    cpp_test_source = f"""#include <iostream>
#include <vector>
#include <unistd.h>
#include <cassert>
#include <cstring>
#include <sys/wait.h>
#include "{SRC_DIR / "frame_reader.h"}"

int main() {{
    int pipefd[2];
    if (pipe(pipefd) != 0) {{
        std::cerr << "pipe failed\\n";
        return 1;
    }}

    pid_t pid = fork();
    if (pid == 0) {{
        // Child: writer
        close(pipefd[0]);
        // Write 2.5 frames in irregular chunks
        // Frame 1: fill with 'A'
        std::vector<uint8_t> f1(614880, 'A');
        // Frame 2: fill with 'B'
        std::vector<uint8_t> f2(614880, 'B');
        // Half frame: fill with 'C'
        std::vector<uint8_t> f_half(307440, 'C');

        std::vector<uint8_t> total;
        total.insert(total.end(), f1.begin(), f1.end());
        total.insert(total.end(), f2.begin(), f2.end());
        total.insert(total.end(), f_half.begin(), f_half.end());

        // Write in irregular chunks (e.g. 1024, 777, 4096, 12345 bytes)
        size_t written = 0;
        size_t chunk_sizes[] = {{1024, 777, 4096, 12345, 500, 32768, 65536, 100}};
        int idx = 0;
        while (written < total.size()) {{
            size_t to_write = chunk_sizes[idx % 8];
            if (written + to_write > total.size()) {{
                to_write = total.size() - written;
            }}
            ssize_t n = write(pipefd[1], total.data() + written, to_write);
            if (n <= 0) break;
            written += n;
            idx++;
        }}
        close(pipefd[1]);
        return 0;
    }}

    // Parent: reader
    close(pipefd[1]);
    std::vector<uint8_t> frame_buf;

    // Frame 1
    bool ok1 = drc_stream::read_frame(pipefd[0], frame_buf);
    assert(ok1 == true);
    assert(frame_buf.size() == 614880);
    assert(frame_buf[0] == 'A');
    assert(frame_buf[614879] == 'A');

    // Frame 2
    bool ok2 = drc_stream::read_frame(pipefd[0], frame_buf);
    assert(ok2 == true);
    assert(frame_buf.size() == 614880);
    assert(frame_buf[0] == 'B');
    assert(frame_buf[614879] == 'B');

    // Third call should attempt to read full frame but hit EOF on the partial half-frame -> return false
    bool ok3 = drc_stream::read_frame(pipefd[0], frame_buf);
    assert(ok3 == false);

    close(pipefd[0]);
    int status = 0;
    waitpid(pid, &status, 0);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    std::cout << "SUCCESS: 2 frames read, EOF detected correctly\\n";
    return 0;
}}
"""
    test_src_path = tmp_path / "test_frame_reader.cpp"
    test_bin_path = tmp_path / "test_frame_reader"
    test_src_path.write_text(cpp_test_source)

    build_res = subprocess.run(
        ["g++", "-std=c++17", "-O2", str(test_src_path), "-o", str(test_bin_path)],
        capture_output=True,
        text=True,
    )
    assert build_res.returncode == 0, f"Compilation failed:\n{build_res.stderr}"

    run_res = subprocess.run(
        [str(test_bin_path)],
        capture_output=True,
        text=True,
    )
    assert run_res.returncode == 0, f"Execution failed:\n{run_res.stderr}\n{run_res.stdout}"
    assert "SUCCESS: 2 frames read, EOF detected correctly" in run_res.stdout


def _run_frame_reader_cpp(tmp_path: Path, body: str) -> subprocess.CompletedProcess:
    src = f"""#include <cstdio>
#include <cstring>
#include <string>
#include <vector>
#include <unistd.h>
#include "{SRC_DIR / "frame_reader.h"}"

#define CHECK(c) do {{ if (!(c)) {{ fprintf(stderr, "FAIL line %d: %s\\n", __LINE__, #c); return 1; }} }} while (0)

static int feed(const std::string& data) {{
    // Escribe todo a un fichero temporal y devuelve un fd de lectura (evita bloqueos de pipe).
    char path[] = "/tmp/frame_reader_XXXXXX";
    int fd = mkstemp(path);
    unlink(path);
    size_t off = 0;
    while (off < data.size()) off += write(fd, data.data() + off, data.size() - off);
    lseek(fd, 0, SEEK_SET);
    return fd;
}}

static std::string frame(char fill) {{ return std::string(614880, fill); }}

int main() {{
{body}
    printf("SUCCESS\\n");
    return 0;
}}
"""
    src_path = tmp_path / "test_fr.cpp"
    bin_path = tmp_path / "test_fr"
    src_path.write_text(src)
    build = subprocess.run(["g++", "-std=c++17", "-O2", str(src_path), "-o", str(bin_path)],
                           capture_output=True, text=True)
    assert build.returncode == 0, f"Compilation failed:\n{build.stderr}"
    return subprocess.run([str(bin_path)], capture_output=True, text=True)


def test_frame_reader_y4m_validates_and_resyncs(tmp_path: Path):
    """Prueba 50: drc_stream::FrameReader. Con rawvideo un desfase de unos bytes en el
    pipe desplaza toda la imagen en el GamePad para siempre (la fila se «da la vuelta»);
    con y4m cada frame empieza por FRAME\n y el lector puede validarlo y realinearse.
    - detecta y4m por la firma YUV4MPEG2 y valida W854 H480 y C420*;
    - lee frames y4m y, si encuentra basura antes de FRAME, se realinea y cuenta resyncs();
    - sin firma y4m lee rawvideo como antes (modo mirror/tests con ffmpeg);
    - cabecera y4m con otro tamaño o un frame truncado -> false.
    """
    body = r"""
    using drc_stream::FrameReader;
    std::vector<uint8_t> buf;
    const std::string hdr = "YUV4MPEG2 W854 H480 F90000:1 Ip A0:0 C420jpeg XYSCSS=420JPEG XCOLORRANGE=FULL\n";

    {   // y4m limpio: 2 frames y EOF
        FrameReader r(feed(hdr + "FRAME\n" + frame('A') + "FRAME\n" + frame('B')));
        CHECK(r.Next(buf)); CHECK(r.is_y4m()); CHECK(buf.size() == 614880);
        CHECK(buf[0] == 'A' && buf[614879] == 'A');
        CHECK(r.Next(buf)); CHECK(buf[0] == 'B' && buf[614879] == 'B');
        CHECK(!r.Next(buf)); CHECK(r.resyncs() == 0);
    }
    {   // basura (7 bytes) entre frames: se realinea con el siguiente FRAME
        FrameReader r(feed(hdr + "FRAME\n" + frame('A') + "xxxxxxx" + "FRAME\n" + frame('B')));
        CHECK(r.Next(buf)); CHECK(buf[0] == 'A');
        CHECK(r.Next(buf)); CHECK(buf[0] == 'B' && buf[614879] == 'B');
        CHECK(r.resyncs() == 1);
        CHECK(!r.Next(buf));
    }
    {   // wf-recorder escribe "selected region 0,0 0x0\n" por stdout antes del y4m:
        // con rawvideo eran 24 bytes que desplazaban toda la imagen 24 px.
        FrameReader r(feed("selected region 0,0 0x0\n" + hdr + "FRAME\n" + frame('A')));
        CHECK(r.Next(buf)); CHECK(r.is_y4m());
        CHECK(buf[0] == 'A' && buf[614879] == 'A');
    }
    {   // FRAME con parámetros (FRAME Ixx\n) también vale
        FrameReader r(feed(hdr + "FRAME Ip\n" + frame('C')));
        CHECK(r.Next(buf)); CHECK(buf[0] == 'C' && buf[614879] == 'C'); CHECK(r.resyncs() == 0);
    }
    {   // tamaño distinto en la cabecera: se rechaza
        FrameReader r(feed("YUV4MPEG2 W1280 H720 F60:1 C420jpeg\nFRAME\n" + std::string(1280*720*3/2, 'D')));
        CHECK(!r.Next(buf));
    }
    {   // frame y4m truncado: false
        FrameReader r(feed(hdr + "FRAME\n" + std::string(1000, 'E')));
        CHECK(!r.Next(buf));
    }
    {   // rawvideo (sin firma): 2 frames exactos y EOF con medio frame
        FrameReader r(feed(frame('R') + frame('S') + std::string(307440, 'T')));
        CHECK(r.Next(buf)); CHECK(!r.is_y4m()); CHECK(buf[0] == 'R' && buf[614879] == 'R');
        CHECK(r.Next(buf)); CHECK(buf[0] == 'S' && buf[614879] == 'S');
        CHECK(!r.Next(buf));
    }
"""
    res = _run_frame_reader_cpp(tmp_path, body)
    assert res.returncode == 0, f"Execution failed:\n{res.stderr}\n{res.stdout}"
    assert "SUCCESS" in res.stdout


def test_map_buttons_and_sticks(tmp_path: Path):
    """Prueba 30: test C++ en el PC que verifica cada máscara kBtn* contra su código
    BTN_*/ABS_HAT0* y que map_stick(-1/0/1) da -32767/0/32767 con Y invertido.
    """
    cpp_source = f"""#include <iostream>
#include <cassert>
#include <linux/input.h>
#include "{SRC_DIR / "uinput_map.h"}"

int main() {{
    using namespace drc_stream;

    // 1. Sticks
    assert(map_stick(0.0f) == 0);
    assert(map_stick(1.0f) == 32767);
    assert(map_stick(-1.0f) == -32767);
    assert(map_stick(1.5f) == 32767);   // Clamping
    assert(map_stick(-1.5f) == -32767);

    // Eje Y invertido (en gamepad standard, arriba es negativo en input_event, libdrc da arriba positivo)
    assert(map_stick_y(0.0f) == 0);
    assert(map_stick_y(1.0f) == -32767);
    assert(map_stick_y(-1.0f) == 32767);

    // 2. Buttons mapping individual check
    auto events = map_buttons(kBtnA);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_EAST && events[0].value == 1);

    events = map_buttons(kBtnB);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_SOUTH && events[0].value == 1);

    events = map_buttons(kBtnX);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_NORTH && events[0].value == 1);

    events = map_buttons(kBtnY);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_WEST && events[0].value == 1);

    events = map_buttons(kBtnL);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_TL && events[0].value == 1);

    events = map_buttons(kBtnR);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_TR && events[0].value == 1);

    events = map_buttons(kBtnZL);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_TL2 && events[0].value == 1);

    events = map_buttons(kBtnZR);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_TR2 && events[0].value == 1);

    events = map_buttons(kBtnMinus);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_SELECT && events[0].value == 1);

    events = map_buttons(kBtnPlus);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_START && events[0].value == 1);

    events = map_buttons(kBtnHome);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_MODE && events[0].value == 1);

    events = map_buttons(kBtnL3);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_THUMBL && events[0].value == 1);

    events = map_buttons(kBtnR3);
    assert(events.size() == 1);
    assert(events[0].type == EV_KEY && events[0].code == BTN_THUMBR && events[0].value == 1);

    // 3. D-Pad (Hat)
    events = map_buttons(kBtnLeft);
    assert(events.size() == 1);
    assert(events[0].type == EV_ABS && events[0].code == ABS_HAT0X && events[0].value == -1);

    events = map_buttons(kBtnRight);
    assert(events.size() == 1);
    assert(events[0].type == EV_ABS && events[0].code == ABS_HAT0X && events[0].value == 1);

    events = map_buttons(kBtnUp);
    assert(events.size() == 1);
    assert(events[0].type == EV_ABS && events[0].code == ABS_HAT0Y && events[0].value == -1);

    events = map_buttons(kBtnDown);
    assert(events.size() == 1);
    assert(events[0].type == EV_ABS && events[0].code == ABS_HAT0Y && events[0].value == 1);

    std::cout << "SUCCESS: All buttons and sticks mapped correctly\\n";
    return 0;
}}
"""
    test_src = tmp_path / "test_map.cpp"
    test_bin = tmp_path / "test_map"
    test_src.write_text(cpp_source)

    build_res = subprocess.run(
        ["g++", "-std=c++17", "-O2", str(test_src), "-o", str(test_bin)],
        capture_output=True,
        text=True,
    )
    assert build_res.returncode == 0, f"Compilation failed:\n{build_res.stderr}"

    run_res = subprocess.run([str(test_bin)], capture_output=True, text=True)
    assert run_res.returncode == 0, f"Run failed:\n{run_res.stderr}\n{run_res.stdout}"
    assert "SUCCESS: All buttons and sticks mapped correctly" in run_res.stdout


def test_map_touch_calibration_and_clamp(tmp_path: Path):
    """Prueba 31: test C++ en el PC que con calibración 0.05 0.95 0.05 0.95
    mapea (0.05,0.05)->(0,0), (0.95,0.95)->(853,479), (0.5,0.5)->(426/427,239/240)
    y recorta valores fuera de rango.
    """
    cpp_source = f"""#include <iostream>
#include <cassert>
#include <cmath>
#include "{SRC_DIR / "uinput_map.h"}"

int main() {{
    using namespace drc_stream;

    TouchCalib calib{{0.05f, 0.95f, 0.05f, 0.95f}};

    // Esquinas calibradas
    TouchCoord c_top_left = map_touch(0.05f, 0.05f, calib);
    assert(c_top_left.x == 0);
    assert(c_top_left.y == 0);

    TouchCoord c_bottom_right = map_touch(0.95f, 0.95f, calib);
    assert(c_bottom_right.x == 853);
    assert(c_bottom_right.y == 479);

    // Centro
    TouchCoord c_center = map_touch(0.5f, 0.5f, calib);
    assert(c_center.x >= 426 && c_center.x <= 427);
    assert(c_center.y >= 239 && c_center.y <= 240);

    // Valores fuera de rango (clamp)
    TouchCoord c_under = map_touch(0.00f, 0.00f, calib);
    assert(c_under.x == 0);
    assert(c_under.y == 0);

    TouchCoord c_over = map_touch(1.00f, 1.00f, calib);
    assert(c_over.x == 853);
    assert(c_over.y == 479);

    // Valores extremos negativos o gigantes
    TouchCoord c_neg = map_touch(-10.0f, -5.0f, calib);
    assert(c_neg.x == 0);
    assert(c_neg.y == 0);

    TouchCoord c_huge = map_touch(99.0f, 50.0f, calib);
    assert(c_huge.x == 853);
    assert(c_huge.y == 479);

    std::cout << "SUCCESS: Touch calibration and clamping verified\\n";
    return 0;
}}
"""
    test_src = tmp_path / "test_touch.cpp"
    test_bin = tmp_path / "test_touch"
    test_src.write_text(cpp_source)

    build_res = subprocess.run(
        ["g++", "-std=c++17", "-O2", str(test_src), "-o", str(test_bin)],
        capture_output=True,
        text=True,
    )
    assert build_res.returncode == 0, f"Compilation failed:\n{build_res.stderr}"

    run_res = subprocess.run([str(test_bin)], capture_output=True, text=True)
    assert run_res.returncode == 0, f"Run failed:\n{run_res.stderr}\n{run_res.stdout}"
    assert "SUCCESS: Touch calibration and clamping verified" in run_res.stdout


def test_map_touch_extended_coordinates(tmp_path: Path):
    """Prueba 39: test C++ en el PC que verifica que con un canvas global de
    2774x1080 (1920x1080 principal + 854x480 extendida a la derecha, offset X=1920, Y=0),
    los toques en las cuatro esquinas y centro del GamePad se mapean exactamente
    al rango [1920..2773] en X y [0..479] en Y.
    """
    cpp_source = f"""#include <iostream>
#include <cassert>
#include "{SRC_DIR / "uinput_map.h"}"

int main() {{
    drc_stream::TouchCalib calib;
    drc_stream::CanvasMapping canvas{{2774, 1080, 1920, 0}};

    // Esquina superior izquierda (0.0, 0.0) -> (1920, 0)
    auto p_top_left = drc_stream::map_touch_extended(0.0f, 0.0f, calib, canvas);
    assert(p_top_left.x == 1920);
    assert(p_top_left.y == 0);

    // Esquina superior derecha (1.0, 0.0) -> (2773, 0)
    auto p_top_right = drc_stream::map_touch_extended(1.0f, 0.0f, calib, canvas);
    assert(p_top_right.x == 2773);
    assert(p_top_right.y == 0);

    // Esquina inferior izquierda (0.0, 1.0) -> (1920, 479)
    auto p_bot_left = drc_stream::map_touch_extended(0.0f, 1.0f, calib, canvas);
    assert(p_bot_left.x == 1920);
    assert(p_bot_left.y == 479);

    // Esquina inferior derecha (1.0, 1.0) -> (2773, 479)
    auto p_bot_right = drc_stream::map_touch_extended(1.0f, 1.0f, calib, canvas);
    assert(p_bot_right.x == 2773);
    assert(p_bot_right.y == 479);

    // Centro (0.5, 0.5) -> (1920 + 427, 240) = (2347, 240)
    auto p_center = drc_stream::map_touch_extended(0.5f, 0.5f, calib, canvas);
    assert(p_center.x >= 1920 && p_center.x <= 2773);
    assert(p_center.y >= 0 && p_center.y <= 479);
    assert(p_center.x == 2347);
    assert(p_center.y == 240);

    std::cout << "SUCCESS: extended coordinates mapped correctly\\n";
    return 0;
}}
"""
    src_file = tmp_path / "test_extended_touch.cpp"
    bin_file = tmp_path / "test_extended_touch"
    src_file.write_text(cpp_source)

    build_res = subprocess.run(
        ["g++", "-std=c++17", "-O2", str(src_file), "-o", str(bin_file)],
        capture_output=True,
        text=True,
    )
    assert build_res.returncode == 0, f"Error de compilación:\n{build_res.stderr}"

    run_res = subprocess.run([str(bin_file)], capture_output=True, text=True)
    assert run_res.returncode == 0, f"Fallo en aserciones:\n{run_res.stderr}"
    assert "SUCCESS" in run_res.stdout


def test_audio_reader_handles_partial_reads_and_eof(tmp_path: Path):
    """Prueba 59: drc_stream::AudioReader entrega bloques de muestras s16 estéreo aunque
    el fd las dé en trozos de bytes impares, guarda los bytes sueltos para la siguiente
    lectura y avisa de EOF (un frame estéreo incompleto al final se descarta).
    """
    src = f"""#include <cstdio>
#include <cstdint>
#include <thread>
#include <vector>
#include <unistd.h>
#include "{SRC_DIR / "audio_reader.h"}"

#define CHECK(c) do {{ if (!(c)) {{ fprintf(stderr, "FAIL line %d: %s\\n", __LINE__, #c); return 1; }} }} while (0)

int main() {{
    int p[2];
    CHECK(pipe(p) == 0);
    // 1000 frames estéreo (L,R) = 4000 bytes con valores 0..1999, más 3 bytes sueltos al final.
    std::vector<uint8_t> bytes;
    for (int i = 0; i < 2000; i++) {{
        int16_t v = static_cast<int16_t>(i);
        bytes.push_back(v & 0xff);
        bytes.push_back((v >> 8) & 0xff);
    }}
    bytes.insert(bytes.end(), {{1, 2, 3}});
    std::thread writer([&]() {{
        const size_t chunks[] = {{1, 3, 7, 1001, 5, 999}};
        size_t off = 0, i = 0;
        while (off < bytes.size()) {{
            size_t n = std::min(chunks[i++ % 6], bytes.size() - off);
            if (write(p[1], bytes.data() + off, n) != (ssize_t)n) break;
            off += n;
            usleep(200);
        }}
        close(p[1]);
    }});

    drc_stream::AudioReader r(p[0]);
    std::vector<int16_t> all, blk;
    while (r.Next(blk)) {{
        CHECK(blk.size() % 2 == 0);  // siempre frames estéreo completos
        CHECK(!blk.empty());
        all.insert(all.end(), blk.begin(), blk.end());
    }}
    writer.join();
    CHECK(all.size() == 2000);
    for (int i = 0; i < 2000; i++) CHECK(all[i] == i);
    CHECK(!r.Next(blk));  // EOF persistente
    printf("SUCCESS\\n");
    return 0;
}}
"""
    src_path = tmp_path / "test_ar.cpp"
    bin_path = tmp_path / "test_ar"
    src_path.write_text(src)
    build = subprocess.run(["g++", "-std=c++17", "-O2", "-pthread", str(src_path), "-o", str(bin_path)],
                           capture_output=True, text=True)
    assert build.returncode == 0, f"Compilation failed:\n{build.stderr}"
    res = subprocess.run([str(bin_path)], capture_output=True, text=True, timeout=30)
    assert res.returncode == 0, f"Execution failed:\n{res.stderr}\n{res.stdout}"
    assert "SUCCESS" in res.stdout


def test_av_sync_clip_flash_and_beep_aligned(tmp_path: Path):
    """Prueba 66: `av_sync_clip.sh <salida>` genera un clip de 10 s con vídeo 854x480 a 60 fps y
    audio estéreo 48 kHz. Al principio de cada segundo hay un destello blanco y un pitido de
    1 kHz a la vez: el primer frame claro (>50 % de brillo) y la primera muestra fuerte (>50 %
    del máximo) de cada segundo caen a menos de 1 frame (≈17 ms) entre sí."""
    import array
    import json

    script = REPO / "archivo" / "av_sync_clip.sh"
    assert script.exists(), f"El script {script} debe existir"
    clip = tmp_path / "clip.mkv"
    res = subprocess.run([str(script), str(clip)], capture_output=True, text=True, timeout=120)
    assert res.returncode == 0, f"Error generando el clip:\n{res.stderr}"

    probe = subprocess.run(
        ["ffprobe", "-v", "error", "-show_streams", "-of", "json", str(clip)],
        capture_output=True, text=True, check=True)
    streams = {s["codec_type"]: s for s in json.loads(probe.stdout)["streams"]}
    v, a = streams["video"], streams["audio"]
    assert (v["width"], v["height"]) == (854, 480), v
    assert v["r_frame_rate"] == "60/1", v["r_frame_rate"]
    assert int(a["sample_rate"]) == 48000 and a["channels"] == 2, a
    assert 9.9 <= float(probe_duration(clip)) <= 10.2

    # Brillo por frame: se reduce cada frame a 1 píxel de gris.
    raw = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(clip), "-vf", "scale=1:1,format=gray", "-f", "rawvideo", "-"],
        capture_output=True, check=True).stdout
    assert len(raw) >= 590, f"pocos frames: {len(raw)}"
    pcm = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(clip), "-ac", "1", "-ar", "48000", "-f", "s16le", "-"],
        capture_output=True, check=True).stdout
    samples = array.array("h")
    samples.frombytes(pcm[: len(pcm) // 2 * 2])
    peak = max(abs(x) for x in samples)
    assert peak > 10000, f"audio demasiado bajo: {peak}"

    for k in range(10):
        f0, f1 = k * 60, min(k * 60 + 30, len(raw))   # ventana de medio segundo
        flash_frame = next(i for i in range(f0, f1) if raw[i] > 128)
        s0, s1 = k * 48000, k * 48000 + 24000
        beep_sample = next(i for i in range(s0, min(s1, len(samples))) if abs(samples[i]) > peak // 2)
        flash_t, beep_t = flash_frame / 60, beep_sample / 48000
        assert abs(flash_t - beep_t) < 1 / 60, f"segundo {k}: destello {flash_t:.4f}s, pitido {beep_t:.4f}s"
        assert abs(flash_t - k) < 1 / 60 and abs(beep_t - k) < 1 / 60, f"segundo {k}: no empieza en el segundo"


def test_pad_status_volume_and_status_file(tmp_path: Path):
    """Prueba 154 (B10, barra de estado): `volume N|+N|-N` en el FIFO de control cambia la
    ganancia del audio que va al GamePad (0 = silencio, 100 = sin tocar, curva cuadrática) y el
    estado del mando (batería, carga, deslizador de volumen, ganancia) se publica en un fichero
    clave=valor que lee la barra (waybar)."""
    src = f"""#include <cstdio>
#include <cstdint>
#include <fstream>
#include <sstream>
#include <vector>
#include "{SRC_DIR / "pad_status.h"}"

#define CHECK(c) do {{ if (!(c)) {{ fprintf(stderr, "FAIL line %d: %s\\n", __LINE__, #c); return 1; }} }} while (0)

int main() {{
    using namespace drc_stream;
    CHECK(ParseVolumeCommand("volume 50", 100) == 50);
    CHECK(ParseVolumeCommand("volume +10", 95) == 100);   // tope 100
    CHECK(ParseVolumeCommand("volume -30", 20) == 0);     // tope 0
    CHECK(ParseVolumeCommand("volume abc", 40) == -1);
    CHECK(ParseVolumeCommand("get battery", 40) == -1);

    std::vector<int16_t> s = {{1000, -1000, 32767, -32768}};
    std::vector<int16_t> full = s;
    ApplyVolume(full, 100);
    CHECK(full == s);
    std::vector<int16_t> half = s;
    ApplyVolume(half, 50);                                 // (0,5)^2 = 0,25
    CHECK(half[0] == 250 && half[1] == -250);
    std::vector<int16_t> mute = s;
    ApplyVolume(mute, 0);
    CHECK(mute[0] == 0 && mute[2] == 0 && mute[3] == 0);

    PadStatus st;
    st.battery = 5; st.power = 0x41; st.slider = 128; st.volume = 70; st.valid = true;
    std::string text = FormatStatus(st);
    CHECK(text.find("battery=5\\n") != std::string::npos);
    CHECK(text.find("charging=1\\n") != std::string::npos);   // bit 0x40
    CHECK(text.find("ac=1\\n") != std::string::npos);         // bit 0x01
    CHECK(text.find("slider=128\\n") != std::string::npos);
    CHECK(text.find("volume=70\\n") != std::string::npos);

    std::string path = "{tmp_path}/drc_status";
    CHECK(WriteStatusFile(path, text));
    std::ifstream f(path);
    std::stringstream ss; ss << f.rdbuf();
    CHECK(ss.str() == text);
    printf("SUCCESS\\n");
    return 0;
}}
"""
    src_path = tmp_path / "test_ps.cpp"
    bin_path = tmp_path / "test_ps"
    src_path.write_text(src)
    build = subprocess.run(["g++", "-std=c++17", "-O2", str(src_path), "-o", str(bin_path)],
                           capture_output=True, text=True)
    assert build.returncode == 0, f"Compilation failed:\n{build.stderr}"
    res = subprocess.run([str(bin_path)], capture_output=True, text=True, timeout=30)
    assert res.returncode == 0, f"Execution failed:\n{res.stderr}\n{res.stdout}"
    assert "SUCCESS" in res.stdout


def probe_duration(clip: Path) -> str:
    return subprocess.run(
        ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", str(clip)],
        capture_output=True, text=True, check=True).stdout.strip()
