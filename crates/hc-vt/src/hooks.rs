// Derived from herdr-core crates/ghostty-vt/src/lib.rs (Apache-2.0).
//! The C callback hooks and `Vt` teardown. Everything the C side can
//! call back into lives here; the rest of the crate sees only owned
//! data through the accessors in `vt.rs`.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;

use crate::ffi;
use crate::vt::{Error, Vt};

/// Bytes the terminal writes to the pty side (query answers, mode
/// reports) are capped: a hostile stream could otherwise grow this
/// without bound while the consumer is not looking. On overflow the
/// latch is set and whole replies are dropped — never partially kept,
/// so a caller can never see a spliced CSI/OSC/DCS fragment.
const REPLIES_MAX_BYTES: usize = 256 * 1024;

/// State the C callbacks receive through the userdata pointer.
///
/// Accessed exclusively through short-lived shared `&Hooks` references backed
/// by interior mutability so Rust never claims a `noalias` unique reference
/// over the allocation while C holds the raw pointer and re-enters callbacks.
pub(crate) struct Hooks {
    /// Bytes the terminal wants written back to the pty (query replies,
    /// mode reports). Separate from input the user produces.
    replies: RefCell<Vec<u8>>,
    /// Set when a whole reply was dropped for capacity; cleared when the
    /// caller drains via `take_replies`.
    replies_overflowed: Cell<bool>,
    /// Reported cell geometry in pixels.
    cell: Cell<(u32, u32)>,
    /// BEL characters seen since the last `take_bell_count`.
    bells: Cell<u64>,
    /// Text programs copied since the last `take_clipboard_writes`.
    clipboard_writes: RefCell<Vec<Vec<u8>>>,
}

/// Owns the heap-allocated [`Hooks`] handed to libghostty-vt via
/// `OPT_USERDATA`. Stored as `NonNull<Hooks>` rather than `Box<Hooks>` so
/// moving or mutably borrowing `Vt` never asserts unique aliasing over the
/// userdata pointee while C can re-enter callbacks.
///
/// Rust drops `Vt`'s fields strictly after `Vt::drop` finishes calling
/// `ghostty_terminal_free(self.raw)`, so this allocation always outlives
/// every callback.
pub(crate) struct HookOwner(NonNull<Hooks>);

impl HookOwner {
    pub(crate) fn new(cell: (u32, u32)) -> Self {
        let raw = Box::into_raw(Box::new(Hooks {
            replies: RefCell::new(Vec::new()),
            replies_overflowed: Cell::new(false),
            cell: Cell::new(cell),
            bells: Cell::new(0),
            clipboard_writes: RefCell::new(Vec::new()),
        }));
        // SAFETY: `Box::into_raw` never returns null.
        Self(unsafe { NonNull::new_unchecked(raw) })
    }

    pub(crate) fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast()
    }

    fn get(&self) -> &Hooks {
        // SAFETY: `self.0` stays valid until `HookOwner::drop`, and neither
        // Rust nor C ever creates a `&mut Hooks`.
        unsafe { self.0.as_ref() }
    }

    pub(crate) fn cell(&self) -> (u32, u32) {
        self.get().cell.get()
    }

    pub(crate) fn set_cell(&self, cell: (u32, u32)) {
        self.get().cell.set(cell);
    }

    pub(crate) fn take_bells(&self) -> u64 {
        self.get().bells.replace(0)
    }

    pub(crate) fn take_clipboard_writes(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut *self.get().clipboard_writes.borrow_mut())
    }

    pub(crate) fn take_replies(&self) -> Result<Vec<u8>, Error> {
        let hooks = self.get();
        if hooks.replies_overflowed.replace(false) {
            hooks.replies.borrow_mut().clear();
            return Err(Error::ReplyOverflow);
        }
        Ok(std::mem::take(&mut *hooks.replies.borrow_mut()))
    }
}

impl Drop for HookOwner {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `Box::into_raw` in `HookOwner::new`.
        // `Vt::drop` already freed `self.raw` before field drops run, so no C
        // pointer or callback can access `Hooks` anymore.
        unsafe {
            drop(Box::from_raw(self.0.as_ptr()));
        }
    }
}

