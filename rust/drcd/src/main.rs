mod ap;
mod audio;
mod capture;
mod config;
mod dhcp;
mod ffi;
mod padbinds;
mod sys;
mod uinput;

use std::env;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ap::{ApConfig, ApGuard};
use audio::AudioHandle;
use capture::{fast_frame_hash, rgba_to_yuv420p_limited, Y4mReader, DRC_YUV_SIZE};
use config::{default_conf_path, load_conf_file};
use ffi::{DrcStreamer, GrabResult, WlCapture, WlPointer};
use padbinds::{parse_binds_list, ComboMatcher, PadBind};
use sys::{install_signal_handlers, set_cpu_affinity, set_realtime_fifo, RUNNING};
use uinput::{
    load_touch_calib, map_touch_extended, resolve_canvas, write_status_file, CanvasMapping,
    UinputGamepad, UinputPen, UinputTouch,
};

struct Config {
    bind_ip: String,
    dest_ip: String,
    mode: String,
    fps: i32,
    output: Option<String>,
    use_stdin: bool,
    use_damage: bool,
    prefer_gpu: bool,
    pw_target: Option<String>,
    audio_fd: i32,
    touch_mode: String,
    binds: Vec<PadBind>,
    canvas: CanvasMapping,
    canvas_given: bool,
    cpu_affinity: Option<String>,
    rt_prio: i32,
    shutdown_on_exit: bool,
    serve_ap: bool,
    ap_cfg: ApConfig,
}

