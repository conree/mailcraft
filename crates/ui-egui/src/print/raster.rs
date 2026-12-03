// SPDX-FileCopyrightText: MailCraft contributors
// SPDX-License-Identifier: MIT OR Apache-2.0
//! Drawing a pass of the window onto a page, in memory, without the GPU: the triangles egui
//! tessellated, filled with their vertex colours and the textures egui handed out (its font
//! atlas, the pictures), blended as egui blends them (premultiplied alpha, in gamma space).
//!
//! Every size is checked before memory is taken: a page and a texture are capped, a triangle is
//! drawn only where it meets the page and its clip rectangle, and nothing is indexed unchecked.

use std::collections::HashMap;

use egui::epaint::textures::TexturesDelta;
use egui::epaint::{ClippedPrimitive, ImageData, Primitive, TextureId};
use egui::{Color32, ColorImage, Pos2};

/// The widest or tallest a texture or a page may be, in pixels.
pub(crate) const MAX_SIDE: usize = 16_384;

/// The textures a pass hands out, kept in memory as they come.
#[derive(Default)]
pub(crate) struct Textures(HashMap<TextureId, ColorImage>);

impl Textures {
    /// Takes in what a pass set and freed: a whole texture, or a patch of one.
    pub(crate) fn apply(&mut self, delta: &TexturesDelta) {
        for (id, deltas) in &delta.set {
            for d in deltas {
                let ImageData::Color(image) = &d.image;
                let image: &ColorImage = image;
                let [w, h] = image.size;
                if w > MAX_SIDE || h > MAX_SIDE || image.pixels.len() != w.saturating_mul(h) {
                    continue;
                }
                match d.pos {
                    None => {
                        self.0.insert(*id, image.clone());
                    }
                    Some([x0, y0]) => {
                        let Some(target) = self.0.get_mut(id) else { continue };
                        let [tw, th] = target.size;
                        for y in 0..h {
                            for x in 0..w {
                                let (tx, ty) = (x0.saturating_add(x), y0.saturating_add(y));
                                if tx >= tw || ty >= th {
                                    continue;
                                }
                                if let (Some(src), Some(dst)) = (image.pixels.get(y * w + x), target.pixels.get_mut(ty * tw + tx)) {
                                    *dst = *src;
                                }
                            }
                        }
                    }
                }
            }
        }
        for id in &delta.free {
            self.0.remove(id);
        }
    }

    fn get(&self, id: TextureId) -> Option<&ColorImage> {
        self.0.get(&id)
    }
}

/// A page of `size` pixels, white, with the part of the drawing from `top` (pixels) down painted
/// on it. `ppp` is pixels per point.
pub(crate) fn page(primitives: &[ClippedPrimitive], textures: &Textures, ppp: f32, top: f32, size: [usize; 2]) -> ColorImage {
    let [w, h] = [size[0].min(MAX_SIDE), size[1].min(MAX_SIDE)];
    let mut canvas = ColorImage::filled([w, h], Color32::WHITE);
    for p in primitives {
        let Primitive::Mesh(mesh) = &p.primitive else { continue };
        let texture = textures.get(mesh.texture_id);
        let clip = [p.clip_rect.min.x * ppp, p.clip_rect.min.y * ppp - top, p.clip_rect.max.x * ppp, p.clip_rect.max.y * ppp - top];
        // Wholly above or below the page: nothing to do.
        if clip[3] <= 0.0 || clip[1] >= h as f32 {
            continue;
        }
        for &[i0, i1, i2] in mesh.indices.as_chunks::<3>().0 {
            let v = |i: u32| mesh.vertices.get(i as usize);
            let (Some(a), Some(b), Some(c)) = (v(i0), v(i1), v(i2)) else { continue };
            let at = |p: Pos2| Pos2::new(p.x * ppp, p.y * ppp - top);
            triangle(&mut canvas, clip, [at(a.pos), at(b.pos), at(c.pos)], [a.uv, b.uv, c.uv], [a.color, b.color, c.color], texture);
        }
    }
    canvas
}

