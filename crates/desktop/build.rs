//! Embeds the app icon on Windows. GPUI uses icon resource 1 for its windows.

include!("src/logo.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/logo.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    std::fs::write(out.join("app.ico"), ico(&[16, 24, 32, 48, 64])).unwrap();
    let rc = out.join("app.rc");
    std::fs::write(&rc, "1 ICON \"app.ico\"\n").unwrap();
    embed_resource::compile(&rc, embed_resource::NONE).manifest_optional().unwrap();
}

/// Icon file with one uncompressed 32-bit image per size.
fn ico(sizes: &[usize]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|s| dib(*s)).collect();
    let mut out = vec![0, 0, 1, 0, sizes.len() as u8, 0];
    let mut offset = 6 + 16 * sizes.len();
    for (s, img) in sizes.iter().zip(&images) {
        out.extend([*s as u8, *s as u8, 0, 0, 1, 0, 32, 0]);
        out.extend((img.len() as u32).to_le_bytes());
        out.extend((offset as u32).to_le_bytes());
        offset += img.len();
    }
    out.extend(images.concat());
    out
}

fn dib(size: usize) -> Vec<u8> {
    let mut out = vec![];
    // BITMAPINFOHEADER; the height covers the colour rows and the mask rows.
    out.extend(40u32.to_le_bytes());
    out.extend((size as u32).to_le_bytes());
    out.extend((size as u32 * 2).to_le_bytes());
    out.extend([1, 0, 32, 0]);
    out.extend([0; 24]);
    for row in pixels(size).chunks(size * 4).rev() {
        out.extend(row);
    }
    // Unused by 32-bit icons but required: one bit per pixel, rows padded to four bytes.
    out.extend(vec![0; size.div_ceil(32) * 4 * size]);
    out
}
