use fontdue::{Font, FontSettings, Metrics};
use glow::HasContext;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

pub const BAR_H: i32 = 50;
const PX: f32 = 15.0;
const BG: [u8; 3] = [32, 33, 36];
const PILL: [u8; 3] = [48, 49, 52];
const EDGE: [u8; 3] = [72, 74, 79];
const ACCENT: [u8; 3] = [138, 180, 248];
const TEXT: [u8; 3] = [232, 234, 237];
const DIM: [u8; 3] = [154, 160, 167];

pub struct Overlay {
    gl: Arc<glow::Context>,
    tex: glow::Texture,
    fbo: glow::Framebuffer,
    font: Font,
    cache: RefCell<HashMap<char, (Metrics, Vec<u8>)>>,
    buf: RefCell<Vec<u8>>,
}

fn blend(buf: &mut [u8], w: usize, x: i32, y: i32, c: [u8; 3], a: f32) {
    if x < 0 || y < 0 || x as usize >= w {
        return;
    }
    let i = (y as usize * w + x as usize) * 4;
    if i + 3 >= buf.len() {
        return;
    }
    for k in 0..3 {
        let d = buf[i + k] as f32;
        buf[i + k] = (d + (c[k] as f32 - d) * a) as u8;
    }
    buf[i + 3] = 255;
}

