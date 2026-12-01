// The app mark, drawn in code so there is no binary asset. Shared with build.rs through `include!`.

/// A rounded tile with a speech bubble: `size` x `size` BGRA pixels, top row first.
pub fn pixels(size: usize) -> Vec<u8> {
    let inside = |x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, rad: f32| {
        let dx = (l + rad - x).max(x - (r - rad)).max(0.);
        let dy = (t + rad - y).max(y - (b - rad)).max(0.);
        dx * dx + dy * dy <= rad * rad
    };
    // Coordinates are on a 32 unit grid; 4x4 samples per pixel smooth the edges.
    let sample = |x: f32, y: f32| -> (u32, u32) {
        let tail = (21. ..=26.).contains(&y) && x >= 10. && x <= 10. + (26. - y) * 1.2;
        let bubble = inside(x, y, 6., 7., 26., 22., 5.) || tail;
        let tile = inside(x, y, 0., 0., 32., 32., 8.);
        (tile as u32, bubble as u32)
    };
    let mut out = Vec::with_capacity(size * size * 4);
    for py in 0..size {
        for px in 0..size {
            let (mut tile, mut bubble) = (0, 0);
            for s in 0..16 {
                let at = |p: usize, k: usize| (p as f32 + (k as f32 + 0.5) / 4.) * 32. / size as f32;
                let (t, b) = sample(at(px, s % 4), at(py, s / 4));
                tile += t;
                bubble += b;
            }
            let mix = |base: u32| (base * 16 + (255 - base) * bubble) / 16;
            out.extend([mix(0xd6) as u8, mix(0x6f) as u8, mix(0x1f) as u8, (tile * 255 / 16) as u8]);
        }
    }
    out
}
