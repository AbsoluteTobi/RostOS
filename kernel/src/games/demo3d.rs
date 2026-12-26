//! 3D-Demo: Neon-Szene mit der RostOS-3D-Engine.
//! Tasten: Pfeile/WASD = Kamera, +/- = Zoom, K = 1 Kern / alle Kerne,
//! H = halbe Aufloesung, Leertaste = Pause, Esc = zurueck

extern crate alloc;

use crate::gfx::{Font, Screen};
use crate::gfx3d::*;
use crate::input::*;
use crate::{sfmt, Ctx};
use alloc::vec;
use alloc::vec::Vec;
use libm::{cosf, sinf};

const PLUS: u8 = 0x1B;  // Taste "+" (deutsches Layout)
const MINUS: u8 = 0x35; // Taste "-"
const KEY_K: u8 = 0x25;
const KEY_H: u8 = 0x23;

fn textures() -> Vec<Texture> {
    vec![
        // 0: Neon-Paneel mit Sechseck
        Texture::new(|x, y| {
            let (fx, fy) = (x as f32 / 128.0 - 1.0, y as f32 / 128.0 - 1.0);
            let edge = x < 6 || y < 6 || x > 249 || y > 249;
            let hex = {
                let ax = fx.abs();
                let ay = fy.abs();
                let d = (ax * 0.866 + ay * 0.5).max(ay);
                (d - 0.62).abs() < 0.045
            };
            if edge || hex { 0x00E5FF } else if (x / 32 + y / 32) % 2 == 0 { 0x101A2E } else { 0x0C1424 }
        }),
        // 1: Boden: dunkel mit leuchtenden Linien
        Texture::new(|x, y| {
            let line = x % 128 < 3 || y % 128 < 3;
            let fine = x % 32 == 0 || y % 32 == 0;
            if line { 0xFF2E88 } else if fine { 0x2A1240 } else { 0x0A0614 }
        }),
        // 2: Metall-Verlauf mit Streifen
        Texture::new(|x, y| {
            let t = sinf(y as f32 / 256.0 * 6.283) * 0.5 + 0.5;
            let base = 120.0 + 100.0 * t;
            let stripe: f32 = if x % 64 < 4 { 1.4 } else { 1.0 };
            let v = (base * stripe).min(255.0) as u32;
            (v / 3) << 16 | (v * 2 / 3) << 8 | v
        }),
        // 3: Rost-Orange
        Texture::new(|x, y| {
            let n = ((x * 7 + y * 13) ^ (x * y)) % 23;
            let v = 200 + n as u32;
            ((v.min(255)) << 16) | ((60 + n as u32 * 2) << 8) | 10
        }),
    ]
}

