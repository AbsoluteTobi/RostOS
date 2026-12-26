//! plasma.rapp – eigenes Fenster mit animiertem Plasma-Effekt.
//! Klick = andere Farben, Esc oder q = beenden.
#![no_std]
#![no_main]

use rapp::*;

const W: usize = 320;
const H: usize = 200;
static mut PIX: [u32; W * H] = [0; W * H];
static mut SIN: [i32; 256] = [0; 256];

fn palette(v: i32, scheme: u32) -> u32 {
    let v = (v & 255) as u32;
    let tri = |x: u32| if x < 128 { x * 2 } else { (255 - x) * 2 };
    let (r, g, b) = match scheme % 3 {
        0 => (tri(v), tri((v + 85) & 255), tri((v + 170) & 255)),
        1 => (tri(v) / 3, tri((v + 40) & 255), 255 - tri(v) / 2),
        _ => (255 - tri(v) / 3, tri((v + 120) & 255) / 2, tri(v)),
    };
    (r.min(255) << 16) | (g.min(255) << 8) | b.min(255)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    let Some(win) = Window::open(W as u32, H as u32, "Plasma (.rapp)") else {
        println!("Kein Fenster bekommen");
        exit(1)
    };
    println!("Plasma läuft in eigenem Fenster. Esc/q oder Fenster schließen beendet es.");
    unsafe {
        for i in 0..256 {
            SIN[i] = (libm::sinf(i as f32 * core::f32::consts::TAU / 256.0) * 127.0) as i32;
        }
    }
    let mut scheme = 0u32;
    let mut frames = 0u64;
    let start = time_ms();
    loop {
        let t = ((time_ms() - start) / 16) as i32;
        unsafe {
            for y in 0..H as i32 {
                for x in 0..W as i32 {
                    let s = |i: i32| SIN[(i & 255) as usize];
                    let v = s(x + t) + s(y * 2 - t) + s((x + y + t * 2) / 2) + s(((x - 160) * (x - 160) + (y - 100) * (y - 100)) / 64 + t);
                    PIX[y as usize * W + x as usize] = palette(v / 2 + t, scheme);
                }
            }
            win.present(&*core::ptr::addr_of!(PIX));
        }
        frames += 1;
        while let Some(e) = win.event() {
            match e {
                Event::Click(_, _) => scheme += 1,
                Event::Char('q') | Event::Key(KEY_ESC) => {
                    println!("{} Bilder gezeigt. Tschüss!", frames);
                    exit(0)
                }
                _ => {}
            }
        }
        sleep(16);
    }
}
