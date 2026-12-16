//! Synchronous C ABI. Each reply has one owner. Handles never contain pointers.
use std::{
    ffi::{CStr, c_char},
    panic::catch_unwind,
    slice,
    sync::LazyLock,
};
use tokio::runtime::{Builder, Runtime};

static RUNTIME: LazyLock<Runtime> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
});

#[repr(C)]
pub struct Reply {
    value: i64,
    data: *mut u8,
    len: usize,
}

impl Reply {
    fn new(value: i64, data: Vec<u8>) -> Self {
        let mut data = data.into_boxed_slice();
        let result = Self {
            value,
            data: data.as_mut_ptr(),
            len: data.len(),
        };
        std::mem::forget(data);
        result
    }
}

/// # Safety
/// op and option must be valid NUL-terminated strings. The input must be readable
/// and immutable for len bytes through return. Release each reply once with opx_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opx_call(
    handle: u32,
    op: *const c_char,
    input: *const u8,
    len: usize,
    option: *const c_char,
) -> Reply {
    let outcome = catch_unwind(|| {
        if op.is_null()
            || option.is_null()
            || (len > 0 && input.is_null())
            || len > isize::MAX as usize
        {
            return Reply::new(-1, b"invalid argument".to_vec());
        }
        // SAFETY: the caller owns these buffers for the full synchronous call.
        let (op, option) =
            unsafe { (CStr::from_ptr(op).to_str(), CStr::from_ptr(option).to_str()) };
        let (Ok(op), Ok(option)) = (op, option) else {
            return Reply::new(-1, b"invalid UTF-8".to_vec());
        };
        let data = if len == 0 {
            &[]
        } else {
            unsafe { slice::from_raw_parts(input, len) }
        };
        match RUNTIME.block_on(openprox_bridge::call(handle, op, data, option)) {
            Ok(reply) => Reply::new(reply.handle.into(), reply.data),
            Err(err) => Reply::new(-1, err.to_string().into_bytes()),
        }
    });
    outcome.unwrap_or_else(|_| Reply::new(-1, b"internal OpenProx error".to_vec()))
}

/// # Safety
/// Pass one unmodified reply from opx_call exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opx_free(reply: Reply) {
    // SAFETY: the original allocation was a boxed slice with exactly this length.
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(reply.data, reply.len)) });
}

#[unsafe(no_mangle)]
pub extern "C" fn opx_close(handle: u32) {
    let _ = catch_unwind(|| openprox_bridge::close(handle));
}
