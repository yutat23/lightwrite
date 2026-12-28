//! Opaque update objects. The caller can only install the asset from the checked release.
use crate::*;
use lightwrite_core::update::{Prepared, Update};
pub struct LWUpdate(Update);
pub struct LWPreparedUpdate(Prepared);

/// # Safety
/// out must be writable and the returned handle freed with lw_update_free.
#[no_mangle]
pub unsafe extern "C" fn lw_update_check(out: *mut *mut LWUpdate) -> LWStatus {
    guard(|| {
        if out.is_null() {
            return invalid("missing output");
        }
        match Update::check() {
            Ok(next) => {
                unsafe { put(out, next.map_or(ptr::null_mut(), |v| into_handle(LWUpdate(v)))) };
                LW_STATUS_OK
            }
            Err(e) => invalid(e),
        }
    })
}
/// # Safety
/// update must be live; the returned bytes are borrowed until the handle is freed.
#[no_mangle]
pub unsafe extern "C" fn lw_update_version(update: *const LWUpdate) -> LWStr {
    guard_value(
        LWStr {
            ptr: ptr::null(),
            len: 0,
        },
        || {
            let v = unsafe { update.as_ref() }.map(|u| u.0.version()).unwrap_or_default();
            LWStr {
                ptr: v.as_ptr(),
                len: v.len(),
            }
        },
    )
}
/// # Safety
/// update must be live, out writable; pass the result once to lw_update_finish.
#[no_mangle]
pub unsafe extern "C" fn lw_update_prepare(update: *const LWUpdate, out: *mut *mut LWPreparedUpdate) -> LWStatus {
    guard(|| {
        let Some(u) = (unsafe { update.as_ref() }) else {
            return invalid("no update");
        };
        if out.is_null() {
            return invalid("missing output");
        }
        match u.0.prepare() {
            Ok(p) => {
                unsafe { put(out, into_handle(LWPreparedUpdate(p))) };
                LW_STATUS_OK
            }
            Err(e) => invalid(e),
        }
    })
}
/// # Safety
/// Consumes the live handle, whether or not installation succeeds.
#[no_mangle]
pub unsafe extern "C" fn lw_update_finish(prepared: *mut LWPreparedUpdate, install: bool) -> LWStatus {
    guard(|| {
        if prepared.is_null() {
            return invalid("no update");
        }
        let p = unsafe { Box::from_raw(prepared) };
        if install {
            if let Err(e) = p.0.install() {
                return invalid(e.to_string());
            }
        }
        LW_STATUS_OK
    })
}
/// # Safety
/// Free once, after the last use. NULL is allowed.
#[no_mangle]
pub unsafe extern "C" fn lw_update_free(update: *mut LWUpdate) {
    unsafe { free_handle(update) }
}
