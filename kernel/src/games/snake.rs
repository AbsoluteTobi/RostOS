use super::overlay;
use crate::input::*;
use crate::{sfmt, Ctx, RUST};

const CELL: i32 = 20;
const HUD: i32 = 40;
const CAP: usize = 4096;

#[derive(Clone, Copy, PartialEq)]
struct Pt(i16, i16);

pub fn run(ctx: &mut Ctx) {
    let gw = (ctx.scr.w / CELL) as i16;
    let gh = ((ctx.scr.h - HUD) / CELL) as i16;
    let ox = (ctx.scr.w - gw as i32 * CELL) / 2;
    let oy = HUD + (ctx.scr.h - HUD - gh as i32 * CELL) / 2;

    let mut body = [Pt(0, 0); CAP];
    let mut head = 0usize;
    let mut len = 0usize;
    let mut dir = Pt(1, 0);
    let mut next_dir = dir;
    let mut food = Pt(0, 0);
    let mut score = 0u32;
    let mut best = 0u32;
    let mut tick = 0u32;
    let mut speed = 8u32;
    let mut dead = false;
    let mut paused = false;
    let mut fresh = true;

    loop {
        if fresh {
            len = 4;
            head = 3;
            for i in 0..4 {
                body[i] = Pt(gw / 2 - 3 + i as i16, gh / 2);
            }
            dir = Pt(1, 0);
            next_dir = dir;
            score = 0;
            speed = 8;
            dead = false;
            food = place_food(ctx, &body, head, len, gw, gh);
            fresh = false;
        }

        let k = &ctx.keys;
        if k.hit(ESC) {
            return;
        }
        if dead {
            if k.hit(ENTER) || k.hit(SPACE) {
                fresh = true;
            }
        } else {
            if k.hit(P) {
                paused = !paused;
            }
            let want = if k.hit(UP) || k.hit(W) { Some(Pt(0, -1)) }
                else if k.hit(DOWN) || k.hit(S) { Some(Pt(0, 1)) }
                else if k.hit(LEFT) || k.hit(A) { Some(Pt(-1, 0)) }
                else if k.hit(RIGHT) || k.hit(D) { Some(Pt(1, 0)) }
                else { None };
            if let Some(nd) = want {
                if nd.0 != -dir.0 || nd.1 != -dir.1 {
                    next_dir = nd;
                }
            }

            if !paused {
                tick += 1;
            }
            if tick >= speed {
                tick = 0;
                dir = next_dir;
                let h = body[head];
                let nh = Pt(h.0 + dir.0, h.1 + dir.1);
                let wall = nh.0 < 0 || nh.1 < 0 || nh.0 >= gw || nh.1 >= gh;
                // Schwanzende darf betreten werden (es bewegt sich weiter)
                let hit_self = (0..len - 1).any(|i| body[(head + CAP - i) % CAP] == nh);
                if wall || hit_self {
                    dead = true;
                    crate::sound::sfx(crate::sound::Sfx::Die);
                    if score > best {
                        best = score;
                    }
                } else {
                    head = (head + 1) % CAP;
                    body[head] = nh;
                    if nh == food {
                        crate::sound::sfx(crate::sound::Sfx::Eat);
                        len = (len + 1).min(CAP - 1);
                        score += 10;
                        if score % 50 == 0 && speed > 3 {
                            speed -= 1;
                        }
                        food = place_food(ctx, &body, head, len, gw, gh);
                    }
                }
            }
        }

        // --- Zeichnen ---
        let s = &mut ctx.scr;
        s.clear(0x0B0F0B);
        for y in 0..gh {
            for x in 0..gw {
                if (x + y) % 2 == 0 {
                    s.rect(ox + x as i32 * CELL, oy + y as i32 * CELL, CELL, CELL, 0x111811);
                }
            }
        }
        s.frame_rect(ox - 3, oy - 3, gw as i32 * CELL + 6, gh as i32 * CELL + 6, 3, 0x2E4A2E);

        let fx = ox + food.0 as i32 * CELL + CELL / 2;
        let fy = oy + food.1 as i32 * CELL + CELL / 2;
        s.circle(fx, fy, CELL / 2 - 2, 0xE03030);
        s.rect(fx - 1, fy - CELL / 2, 3, 5, 0x40A040);

        for i in 0..len {
            let p = body[(head + CAP - i) % CAP];
            let shade = 255 - ((i * 120 / len.max(1)) as u32);
            let c = if i == 0 { RUST } else { (shade / 3) << 16 | shade << 8 | (shade / 4) };
            s.rect(ox + p.0 as i32 * CELL + 1, oy + p.1 as i32 * CELL + 1, CELL - 2, CELL - 2, c);
        }
        // Augen
        let h = body[head];
        let hx = ox + h.0 as i32 * CELL;
        let hy = oy + h.1 as i32 * CELL;
        s.rect(hx + 5, hy + 5, 4, 4, 0);
        s.rect(hx + CELL - 9, hy + 5, 4, 4, 0);

        let hud = sfmt!("SNAKE   Punkte: {}   Rekord: {}", score, best);
        s.text_s(14, 12, hud.as_str(), 2, 0xE0FFE0);
        let help = "P: Pause  Esc: Menue";
        s.text(s.w - crate::gfx::Screen::text_width(help, 1) - 10, 16, help, 1, 0x80A080);

        if dead {
            overlay(s, "GAME OVER", 0xFF5050, "Enter: Nochmal   Esc: Menue");
        } else if paused {
            overlay(s, "PAUSE", 0xFFFFFF, "P: Weiter");
        }
        ctx.frame();
    }
}

fn place_food(ctx: &mut Ctx, body: &[Pt; CAP], head: usize, len: usize, gw: i16, gh: i16) -> Pt {
    for _ in 0..1000 {
        let p = Pt(ctx.rng.range(gw as u32) as i16, ctx.rng.range(gh as u32) as i16);
        if !(0..len).any(|i| body[(head + CAP - i) % CAP] == p) {
            return p;
        }
    }
    Pt(0, 0)
}
