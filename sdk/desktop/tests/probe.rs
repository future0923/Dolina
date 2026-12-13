//! Offline linker probe for locally generated test fixtures only. No window or model.
use peregrine_desktop_sdk::desktop::{self, Entry, Exports};
use std::ffi::{CStr, CString};

unsafe extern "C" {
    fn dlopen(name: *const i8, flags: i32) -> *mut ();
    fn dlerror() -> *const i8;
    fn dlsym(lib: *mut (), name: *const u8) -> *const ();
}

fn load(path: &str) -> &'static Exports {
    let name = CString::new(path).unwrap();
    // SAFETY: the test compiled these two fixtures from trusted sources against
    // this exact runtime. Keep the image mapped for all returned references.
    unsafe {
        let lib = dlopen(name.as_ptr(), 0x6); // RTLD_NOW | RTLD_LOCAL on macOS
        if lib.is_null() {
            panic!("{:?}", CStr::from_ptr(dlerror()));
        }
        let symbol = dlsym(lib, desktop::SYMBOL.as_ptr());
        assert!(!symbol.is_null());
        let entry: Entry = std::mem::transmute(symbol);
        assert!(entry(std::ptr::null()).is_null());
        entry(desktop::runtime()).as_ref().unwrap()
    }
}

fn main() {
    let mut paths = std::env::args().skip(1);
    let old = load(&paths.next().unwrap());
    let new = load(&paths.next().unwrap());
    assert_eq!(old.surfaces[0].title, "Revision one");
    assert_eq!(new.surfaces[0].title, "Revision two");
    assert_eq!(old.surfaces[0].plugin, new.surfaces[0].plugin);
}
