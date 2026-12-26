//! RostOS 3D-Engine (Software-Renderer)
//!
//! - Mathematik: Vektoren, 4x4-Matrizen, Perspektive, Kamera
//! - Vertex-Stufe: Transformation, Licht pro Eckpunkt (Umgebung + diffus + Glanz)
//! - Clipping an der vorderen Ebene, Rueckseiten-Entfernung
//! - Rasterizer: Kantenfunktionen, Tiefenpuffer, perspektivisch korrekte Texturen, Nebel
//! - Parallel: das Bild wird in Streifen geteilt, jeder CPU-Kern rendert einen Streifen

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::ops::{Add, Mul, Sub};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use libm::{cosf, sinf, sqrtf, tanf};

// ======================================================================= Mathematik

#[derive(Clone, Copy, Default)]
pub struct V3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const fn v3(x: f32, y: f32, z: f32) -> V3 {
    V3 { x, y, z }
}

impl Add for V3 { type Output = V3; fn add(self, o: V3) -> V3 { v3(self.x + o.x, self.y + o.y, self.z + o.z) } }
impl Sub for V3 { type Output = V3; fn sub(self, o: V3) -> V3 { v3(self.x - o.x, self.y - o.y, self.z - o.z) } }
impl Mul<f32> for V3 { type Output = V3; fn mul(self, s: f32) -> V3 { v3(self.x * s, self.y * s, self.z * s) } }

impl V3 {
    pub fn dot(self, o: V3) -> f32 { self.x * o.x + self.y * o.y + self.z * o.z }
    pub fn cross(self, o: V3) -> V3 {
        v3(self.y * o.z - self.z * o.y, self.z * o.x - self.x * o.z, self.x * o.y - self.y * o.x)
    }
    pub fn len(self) -> f32 { sqrtf(self.dot(self)) }
    pub fn norm(self) -> V3 {
        let l = self.len();
        if l > 1e-6 { self * (1.0 / l) } else { self }
    }
}

/// 4x4-Matrix, Zeilen-Reihenfolge, wirkt auf Spaltenvektoren: v' = M * v
#[derive(Clone, Copy)]
pub struct M4 {
    pub m: [f32; 16],
}

impl M4 {
    pub const fn identity() -> M4 {
        M4 { m: [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0] }
    }
    pub fn mul(&self, o: &M4) -> M4 {
        let mut r = [0.0f32; 16];
        for i in 0..4 {
            for j in 0..4 {
                let mut s = 0.0;
                for k in 0..4 { s += self.m[i * 4 + k] * o.m[k * 4 + j]; }
                r[i * 4 + j] = s;
            }
        }
        M4 { m: r }
    }
    pub fn translate(t: V3) -> M4 {
        let mut r = M4::identity();
        r.m[3] = t.x;
        r.m[7] = t.y;
        r.m[11] = t.z;
        r
    }
    pub fn scale(s: f32) -> M4 {
        let mut r = M4::identity();
        r.m[0] = s;
        r.m[5] = s;
        r.m[10] = s;
        r
    }
    pub fn rot_x(a: f32) -> M4 {
        let (s, c) = (sinf(a), cosf(a));
        M4 { m: [1.0, 0.0, 0.0, 0.0, 0.0, c, -s, 0.0, 0.0, s, c, 0.0, 0.0, 0.0, 0.0, 1.0] }
    }
    pub fn rot_y(a: f32) -> M4 {
        let (s, c) = (sinf(a), cosf(a));
        M4 { m: [c, 0.0, s, 0.0, 0.0, 1.0, 0.0, 0.0, -s, 0.0, c, 0.0, 0.0, 0.0, 0.0, 1.0] }
    }
    pub fn rot_z(a: f32) -> M4 {
        let (s, c) = (sinf(a), cosf(a));
        M4 { m: [c, -s, 0.0, 0.0, s, c, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0] }
    }
    pub fn perspective(fovy: f32, aspect: f32, near: f32, far: f32) -> M4 {
        let f = 1.0 / tanf(fovy / 2.0);
        M4 {
            m: [
                f / aspect, 0.0, 0.0, 0.0,
                0.0, f, 0.0, 0.0,
                0.0, 0.0, (far + near) / (near - far), 2.0 * far * near / (near - far),
                0.0, 0.0, -1.0, 0.0,
            ],
        }
    }
    pub fn look_at(eye: V3, target: V3, up: V3) -> M4 {
        let f = (target - eye).norm();
        let s = f.cross(up).norm();
        let u = s.cross(f);
        M4 {
            m: [
                s.x, s.y, s.z, -s.dot(eye),
                u.x, u.y, u.z, -u.dot(eye),
                -f.x, -f.y, -f.z, f.dot(eye),
                0.0, 0.0, 0.0, 1.0,
            ],
        }
    }
    pub fn point(&self, v: V3) -> [f32; 4] {
        let m = &self.m;
        [
            m[0] * v.x + m[1] * v.y + m[2] * v.z + m[3],
            m[4] * v.x + m[5] * v.y + m[6] * v.z + m[7],
            m[8] * v.x + m[9] * v.y + m[10] * v.z + m[11],
            m[12] * v.x + m[13] * v.y + m[14] * v.z + m[15],
        ]
    }
    pub fn dir(&self, v: V3) -> V3 {
        let m = &self.m;
        v3(m[0] * v.x + m[1] * v.y + m[2] * v.z, m[4] * v.x + m[5] * v.y + m[6] * v.z, m[8] * v.x + m[9] * v.y + m[10] * v.z)
    }
}

