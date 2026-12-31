//! The same data drives the client set and prediction. Half extents are metres.
use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Deserialize)]
pub(super) struct Map {
    pub v: u32,
    pub half: [f32; 2],
    pub radius: f32,
    pub aim: [f32; 8],
    pub walk: f32,
    pub sprint: f32,
    pub ads: f32,
    pub cover: Vec<[f32; 5]>,
    pub spawn: Vec<[f32; 2]>,
    pub weapons: [[u32; 5]; 2],
}

pub(super) const JSON: &str = include_str!("layout.json");
pub(super) fn map() -> &'static Map {
    static DATA: OnceLock<Map> = OnceLock::new();
    DATA.get_or_init(|| serde_json::from_str(JSON).expect("validated deck layout"))
}
pub(super) fn fingerprint() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    use sha2::{Digest, Sha256};
    HASH.get_or_init(|| hex::encode(Sha256::digest(JSON.trim().as_bytes())))
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct V(pub f32, pub f32, pub f32);
impl V {
    pub fn add(self, b: V) -> V {
        V(self.0 + b.0, self.1 + b.1, self.2 + b.2)
    }
    pub fn sub(self, b: V) -> V {
        self.add(b.mul(-1.))
    }
    pub fn mul(self, k: f32) -> V {
        V(k * self.0, k * self.1, k * self.2)
    }
    pub fn dot(self, b: V) -> f32 {
        self.0 * b.0 + self.1 * b.1 + self.2 * b.2
    }
    pub fn len(self) -> f32 {
        self.dot(self).sqrt()
    }
    pub fn unit(self) -> V {
        self.mul(1. / self.len().max(0.00001))
    }
    pub fn packed(self) -> [f32; 3] {
        [self.0, self.1, self.2]
    }
    pub fn high(self, y: f32) -> V {
        V(self.0, self.1 + y, self.2)
    }
    pub fn forward(yaw: f32, pitch: f32) -> V {
        let (s, c) = yaw.to_radians().sin_cos();
        let (p, q) = pitch.to_radians().sin_cos();
        V(s * q, p, c * q)
    }
}
pub(super) fn walk(at: V, yaw: f32, side: f32, forward: f32, distance: f32) -> V {
    let m = map();
    let mut pos = [at.0, at.2];
    let f = V::forward(yaw, 0.);
    let d = f.mul(forward).add(V(f.2, 0., -f.0).mul(side));
    let delta = d.mul(distance / d.len().max(1.));
    for (i, step) in [delta.0, delta.2].into_iter().enumerate() {
        let max = m.half[i] - m.radius;
        let mut x = (pos[i] + step).clamp(-max, max);
        let j = 1 - i;
        for b in &m.cover {
            let r = b[i + 2] + m.radius;
            if (x - b[i]).abs() < r && (pos[j] - b[j]).abs() < b[j + 2] + m.radius - 0.0001 {
                x = b[i] + if pos[i] < b[i] { -r } else { r };
            }
        }
        pos[i] = x;
    }
    V(pos[0], 0., pos[1])
}
fn slab(near: &mut f32, far: &mut f32, v: f32, d: f32, r: f32) -> bool {
    if d.abs() < 1e-6 {
        return v.abs() <= r;
    }
    let t = (-r - v) / d;
    let u = (r - v) / d;
    *near = near.max(t.min(u));
    *far = far.min(t.max(u));
    *far >= *near
}
pub(super) fn barrier(o: V, d: V, mut end: f32, pad: f32) -> f32 {
    let m = map();
    for (p, v, h) in [(o.0, d.0, m.half[0]), (o.2, d.2, m.half[1])] {
        if v.abs() > 1e-6 {
            end = end.min(((h - pad) * v.signum() - p) / v)
        }
    }
    if d.1 < -1e-6 {
        end = end.min((pad - o.1) / d.1)
    }
    for &[x, z, rx, rz, h] in &m.cover {
        let (mut a, mut b) = (0., end);
        if slab(&mut a, &mut b, o.0 - x, d.0, rx + pad)
            && slab(&mut a, &mut b, o.2 - z, d.2, rz + pad)
            && slab(&mut a, &mut b, o.1 - h * 0.5, d.1, h * 0.5 + pad)
        {
            end = a
        }
    }
    end.max(0.)
}
pub(super) fn clear(a: V, b: V) -> bool {
    let d = b.sub(a);
    barrier(a, d.unit(), d.len(), 0.) >= d.len() - 0.0001
}
fn sphere(o: V, d: V, r: f32) -> f32 {
    let v = o.dot(d);
    let c = o.dot(o) - r * r;
    if c <= 0. {
        return 0.;
    }
    if v >= 0. || v * v < c {
        return f32::INFINITY;
    }
    -v - (v * v - c).sqrt()
}
// Vertical capsule plus a separate head sphere. Team colour and animation
// never change their size. Pick the nearest actual surface, not the centre.
fn target(o: V, d: V, b: V) -> (f32, bool) {
    let v = o.sub(b);
    let head = sphere(v.high(-1.625), d, 0.211);
    let mut body = sphere(v.high(-1.119), d, 0.301).min(sphere(v.high(-0.31), d, 0.301));
    let a = d.0 * d.0 + d.2 * d.2;
    let k = v.0 * d.0 + v.2 * d.2;
    let c = v.0 * v.0 + v.2 * v.2 - 0.301 * 0.301;
    if a > 1e-6 && k * k >= a * c {
        let t = (-k - (k * k - a * c).sqrt()) / a;
        if t >= 0. && (0.31..=1.119).contains(&(v.1 + d.1 * t)) {
            body = body.min(t)
        }
    }
    (body.min(head), head < body)
}
fn trace(o: V, d: V, end: f32, bodies: &[(usize, V)]) -> (V, Option<(usize, bool)>) {
    let mut distance = barrier(o, d, end, 0.);
    let mut hit = None;
    for &(slot, b) in bodies {
        let (t, h) = target(o, d, b);
        if t < distance {
            distance = t;
            hit = Some((slot, h))
        }
    }
    (o.add(d.mul(distance)), hit)
}
pub(super) struct Impact {
    pub point: V,
    pub hit: Option<(usize, bool)>,
    pub blocked: bool,
}
pub(super) fn shoot(at: V, yaw: f32, pitch: f32, ads: bool, bodies: &[(usize, V)]) -> Impact {
    let [eye, side, rise, hip, zoom, sx, sy, reach] = map().aim;
    let f = V::forward(yaw, pitch);
    let r = V::forward(yaw + 90., 0.);
    let anchor = at.high(eye);
    let offset = r
        .mul(side)
        .high(rise)
        .add(f.mul(-if ads { zoom } else { hip }));
    let arm = barrier(anchor, offset.unit(), offset.len(), 0.12);
    let camera = anchor.add(offset.unit().mul(arm));
    let (aim, under_reticle) = trace(camera, f, 75., bodies);
    // The muzzle is offset from the shoulder camera. A second, physical ray
    // can veto an obstructed shot. It must never select a different target,
    // award a hit after a reticle miss, or promote a body shot to a headshot.
    let confirmed = |physical: Option<(usize, bool)>| {
        match (under_reticle, physical) {
            (Some((a, head)), Some((b, contact))) if a == b => Some((a, head && contact)),
            _ => None,
        }
    };
    let pivot = at.high(sy);
    let shoulder = pivot.add(r.mul(sx));
    let muzzle = shoulder.add(f.mul(reach));
    for (a, b) in [(pivot, shoulder), (shoulder, muzzle)] {
        let step = b.sub(a);
        let (point, hit) = trace(a, step.unit(), step.len(), bodies);
        if hit.is_some() || point.sub(b).len() > 0.0001 {
            return Impact {
                point,
                hit: confirmed(hit),
                blocked: hit.is_none(),
            };
        }
    }
    let path = aim.sub(muzzle);
    if path.dot(f) <= 0.001 {
        return Impact {
            point: aim,
            hit: None,
            blocked: true,
        };
    }
    let (point, hit) = trace(muzzle, path.unit(), path.len() + 0.003, bodies);
    Impact {
        point,
        hit: confirmed(hit),
        blocked: hit.is_none() && point.sub(aim).len() > 0.03,
    }
}
