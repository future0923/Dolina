#[cfg(target_os = "macos")]
mod native {
    use core_foundation::{base::TCFType, data::{CFData, CFDataRef}};
    use gpui_kit::RenderImage;
    use smallvec::smallvec;
    use std::{
        ffi::{CString, c_char, c_void},
        os::unix::ffi::OsStrExt,
        path::Path,
        ptr::NonNull,
        sync::Arc,
    };

    unsafe extern "C" {
        fn peregrine_image_preview(bytes: *const u8, len: usize, max_edge: usize, tile: *mut CFDataRef) -> CFDataRef;
        fn peregrine_movie_poster(path: *const c_char, output: *const c_char) -> f64;
        fn peregrine_movie_open(path: *const c_char) -> *mut c_void;
        fn peregrine_movie_close(handle: *mut c_void);
        fn peregrine_movie_play(handle: *mut c_void, play: bool);
        fn peregrine_movie_seek(handle: *mut c_void, seconds: f64);
        fn peregrine_movie_position(handle: *mut c_void) -> f64;
        fn peregrine_movie_frame(handle: *mut c_void, width: *mut u32, height: *mut u32)
        -> *mut u8;
        fn peregrine_movie_free(bytes: *mut c_void);
    }

    pub fn image_preview(bytes: &[u8], max_edge: u32) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
        let mut tile = std::ptr::null();
        // ImageIO borrows bytes only during this call and returns owned CFData objects.
        let preview = unsafe { peregrine_image_preview(bytes.as_ptr(), bytes.len(), max_edge as usize, &mut tile) };
        let take = |data: CFDataRef| (!data.is_null()).then(|| {
            unsafe { CFData::wrap_under_create_rule(data) }.bytes().to_vec()
        });
        Some((take(preview)?, take(tile)))
    }

    pub fn poster(path: &Path, output: &Path) -> Option<f64> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let output = CString::new(output.as_os_str().as_bytes()).ok()?;
        let seconds = unsafe { peregrine_movie_poster(path.as_ptr(), output.as_ptr()) };
        (seconds.is_finite() && seconds > 0.).then_some(seconds)
    }

    pub struct Video(NonNull<c_void>);

    impl Video {
        pub fn open(path: &Path) -> Option<Self> {
            let path = CString::new(path.as_os_str().as_bytes()).ok()?;
            NonNull::new(unsafe { peregrine_movie_open(path.as_ptr()) }).map(Self)
        }
        pub fn play(&self, play: bool) {
            unsafe { peregrine_movie_play(self.0.as_ptr(), play) };
        }
        pub fn seek(&self, seconds: f64) {
            unsafe { peregrine_movie_seek(self.0.as_ptr(), seconds) };
        }
        pub fn position(&self) -> f64 {
            let position = unsafe { peregrine_movie_position(self.0.as_ptr()) };
            if position.is_finite() { position } else { 0. }
        }
        pub fn frame(&self) -> Option<Arc<RenderImage>> {
            let (mut width, mut height) = (0, 0);
            let bytes = NonNull::new(unsafe {
                peregrine_movie_frame(self.0.as_ptr(), &mut width, &mut height)
            })?;
            let data = unsafe {
                std::slice::from_raw_parts(bytes.as_ptr(), width as usize * height as usize * 4)
            }
            .to_vec();
            unsafe { peregrine_movie_free(bytes.as_ptr().cast()) };
            let frame = image::Frame::new(image::RgbaImage::from_raw(width, height, data)?);
            Some(Arc::new(RenderImage::new(smallvec![frame])))
        }
    }

    impl Drop for Video {
        fn drop(&mut self) {
            unsafe { peregrine_movie_close(self.0.as_ptr()) };
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    use gpui_kit::RenderImage;
    use std::{path::Path, sync::Arc};

    pub fn poster(_: &Path, _: &Path) -> Option<f64> {
        None
    }
    pub struct Video;
    impl Video {
        pub fn open(_: &Path) -> Option<Self> {
            None
        }
        pub fn play(&self, _: bool) {}
        pub fn seek(&self, _: f64) {}
        pub fn position(&self) -> f64 {
            0.
        }
        pub fn frame(&self) -> Option<Arc<RenderImage>> {
            None
        }
    }
}

pub use native::*;
