//! Looks at videos and makes them playable: `video <file>...`. Nothing leaves this computer.

use std::{path::Path, time::Instant};
use zalo_core::video;

fn main() {
    for (i, name) in std::env::args().skip(1).enumerate() {
        let path = Path::new(&name);
        let dir = std::env::temp_dir().join("zalo-gpui").join(format!("video-test-{i}"));
        std::fs::create_dir_all(&dir).unwrap();
        let t = Instant::now();
        let info = match video::look(path, &dir.join("thumb.jpg")) {
            Ok(i) => i,
            Err(e) => {
                println!("{name}: {e}");
                continue;
            }
        };
        let looked = t.elapsed();
        let t = Instant::now();
        let steps = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = steps.clone();
        let made =
            video::playable(path, &info, &dir, move |_| _ = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let size = made.as_ref().map(|p| std::fs::metadata(p).map_or(0, |m| m.len() / 1000));
        println!(
            "{name}: {}x{} {} ms, looked {looked:?}; {} {size:?} kB in {:?}, {} steps, {}",
            info.w,
            info.h,
            info.ms,
            if made.as_ref().is_ok_and(|p| p == path) { "as it is" } else { "encoded" },
            t.elapsed(),
            steps.load(std::sync::atomic::Ordering::Relaxed),
            dir.display(),
        );
    }
}
