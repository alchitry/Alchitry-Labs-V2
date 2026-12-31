use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use libloading::Library;

use crate::error::{InterfaceError, Result};

static EXTRACT_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
enum CachedLoadError {
    Unsupported(String),
    LibraryLoad(String),
}

impl CachedLoadError {
    fn from_error(err: InterfaceError) -> Self {
        match err {
            InterfaceError::Unsupported(msg) => Self::Unsupported(msg),
            other => Self::LibraryLoad(other.to_string()),
        }
    }

    fn to_error(&self) -> InterfaceError {
        match self {
            Self::Unsupported(msg) => InterfaceError::Unsupported(msg.clone()),
            Self::LibraryLoad(msg) => InterfaceError::LibraryLoad(msg.clone()),
        }
    }
}

/// Process-wide lock serializing one-time native USB initialization (`dlopen` of bundled FTDI
/// dylibs and `rusb::Context::new()`).
///
/// On macOS, `libftd3xx` and `libftd2xx` run static constructors (`__mod_init_func`) that
/// initialize an embedded `libusb` and spawn polling/Darwin IOKit event threads while holding the
/// `dyld` loader lock. Running those initializers concurrently with each other or with
/// `rusb::Context::new()` can deadlock inside `dyld`/IOKit.
pub(crate) fn native_usb_init_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const D2XX_BYTES: Option<(&str, &[u8])> = Some((
    "ftd2xx.dll",
    include_bytes!("../../../resources/native/windows/x64/FTD2XX64.dll"),
));
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const D2XX_BYTES: Option<(&str, &[u8])> = Some((
    "libftd2xx.so",
    include_bytes!("../../../resources/native/linux/x64/libftd2xx.so.1.4.34"),
));
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const D2XX_BYTES: Option<(&str, &[u8])> = Some((
    "libftd2xx.so",
    include_bytes!("../../../resources/native/linux/arm64/libftd2xx.so.1.4.34"),
));
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const D2XX_BYTES: Option<(&str, &[u8])> = Some((
    "libftd2xx.dylib",
    include_bytes!("../../../resources/native/macos/x64-arm64/libftd2xx.1.4.30.dylib"),
));
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
const D2XX_BYTES: Option<(&str, &[u8])> = None;

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const D3XX_BYTES: Option<(&str, &[u8])> = Some((
    "FTD3XXWU.dll",
    include_bytes!("../../../resources/native/windows/x64/FTD3XXWU.dll"),
));
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const D3XX_BYTES: Option<(&str, &[u8])> = Some((
    "libftd3xx.so",
    include_bytes!("../../../resources/native/linux/x64/libftd3xx.so.1.1.6"),
));
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const D3XX_BYTES: Option<(&str, &[u8])> = Some((
    "libftd3xx.so",
    include_bytes!("../../../resources/native/linux/arm64/libftd3xx.so.1.1.6"),
));
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const D3XX_BYTES: Option<(&str, &[u8])> = Some((
    "libftd3xx.dylib",
    include_bytes!("../../../resources/native/macos/x64-arm64/libftd3xx.1.1.6.dylib"),
));
#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "linux", target_arch = "aarch64"),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
const D3XX_BYTES: Option<(&str, &[u8])> = None;

/// Loads the bundled (or env-overridden) D2XX library once and keeps it loaded for the lifetime
/// of the process so its embedded native USB state is never torn down mid-process via `dlclose`.
pub fn load_d2xx_library() -> Result<&'static Library> {
    static LIB: OnceLock<std::result::Result<Library, CachedLoadError>> = OnceLock::new();
    let res = LIB.get_or_init(|| {
        let _guard = native_usb_init_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        load_native_library("ALCHITRY_D2XX_PATH", "d2xx", D2XX_BYTES)
            .map_err(CachedLoadError::from_error)
    });
    res.as_ref().map_err(CachedLoadError::to_error)
}

/// Loads the bundled (or env-overridden) D3XX library once and keeps it loaded for the lifetime
/// of the process so `ftd3xx_library_cleanup` (`pthread_join` / `libusb_exit`) is never triggered
/// mid-process via `dlclose`.
pub fn load_d3xx_library() -> Result<&'static Library> {
    static LIB: OnceLock<std::result::Result<Library, CachedLoadError>> = OnceLock::new();
    let res = LIB.get_or_init(|| {
        let _guard = native_usb_init_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        load_native_library("ALCHITRY_D3XX_PATH", "d3xx", D3XX_BYTES)
            .map_err(CachedLoadError::from_error)
    });
    res.as_ref().map_err(CachedLoadError::to_error)
}

fn load_native_library(
    env_override: &str,
    sub_dir: &str,
    bundled: Option<(&str, &[u8])>,
) -> Result<Library> {
    if let Some(path) = std::env::var_os(env_override) {
        return unsafe { Library::new(&path) }.map_err(|e| {
            InterfaceError::LibraryLoad(format!(
                "failed to load {} from {}: {e}",
                env_override,
                Path::new(&path).display()
            ))
        });
    }

    let Some((file_name, bytes)) = bundled else {
        return Err(InterfaceError::Unsupported(format!(
            "bundled {sub_dir} native library is not supported on {}-{}",
            std::env::consts::OS,
            std::env::consts::ARCH
        )));
    };

    let path = extract_library(sub_dir, file_name, bytes)?;
    unsafe { Library::new(&path) }.map_err(|e| {
        InterfaceError::LibraryLoad(format!(
            "failed to load extracted {sub_dir} library at {}: {e}",
            path.display()
        ))
    })
}

fn extract_library(sub_dir: &str, file_name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let dir = std::env::temp_dir()
        .join(format!("alchitry-interface-{}", env!("CARGO_PKG_VERSION")))
        .join(sub_dir);
    fs::create_dir_all(&dir)?;

    let target = dir.join(file_name);
    if let Ok(existing) = fs::read(&target)
        && existing == bytes
    {
        ensure_executable(&target)?;
        return Ok(target);
    }

    let seq = EXTRACT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{file_name}.{}.{seq}.tmp", std::process::id());
    let tmp_path = dir.join(tmp_name);
    {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    ensure_executable(&tmp_path)?;

    match fs::rename(&tmp_path, &target) {
        Ok(()) => Ok(target),
        Err(rename_err) => {
            if let Ok(existing) = fs::read(&target)
                && existing == bytes
            {
                let _ = fs::remove_file(&tmp_path);
                return Ok(target);
            }
            // Fallback: keep unique file if target is locked (e.g. Windows DLL already loaded).
            if target.exists() {
                let _ = fs::remove_file(&tmp_path);
                let unique = dir.join(format!("{}.{seq}.{file_name}", std::process::id()));
                fs::write(&unique, bytes)?;
                ensure_executable(&unique)?;
                Ok(unique)
            } else {
                let _ = fs::remove_file(&tmp_path);
                Err(InterfaceError::Io(rename_err))
            }
        }
    }
}

fn ensure_executable(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(_path, perms)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::extract_library;

    #[test]
    fn concurrent_extractions_do_not_collide_on_temp_files() {
        let sub_dir = format!("test-concurrent-{}", std::process::id());
        let dir = std::env::temp_dir()
            .join(format!("alchitry-interface-{}", env!("CARGO_PKG_VERSION")))
            .join(&sub_dir);
        let _ = std::fs::remove_dir_all(&dir);

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let sub_dir = sub_dir.clone();
                std::thread::spawn(move || {
                    let path = extract_library(&sub_dir, "dummy.so", b"payload-bytes")
                        .expect("concurrent extract_library should succeed");
                    assert_eq!(std::fs::read(path).unwrap(), b"payload-bytes");
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
