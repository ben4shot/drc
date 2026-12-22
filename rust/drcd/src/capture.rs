use std::io::Read;

pub const DRC_W: usize = 854;
pub const DRC_H: usize = 480;
pub const DRC_UV_W: usize = DRC_W / 2;
pub const DRC_UV_H: usize = DRC_H / 2;
pub const DRC_YUV_SIZE: usize = DRC_W * DRC_H + 2 * DRC_UV_W * DRC_UV_H;

// wl_shm formats (Wayland): ARGB8888=0, XRGB8888=1; DRM_FORMAT_XBGR8888=0x34324258
const WL_SHM_FORMAT_ARGB8888: u32 = 0;
const WL_SHM_FORMAT_XRGB8888: u32 = 1;
const DRM_FORMAT_XBGR8888: u32 = 0x3432_4258;
const DRM_FORMAT_ABGR8888: u32 = 0x3432_4241;
// 24 bits, lo que ofrece wlroots sobre NVIDIA: R,G,B y B,G,R en memoria
const DRM_FORMAT_BGR888: u32 = 0x3432_4742;
const DRM_FORMAT_RGB888: u32 = 0x3432_4752;

/// Convierte un búfer BGRA/XRGB8888 (o RGBA/XBGR8888) a YUV420p rango limitado BT.601 (854×480).
/// Usa aritmética entera fija (sin float por píxel) y escala vecino más cercano si w/h != 854×480.
pub fn rgba_to_yuv420p_limited(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    stride: u32,
    fmt: u32,
    y_invert: bool,
    out: &mut [u8],
) {
    assert!(out.len() >= DRC_YUV_SIZE);
    let sw = src_w as usize;
    let sh = src_h as usize;
    let st = stride as usize;
    let bpp = if matches!(fmt, DRM_FORMAT_BGR888 | DRM_FORMAT_RGB888) { 3 } else { 4 };
    if sw == 0 || sh == 0 || st < sw * bpp || src.len() < st * sh {
        return;
    }

    let is_rgba = matches!(fmt, DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_BGR888);
    let (r_off, g_off, b_off) = if is_rgba {
        (0usize, 1usize, 2usize)
    } else {
        // ARGB8888 / XRGB8888 en little-endian = B, G, R, A/X
        let _ = (WL_SHM_FORMAT_ARGB8888, WL_SHM_FORMAT_XRGB8888);
        (2usize, 1usize, 0usize)
    };

    let (y_plane, uv_planes) = out.split_at_mut(DRC_W * DRC_H);
    let (u_plane, v_plane) = uv_planes.split_at_mut(DRC_UV_W * DRC_UV_H);

    // Fast path: resolución nativa exacta 854×480
    if sw == DRC_W && sh == DRC_H {
        for y in 0..DRC_H {
            let sy = if y_invert { DRC_H - 1 - y } else { y };
            let row = &src[sy * st..sy * st + DRC_W * bpp];
            let y_row = &mut y_plane[y * DRC_W..(y + 1) * DRC_W];
            for x in 0..DRC_W {
                let p = x * bpp;
                let r = row[p + r_off] as i32;
                let g = row[p + g_off] as i32;
                let b = row[p + b_off] as i32;
                y_row[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
            }
        }
        // Planos U/V promediando bloques 2×2
        for by in 0..DRC_UV_H {
            let y0 = by * 2;
            let sy0 = if y_invert { DRC_H - 1 - y0 } else { y0 };
            let sy1 = if y_invert { DRC_H - 2 - y0 } else { y0 + 1 };
            let row0 = &src[sy0 * st..sy0 * st + DRC_W * bpp];
            let row1 = &src[sy1 * st..sy1 * st + DRC_W * bpp];
            let u_row = &mut u_plane[by * DRC_UV_W..(by + 1) * DRC_UV_W];
            let v_row = &mut v_plane[by * DRC_UV_W..(by + 1) * DRC_UV_W];
            for bx in 0..DRC_UV_W {
                let p0 = bx * 2 * bpp;
                let p1 = p0 + bpp;
                let r = (row0[p0 + r_off] as i32
                    + row0[p1 + r_off] as i32
                    + row1[p0 + r_off] as i32
                    + row1[p1 + r_off] as i32
                    + 2)
                    >> 2;
                let g = (row0[p0 + g_off] as i32
                    + row0[p1 + g_off] as i32
                    + row1[p0 + g_off] as i32
                    + row1[p1 + g_off] as i32
                    + 2)
                    >> 2;
                let b = (row0[p0 + b_off] as i32
                    + row0[p1 + b_off] as i32
                    + row1[p0 + b_off] as i32
                    + row1[p1 + b_off] as i32
                    + 2)
                    >> 2;
                u_row[bx] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                v_row[bx] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            }
        }
        return;
    }

    // Ruta general escalada (vecino más cercano)
    for y in 0..DRC_H {
        let mut sy = (y * sh) / DRC_H;
        if y_invert {
            sy = sh - 1 - sy;
        }
        let row = &src[sy * st..sy * st + sw * bpp];
        let y_row = &mut y_plane[y * DRC_W..(y + 1) * DRC_W];
        for x in 0..DRC_W {
            let sx = (x * sw) / DRC_W;
            let p = sx * bpp;
            let r = row[p + r_off] as i32;
            let g = row[p + g_off] as i32;
            let b = row[p + b_off] as i32;
            y_row[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16).clamp(16, 235) as u8;
            if (y & 1) == 0 && (x & 1) == 0 {
                let idx = (y / 2) * DRC_UV_W + (x / 2);
                u_plane[idx] =
                    (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
                v_plane[idx] =
                    (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(16, 240) as u8;
            }
        }
    }
}

/// Hash rápido (muestra 1 de cada 59 bytes) para estadísticas de cambios. El paso no puede dividir a 854: con 61
/// (854 = 61·14) miraba siempre las mismas columnas.
pub fn fast_frame_hash(buf: &[u8]) -> u64 {
    let mut h: u64 = 1469598103934665603;
    let mut i = 0;
    while i < buf.len() {
        h = (h ^ buf[i] as u64).wrapping_mul(1099511628211);
        i += 59;
    }
    h
}

/// Lector de respaldo para flujos Y4M o YUV420p crudo (stdin / socket).
pub struct Y4mReader<R: Read> {
    reader: R,
    started: bool,
    is_y4m: bool,
}

impl<R: Read> Y4mReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            started: false,
            is_y4m: false,
        }
    }

    pub fn is_y4m(&self) -> bool {
        self.is_y4m
    }

    fn read_line_discard(&mut self) -> bool {
        let mut b = [0u8; 1];
        loop {
            match self.reader.read(&mut b) {
                Ok(0) | Err(_) => return false,
                Ok(_) if b[0] == b'\n' => return true,
                Ok(_) => {}
            }
        }
    }

    pub fn next_frame(&mut self, out: &mut [u8]) -> bool {
        assert!(out.len() >= DRC_YUV_SIZE);
        if !self.started {
            self.started = true;
            let mut magic = [0u8; 10];
            if self.reader.read_exact(&mut magic).is_err() {
                return false;
            }
            if &magic == b"YUV4MPEG2 " {
                self.is_y4m = true;
                if !self.read_line_discard() {
                    return false;
                }
            } else {
                out[..10].copy_from_slice(&magic);
                return self.reader.read_exact(&mut out[10..DRC_YUV_SIZE]).is_ok();
            }
        }

        if self.is_y4m {
            let mut hdr = [0u8; 5];
            if self.reader.read_exact(&mut hdr).is_err() {
                return false;
            }
            if &hdr != b"FRAME" {
                return false;
            }
            if !self.read_line_discard() {
                return false;
            }
        }
        self.reader.read_exact(&mut out[..DRC_YUV_SIZE]).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_black_and_white_bt601_limited() {
        let mut src = vec![0u8; DRC_W * DRC_H * 4];
        let mut yuv = vec![0u8; DRC_YUV_SIZE];

        // Negro: (0,0,0) -> Y=16, U=128, V=128
        rgba_to_yuv420p_limited(&src, DRC_W as u32, DRC_H as u32, (DRC_W * 4) as u32, 0, false, &mut yuv);
        assert_eq!(yuv[0], 16);
        assert_eq!(yuv[DRC_W * DRC_H], 128);
        assert_eq!(yuv[DRC_W * DRC_H + DRC_UV_W * DRC_UV_H], 128);

        // Blanco: (255,255,255) -> Y=235, U=128, V=128
        src.fill(255);
        rgba_to_yuv420p_limited(&src, DRC_W as u32, DRC_H as u32, (DRC_W * 4) as u32, 0, false, &mut yuv);
        assert_eq!(yuv[0], 235);
        assert_eq!(yuv[DRC_W * DRC_H], 128);
        assert_eq!(yuv[DRC_W * DRC_H + DRC_UV_W * DRC_UV_H], 128);
    }

    /// Los mismos colores en 24 y 32 bits, a tamaño exacto y escalado, dan el mismo cuadro.
    #[test]
    fn formatos_de_24_bits_como_los_de_32() {
        for (w, h) in [(DRC_W, DRC_H), (640, 360)] {
            let color = |i: usize| [(i * 7) as u8, (i * 13) as u8, (i * 29) as u8]; // r, g, b
            let (mut xrgb, mut bgr, mut rgb) = (vec![], vec![], vec![]);
            for i in 0..w * h {
                let [r, g, b] = color(i);
                xrgb.extend([b, g, r, 0]);
                bgr.extend([r, g, b]);
                rgb.extend([b, g, r]);
            }
            let yuv = |s: &[u8], bpp: usize, f: u32| {
                let mut o = vec![0u8; DRC_YUV_SIZE];
                rgba_to_yuv420p_limited(s, w as u32, h as u32, (w * bpp) as u32, f, false, &mut o);
                o
            };
            let bien = yuv(&xrgb, 4, WL_SHM_FORMAT_XRGB8888);
            assert!(bien.iter().any(|v| *v != 0));
            assert!(bien == yuv(&bgr, 3, DRM_FORMAT_BGR888) && bien == yuv(&rgb, 3, DRM_FORMAT_RGB888));
        }
    }

    #[test]
    fn y4m_reader_parses_two_frames() {
        let mut stream = Vec::new();
        stream.extend_from_slice(b"YUV4MPEG2 W854 H480 F60:1 Ip A1:1 C420jpeg\n");
        stream.extend_from_slice(b"FRAME\n");
        stream.extend(std::iter::repeat(0x22).take(DRC_YUV_SIZE));
        stream.extend_from_slice(b"FRAME\n");
        stream.extend(std::iter::repeat(0x44).take(DRC_YUV_SIZE));

        let mut reader = Y4mReader::new(stream.as_slice());
        let mut buf = vec![0u8; DRC_YUV_SIZE];
        assert!(reader.next_frame(&mut buf));
        assert!(reader.is_y4m());
        assert_eq!(buf[0], 0x22);
        assert!(reader.next_frame(&mut buf));
        assert_eq!(buf[0], 0x44);
        assert!(!reader.next_frame(&mut buf));
    }
}