// ======================================================================= Meshes

#[derive(Clone, Copy)]
pub struct Vertex {
    pub pos: V3,
    pub normal: V3,
    pub u: f32,
    pub v: f32,
}

pub struct Mesh {
    pub verts: Vec<Vertex>,
    pub tris: Vec<[u32; 3]>,
}

impl Mesh {
    pub fn cube() -> Mesh {
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        let faces = [
            (v3(0.0, 0.0, 1.0), v3(1.0, 0.0, 0.0), v3(0.0, 1.0, 0.0)),
            (v3(0.0, 0.0, -1.0), v3(-1.0, 0.0, 0.0), v3(0.0, 1.0, 0.0)),
            (v3(1.0, 0.0, 0.0), v3(0.0, 0.0, -1.0), v3(0.0, 1.0, 0.0)),
            (v3(-1.0, 0.0, 0.0), v3(0.0, 0.0, 1.0), v3(0.0, 1.0, 0.0)),
            (v3(0.0, 1.0, 0.0), v3(1.0, 0.0, 0.0), v3(0.0, 0.0, -1.0)),
            (v3(0.0, -1.0, 0.0), v3(1.0, 0.0, 0.0), v3(0.0, 0.0, 1.0)),
        ];
        for (n, r, u) in faces {
            let b = verts.len() as u32;
            for (a, c, tu, tv) in [(-1.0, -1.0, 0.0, 1.0), (1.0, -1.0, 1.0, 1.0), (1.0, 1.0, 1.0, 0.0), (-1.0, 1.0, 0.0, 0.0)] {
                verts.push(Vertex { pos: n + r * a + u * c, normal: n, u: tu, v: tv });
            }
            tris.push([b, b + 1, b + 2]);
            tris.push([b, b + 2, b + 3]);
        }
        Mesh { verts, tris }
    }

    pub fn torus(big: f32, small: f32, seg: u32, ring: u32) -> Mesh {
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        for i in 0..=seg {
            let a = i as f32 / seg as f32 * core::f32::consts::TAU;
            for j in 0..=ring {
                let b = j as f32 / ring as f32 * core::f32::consts::TAU;
                let center = v3(cosf(a) * big, 0.0, sinf(a) * big);
                let n = v3(cosf(a) * cosf(b), sinf(b), sinf(a) * cosf(b));
                verts.push(Vertex { pos: center + n * small, normal: n, u: i as f32 / seg as f32 * 4.0, v: j as f32 / ring as f32 });
            }
        }
        let w = ring + 1;
        for i in 0..seg {
            for j in 0..ring {
                let p = i * w + j;
                tris.push([p, p + 1, p + w + 1]);
                tris.push([p, p + w + 1, p + w]);
            }
        }
        Mesh { verts, tris }
    }

    pub fn sphere(r: f32, seg: u32, ring: u32) -> Mesh {
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        for j in 0..=ring {
            let b = j as f32 / ring as f32 * core::f32::consts::PI;
            for i in 0..=seg {
                let a = i as f32 / seg as f32 * core::f32::consts::TAU;
                let n = v3(sinf(b) * cosf(a), cosf(b), sinf(b) * sinf(a));
                verts.push(Vertex { pos: n * r, normal: n, u: i as f32 / seg as f32 * 2.0, v: j as f32 / ring as f32 });
            }
        }
        let w = seg + 1;
        for j in 0..ring {
            for i in 0..seg {
                let p = j * w + i;
                tris.push([p, p + w + 1, p + w]);
                tris.push([p, p + 1, p + w + 1]);
            }
        }
        Mesh { verts, tris }
    }