pub fn run(ctx: &mut Ctx) {
    let (sw, sh) = (ctx.scr.w as usize, ctx.scr.h as usize);
    let cores = crate::smp::CPU_COUNT.load(core::sync::atomic::Ordering::Relaxed) as usize;
    let texs = textures();
    let torus = Mesh::torus(1.0, 0.38, 40, 18);
    let sphere = Mesh::sphere(0.55, 24, 16);
    let cube = Mesh::cube();
    let floor = Mesh::floor(30.0, 12, 15.0);

    let mut half = false;
    let mut multi = cores > 1;
    let mut paused = false;
    let mut t = 0.0f32;
    let mut yaw = 0.6f32;
    let mut pitch = 0.35f32;
    let mut dist = 6.5f32;
    let mut zbuf: Vec<f32> = vec![0.0; sw * sh];
    let mut small: Vec<u32> = vec![0; (sw / 2) * (sh / 2)];
    let mut avg_ms = 0.0f32;
    if cores > 1 { start_workers(cores - 1); }

    loop {
        let k = &ctx.keys;
        if k.hit(ESC) { break; }
        if k.hit(KEY_K) && cores > 1 { multi = !multi; }
        if k.hit(KEY_H) { half = !half; }
        if k.hit(SPACE) { paused = !paused; }
        if k.held(LEFT) || k.held(A) { yaw -= 0.04; }
        if k.held(RIGHT) || k.held(D) { yaw += 0.04; }
        if k.held(UP) || k.held(W) { pitch = (pitch + 0.03).min(1.3); }
        if k.held(DOWN) || k.held(S) { pitch = (pitch - 0.03).max(0.05); }
        if k.held(PLUS) { dist = (dist - 0.1).max(3.0); }
        if k.held(MINUS) { dist = (dist + 0.1).min(14.0); }
        if !paused { t += 1.0 / 60.0; yaw += 0.003; }

        let t0 = crate::arch::rdtsc();
        let (w, h) = if half { (sw / 2, sh / 2) } else { (sw, sh) };
        let eye = v3(cosf(yaw) * cosf(pitch) * dist, sinf(pitch) * dist + 0.3, sinf(yaw) * cosf(pitch) * dist);
        let view = M4::look_at(eye, v3(0.0, 0.2, 0.0), v3(0.0, 1.0, 0.0));
        let proj = M4::perspective(1.0, w as f32 / h as f32, 0.1, 60.0);
        let vp = proj.mul(&view);
        let lights = [
            Light { pos: v3(cosf(t * 0.9) * 3.0, 2.2, sinf(t * 0.9) * 3.0), color: v3(0.2, 0.9, 1.0) },
            Light { pos: v3(cosf(t * 0.6 + 3.0) * 3.5, 1.5, sinf(t * 0.6 + 3.0) * 3.5), color: v3(1.0, 0.25, 0.6) },
        ];
        let amb = v3(0.18, 0.16, 0.24);

        let mut f = Frame3d::new(w, h);
        f.draw(&floor, &M4::translate(v3(0.0, -1.3, 0.0)), &vp, eye, &lights, amb, 1, 40, 0.3);
        let tm = M4::translate(v3(0.0, 0.3, 0.0)).mul(&M4::rot_x(t * 0.7)).mul(&M4::rot_z(t * 0.4));
        f.draw(&torus, &tm, &vp, eye, &lights, amb, 2, 0, 1.5);
        let sm = M4::translate(v3(0.0, 0.3 + sinf(t * 1.7) * 0.25, 0.0));
        f.draw(&sphere, &sm, &vp, eye, &lights, amb, 3, 30, 2.0);
        for i in 0..6 {
            let a = t * 0.5 + i as f32 * core::f32::consts::TAU / 6.0;
            let cm = M4::translate(v3(cosf(a) * 3.2, -0.6 + sinf(t * 2.0 + i as f32) * 0.3, sinf(a) * 3.2))
                .mul(&M4::rot_y(t + i as f32))
                .mul(&M4::rot_x(t * 0.8))
                .mul(&M4::scale(0.4));
            f.draw(&cube, &cm, &vp, eye, &lights, amb, 0, 25, 1.0);
        }

        let style = Style { sky_top: 0x05020F, sky_bottom: 0x2A0B3A, fog: 0x1E0A2C, fog_start: 6.0, fog_end: 22.0 };
        let bands = if multi { cores } else { 1 };
        if half {
            let tg = Target { px: small.as_mut_ptr(), z: zbuf.as_mut_ptr(), w, h };
            render(&f, tg, &texs, style, bands);
            // auf volle Groesse hochskalieren
            let back = ctx.scr.raw_back();
            for y in 0..sh {
                let sy = (y / 2).min(h - 1);
                for x in 0..sw {
                    unsafe { *back.add(y * sw + x) = small[sy * w + (x / 2).min(w - 1)]; }
                }
            }
        } else {
            let tg = Target { px: ctx.scr.raw_back(), z: zbuf.as_mut_ptr(), w, h };
            render(&f, tg, &texs, style, bands);
        }
        let ms = (crate::arch::rdtsc() - t0) as f32 / ctx.clock.tpms() as f32;
        avg_ms = if avg_ms == 0.0 { ms } else { avg_ms * 0.9 + ms * 0.1 };

        // HUD
        let s = &mut ctx.scr;
        crate::desktop::ui::glass(s, 12, 12, 300, 112, 12, 0x00E5FF, false);
        s.ttext(24, 20, "RostOS 3D-Engine", Font::Normal, 0xE8F0FF);
        let fps = 1000.0 / avg_ms.max(1.0);
        s.ttext(24, 46, sfmt!("{:.1} ms pro Bild  (~{} FPS möglich)", avg_ms, fps as u32).as_str(), Font::Small, 0x00E5FF);
        let mode = if multi { sfmt!("Kerne: {} von {} (K)", bands, cores) } else { sfmt!("Kerne: 1 von {} (K)", cores) };
        s.ttext(24, 66, mode.as_str(), Font::Small, 0xA8B4D0);
        s.ttext(24, 86, sfmt!("Dreiecke: {} sichtbar / {}", f.tris.len(), f.submitted).as_str(), Font::Small, 0xA8B4D0);
        s.ttext(24, 104, sfmt!("{}x{}{}", w, h, if half { " (halb, H)" } else { " (H = halb)" }).as_str(), Font::Small, 0xA8B4D0);
        let help = "Pfeile/WASD Kamera   +/- Zoom   Leertaste Pause   Esc zurück";
        s.ttext((sw as i32 - Screen::twidth(help, Font::Small)) / 2, sh as i32 - 26, help, Font::Small, 0xA8B4D0);
        ctx.frame();
    }
    stop_workers();
}
