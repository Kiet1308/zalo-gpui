//! Talks to the real servers without an account: `cargo test -p zalo-core --test live -- --ignored --nocapture`

use std::time::Duration;
use zalo_core::{
    crypto,
    http::{Client, USER_AGENT},
    login::QrEvent,
};

#[test]
#[ignore = "needs network"]
fn qr_code_is_issued() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let client = Client::new(&crypto::new_imei(USER_AGENT).unwrap(), None).unwrap();
        let mut png = vec![];
        // Nobody scans it, so the poll is cut short once the image is in.
        let flow = client.login_qr(|e| {
            if let QrEvent::Code(p) = e {
                png = p;
            }
        });
        let _ = tokio::time::timeout(Duration::from_secs(12), flow).await;
        println!("qr: {} bytes", png.len());
        assert!(png.starts_with(b"\x89PNG"));
    });
}

#[test]
#[ignore = "needs network"]
fn sync_module_runs_in_the_sandbox() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let wasm = rt.block_on(zalo_core::sync::download_module(&Client::new("probe", None).unwrap())).unwrap();
    let mut z = zalo_core::zproto::ZProto::new(&wasm).unwrap();
    let (a, b) = (z.key_pair().unwrap(), z.key_pair().unwrap());
    println!("module {} KB, keys {}/{} bytes", wasm.len() / 1024, a.public.len(), a.private.len());
    assert_ne!(a.private, b.private);
    assert!((32..=33).contains(&a.public.len()) && (32..=64).contains(&a.private.len()));
    assert!(a.public.iter().any(|b| *b != a.public[0]));
    // Garbage has to come back as an error, not a crash.
    assert!(z.open_metadata(&[1, 2, 3], &a, &b).is_err());
    assert!(z.open_message(&[0; 64], &[0; 64]).is_err());
    assert!(z.key_pair().is_ok());
}

#[test]
#[ignore = "needs network"]
fn web_version_is_detected() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let client = Client::new("probe", None).unwrap();
        let found = client.detect_version(None).await;
        println!("version: {found:?}");
        assert!(found.unwrap().1 >= 600);
    });
}