impl Config {
    fn from_args() -> Result<Self, String> {
        let args: Vec<String> = env::args().collect();

        // 1. Pre-escanear --conf para cargar drc.conf + perfil de plataforma ANTES de leer env
        let mut conf_path: Option<PathBuf> = None;
        let mut i = 1;
        while i < args.len() {
            if args[i] == "--conf" && i + 1 < args.len() {
                conf_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            } else {
                i += 1;
            }
        }
        let conf_map = if let Some(p) = conf_path.or_else(default_conf_path) {
            match load_conf_file(&p) {
                Ok(m) => {
                    eprintln!("[drcd] Configuración cargada desde {}", p.display());
                    m
                }
                Err(e) => {
                    eprintln!("[drcd] Aviso: {e}");
                    Default::default()
                }
            }
        } else {
            Default::default()
        };

        let mut cfg = Self {
            bind_ip: "0.0.0.0".into(),
            dest_ip: "192.168.1.11".into(),
            mode: conf_map
                .get("DRC_MODE")
                .cloned()
                .unwrap_or_else(|| "extended".into()),
            fps: 60,
            output: Some("DRC-1".into()),
            use_stdin: false,
            use_damage: env::var("DRC_WF_DAMAGE").map(|v| v != "0").unwrap_or(true),
            prefer_gpu: env::var("DRC_GPU_CAPTURE").map(|v| v != "0").unwrap_or(true),
            pw_target: Some("drc-gamepad".into()),
            audio_fd: -1,
            touch_mode: env::var("DRC_TOUCH_MODE")
                .ok()
                .or_else(|| conf_map.get("DRC_TOUCH_MODE").cloned())
                .unwrap_or_else(|| "pointer".into()),
            binds: env::var("GAMEPAD_BINDS")
                .ok()
                .or_else(|| conf_map.get("GAMEPAD_BINDS").cloned())
                .map(|s| parse_binds_list(&s))
                .unwrap_or_default(),
            canvas: CanvasMapping::default(),
            canvas_given: false,
            cpu_affinity: env::var("DRC_CPU_AFFINITY")
                .ok()
                .or_else(|| conf_map.get("DRC_CPU_AFFINITY").cloned())
                .filter(|s| !s.is_empty()),
            rt_prio: env::var("DRC_RT_PRIO")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(50),
            shutdown_on_exit: false,
            serve_ap: false,
            ap_cfg: ApConfig::from_conf_map(&conf_map),
        };

        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--conf" if i + 1 < args.len() => i += 1,
                "--bind" if i + 1 < args.len() => {
                    i += 1;
                    cfg.bind_ip = args[i].clone();
                }
                "--dest" if i + 1 < args.len() => {
                    i += 1;
                    cfg.dest_ip = args[i].clone();
                }
                "--mode" if i + 1 < args.len() => {
                    i += 1;
                    cfg.mode = args[i].clone();
                }
                "--fps" if i + 1 < args.len() => {
                    i += 1;
                    cfg.fps = args[i].parse().unwrap_or(60);
                }
                "--output" if i + 1 < args.len() => {
                    i += 1;
                    cfg.output = Some(args[i].clone());
                    cfg.use_stdin = false;
                }
                "--stdin" => {
                    cfg.use_stdin = true;
                    cfg.output = None;
                }
                "--no-damage" => cfg.use_damage = false,
                "--no-gpu" => cfg.prefer_gpu = false,
                "--touch-mode" if i + 1 < args.len() => {
                    i += 1;
                    cfg.touch_mode = args[i].clone();
                }
                "--bind-combo" if i + 1 < args.len() => {
                    i += 1;
                    cfg.binds.extend(parse_binds_list(&args[i]));
                }
                "--pw-target" if i + 1 < args.len() => {
                    i += 1;
                    cfg.pw_target = Some(args[i].clone());
                }
                "--no-audio" => {
                    cfg.pw_target = None;
                    cfg.audio_fd = -1;
                }
                "--audio-fd" if i + 1 < args.len() => {
                    i += 1;
                    cfg.audio_fd = args[i].parse().unwrap_or(-1);
                    cfg.pw_target = None;
                }
                "--canvas-w" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.total_w = args[i].parse().unwrap_or(854);
                    cfg.canvas_given = true;
                }
                "--canvas-h" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.total_h = args[i].parse().unwrap_or(480);
                    cfg.canvas_given = true;
                }
                "--offset-x" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.offset_x = args[i].parse().unwrap_or(0);
                    cfg.canvas_given = true;
                }
                "--offset-y" if i + 1 < args.len() => {
                    i += 1;
                    cfg.canvas.offset_y = args[i].parse().unwrap_or(0);
                    cfg.canvas_given = true;
                }
                "--cpu-affinity" if i + 1 < args.len() => {
                    i += 1;
                    cfg.cpu_affinity = Some(args[i].clone());
                }
                "--rt-prio" if i + 1 < args.len() => {
                    i += 1;
                    cfg.rt_prio = args[i].parse().unwrap_or(50);
                }
                "--shutdown-pad" => cfg.shutdown_on_exit = true,
                "--serve" => cfg.serve_ap = true,
                "--help" | "-h" => {
                    return Err(
                        "Uso: drcd [--serve] [--conf drc.conf] [--dest IP] [--bind IP] [--mode extended|separate] \
                         [--fps 60] [--output DRC-1 | --stdin] [--no-damage] [--no-gpu] \
                         [--touch-mode pointer|touch|pen] [--bind-combo 'HOME+X=cmd'] \
                         [--pw-target drc-gamepad | --audio-fd N | --no-audio] \
                         [--cpu-affinity 4-7] [--rt-prio 50] [--shutdown-pad]"
                            .into(),
                    );
                }
                other => return Err(format!("Opción desconocida: {other}")),
            }
            i += 1;
        }
        cfg.canvas = resolve_canvas(&cfg.mode, cfg.canvas, cfg.canvas_given);
        Ok(cfg)
    }
}

