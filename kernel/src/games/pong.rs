use super::{absf, clampf, overlay};
use crate::input::*;
use crate::{sfmt, Ctx, RUST};

const WIN: u32 = 7;

pub fn run(ctx: &mut Ctx) {
    let w = ctx.scr.w as f32;
    let h = ctx.scr.h as f32;
    let ph = h / 6.0;
    let pw = 14.0;
    let bs = 14.0;
    let px = 30.0;
    let cx = w - 30.0 - pw;

    let mut py = (h - ph) / 2.0;
    let mut cy = py;
    let (mut bx, mut by, mut vx, mut vy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut sp = 0u32;
    let mut sc = 0u32;
    let mut serve_timer = 0u32;
    let mut serve_dir = 1.0f32;
    let mut new_round = true;
    let mut over = false;
    let mut paused = false;

    loop {
        let k = &ctx.keys;
        if k.hit(ESC) {
            return;
        }
        if over {
            if k.hit(ENTER) || k.hit(SPACE) {
                sp = 0;
                sc = 0;
                over = false;
                new_round = true;
            }
        } else if k.hit(P) {
            paused = !paused;
        }

        if new_round {
            bx = (w - bs) / 2.0;
            by = (h - bs) / 2.0;
            vx = 0.0;
            vy = 0.0;
            serve_timer = 45;
            new_round = false;
        }

        if !over && !paused {
            // Spieler
            let speed = 8.0;
            if k.held(UP) || k.held(W) { py -= speed; }
            if k.held(DOWN) || k.held(S) { py += speed; }
            py = clampf(py, 0.0, h - ph);

            // Computer folgt dem Ball, aber begrenzt schnell
            let target = by + bs / 2.0 - ph / 2.0;
            let cmax = 5.2 + (sp as f32) * 0.25;
            let d = target - cy;
            if vx > 0.0 || absf(d) > ph {
                cy += clampf(d, -cmax, cmax);
            }
            cy = clampf(cy, 0.0, h - ph);

            if serve_timer > 0 {
                serve_timer -= 1;
                if serve_timer == 0 {
                    vx = 6.0 * serve_dir;
                    vy = (ctx.rng.range(80) as f32 - 40.0) / 10.0;
                }
            }

            bx += vx;
            by += vy;
            if by < 0.0 { by = 0.0; vy = absf(vy); crate::sound::sfx(crate::sound::Sfx::Wall); }
            if by > h - bs { by = h - bs; vy = -absf(vy); crate::sound::sfx(crate::sound::Sfx::Wall); }

            // Schlaeger-Kollision
            if vx < 0.0 && bx <= px + pw && bx + bs >= px && by + bs >= py && by <= py + ph {
                bx = px + pw;
                crate::sound::sfx(crate::sound::Sfx::Bounce);
                let off = (by + bs / 2.0 - (py + ph / 2.0)) / (ph / 2.0);
                vx = clampf(-vx * 1.06, 0.0, 15.0);
                vy = off * 7.0;
            }
            if vx > 0.0 && bx + bs >= cx && bx <= cx + pw && by + bs >= cy && by <= cy + ph {
                bx = cx - bs;
                crate::sound::sfx(crate::sound::Sfx::Bounce);
                let off = (by + bs / 2.0 - (cy + ph / 2.0)) / (ph / 2.0);
                vx = -clampf(vx * 1.06, 0.0, 15.0);
                vy = off * 7.0;
            }

            if bx < -bs * 2.0 {
                sc += 1;
                crate::sound::sfx(crate::sound::Sfx::LoseLife);
                serve_dir = -1.0;
                new_round = true;
            } else if bx > w + bs {
                sp += 1;
                crate::sound::sfx(crate::sound::Sfx::Score);
                serve_dir = 1.0;
                new_round = true;
            }
            if sp >= WIN || sc >= WIN {
                over = true;
                crate::sound::sfx(if sp >= WIN { crate::sound::Sfx::Win } else { crate::sound::Sfx::Die });
            }
        }

        // --- Zeichnen ---
        let s = &mut ctx.scr;
        s.clear(0x080810);
        let mut y = 10;
        while y < s.h {
            s.rect(s.w / 2 - 3, y, 6, 20, 0x303048);
            y += 36;
        }
        let a = sfmt!("{}", sp);
        let b = sfmt!("{}", sc);
        s.text_s(s.w / 2 - 80 - crate::gfx::Screen::text_width(a.as_str(), 6), 30, a.as_str(), 6, 0xE0E0FF);
        s.text_s(s.w / 2 + 80, 30, b.as_str(), 6, 0xE0E0FF);
        s.text(20, s.h - 20, "Du (W/S oder Pfeile)", 1, 0x707090);
        s.text(s.w - 100, s.h - 20, "Computer", 1, 0x707090);

        s.rect(px as i32, py as i32, pw as i32, ph as i32, RUST);
        s.rect(cx as i32, cy as i32, pw as i32, ph as i32, 0x50A0FF);
        s.rect(bx as i32, by as i32, bs as i32, bs as i32, 0xFFFFFF);

        if over {
            let (t, c) = if sp >= WIN { ("GEWONNEN!", 0x60FF60) } else { ("VERLOREN", 0xFF5050) };
            overlay(s, t, c, "Enter: Nochmal   Esc: Menue");
        } else if paused {
            overlay(s, "PAUSE", 0xFFFFFF, "P: Weiter");
        }
        ctx.frame();
    }
}
