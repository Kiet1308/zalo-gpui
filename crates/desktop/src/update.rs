//! Updates from the project's public releases, fetched with the `curl` that comes with Windows 10 and 11. Without it
//! there are no updates, and nothing else changes.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

const REPO: &str = "Kiet1308/zalo-gpui";
const FILE: &str = "zalo-gpui.exe";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: (u32, u32, u32),
    pub tag: String,
    /// SHA-256 of the program, as GitHub computed it.
    digest: String,
}

pub fn current() -> (u32, u32, u32) {
    parse(env!("CARGO_PKG_VERSION")).unwrap_or_default()
}

/// `v1.2.3` or `1.2.3`.
fn parse(tag: &str) -> Option<(u32, u32, u32)> {
    let mut parts = tag.strip_prefix('v').unwrap_or(tag).split('.').map(|p| p.parse().ok());
    let v = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(v)
}

fn curl(args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("curl");
    cmd.args(["-fsSL", "--retry", "2", "--max-time", "900"]).args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// The newest release, when it is newer than this program. Blocks; not for the main thread.
pub fn check() -> Option<Release> {
    let answer = curl(&[&format!("https://api.github.com/repos/{REPO}/releases/latest")])?;
    let r = release(&answer)?;
    (r.version > current()).then_some(r)
}

fn release(json: &[u8]) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let tag = v["tag_name"].as_str()?;
    // The tag goes into a command line and a file name.
    let version = parse(tag)?;
    let asset = v["assets"].as_array()?.iter().find(|a| a["name"] == FILE)?;
    let digest = asset["digest"].as_str()?.strip_prefix("sha256:")?.to_ascii_lowercase();
    Some(Release { version, tag: tag.to_owned(), digest })
}

/// Downloads a release next to the running program and puts it in its place. The running one keeps going from its
/// new name until it is restarted. Blocks for as long as the download takes.
pub fn install(r: &Release) -> Result<(), String> {
    install_to(r, &std::env::current_exe().map_err(|e| e.to_string())?)
}

fn install_to(r: &Release, exe: &Path) -> Result<(), String> {
    let dir = std::env::temp_dir().join("zalo-gpui").join(format!("update-{}", r.tag));
    std::fs::create_dir_all(&dir).map_err(|e| format!("Không tạo được thư mục tạm: {e}"))?;
    let new = dir.join(FILE);
    let url = format!("https://github.com/{REPO}/releases/download/{}/{FILE}", r.tag);
    curl(&["-o", &new.to_string_lossy(), &url]).ok_or("Không tải được bản mới")?;
    let done = verify(&new, &r.digest).and_then(|()| replace(&new, exe));
    let _ = std::fs::remove_dir_all(&dir);
    done
}

fn verify(file: &Path, digest: &str) -> Result<(), String> {
    let bytes = std::fs::read(file).map_err(|e| format!("Không đọc được bản mới: {e}"))?;
    if zalo_core::crypto::sha256_hex(&bytes) == digest {
        Ok(())
    } else {
        Err("Bản tải về bị lỗi, hãy thử lại".into())
    }
}

/// Swaps `new` in for `exe`, or leaves everything as it was.
fn replace(new: &Path, exe: &Path) -> Result<(), String> {
    let fail = |what: &str, e: std::io::Error| format!("{what}: {e}");
    let fresh = exe.with_extension("new");
    std::fs::copy(new, &fresh).map_err(|e| fail("Không chép được bản mới", e))?;
    // Windows lets a running program be renamed, but not overwritten.
    let old = old(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).map_err(|e| fail("Không đổi được tên bản cũ", e))?;
    if let Err(e) = std::fs::rename(&fresh, exe) {
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&fresh);
        return Err(fail("Không thay được bản mới", e));
    }
    Ok(())
}

fn old(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

/// Removes what the last update left behind.
pub fn clean() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(old(&exe));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn releases_are_read() {
        let json = |tag: &str, name: &str| {
            format!(r#"{{"tag_name":"{tag}","assets":[{{"name":"{name}","digest":"sha256:AB12"}}]}}"#)
        };
        let r = release(json("v1.4.0", FILE).as_bytes()).unwrap();
        assert_eq!((r.version, &*r.tag, &*r.digest), ((1, 4, 0), "v1.4.0", "ab12"));
        assert!(release(json("v1.4.0", "other.zip").as_bytes()).is_none());
        assert!(release(json("latest --repo evil/x", FILE).as_bytes()).is_none());
        assert!(release(b"{}").is_none());
        assert!((0, 10, 0) > parse("v0.9.9").unwrap());
        assert_eq!((parse("1.2"), parse("1.2.3.4")), (None, None));
    }

    #[test]
    #[ignore = "needs the network and a release"]
    fn the_latest_release_installs() {
        let r = release(&curl(&[&format!("https://api.github.com/repos/{REPO}/releases/latest")]).unwrap()).unwrap();
        let dir = std::env::temp_dir().join(format!("zalo-latest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("app.exe");
        std::fs::write(&exe, "old").unwrap();
        install_to(&r, &exe).unwrap();
        assert!(std::fs::read(&exe).unwrap().starts_with(b"MZ"));
        // A damaged download must not replace anything.
        let bad = Release { digest: "00".into(), ..r };
        assert!(install_to(&bad, &exe).is_err());
        assert!(std::fs::read(&exe).unwrap().starts_with(b"MZ"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_program_is_swapped_or_left_alone() {
        let dir = std::env::temp_dir().join(format!("zalo-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, new) = (dir.join("app.exe"), dir.join("down.exe"));
        std::fs::write(&exe, "v1").unwrap();
        std::fs::write(&new, "v2").unwrap();
        assert!(verify(&new, &zalo_core::crypto::sha256_hex(b"v2")).is_ok());
        assert!(verify(&new, "00").is_err());
        replace(&new, &exe).unwrap();
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "v2");
        assert_eq!(std::fs::read_to_string(old(&exe)).unwrap(), "v1");
        assert!(replace(&dir.join("missing"), &exe).is_err());
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "v2");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
