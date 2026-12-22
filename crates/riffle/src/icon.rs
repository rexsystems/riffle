//! The app icon, drawn in code: a stone in the current.

/// RGBA pixels of the icon at any size.
pub fn pixels(size: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    const STEPS: u32 = 4;
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0.0f32; 4];
            for s in 0..STEPS * STEPS {
                let at = |v: u32, i: u32| (v as f32 + (i as f32 + 0.5) / STEPS as f32) / size as f32 * 2.0 - 1.0;
                let c = color(at(x, s % STEPS), at(y, s / STEPS));
                for (a, b) in sum.iter_mut().zip([c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]) {
                    *a += b;
                }
            }
            let a = sum[3].max(1e-6);
            let n = (STEPS * STEPS) as f32;
            out.extend([sum[0] / a, sum[1] / a, sum[2] / a, sum[3] / n].map(|v| (v * 255.0).round() as u8));
        }
    }
    out
}

fn color(x: f32, y: f32) -> [f32; 4] {
    const DEEP: [f32; 4] = [0.078, 0.204, 0.231, 1.0];
    const FOAM: [f32; 4] = [0.686, 0.788, 0.769, 1.0];
    const STONE: [f32; 4] = [0.851, 0.824, 0.765, 1.0];
    const TROUT: [f32; 4] = [0.941, 0.478, 0.294, 1.0];
    // Rounded square.
    let edge = 0.94f32;
    let r = 0.42;
    let (qx, qy) = ((x.abs() - edge + r).max(0.0), (y.abs() - edge + r).max(0.0));
    if qx.hypot(qy) > r || x.abs() > edge || y.abs() > edge {
        return [0.0; 4];
    }
    // The stone, wider than high.
    let (u, v) = ((x + 0.02) / 0.44, (y - 0.02) / 0.34);
    let d = u * u + v * v;
    if d < 0.8 {
        let (tx, ty) = (x + 0.02, y - 0.02);
        // A play mark, so nobody mistakes it for a pebble collection.
        let inside = tx > -0.11 && ty.abs() < (0.17 - tx) * 0.62;
        return if inside { TROUT } else { STONE };
    }
    // Stream function of flow around it: every line is a level of it.
    let psi = v * (1.0 - 1.0 / d.max(0.8));
    let level = psi / 0.62;
    let near = (level - level.round()).abs();
    // Level 0 would run straight into the stone.
    if near < 0.13 && level.round() != 0.0 { FOAM } else { DEEP }
}

pub fn window_icon() -> Option<winit::window::Icon> {
    winit::window::Icon::from_rgba(pixels(64), 64, 64).ok()
}
