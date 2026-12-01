//! Fills a folder with made-up data for `zalo-gpui --offline <dir>`: `cargo run --release --example seed -- <dir>`

use std::path::Path;
use zalo_core::{
    Body, Contact, Kind, Message, Quote, Status, Thread,
    crypto::md5_hex,
    store::{Flag, Store},
};

const ME: u64 = 1;
const FIRST: [&str; 8] = ["Nguyễn", "Trần", "Lê", "Phạm", "Hoàng", "Đặng", "Bùi", "Vũ"];
const LAST: [&str; 8] = ["An", "Bình", "Châu", "Dũng", "Hương", "Khánh", "Linh", "Quân"];
const LINES: [&str; 8] = [
    "Chào bạn, hôm nay thế nào rồi?",
    "Mai mình họp lúc 9 giờ nhé, nhớ mang theo tài liệu.",
    "Ok 👍",
    "Xem giúp mình link này https://www.example.com/tai-lieu?id=42 được không?",
    "Đoạn này dài một chút để kiểm tra việc xuống dòng trong bong bóng, phần lớn tin nhắn công việc đều có độ dài cỡ này hoặc hơn.",
    "😂😂😂",
    "Tối nay đi ăn không?",
    "Mình gửi lại báo cáo rồi đó.",
];

fn name(i: u64) -> String {
    format!("{} {} {}", FIRST[(i % 8) as usize], LAST[(i / 8 % 8) as usize], LAST[(i / 64 % 8) as usize])
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: seed <dir>");
    let dir = Path::new(&dir);
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    let store = Store::open(&dir.join("zalo.db")).unwrap();
    store.set("me", &format!(r#"{{"id":{ME},"name":"Người Dùng Thử","avatar":""}}"#)).unwrap();
    store.set("uid", &ME.to_string()).unwrap();

    // Pictures are served from the cache, keyed the way the engine keys them.
    let url = |kind: &str, i: u64| format!("https://demo.zdn.vn/{kind}/{i}.png");
    for i in 0..40 {
        let save = |kind: &str, w: u32, h: u32| {
            let png = picture(w, h, i as u32);
            std::fs::write(dir.join("cache").join(md5_hex(url(kind, i))), png).unwrap();
        };
        save("ava", 120, 120);
        save("photo", 1280, 960);
    }

    let contacts = |kind: Kind, n: u64| -> Vec<Contact> {
        (0..n)
            .map(|i| Contact {
                id: 1000 + i,
                name: if kind == Kind::User { name(i) } else { format!("Nhóm {} {}", name(i), i) },
                avatar: url("ava", i % 40),
                extra: if kind == Kind::User { zalo_core::now_ms() as i64 - i as i64 * 600_000 } else { 3 + i as i64 },
                is_friend: true,
            })
            .collect()
    };
    store.set_contacts(Kind::User, &contacts(Kind::User, 1500)).unwrap();
    store.set_contacts(Kind::Group, &contacts(Kind::Group, 500)).unwrap();

    let now = zalo_core::now_ms() as i64;
    let mut id = 10_000_000;
    for (kind, n) in [(Kind::User, 1500u64), (Kind::Group, 500)] {
        for c in 0..n {
            let t = Thread { kind, id: 1000 + c };
            let count = if c == 0 { 20_000 } else { 90 };
            store
                .batch(|s| {
                    for k in 0..count {
                        id += 1;
                        let from = if k % 3 == 0 { ME } else { 1000 + (c + k / 4) % 60 };
                        let body = match k % 11 {
                            7 => Body::Photo {
                                url: url("photo", (c + k) % 40),
                                thumb: url("photo", (c + k) % 40),
                                w: 1280,
                                h: 960,
                                caption: String::new(),
                            },
                            9 => Body::File {
                                url: String::new(),
                                name: format!("bao-cao-{k}.pdf"),
                                size: 48_000 * (k + 1),
                            },
                            r => Body::Text { text: LINES[(r % 8) as usize].into() },
                        };
                        let quote = (k % 17 == 5).then(|| {
                            Box::new(Quote { owner: ME, msg_id: id - 3, name: name(c), text: LINES[1].into() })
                        });
                        let m = Message {
                            id,
                            cli_id: id,
                            from,
                            from_name: name(from % 1000),
                            ts: now - c as i64 * 900_000 - (count - k) as i64 * 70_000,
                            msg_type: "webchat".into(),
                            body,
                            quote,
                            status: Status::Seen,
                            reacts: vec![],
                        };
                        s.put_msg(t, &m, c < 5 && k + 3 > count)?;
                        if k % 23 == 0 {
                            s.react(t, id, 1001, "/-heart")?;
                        }
                    }
                    Ok(())
                })
                .unwrap();
        }
    }
    store.flag(Thread { kind: Kind::User, id: 1003 }, Flag::Pinned, 1).unwrap();
    println!("{} tin nhắn", id - 10_000_000);
}

/// Minimal uncompressed PNG with a gradient, so the example needs no image encoder.
fn picture(w: u32, h: u32, seed: u32) -> Vec<u8> {
    use std::io::Write;
    let mut raw = Vec::with_capacity(((w * 3 + 1) * h) as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            let c = |k: u32| ((x * 160 / w + y * 90 / h + seed * k) % 256) as u8;
            raw.extend([c(37), c(61), c(97)]);
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::fast());
    z.write_all(&raw).unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = vec![];
    head.extend(w.to_be_bytes());
    head.extend(h.to_be_bytes());
    head.extend([8, 2, 0, 0, 0]);
    for (kind, data) in [(b"IHDR", head), (b"IDAT", z.finish().unwrap()), (b"IEND", vec![])] {
        out.extend((data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(&data);
        out.extend(kind);
        out.extend(&data);
        out.extend(crc.sum().to_be_bytes());
    }
    out
}
