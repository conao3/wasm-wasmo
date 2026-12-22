use std::cell::RefCell;
use std::mem::MaybeUninit;
use std::ptr;

use wasmo_core::Emulator;
use wasmo_core::env::Env;
use wasmo_core::wire::{Request, RequestMeta, Response};

#[cfg(target_arch = "wasm32")]
const _: () = assert!(usize::BITS <= 32);

#[link(wasm_import_module = "wasmo")]
unsafe extern "C" {
    #[link_name = "now_ms"]
    fn host_now_ms() -> f64;
    #[link_name = "random_fill"]
    fn host_random_fill(ptr: *mut u8, len: usize);
    #[link_name = "invoke"]
    fn host_invoke(
        meta_ptr: *const u8,
        meta_len: usize,
        payload_ptr: *const u8,
        payload_len: usize,
    );
}

struct HostEnv;

impl Env for HostEnv {
    fn now_ms(&self) -> f64 {
        unsafe { host_now_ms() }
    }

    fn random_fill(&mut self, buf: &mut [u8]) {
        unsafe { host_random_fill(buf.as_mut_ptr(), buf.len()) }
    }

    fn invoke(&mut self, meta: &[u8], payload: &[u8]) {
        unsafe { host_invoke(meta.as_ptr(), meta.len(), payload.as_ptr(), payload.len()) }
    }
}

thread_local! {
    static EMULATOR: RefCell<Emulator<HostEnv>> = RefCell::new(Emulator::new(HostEnv));
}

#[unsafe(no_mangle)]
pub extern "C" fn wasmo_alloc(len: usize) -> *mut u8 {
    Box::into_raw(Box::<[u8]>::new_uninit_slice(len)).cast::<u8>()
}

/// # Safety
///
/// `ptr` and `len` must describe a still-owned buffer returned by
/// `wasmo_alloc`, `wasmo_handle`, or `wasmo_complete`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasmo_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() && len == 0 {
        return;
    }
    // A host may free an allocation without writing to it first.
    let raw = ptr::slice_from_raw_parts_mut(ptr.cast::<MaybeUninit<u8>>(), len);
    unsafe { drop(Box::from_raw(raw)) }
}

unsafe fn take_input(ptr: *mut u8, len: usize) -> Vec<u8> {
    if ptr.is_null() && len == 0 {
        return Vec::new();
    }
    let raw = ptr::slice_from_raw_parts_mut(ptr, len);
    unsafe { Box::from_raw(raw) }.into_vec()
}

/// Takes ownership of both input buffers (allocated with `wasmo_alloc`) and
/// returns `(ptr << 32) | len` of a response frame: a big-endian u32 meta
/// length, the meta JSON, then the body bytes. The host frees it with
/// `wasmo_free(ptr, len)`.
///
/// # Safety
///
/// Both buffers must be distinct allocations from `wasmo_alloc` with exactly
/// these lengths, and every byte must have been initialized by the host.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasmo_handle(
    meta_ptr: *mut u8,
    meta_len: usize,
    body_ptr: *mut u8,
    body_len: usize,
) -> u64 {
    let meta_bytes = unsafe { take_input(meta_ptr, meta_len) };
    let body = unsafe { take_input(body_ptr, body_len) };
    let res = match serde_json::from_slice::<RequestMeta>(&meta_bytes) {
        Ok(meta) => {
            let req = Request::from_meta(meta, body);
            EMULATOR.with(|cell| match cell.try_borrow_mut() {
                Ok(mut emu) => emu.handle(&req),
                Err(_) => Response::text(
                    500,
                    "wasmo: emulator instance is poisoned or already borrowed".to_string(),
                ),
            })
        }
        Err(e) => Response::text(400, format!("wasmo: invalid request meta: {e}")),
    };
    pack(res.encode_frame())
}

/// Answers an invocation the module announced through the `invoke` import.
/// Takes ownership of both buffers (allocated with `wasmo_alloc`): the result
/// meta JSON and the function's response payload. Returns 0, or the response
/// frame of the request that waited for this invocation, freed like a
/// `wasmo_handle` result.
///
/// # Safety
///
/// Both buffers must be distinct allocations from `wasmo_alloc` with exactly
/// these lengths, and every byte must have been initialized by the host.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wasmo_complete(
    meta_ptr: *mut u8,
    meta_len: usize,
    payload_ptr: *mut u8,
    payload_len: usize,
) -> u64 {
    let meta = unsafe { take_input(meta_ptr, meta_len) };
    let payload = unsafe { take_input(payload_ptr, payload_len) };
    let res = EMULATOR.with(|cell| match cell.try_borrow_mut() {
        Ok(mut emu) => emu.complete(&meta, payload),
        Err(_) => Some(Response::text(
            500,
            "wasmo: emulator instance is poisoned or already borrowed".to_string(),
        )),
    });
    match res {
        Some(res) => pack(res.encode_frame()),
        None => 0,
    }
}

fn pack(frame: Vec<u8>) -> u64 {
    let frame = frame.into_boxed_slice();
    let len = frame.len();
    let ptr = Box::into_raw(frame).cast::<u8>();
    ((ptr as u64) << 32) | len as u64
}