    /// Bodenplatte aus n x n Feldern, Textur wiederholt sich `rep`-mal
    pub fn floor(size: f32, n: u32, rep: f32) -> Mesh {
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        for j in 0..=n {
            for i in 0..=n {
                let x = (i as f32 / n as f32 - 0.5) * size;
                let z = (j as f32 / n as f32 - 0.5) * size;
                verts.push(Vertex { pos: v3(x, 0.0, z), normal: v3(0.0, 1.0, 0.0), u: i as f32 / n as f32 * rep, v: j as f32 / n as f32 * rep });
            }
        }
        let w = n + 1;
        for j in 0..n {
            for i in 0..n {
                let p = j * w + i;
                tris.push([p, p + w, p + w + 1]);
                tris.push([p, p + w + 1, p + 1]);
            }
        }
        Mesh { verts, tris }
    }
}

// ======================================================================= Texturen

pub const TEX: usize = 256;

pub struct Texture {
    pub px: Vec<u32>,
}

impl Texture {
    pub fn new(f: impl Fn(usize, usize) -> u32) -> Texture {
        let mut px = vec![0u32; TEX * TEX];
        for y in 0..TEX {
            for x in 0..TEX {
                px[y * TEX + x] = f(x, y);
            }
        }
        Texture { px }
    }
}

// ======================================================================= Szene -> Dreiecke

#[derive(Clone, Copy)]
pub struct Light {
    pub pos: V3,
    pub color: V3,
}

/// Dreieck in Bildschirmkoordinaten, fertig zum Rastern
#[derive(Clone, Copy)]
pub struct Tri {
    x: [f32; 3],
    y: [f32; 3],
    iw: [f32; 3],  // 1/w (fuer Tiefe und perspektivische Korrektur)
    uw: [f32; 3],  // u/w
    vw: [f32; 3],  // v/w
    l: [[f32; 3]; 3], // Licht pro Eckpunkt (r, g, b)
    tex: u8,
    glow: u8,
}

#[derive(Clone, Copy)]
struct CV {
    c: [f32; 4],
    u: f32,
    v: f32,
    l: [f32; 3],
}

fn lerp_cv(a: &CV, b: &CV, t: f32) -> CV {
    let mut c = [0.0; 4];
    for i in 0..4 { c[i] = a.c[i] + (b.c[i] - a.c[i]) * t; }
    let mut l = [0.0; 3];
    for i in 0..3 { l[i] = a.l[i] + (b.l[i] - a.l[i]) * t; }
    CV { c, u: a.u + (b.u - a.u) * t, v: a.v + (b.v - a.v) * t, l }
}

const NEAR_W: f32 = 0.05;

pub struct Frame3d {
    pub tris: Vec<Tri>,
    pub w: f32,
    pub h: f32,
    pub submitted: usize,
}

impl Frame3d {
    pub fn new(w: usize, h: usize) -> Self {
        Frame3d { tris: Vec::with_capacity(8192), w: w as f32, h: h as f32, submitted: 0 }
    }

