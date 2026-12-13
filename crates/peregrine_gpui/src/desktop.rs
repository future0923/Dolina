//! A signed desktop module shares the client's Rust standard library, GPUI
//! runtime, theme, and type identities. Never load this as an untrusted Worker.

pub struct Exports {
    pub surfaces: &'static [crate::surface::Contribution],
    pub tasks: &'static [crate::task::Contribution],
}

/// Only the bootstrap crosses a C boundary. Rust pointers are used after the
/// signed SDK build identity AND the runtime instance have been checked.
pub type Entry = unsafe extern "C" fn(*const u8) -> *const Exports;
pub const SYMBOL: &[u8] = b"peregrine_desktop_v1\0";

#[inline(never)]
pub fn runtime() -> *const u8 {
    static INSTANCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    INSTANCE.as_ptr()
}

#[macro_export]
macro_rules! export_desktop {
    (surfaces: [$($surface:expr),* $(,)?], tasks: [$($task:expr),* $(,)?] $(,)?) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn peregrine_desktop_v1(
            identity: *const u8,
        ) -> *const $crate::desktop::Exports {
            if identity != $crate::desktop::runtime() {
                return ::std::ptr::null();
            }
            static ITEMS: $crate::desktop::Exports = $crate::desktop::Exports {
                surfaces: &[$($surface),*],
                tasks: &[$($task),*],
            };
            &ITEMS
        }
    };
}