fn edge(a: Pos2, b: Pos2, x: f32, y: f32) -> f32 {
    (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x)
}

fn triangle(canvas: &mut ColorImage, clip: [f32; 4], p: [Pos2; 3], uv: [Pos2; 3], color: [Color32; 3], texture: Option<&ColorImage>) {
    let area = edge(p[0], p[1], p[2].x, p[2].y);
    if area.abs() < 1e-6 || !area.is_finite() {
        return;
    }
    let [w, h] = canvas.size;
    let min_x = p.iter().map(|q| q.x).fold(f32::INFINITY, f32::min).max(clip[0]).max(0.0);
    let min_y = p.iter().map(|q| q.y).fold(f32::INFINITY, f32::min).max(clip[1]).max(0.0);
    let max_x = p.iter().map(|q| q.x).fold(f32::NEG_INFINITY, f32::max).min(clip[2]).min(w as f32);
    let max_y = p.iter().map(|q| q.y).fold(f32::NEG_INFINITY, f32::max).min(clip[3]).min(h as f32);
    if !(min_x < max_x && min_y < max_y) {
        return;
    }
    let (x0, y0) = (min_x.floor() as usize, min_y.floor() as usize);
    let (x1, y1) = ((max_x.ceil() as usize).min(w), (max_y.ceil() as usize).min(h));
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        if py < clip[1] || py >= clip[3] {
            continue;
        }
        for x in x0..x1 {
            let px = x as f32 + 0.5;
            if px < clip[0] || px >= clip[2] {
                continue;
            }
            let w0 = edge(p[1], p[2], px, py) / area;
            let w1 = edge(p[2], p[0], px, py) / area;
            let w2 = 1.0 - w0 - w1;
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let mix = |f: fn(Color32) -> u8| -> f32 { w0 * f32::from(f(color[0])) + w1 * f32::from(f(color[1])) + w2 * f32::from(f(color[2])) };
            let mut src = [mix(|c| c.r()), mix(|c| c.g()), mix(|c| c.b()), mix(|c| c.a())];
            if let Some(t) = texture {
                let u = w0 * uv[0].x + w1 * uv[1].x + w2 * uv[2].x;
                let v = w0 * uv[0].y + w1 * uv[1].y + w2 * uv[2].y;
                let s = sample(t, u, v);
                for (c, k) in src.iter_mut().zip(s) {
                    *c = *c * k / 255.0;
                }
            }
            if src[3] <= 0.0 {
                continue;
            }
            let Some(dst) = canvas.pixels.get_mut(y * w + x) else { continue };
            let keep = 1.0 - (src[3] / 255.0).clamp(0.0, 1.0);
            let blend = |s: f32, d: u8| (s + f32::from(d) * keep).round().clamp(0.0, 255.0) as u8;
            *dst = Color32::from_rgba_premultiplied(blend(src[0], dst.r()), blend(src[1], dst.g()), blend(src[2], dst.b()), blend(src[3], dst.a()));
        }
    }
}

/// The texture at `(u, v)` (0–1 across it), bilinear, premultiplied.
fn sample(t: &ColorImage, u: f32, v: f32) -> [f32; 4] {
    let [w, h] = t.size;
    if w == 0 || h == 0 {
        return [255.0; 4];
    }
    let x = (u * w as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let y = (v * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (x.floor() as usize, y.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let px = |x: usize, y: usize| t.pixels.get(y * w + x).copied().unwrap_or(Color32::TRANSPARENT);
    let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    let ch = |f: fn(Color32) -> u8| {
        let top = f32::from(f(a)) * (1.0 - fx) + f32::from(f(b)) * fx;
        let bottom = f32::from(f(c)) * (1.0 - fx) + f32::from(f(d)) * fx;
        top * (1.0 - fy) + bottom * fy
    };
    [ch(|c| c.r()), ch(|c| c.g()), ch(|c| c.b()), ch(|c| c.a())]
}