fn main() {
    let cfg = match Config::from_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(if msg.starts_with("Uso:") { 0 } else { 2 });
        }
    };

    install_signal_handlers();

    // Modo --serve: levanta AP Wi-Fi + hostapd + servidor DHCP propio y espera al GamePad
    let _ap_guard = if cfg.serve_ap {
        match ApGuard::start(&cfg.ap_cfg) {
            Ok(ap) => {
                if !ap.wait_for_gamepad(&RUNNING) {
                    return;
                }
                Some(ap)
            }
            Err(e) => {
                eprintln!("[drcd/ap] Error al iniciar AP: {e}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };

    // Afinidad y prioridad RT ANTES de arrancar libdrc para que los hilos x264 hereden CPUs 4-7
    if let Some(ref aff) = cfg.cpu_affinity {
        match set_cpu_affinity(aff) {
            Ok(()) => eprintln!("[drcd] Afinidad CPU fijada a {aff}"),
            Err(e) => eprintln!("[drcd] Aviso: {e}"),
        }
    }
    if cfg.rt_prio > 0 {
        if let Err(e) = set_realtime_fifo(cfg.rt_prio) {
            eprintln!("[drcd] Aviso: {e}");
        }
    }

    eprintln!(
        "[drcd] Iniciando monolito bind={} dest={} fps={} modo={} touch={} atajos={}",
        cfg.bind_ip,
        cfg.dest_ip,
        cfg.fps,
        cfg.mode,
        cfg.touch_mode,
        cfg.binds.len()
    );
    let streamer =
        Arc::new(DrcStreamer::new(&cfg.bind_ip, &cfg.dest_ip).expect("DrcStreamer::new"));
    if !streamer.start(cfg.fps) {
        eprintln!("[drcd] Falló drc::Streamer::Start()");
        std::process::exit(1);
    }

    // Hilo de entrada (180 Hz): uinput gamepad + puntero virtual Wayland (o uinput touch) + padbinds + /tmp/drc_status
    let inp_streamer = Arc::clone(&streamer);
    let canvas = cfg.canvas;
    let pointer_mode = cfg.touch_mode == "pointer";
    let pen_mode = cfg.touch_mode == "pen";
    let pointer_output = cfg.output.clone().unwrap_or_else(|| "DRC-1".into());
    let binds = cfg.binds.clone();
    let input_thread = thread::Builder::new()
        .name("drcd-input".into())
        .spawn(move || {
            let mut pad = UinputGamepad::open();
            let mut wl_ptr = if pointer_mode {
                let p = WlPointer::open(&pointer_output);
                if p.is_some() {
                    eprintln!("[drcd] Puntero virtual Wayland directo en '{pointer_output}'");
                }
                p
            } else {
                None
            };
            let mut pen = if pen_mode {
                Some(UinputPen::open(canvas))
            } else {
                None
            };
            let mut touch = if wl_ptr.is_none() && pen.is_none() {
                Some(UinputTouch::open(canvas))
            } else {
                None
            };
            let mut combos = ComboMatcher::new(binds);
            let calib = load_touch_calib();
            let mut last_status = Instant::now() - Duration::from_secs(2);
            while RUNNING.load(Ordering::Relaxed) {
                let inp = inp_streamer.poll_input();
                let now = Instant::now();
                if now.duration_since(last_status) >= Duration::from_secs(1) {
                    last_status = now;
                    write_status_file(&inp, inp_streamer.volume());
                }
                if inp.valid != 0 {
                    combos.update_and_run(inp.buttons);
                    pad.update(&inp);
                    if let Some(ref mut ptr) = wl_ptr {
                        let (x, y) = map_touch_extended(
                            inp.ts_x,
                            inp.ts_y,
                            calib,
                            CanvasMapping::default(),
                        );
                        ptr.update(inp.ts_pressed != 0, x, y, 854, 480);
                    } else if let Some(ref mut p) = pen {
                        p.update(&inp, calib);
                    } else if let Some(ref mut t) = touch {
                        t.update(&inp, calib);
                    }
                }
                thread::sleep(Duration::from_micros(5555));
            }
        })
        .expect("spawn input thread");

    // Hilo FIFO de control (/tmp/drc_ctl)
    let ctl_streamer = Arc::clone(&streamer);
    let ctl_thread = thread::Builder::new()
        .name("drcd-ctl".into())
        .spawn(move || ctl_streamer.ctl_loop())
        .expect("spawn ctl thread");

    // Audio: PipeWire nativo (preferido) o --audio-fd
    let audio_handle = if let Some(ref target) = cfg.pw_target {
        match AudioHandle::start_pipewire(Arc::clone(&streamer), target, 55) {
            Ok(h) => {
                eprintln!("[drcd] Audio PipeWire directo desde '{target}'");
                Some(h)
            }
            Err(e) => {
                eprintln!("[drcd] Aviso audio PipeWire: {e}");
                None
            }
        }
    } else if cfg.audio_fd >= 0 {
        AudioHandle::start_fd(Arc::clone(&streamer), cfg.audio_fd, 55).ok()
    } else {
        None
    };

    // Bucle principal de captura y envío de vídeo
    let skip_identical = env::var("DRC_SALTAR_IGUALES")
        .map(|v| v != "0")
        .unwrap_or(true);
    let mut yuv = vec![0u8; DRC_YUV_SIZE];
    let mut prev_yuv: Vec<u8> = Vec::new();
    let mut total_frames = 0u64;
    let mut window_frames = 0u64;
    let mut changed = 0u64;
    let mut skipped = 0u64;
    let mut last_hash = 0u64;
    let mut last_report = Instant::now();

    let mut push_frame = |buf: &[u8], tag: &str| {
        let h = fast_frame_hash(buf);
        if h != last_hash {
            changed += 1;
            last_hash = h;
        }
        if skip_identical && prev_yuv.len() == buf.len() && prev_yuv.as_slice() == buf {
            skipped += 1;
        } else {
            if skip_identical {
                prev_yuv.clear();
                prev_yuv.extend_from_slice(buf);
            }
            streamer.push_yuv420p(buf);
        }
        total_frames += 1;
        window_frames += 1;
        let now = Instant::now();
        let ms = now.duration_since(last_report).as_millis();
        if ms >= 5000 {
            let fps = (window_frames as f64 * 1000.0) / (ms as f64);
            eprintln!(
                "[drcd] frames={total_frames} ({fps:.1} fps, cambian={changed}, saltados={skipped}, via={tag})"
            );
            last_report = now;
            window_frames = 0;
            changed = 0;
            skipped = 0;
        }
    };

    if cfg.use_stdin {
        eprintln!("[drcd] Leyendo YUV420p/Y4M desde stdin");
        let stdin = io::stdin();
        let mut reader = Y4mReader::new(stdin.lock());
        while RUNNING.load(Ordering::Relaxed) && reader.next_frame(&mut yuv) {
            let tag = if reader.is_y4m() { "y4m" } else { "raw" };
            push_frame(&yuv, tag);
        }
    } else if let Some(ref out_name) = cfg.output {
        match WlCapture::open(out_name, cfg.use_damage, cfg.prefer_gpu) {
            Ok(mut wl) => {
                eprintln!(
                    "[drcd] Captura Wayland directa en '{out_name}' (damage={} gpu={})",
                    cfg.use_damage, cfg.prefer_gpu
                );
                while RUNNING.load(Ordering::Relaxed) {
                    match wl.grab(&mut yuv) {
                        Some(GrabResult::GpuYuv) => push_frame(&yuv, "dmabuf+gpu"),
                        Some(GrabResult::ShmRaw {
                            data,
                            w,
                            h,
                            stride,
                            fmt,
                            y_invert,
                        }) => {
                            rgba_to_yuv420p_limited(data, w, h, stride, fmt, y_invert, &mut yuv);
                            push_frame(&yuv, "shm+cpu");
                        }
                        None => {
                            if !RUNNING.load(Ordering::Relaxed) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("[drcd] {e}");
                RUNNING.store(false, Ordering::SeqCst);
            }
        }
    }

    if cfg.shutdown_on_exit {
        streamer.shutdown_pad();
    }
    RUNNING.store(false, Ordering::SeqCst);
    streamer.ctl_stop();
    if let Some(h) = audio_handle {
        h.stop();
    }
    let _ = input_thread.join();
    let _ = ctl_thread.join();
    streamer.stop();
    eprintln!("[drcd] Salida limpia.");
}