pub(crate) extern "C" fn on_bell(_: ffi::Terminal, ud: *mut c_void) {
    if ud.is_null() {
        return;
    }
    // SAFETY: `ud` is the `Hooks` pointer installed with OPT_USERDATA,
    // valid for the terminal's life. Saturating keeps a hostile BEL flood
    // countable rather than wrapping.
    let hooks = unsafe { &*(ud as *const Hooks) };
    hooks.bells.set(hooks.bells.get().saturating_add(1));
}

/// The largest clipboard write kept, the same limit the reference uses.
const CLIPBOARD_MAX_BYTES: usize = 192 * 1024;

/// Writes kept for the next `take_clipboard_writes`; past this the oldest
/// is dropped. A program that copies in a loop faster than its writes are
/// taken would otherwise grow the queue without limit. Sixteen is a
/// judgment call: enough for a burst of copies between two takes, and with
/// `CLIPBOARD_MAX_BYTES` it bounds the backlog at 3 MiB.
const CLIPBOARD_MAX_WRITES: usize = 16;

// `on_clipboard_write` and `capture_clipboard_write` are derived from
// herdr crates/ghostty-vt/src/lib.rs (Apache-2.0).
pub(crate) extern "C" fn on_clipboard_write(
    _: ffi::Terminal,
    ud: *mut c_void,
    write: *const ffi::ClipboardWrite,
) {
    if ud.is_null() || write.is_null() {
        return;
    }
    // SAFETY: `ud` is the `Hooks` pointer installed with OPT_USERDATA. The
    // library keeps the request alive for this callback, and the size check
    // covers every field read here and in the capture below.
    unsafe {
        if (*write).size < std::mem::size_of::<ffi::ClipboardWrite>() {
            return;
        }
        let Some(reply) = (*write).reply else {
            return;
        };
        let result = capture_clipboard_write(&*(ud as *const Hooks), &*write);
        let response = ffi::ClipboardWriteReply {
            size: std::mem::size_of::<ffi::ClipboardWriteReply>(),
            result,
            remember: false,
        };
        reply(write, &response);
    }
}

