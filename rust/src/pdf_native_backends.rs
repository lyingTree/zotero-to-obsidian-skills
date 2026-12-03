use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::{ffi::{c_char, c_int, c_void, CStr}, path::Path};

type Emit = unsafe extern "C" fn(*mut c_void, u32, u32, f64, f64, f64, f64) -> c_int;
type Extract = unsafe extern "C" fn(*const u8, usize, c_int, Emit, *mut c_void) -> c_int;

pub(crate) struct Engines {
    library: *mut c_void,
    mupdf: Extract,
    poppler: Extract,
}

#[cfg(windows)]
mod loader {
    use super::*;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(path: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> c_int;
    }

    pub(super) unsafe fn open(path: &Path) -> Result<*mut c_void> {
        let path = crate::files::win32_entry_path(path)?;
        let path = path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let handle = LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), 0x100 | 0x800);
        ensure!(!handle.is_null(), "Native PDF library: {}", std::io::Error::last_os_error());
        Ok(handle)
    }
    pub(super) unsafe fn symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
        GetProcAddress(handle, name.as_ptr())
    }
    pub(super) unsafe fn close(handle: *mut c_void) {
        FreeLibrary(handle);
    }
}

#[cfg(unix)]
mod loader {
    use super::*;
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    pub(super) unsafe fn open(path: &Path) -> Result<*mut c_void> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        let handle = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        if handle.is_null() {
            let error = libc::dlerror();
            let message = if error.is_null() { "unknown loader error".into() }
                else { CStr::from_ptr(error).to_string_lossy() };
            anyhow::bail!("Native PDF library: {message}");
        }
        Ok(handle)
    }
    pub(super) unsafe fn symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
        libc::dlsym(handle, name.as_ptr())
    }
    pub(super) unsafe fn close(handle: *mut c_void) {
        libc::dlclose(handle);
    }
}

struct Library(*mut c_void);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe { loader::close(self.0) }
    }
}

impl Drop for Engines {
    fn drop(&mut self) {
        unsafe { loader::close(self.library) }
    }
}

unsafe extern "C" fn emit(
    user: *mut c_void, line: u32, symbol: u32, x0: f64, y0: f64, x1: f64, y1: f64,
) -> c_int {
    let glyphs = &mut *user.cast::<Vec<Value>>();
    if glyphs.len() >= 250_000 || ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return 1;
    }
    let symbol = char::from_u32(symbol).unwrap_or(char::REPLACEMENT_CHARACTER);
    if !symbol.is_control() {
        glyphs.push(json!({"line_index":line, "text":symbol.to_string(), "space_before": false,
            "bbox":[x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]}));
    }
    0
}

const LIBRARY_NAME: &str = if cfg!(windows) {
    "z2o_pdf_native.dll"
} else if cfg!(target_os = "macos") {
    "libz2o_pdf_native.dylib"
} else {
    "libz2o_pdf_native.so"
};

pub(crate) fn bridge_path() -> Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.parent().context("Missing runtime directory")?.join("pdf-native").join(LIBRARY_NAME))
}

impl Engines {
    pub(crate) fn open() -> Result<Option<Self>> {
        let bridge = bridge_path()?;
        if !bridge.try_exists()? {
            return Ok(None);
        }
        let directory = bridge.parent().context("Missing native PDF runtime directory")?;
        let metadata = std::fs::symlink_metadata(directory)?;
        ensure!(metadata.is_dir() && !crate::files::is_linked(directory, &metadata),
            "Refusing linked native PDF runtime directory");
        let metadata = std::fs::symlink_metadata(&bridge)?;
        ensure!(metadata.is_file() && !crate::files::is_linked(&bridge, &metadata),
            "Refusing linked native PDF library");
        unsafe {
            let library = Library(loader::open(&bridge)?);
            let abi = loader::symbol(library.0, c"z2o_pdf_native_abi");
            let mupdf = loader::symbol(library.0, c"z2o_mupdf_extract");
            let poppler = loader::symbol(library.0, c"z2o_poppler_extract");
            ensure!(!abi.is_null() && !mupdf.is_null() && !poppler.is_null(),
                "Incomplete native PDF ABI");
            let abi: unsafe extern "C" fn() -> u32 = std::mem::transmute(abi);
            ensure!(abi() == 1, "Unsupported native PDF ABI");
            let handle = library.0;
            std::mem::forget(library);
            Ok(Some(Self {
                library: handle,
                mupdf: std::mem::transmute::<*mut c_void, Extract>(mupdf),
                poppler: std::mem::transmute::<*mut c_void, Extract>(poppler),
            }))
        }
    }

    pub(crate) fn extract(&self, bytes: &[u8], page: usize) -> [(&'static str, Result<Value>); 2] {
        [("mupdf", self.mupdf), ("poppler", self.poppler)].map(|(name, engine)| {
            let result = (|| {
                let page = c_int::try_from(page.checked_sub(1).context("Page numbers are one-based")?)?;
                let mut glyphs = Vec::<Value>::new();
                let status = unsafe {
                    engine(bytes.as_ptr(), bytes.len(), page, emit, (&mut glyphs as *mut Vec<Value>).cast())
                };
                ensure!(status == 0, "{name} extraction failed with status {status}");
                Ok(json!({"glyphs":glyphs, "truncated":false}))
            })();
            (name, result)
        })
    }
}