    /// Mesh transformieren, beleuchten, clippen und als Dreiecke ablegen
    pub fn draw(&mut self, mesh: &Mesh, model: &M4, view_proj: &M4, eye: V3, lights: &[Light], ambient: V3, tex: u8, glow: u8, shine: f32) {
        let mut cvs: Vec<CV> = Vec::with_capacity(mesh.verts.len());
        for v in &mesh.verts {
            let wp4 = model.point(v.pos);
            let wp = v3(wp4[0], wp4[1], wp4[2]);
            let n = model.dir(v.normal).norm();
            let mut l = [ambient.x, ambient.y, ambient.z];
            let view = (eye - wp).norm();
            for li in lights {
                let d = li.pos - wp;
                let dist = d.len();
                let ld = d * (1.0 / dist.max(1e-4));
                let att = 1.0 / (1.0 + 0.04 * dist * dist);
                let diff = n.dot(ld).max(0.0) * att;
                let h = (ld + view).norm();
                let mut spec = n.dot(h).max(0.0);
                spec = spec * spec;
                spec = spec * spec;
                spec = spec * spec;
                spec = spec * spec * shine * att;
                l[0] += li.color.x * (diff + spec);
                l[1] += li.color.y * (diff + spec);
                l[2] += li.color.z * (diff + spec);
            }
            cvs.push(CV { c: view_proj.point(wp), u: v.u, v: v.v, l });
        }
        for t in &mesh.tris {
            self.submitted += 1;
            let p = [cvs[t[0] as usize], cvs[t[1] as usize], cvs[t[2] as usize]];
            // An der vorderen Ebene clippen (w > NEAR_W)
            let inside = [p[0].c[3] > NEAR_W, p[1].c[3] > NEAR_W, p[2].c[3] > NEAR_W];
            let n_in = inside.iter().filter(|&&b| b).count();
            if n_in == 0 { continue; }
            if n_in == 3 {
                self.emit(&p[0], &p[1], &p[2], tex, glow);
                continue;
            }
            let mut poly: [CV; 4] = [p[0]; 4];
            let mut k = 0;
            for i in 0..3 {
                let a = &p[i];
                let b = &p[(i + 1) % 3];
                let ai = a.c[3] > NEAR_W;
                let bi = b.c[3] > NEAR_W;
                if ai { poly[k] = *a; k += 1; }
                if ai != bi {
                    let t = (NEAR_W - a.c[3]) / (b.c[3] - a.c[3]);
                    poly[k] = lerp_cv(a, b, t);
                    k += 1;
                }
            }
            if k >= 3 { self.emit(&poly[0], &poly[1], &poly[2], tex, glow); }
            if k == 4 { self.emit(&poly[0], &poly[2], &poly[3], tex, glow); }
        }
    }

    fn emit(&mut self, a: &CV, b: &CV, c: &CV, tex: u8, glow: u8) {
        let mut t = Tri { x: [0.0; 3], y: [0.0; 3], iw: [0.0; 3], uw: [0.0; 3], vw: [0.0; 3], l: [[0.0; 3]; 3], tex, glow };
        for (i, v) in [a, b, c].iter().enumerate() {
            let iw = 1.0 / v.c[3];
            t.x[i] = (v.c[0] * iw * 0.5 + 0.5) * self.w;
            t.y[i] = (0.5 - v.c[1] * iw * 0.5) * self.h;
            t.iw[i] = iw;
            t.uw[i] = v.u * iw;
            t.vw[i] = v.v * iw;
            t.l[i] = v.l;
        }
        // Rueckseiten weglassen (gegen den Uhrzeigersinn = vorne)
        let area = (t.x[1] - t.x[0]) * (t.y[2] - t.y[0]) - (t.x[2] - t.x[0]) * (t.y[1] - t.y[0]);
        if area >= 0.0 { return; }
        // Komplett ausserhalb?
        let minx = t.x[0].min(t.x[1]).min(t.x[2]);
        let maxx = t.x[0].max(t.x[1]).max(t.x[2]);
        let miny = t.y[0].min(t.y[1]).min(t.y[2]);
        let maxy = t.y[0].max(t.y[1]).max(t.y[2]);
        if maxx < 0.0 || maxy < 0.0 || minx >= self.w || miny >= self.h { return; }
        self.tris.push(t);
    }
}

// ======================================================================= Rasterizer

#[derive(Clone, Copy)]
pub struct Target {
    pub px: *mut u32,
    pub z: *mut f32,
    pub w: usize,
    pub h: usize,
}

#[derive(Clone, Copy)]
pub struct Style {
    pub sky_top: u32,
    pub sky_bottom: u32,
    pub fog: u32,
    pub fog_start: f32,
    pub fog_end: f32,
}

