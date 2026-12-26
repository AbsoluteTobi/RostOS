use super::{absf, clampf, overlay};
use crate::input::*;
use crate::{sfmt, Ctx};

const COLS: usize = 10;
const ROWS: usize = 6;
const ROW_COLORS: [u32; ROWS] = [0xFF4040, 0xFF8C1A, 0xFFD21A, 0x4CD94C, 0x3FA7FF, 0xA05CFF];

pub fn run(ctx: &mut Ctx) {
    let w = ctx.scr.w as f32;
    let h = ctx.scr.h as f32;
    let margin = 30.0;
    let gap = 6.0;
    let bw = (w - 2.0 * margin - gap * (COLS as f32 - 1.0)) / COLS as f32;
    let bh = 22.0;
    let top = 80.0;
    let padw = 120.0;
    let padh = 14.0;
    let pady = h - 50.0;
    let r = 7.0;

    let mut bricks = [[true; COLS]; ROWS];
    let mut padx = (w - padw) / 2.0;
    let (mut bx, mut by, mut vx, mut vy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    let mut stuck = true;
    let mut lives = 3u32;
    let mut score = 0u32;
    let mut left = COLS * ROWS;
    let mut state = 0u8; // 0 = Spiel, 1 = verloren, 2 = gewonnen
    let mut paused = false;

    loop {
        let k = &ctx.keys;
        if k.hit(ESC) {
            return;
        }
        if state != 0 {
            if k.hit(ENTER) || k.hit(SPACE) {
                bricks = [[true; COLS]; ROWS];
                lives = 3;
                score = 0;
                left = COLS * ROWS;
                stuck = true;
                state = 0;
            }
        } else if k.hit(P) {
            paused = !paused;
        }

        if state == 0 && !paused {
            let speed = 10.0;
            if k.held(LEFT) || k.held(A) { padx -= speed; }
            if k.held(RIGHT) || k.held(D) { padx += speed; }
            padx = clampf(padx, 0.0, w - padw);

            if stuck {
                bx = padx + padw / 2.0;
                by = pady - r - 1.0;
                if k.hit(SPACE) || k.hit(ENTER) || k.hit(UP) {
                    stuck = false;
                    vx = (ctx.rng.range(60) as f32 - 30.0) / 10.0;
                    vy = -6.5;
                }
            } else {
                let ox = bx;
                bx += vx;
                by += vy;
                if bx < r { bx = r; vx = absf(vx); }
                if bx > w - r { bx = w - r; vx = -absf(vx); }
                if by < r + 40.0 { by = r + 40.0; vy = absf(vy); }

                // Schlaeger
                if vy > 0.0 && by + r >= pady && by - r <= pady + padh && bx >= padx - r && bx <= padx + padw + r {
                    by = pady - r;
                    crate::sound::sfx(crate::sound::Sfx::Bounce);
                    let off = (bx - (padx + padw / 2.0)) / (padw / 2.0);
                    vx = off * 7.0;
                    vy = -absf(vy);
                }

                // Steine
                'outer: for row in 0..ROWS {
                    for col in 0..COLS {
                        if !bricks[row][col] { continue; }
                        let x0 = margin + col as f32 * (bw + gap);
                        let y0 = top + row as f32 * (bh + gap);
                        if bx + r > x0 && bx - r < x0 + bw && by + r > y0 && by - r < y0 + bh {
                            bricks[row][col] = false;
                            crate::sound::sfx(crate::sound::Sfx::Brick);
                            left -= 1;
                            score += (ROWS - row) as u32 * 10;
                            if ox + r <= x0 || ox - r >= x0 + bw { vx = -vx; } else { vy = -vy; }
                            // etwas schneller mit der Zeit
                            vy = clampf(vy * 1.01, -10.0, 10.0);
                            break 'outer;
                        }
                    }
                }
                if left == 0 && state == 0 { state = 2; crate::sound::sfx(crate::sound::Sfx::Win); }

                if by > h + r {
                    lives -= 1;
                    crate::sound::sfx(crate::sound::Sfx::LoseLife);
                    stuck = true;
                    if lives == 0 { state = 1; }
                }
            }
        }

        // --- Zeichnen ---
        let s = &mut ctx.scr;
        s.gradient(0x0A0A18, 0x18081A);
        for row in 0..ROWS {
            for col in 0..COLS {
                if !bricks[row][col] { continue; }
                let x = (margin + col as f32 * (bw + gap)) as i32;
                let y = (top + row as f32 * (bh + gap)) as i32;
                let c = ROW_COLORS[row];
                s.rect(x, y, bw as i32, bh as i32, c);
                s.rect(x, y, bw as i32, 4, crate::gfx::blend(c, 0xFFFFFF, 110));
                s.rect(x, y + bh as i32 - 4, bw as i32, 4, crate::gfx::blend(c, 0, 100));
            }
        }
        s.rect(padx as i32, pady as i32, padw as i32, padh as i32, 0xE0E0E0);
        s.rect(padx as i32, pady as i32, padw as i32, 4, 0xFFFFFF);
        s.circle(bx as i32, by as i32, r as i32, 0xFFFFFF);

        s.rect(0, 0, s.w, 40, 0x000000);
        let hud = sfmt!("BREAKOUT   Punkte: {}", score);
        s.text_s(14, 12, hud.as_str(), 2, 0xFFFFFF);
        for i in 0..lives as i32 {
            s.circle(s.w - 30 - i * 26, 20, 8, 0xFF5070);
        }
        if stuck && state == 0 {
            s.text_center(pady as i32 - 60, "Leertaste: Ball abschiessen", 2, 0xC0C0C0);
        }

        match state {
            1 => overlay(s, "GAME OVER", 0xFF5050, "Enter: Nochmal   Esc: Menue"),
            2 => overlay(s, "GEWONNEN!", 0x60FF60, "Enter: Nochmal   Esc: Menue"),
            _ => if paused { overlay(s, "PAUSE", 0xFFFFFF, "P: Weiter") },
        }
        ctx.frame();
    }
}