fn cover(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> f32 {
    let qx = (px - x - w / 2.0).abs() - (w / 2.0 - r);
    let qy = (py - y - h / 2.0).abs() - (h / 2.0 - r);
    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
    (0.5 - d).clamp(0.0, 1.0)
}

fn rrect(buf: &mut [u8], w: usize, x: f32, y: f32, rw: f32, rh: f32, r: f32, c: [u8; 3], a: f32) {
    for py in y.floor() as i32..(y + rh).ceil() as i32 {
        for px in x.floor() as i32..(x + rw).ceil() as i32 {
            let k = cover(px as f32 + 0.5, py as f32 + 0.5, x, y, rw, rh, r);
            if k > 0.0 {
                blend(buf, w, px, py, c, k * a);
            }
        }
    }
}

fn line(buf: &mut [u8], w: usize, x0: f32, y0: f32, x1: f32, y1: f32, t: f32, c: [u8; 3]) {
    let (dx, dy) = (x1 - x0, y1 - y0);
    let l2 = dx * dx + dy * dy;
    for py in (y0.min(y1) - t) as i32..(y0.max(y1) + t) as i32 + 1 {
        for px in (x0.min(x1) - t) as i32..(x0.max(x1) + t) as i32 + 1 {
            let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
            let s = (((fx - x0) * dx + (fy - y0) * dy) / l2).clamp(0.0, 1.0);
            let d = (fx - x0 - s * dx).hypot(fy - y0 - s * dy);
            let k = (0.5 + t / 2.0 - d).clamp(0.0, 1.0);
            if k > 0.0 {
                blend(buf, w, px, py, c, k);
            }
        }
    }
}

fn search_icon(buf: &mut [u8], w: usize, cx: f32, cy: f32) {
    rrect(buf, w, cx - 6.0, cy - 6.0, 12.0, 12.0, 6.0, DIM, 1.0);
    rrect(buf, w, cx - 4.5, cy - 4.5, 9.0, 9.0, 4.5, PILL, 1.0);
    line(buf, w, cx + 4.2, cy + 4.2, cx + 8.0, cy + 8.0, 2.0, DIM);
}

fn lock_icon(buf: &mut [u8], w: usize, cx: f32, cy: f32) {
    rrect(buf, w, cx - 4.0, cy - 8.0, 8.0, 10.0, 4.0, DIM, 1.0);
    rrect(buf, w, cx - 2.5, cy - 6.5, 5.0, 9.0, 2.5, PILL, 1.0);
    rrect(buf, w, cx - 6.0, cy - 2.0, 12.0, 9.0, 2.0, DIM, 1.0);
}

impl Overlay {
    pub fn new(gl: Arc<glow::Context>) -> Self {
        let font = Font::from_bytes(
            include_bytes!("../assets/font.ttf") as &[u8],
            FontSettings::default(),
        )
        .expect("font");
        unsafe {
            let tex = gl.create_texture().expect("texture");
            let fbo = gl.create_framebuffer().expect("framebuffer");
            Self {
                gl,
                tex,
                fbo,
                font,
                cache: RefCell::new(HashMap::new()),
                buf: RefCell::new(Vec::new()),
            }
        }
    }

    fn width(&self, s: &str) -> f32 {
        let mut cache = self.cache.borrow_mut();
        s.chars()
            .map(|c| {
                cache
                    .entry(c)
                    .or_insert_with(|| self.font.rasterize(c, PX))
                    .0
                    .advance_width
            })
            .sum()
    }

    fn text(&self, buf: &mut [u8], w: usize, s: &str, x: f32, base: f32, l: f32, r: f32, c: [u8; 3]) {
        let mut cache = self.cache.borrow_mut();
        let mut pen = x;
        for ch in s.chars() {
            let (m, bits) = cache
                .entry(ch)
                .or_insert_with(|| self.font.rasterize(ch, PX));
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = (base - m.height as f32 - m.ymin as f32).round() as i32;
            for row in 0..m.height {
                for col in 0..m.width {
                    let px = gx + col as i32;
                    if (px as f32) < l || (px as f32) >= r {
                        continue;
                    }
                    let a = bits[row * m.width + col] as f32 / 255.0;
                    if a > 0.0 {
                        blend(buf, w, px, gy + row as i32, c, a);
                    }
                }
            }
            pen += m.advance_width;
        }
    }

    pub fn draw(&self, win_w: i32, win_h: i32, input: &str, focused: bool, selected: bool) {
        let w = win_w as usize;
        let mut guard = self.buf.borrow_mut();
        guard.clear();
        guard.resize(w * BAR_H as usize * 4, 0);
        let buf: &mut [u8] = &mut guard;
        for p in buf.chunks_exact_mut(4) {
            p.copy_from_slice(&[BG[0], BG[1], BG[2], 255]);
        }

        let wf = w as f32;
        rrect(buf, w, 0.0, BAR_H as f32 - 1.0, wf, 1.0, 0.0, [20, 21, 23], 1.0);

        let (bx, by, bw, bh) = (12.0, 9.0, wf - 24.0, 32.0);
        let (edge, t) = if focused { (ACCENT, 2.0) } else { (EDGE, 1.0) };
        let (ix, iy, iw, ih, ir) = (bx + t, by + t, bw - 2.0 * t, bh - 2.0 * t, 16.0 - t);
        rrect(buf, w, bx, by, bw, bh, 16.0, edge, 1.0);
        rrect(buf, w, ix, iy, iw, ih, ir, PILL, 1.0);

        for row in 0..5 {
            let a = 0.35 * (1.0 - row as f32 / 5.0);
            for px in ix as i32..(ix + iw) as i32 {
                let k = cover(px as f32 + 0.5, iy + row as f32 + 0.5, ix, iy, iw, ih, ir);
                blend(buf, w, px, iy as i32 + row, [0, 0, 0], a * k);
            }
        }

        let cy = by + bh / 2.0;
        if input.starts_with("https") {
            lock_icon(buf, w, bx + 22.0, cy);
        } else {
            search_icon(buf, w, bx + 22.0, cy);
        }

        let tx = bx + 40.0;
        let avail = bw - 54.0;
        let total = self.width(input);
        let off = (total - avail).max(0.0);
        let base = cy
            + self
                .font
                .horizontal_line_metrics(PX)
                .map_or(PX * 0.3, |m| (m.ascent + m.descent) / 2.0);

        if focused && selected && total > 0.0 {
            rrect(buf, w, tx - 3.0, cy - 10.0, total.min(avail) + 6.0, 20.0, 4.0, ACCENT, 0.4);
        }

        if input.is_empty() {
            self.text(buf, w, "Search or enter address", tx, base, tx, tx + avail, DIM);
        } else {
            self.text(buf, w, input, tx - off, base, tx, tx + avail, TEXT);
        }

        if focused && !selected {
            rrect(buf, w, tx + total - off + 1.0, cy - 9.0, 1.5, 18.0, 0.75, TEXT, 1.0);
        }

        unsafe {
            let gl = &self.gl;
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.tex));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                win_w,
                BAR_H,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&*buf)),
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.fbo));
            gl.framebuffer_texture_2d(
                glow::READ_FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(self.tex),
                0,
            );
            gl.blit_framebuffer(
                0,
                0,
                win_w,
                BAR_H,
                0,
                win_h,
                win_w,
                win_h - BAR_H,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
    }
}
