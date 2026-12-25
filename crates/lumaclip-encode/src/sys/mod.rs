#![allow(non_camel_case_types, non_snake_case, non_upper_case_globals, dead_code, warnings)]
//! Windows x64 NVENC API 12.1 bindings (MIT-licensed bindgen output from
//! `nvidia-video-codec-sdk`), dynamically loaded at runtime from `nvEncodeAPI64.dll`
//! so zero link-time SDK `.lib` files are required.

pub mod nv_encode_api;
pub use nv_encode_api as nvEncodeAPI;
pub mod guid;
pub mod version;

pub use guid::*;
pub use nv_encode_api::*;
pub use version::*;

use anyhow::{anyhow, Context, Result};
use libloading::Library;
use std::sync::OnceLock;

type FnGetMaxSupportedVersion = unsafe extern "system" fn(*mut u32) -> NVENCSTATUS;
type FnCreateInstance = unsafe extern "system" fn(*mut NV_ENCODE_API_FUNCTION_LIST) -> NVENCSTATUS;

pub struct NvencApi {
    _lib: Library,
    pub fns: NV_ENCODE_API_FUNCTION_LIST,
    pub driver_major: u32,
    pub driver_minor: u32,
}

unsafe impl Send for NvencApi {}
unsafe impl Sync for NvencApi {}

static NVENC_API: OnceLock<NvencApi> = OnceLock::new();

/// Loads the encoder library of the graphics driver, once it can be loaded: after a failure
/// the next call looks again, because a new driver may have been installed since.
pub fn load_nvenc_api() -> Result<&'static NvencApi> {
    get_or_try(&NVENC_API, load_nvenc_api_inner)
}

/// What `cell` holds, or else what `attempt` makes now. A failure is not kept.
fn get_or_try<T>(cell: &OnceLock<T>, attempt: impl FnOnce() -> Result<T>) -> Result<&T> {
    if let Some(value) = cell.get() {
        return Ok(value);
    }
    let value = attempt()?;
    Ok(cell.get_or_init(|| value))
}

fn load_nvenc_api_inner() -> Result<NvencApi> {
    unsafe {
        let lib = Library::new("nvEncodeAPI64.dll")
            .context("no NVIDIA graphics driver with a video encoder is installed")?;

        let get_ver: libloading::Symbol<FnGetMaxSupportedVersion> = lib
            .get(b"NvEncodeAPIGetMaxSupportedVersion\0")
            .context("Missing NvEncodeAPIGetMaxSupportedVersion in nvEncodeAPI64.dll")?;

        let mut max_ver = 0u32;
        let status = get_ver(&mut max_ver);
        if status != _NVENCSTATUS::NV_ENC_SUCCESS {
            return Err(anyhow!(
                "NvEncodeAPIGetMaxSupportedVersion failed with status {status:?}"
            ));
        }

        let driver_major = max_ver >> 4;
        let driver_minor = max_ver & 0xF;
        let req_ver = (NVENCAPI_MAJOR_VERSION << 4) | NVENCAPI_MINOR_VERSION;
        if max_ver < req_ver {
            return Err(anyhow!(
                "the installed NVIDIA driver is too old (its encoder has version \
                 {driver_major}.{driver_minor}, LumaClip needs {}.{} or newer)",
                NVENCAPI_MAJOR_VERSION,
                NVENCAPI_MINOR_VERSION
            ));
        }

        let create_inst: libloading::Symbol<FnCreateInstance> = lib
            .get(b"NvEncodeAPICreateInstance\0")
            .context("Missing NvEncodeAPICreateInstance in nvEncodeAPI64.dll")?;

        let mut fns_uninit = std::mem::MaybeUninit::<NV_ENCODE_API_FUNCTION_LIST>::zeroed();
        (*fns_uninit.as_mut_ptr()).version = NV_ENCODE_API_FUNCTION_LIST_VER;
        let status = create_inst(fns_uninit.as_mut_ptr());
        if status != _NVENCSTATUS::NV_ENC_SUCCESS {
            return Err(anyhow!(
                "NvEncodeAPICreateInstance failed with status {status:?}"
            ));
        }
        let fns = fns_uninit.assume_init();

        tracing::info!(
            "Loaded nvEncodeAPI64.dll (driver supports NVENC {}.{}, using API {}.{})",
            driver_major,
            driver_minor,
            NVENCAPI_MAJOR_VERSION,
            NVENCAPI_MINOR_VERSION
        );

        Ok(NvencApi {
            _lib: lib,
            fns,
            driver_major,
            driver_minor,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_attempt_is_made_again_and_a_success_is_kept() {
        let cell = OnceLock::new();
        assert!(get_or_try(&cell, || Err::<u32, _>(anyhow!("the driver is too old"))).is_err());
        assert_eq!(*get_or_try(&cell, || Ok(1)).unwrap(), 1);
        assert_eq!(*get_or_try(&cell, || panic!("not needed any more")).unwrap(), 1);
    }
}