/// Keeps a plain-text write to the standard clipboard. A request to clear
/// the clipboard succeeds and does nothing.
///
/// # Safety
/// The request's contents and their strings must be valid for this call.
unsafe fn capture_clipboard_write(hooks: &Hooks, request: &ffi::ClipboardWrite) -> i32 {
    if request.location != ffi::CLIPBOARD_LOCATION_STANDARD {
        return ffi::CLIPBOARD_WRITE_UNSUPPORTED;
    }
    if request.contents_len == 0 {
        return ffi::CLIPBOARD_WRITE_SUCCESS;
    }
    if request.contents_len != 1 {
        return ffi::CLIPBOARD_WRITE_UNSUPPORTED;
    }
    if request.contents.is_null() {
        return ffi::CLIPBOARD_WRITE_INVALID_DATA;
    }
    // SAFETY: non-null, and valid for this call per the contract above.
    let content = unsafe { &*request.contents };
    // SAFETY: as above; both strings are borrowed from the live request.
    let (Some(mime), Some(bytes)) = (unsafe { borrowed_bytes(&content.mime) }, unsafe {
        borrowed_bytes(&content.data)
    }) else {
        return ffi::CLIPBOARD_WRITE_INVALID_DATA;
    };
    let is_text = std::str::from_utf8(mime)
        .ok()
        .and_then(|mime| mime.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/plain"));
    if !is_text || bytes.is_empty() {
        return ffi::CLIPBOARD_WRITE_UNSUPPORTED;
    }
    if bytes.len() > CLIPBOARD_MAX_BYTES {
        return ffi::CLIPBOARD_WRITE_INVALID_DATA;
    }
    let Ok(mut writes) = hooks.clipboard_writes.try_borrow_mut() else {
        return ffi::CLIPBOARD_WRITE_UNSUPPORTED;
    };
    writes.push(bytes.to_vec());
    if writes.len() > CLIPBOARD_MAX_WRITES {
        writes.remove(0);
    }
    ffi::CLIPBOARD_WRITE_SUCCESS
}

/// # Safety
/// A non-empty `value` must point at `len` bytes that outlive `'a`.
unsafe fn borrowed_bytes<'a>(value: &ffi::StringView) -> Option<&'a [u8]> {
    if value.len == 0 {
        Some(&[])
    } else if value.ptr.is_null() || value.len > isize::MAX as usize {
        None
    } else {
        // SAFETY: per this function's contract.
        Some(unsafe { std::slice::from_raw_parts(value.ptr, value.len) })
    }
}

pub(crate) extern "C" fn on_write_pty(
    _: ffi::Terminal,
    ud: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if ud.is_null() || len == 0 || data.is_null() {
        return;
    }
    // SAFETY: `ud` is the `Hooks` pointer installed with OPT_USERDATA,
    // valid for the terminal's life. Check remaining capacity before forming
    // a slice so a huge `len` can neither wrap `replies.len() + len` nor pass
    // an invalid length into `slice::from_raw_parts`. No panics cross the FFI
    // boundary.
    let hooks = unsafe { &*(ud as *const Hooks) };
    let Ok(mut replies) = hooks.replies.try_borrow_mut() else {
        hooks.replies_overflowed.set(true);
        return;
    };
    if len > REPLIES_MAX_BYTES.saturating_sub(replies.len()) {
        hooks.replies_overflowed.set(true);
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(data, len) };
    replies.extend_from_slice(slice);
}

pub(crate) extern "C" fn on_size(
    t: ffi::Terminal,
    ud: *mut c_void,
    out: *mut ffi::SizeReport,
) -> bool {
    if ud.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: as on_write_pty; `out` is non-null and valid per contract.
    unsafe {
        let hooks = &*(ud as *const Hooks);
        let (mut cols, mut rows) = (0u16, 0u16);
        let ok = ffi::ghostty_terminal_get(t, ffi::DATA_COLS, (&raw mut cols).cast())
            == ffi::SUCCESS
            && ffi::ghostty_terminal_get(t, ffi::DATA_ROWS, (&raw mut rows).cast()) == ffi::SUCCESS;
        if !ok {
            return false; // read failure: report "no size", never garbage
        }
        let (cell_width, cell_height) = hooks.cell.get();
        *out = ffi::SizeReport {
            rows,
            columns: cols,
            cell_width,
            cell_height,
        };
        true
    }
}

impl Drop for Vt {
    fn drop(&mut self) {
        unsafe {
            ffi::ghostty_render_state_row_cells_free(self.cells);
            ffi::ghostty_render_state_row_iterator_free(self.rows);
            ffi::ghostty_render_state_free(self.render);
            ffi::ghostty_terminal_free(self.raw);
        }
    }
}

// The owning side may move between threads; the C handles and `HookOwner` are
// owned exclusively by this `Vt` and callbacks only fire inside its methods.
unsafe impl Send for Vt {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    #[test]
    fn callbacks_tolerate_null_pointers_and_huge_reply_lengths() {
        on_bell(ptr::null_mut(), ptr::null_mut());
        on_clipboard_write(ptr::null_mut(), ptr::null_mut(), ptr::null());
        on_write_pty(ptr::null_mut(), ptr::null_mut(), ptr::null(), 10);
        assert!(!on_size(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()));

        let owner = HookOwner::new((10, 20));
        let ud = owner.as_ptr().cast_mut();
        on_bell(ptr::null_mut(), ud);
        assert_eq!(owner.take_bells(), 1);
        assert!(!on_size(ptr::null_mut(), ud, ptr::null_mut()));

        // Null data or zero length is ignored without latching overflow.
        on_write_pty(ptr::null_mut(), ud, ptr::null(), 16);
        on_write_pty(ptr::null_mut(), ud, b"x".as_ptr(), 0);
        assert_eq!(owner.take_replies(), Ok(Vec::new()));

        // Valid write succeeds, then usize::MAX trips overflow without
        // wrapping `replies.len() + len` or calling `from_raw_parts`.
        on_write_pty(ptr::null_mut(), ud, b"ok".as_ptr(), 2);
        on_write_pty(ptr::null_mut(), ud, b"x".as_ptr(), usize::MAX);
        assert_eq!(owner.take_replies(), Err(Error::ReplyOverflow));
        assert_eq!(owner.take_replies(), Ok(Vec::new()));
    }
}
