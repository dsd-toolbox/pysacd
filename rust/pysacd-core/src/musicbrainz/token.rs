//! The OAuth token file (ported from `save_token`, `load_token`, `check_folder` and
//! `check_private` in `src/pysacd/isrcsubmit.py`). The file holds secrets: it is created
//! owner-only from the start under an unpredictable temporary name and moved into place, never
//! followed through a symlink, and a folder or file that others can write or read is refused.

use super::MbError;
use crate::json::{self, Json};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn err<T>(s: String) -> Result<T, MbError> {
    Err(MbError(s))
}

/// Largest token file read.
const MAX_TOKEN: u64 = 1 << 20;

#[cfg(unix)]
pub fn check_folder(folder: &Path) -> Result<(), MbError> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(folder).map_err(|e| MbError(format!("{}: {e}", folder.display())))?;
    let probe_uid = own_uid(folder)?;
    if m.uid() != probe_uid {
        return err(format!("{} belongs to another user; the token is not saved there", folder.display()));
    }
    if m.mode() & 0o022 != 0 {
        return err(format!("{} is writable by other users; run chmod go-w on it (or chmod 700)", folder.display()));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn check_folder(_folder: &Path) -> Result<(), MbError> {
    Ok(())
}

/// The user id of this process, found without `libc`: `/proc/self` belongs to it on Linux; on
/// other systems a temporary file made in the folder does.
#[cfg(unix)]
fn own_uid(folder: &Path) -> Result<u32, MbError> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(m) = fs::metadata("/proc/self") {
        return Ok(m.uid());
    }
    let probe = folder.join(format!(".probe-{}", std::process::id()));
    let f = fs::OpenOptions::new().write(true).create_new(true).open(&probe).map_err(|e| MbError(format!("{}: {e}", probe.display())))?;
    let uid = f.metadata().map(|m| m.uid()).map_err(|e| MbError(e.to_string()));
    drop(f);
    let _ = fs::remove_file(&probe);
    uid
}

/// Refuse a token file that anyone but its owner can read or write (POSIX only).
pub fn check_private(mode: u32, path: &Path) -> Result<(), MbError> {
    if cfg!(unix) && mode & 0o077 != 0 {
        return err(format!("{} is readable by others; chmod 600 it", path.display()));
    }
    Ok(())
}

fn tmp_name(path: &Path) -> PathBuf {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos());
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.{}.{nanos:08x}.tmp", std::process::id()))
}

/// Serialise a flat token object: strings, whole numbers and numbers, as the Python code stores.
pub fn to_json(token: &[(String, Json)]) -> String {
    fn quote(s: &str) -> String {
        let mut o = String::from("\"");
        for c in s.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('"');
        o
    }
    let parts: Vec<String> = token
        .iter()
        .filter_map(|(k, v)| {
            let v = match v {
                Json::Str(s) => quote(s),
                Json::Int(i) => i.to_string(),
                Json::Float(f) if f.is_finite() => f.to_string(),
                Json::Bool(b) => b.to_string(),
                _ => return None,
            };
            Some(format!("{}:{v}", quote(k)))
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

/// Write the token owner-only: a new file (`create_new`, mode 0600 from creation), then renamed.
pub fn save_token(token: &[(String, Json)], path: &Path) -> Result<(), MbError> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let io = |e: std::io::Error| MbError(format!("{}: {e}", path.display()));
    if !folder.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().recursive(true).mode(0o700).create(folder).map_err(io)?;
        }
        #[cfg(not(unix))]
        fs::create_dir_all(folder).map_err(io)?;
    }
    check_folder(folder)?;
    let tmp = tmp_name(path);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc_o_nofollow());
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        f.write_all(to_json(token).as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

/// `O_NOFOLLOW` of the platforms this builds on (Linux and the BSDs, macOS).
#[cfg(unix)]
fn libc_o_nofollow() -> i32 {
    if cfg!(any(target_os = "macos", target_os = "ios", target_os = "freebsd", target_os = "netbsd", target_os = "openbsd")) {
        0x100
    } else if cfg!(any(target_arch = "x86", target_arch = "x86_64")) {
        0o400000 // Linux x86
    } else {
        0o100000 // Linux arm, aarch64, riscv: the generic ABI
    }
}

/// The token, or `None` when there is no file (or it is not a JSON object). A file that others
/// can read, or a symlink, is an error.
pub fn load_token(path: &Path) -> Result<Option<Json>, MbError> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc_o_nofollow());
    }
    let f = match opts.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return err(format!("{}: {e}", path.display())),
    };
    let m = f.metadata().map_err(|e| MbError(format!("{}: {e}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        check_private(m.mode(), path)?; // the file actually opened
    }
    if m.len() > MAX_TOKEN {
        return err(format!("{} is larger than {MAX_TOKEN} bytes", path.display()));
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(f, MAX_TOKEN), &mut text)
        .map_err(|e| MbError(format!("{}: {e}", path.display())))?;
    match json::parse(&text) {
        Ok(v) if v.is_obj() => Ok(Some(v)),
        _ => Ok(None),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pysacd-token-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
        d
    }

    fn token() -> Vec<(String, Json)> {
        vec![("access_token".into(), Json::Str("a\"b".into())), ("expires_at".into(), Json::Int(5))]
    }

    #[test]
    fn saved_token_is_private_and_loads_back() {
        let d = dir("roundtrip");
        let p = d.join("sub").join("t.json");
        save_token(&token(), &p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        let t = load_token(&p).unwrap().unwrap();
        assert_eq!(t.get("access_token").and_then(Json::as_str), Some("a\"b"));
        assert_eq!(t.get("expires_at"), Some(&Json::Int(5)));
        assert!(fs::read_dir(p.parent().unwrap()).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_file_is_none_and_garbage_is_none() {
        let d = dir("missing");
        let p = d.join("t.json");
        assert_eq!(load_token(&p).unwrap(), None);
        fs::write(&p, "[1]").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(load_token(&p).unwrap(), None);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn readable_token_file_is_refused() {
        let d = dir("mode");
        let p = d.join("t.json");
        fs::write(&p, "{}").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_token(&p).unwrap_err().0.contains("readable by others"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn group_writable_folder_is_refused() {
        let d = dir("folder");
        fs::set_permissions(&d, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(save_token(&token(), &d.join("t.json")).unwrap_err().0.contains("writable by other users"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn symlinked_token_file_is_not_followed() {
        let d = dir("link");
        let real = d.join("real.json");
        fs::write(&real, "{}").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let link = d.join("t.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(load_token(&link).is_err());
        let _ = fs::remove_dir_all(&d);
    }
}