fn rgb_f(c: u32) -> [f32; 3] {
    [((c >> 16) & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, (c & 0xFF) as f32]
}

const BLOCK: usize = 8;

/// Streifen `band` von `bands` rendern. Die Zeilen sind in 8er-Bloecken verschraenkt
/// verteilt (Block b gehoert zu Streifen b % bands), damit alle Kerne gleich viel Arbeit haben.
fn raster_band(tris: &[Tri], tg: Target, texs: &[Texture], st: Style, band: usize, bands: usize) {
    let w = tg.w;
    let mine = |y: usize| (y / BLOCK) % bands == band;
    let top = rgb_f(st.sky_top);
    let bot = rgb_f(st.sky_bottom);
    for y in 0..tg.h {
        if !mine(y) { continue; }
        let t = y as f32 / tg.h as f32;
        let c = (((top[0] + (bot[0] - top[0]) * t) as u32) << 16)
            | (((top[1] + (bot[1] - top[1]) * t) as u32) << 8)
            | ((top[2] + (bot[2] - top[2]) * t) as u32);
        unsafe {
            let row = core::slice::from_raw_parts_mut(tg.px.add(y * w), w);
            row.fill(c);
            let zr = core::slice::from_raw_parts_mut(tg.z.add(y * w), w);
            zr.fill(0.0);
        }
    }
    let fog = rgb_f(st.fog);
    let fog_range = (st.fog_end - st.fog_start).max(0.01);
    for t in tris {
        let miny = t.y[0].min(t.y[1]).min(t.y[2]).max(0.0);
        let maxy = t.y[0].max(t.y[1]).max(t.y[2]).min(tg.h as f32 - 1.0);
        if miny > maxy { continue; }
        let minx = t.x[0].min(t.x[1]).min(t.x[2]).max(0.0);
        let maxx = t.x[0].max(t.x[1]).max(t.x[2]).min(w as f32 - 1.0);
        if minx > maxx { continue; }
        let area = (t.x[1] - t.x[0]) * (t.y[2] - t.y[0]) - (t.x[2] - t.x[0]) * (t.y[1] - t.y[0]);
        let inv_area = 1.0 / area;
        // Kantenfunktionen: Aenderung pro Pixel in x und y
        let e = |i: usize, j: usize| (t.y[i] - t.y[j], t.x[j] - t.x[i]);
        let (a0, b0) = e(1, 2);
        let (a1, b1) = e(2, 0);
        let (a2, b2) = e(0, 1);
        let tex = &texs[(t.tex as usize).min(texs.len() - 1)].px;
        let glow = t.glow as f32 / 255.0;
        let ys = miny as usize;
        let ye = maxy as usize;
        let xs = minx as usize;
        let xe = maxx as usize;
        for y in ys..=ye {
            if !mine(y) { continue; }
            let py = y as f32 + 0.5;
            let px0 = xs as f32 + 0.5;
            let mut w0 = (px0 - t.x[1]) * a0 + (py - t.y[1]) * b0;
            let mut w1 = (px0 - t.x[2]) * a1 + (py - t.y[2]) * b1;
            let mut w2 = (px0 - t.x[0]) * a2 + (py - t.y[0]) * b2;
            let row = y * w;
            for x in xs..=xe {
                // alle drei <= 0 (Dreiecke sind im Uhrzeigersinn auf dem Bildschirm)
                if w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0 {
                    let l0 = w0 * inv_area;
                    let l1 = w1 * inv_area;
                    let l2 = 1.0 - l0 - l1;
                    let iw = l0 * t.iw[0] + l1 * t.iw[1] + l2 * t.iw[2];
                    unsafe {
                        let zp = tg.z.add(row + x);
                        if iw > *zp {
                            *zp = iw;
                            let depth = 1.0 / iw;
                            let u = (l0 * t.uw[0] + l1 * t.uw[1] + l2 * t.uw[2]) * depth;
                            let v = (l0 * t.vw[0] + l1 * t.vw[1] + l2 * t.vw[2]) * depth;
                            let tu = ((u * TEX as f32) as i32 as usize) & (TEX - 1);
                            let tv = ((v * TEX as f32) as i32 as usize) & (TEX - 1);
                            let tc = tex[tv * TEX + tu];
                            let tr = ((tc >> 16) & 0xFF) as f32;
                            let tgc = ((tc >> 8) & 0xFF) as f32;
                            let tb = (tc & 0xFF) as f32;
                            let lr = l0 * t.l[0][0] + l1 * t.l[1][0] + l2 * t.l[2][0];
                            let lg = l0 * t.l[0][1] + l1 * t.l[1][1] + l2 * t.l[2][1];
                            let lb = l0 * t.l[0][2] + l1 * t.l[1][2] + l2 * t.l[2][2];
                            let mut r = tr * (lr + glow);
                            let mut g = tgc * (lg + glow);
                            let mut b = tb * (lb + glow);
                            let f = ((depth - st.fog_start) / fog_range).clamp(0.0, 1.0);
                            r += (fog[0] - r) * f;
                            g += (fog[1] - g) * f;
                            b += (fog[2] - b) * f;
                            let r = (r.min(255.0)) as u32;
                            let g = (g.min(255.0)) as u32;
                            let b = (b.min(255.0)) as u32;
                            *tg.px.add(row + x) = (r << 16) | (g << 8) | b;
                        }
                    }
                }
                w0 += a0;
                w1 += a1;
                w2 += a2;
            }
        }
    }
}

// ======================================================================= Parallel

struct Job {
    tris: *const Tri,
    n: usize,
    tg: Target,
    texs: *const Texture,
    ntex: usize,
    style: Style,
    bands: usize,
}

static mut JOB: Job = Job {
    tris: core::ptr::null(),
    n: 0,
    tg: Target { px: core::ptr::null_mut(), z: core::ptr::null_mut(), w: 0, h: 0 },
    texs: core::ptr::null(),
    ntex: 0,
    style: Style { sky_top: 0, sky_bottom: 0, fog: 0, fog_start: 0.0, fog_end: 1.0 },
    bands: 1,
};
static GEN: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicUsize = AtomicUsize::new(0);
static RUN: AtomicBool = AtomicBool::new(false);
static NEXT_WORKER: AtomicUsize = AtomicUsize::new(1);
static WORKERS: AtomicUsize = AtomicUsize::new(0);

unsafe fn run_band(i: usize) {
    let j = &*core::ptr::addr_of!(JOB);
    let tris = core::slice::from_raw_parts(j.tris, j.n);
    let texs = core::slice::from_raw_parts(j.texs, j.ntex);
    raster_band(tris, j.tg, texs, j.style, i, j.bands);
}

/// Render-Task: wartet auf ein neues Bild, rendert seinen Streifen
fn worker() {
    let me = NEXT_WORKER.fetch_add(1, Ordering::AcqRel);
    let mut seen = GEN.load(Ordering::Acquire);
    let mut idle = 0u32;
    while RUN.load(Ordering::Acquire) {
        let g = GEN.load(Ordering::Acquire);
        if g != seen {
            seen = g;
            idle = 0;
            let bands = unsafe { (*core::ptr::addr_of!(JOB)).bands };
            if me < bands {
                unsafe { run_band(me) };
                DONE.fetch_add(1, Ordering::AcqRel);
            }
        } else {
            idle += 1;
            if idle < 2000 { core::hint::spin_loop(); } else { crate::sched::sleep_ms(1); }
        }
    }
    WORKERS.fetch_sub(1, Ordering::AcqRel);
}

/// Render-Tasks starten (einer weniger als Kerne: der Aufrufer rendert mit)
pub fn start_workers(n: usize) {
    RUN.store(true, Ordering::Release);
    NEXT_WORKER.store(1, Ordering::Release);
    for _ in 0..n {
        WORKERS.fetch_add(1, Ordering::AcqRel);
        crate::sched::spawn_ex("3d-render", worker, true, crate::sched::PRIO_UI);
    }
}

pub fn stop_workers() {
    RUN.store(false, Ordering::Release);
    let end = crate::idt::ticks() + 500;
    while WORKERS.load(Ordering::Acquire) > 0 && crate::idt::ticks() < end {
        crate::sched::sleep_ms(1);
    }
}

/// Bild rendern: bands = 1 -> nur dieser Kern, sonst parallel
pub fn render(frame: &Frame3d, tg: Target, texs: &[Texture], style: Style, bands: usize) {
    let bands = bands.max(1);
    unsafe {
        let j = &mut *core::ptr::addr_of_mut!(JOB);
        j.tris = frame.tris.as_ptr();
        j.n = frame.tris.len();
        j.tg = tg;
        j.texs = texs.as_ptr();
        j.ntex = texs.len();
        j.style = style;
        j.bands = bands;
    }
    if bands == 1 {
        unsafe { run_band(0) };
        return;
    }
    DONE.store(0, Ordering::Release);
    GEN.fetch_add(1, Ordering::AcqRel);
    unsafe { run_band(0) };
    let end = crate::idt::ticks() + 2000;
    while DONE.load(Ordering::Acquire) < bands - 1 {
        core::hint::spin_loop();
        if crate::idt::ticks() > end { break; } // Sicherheitsnetz
    }
}
