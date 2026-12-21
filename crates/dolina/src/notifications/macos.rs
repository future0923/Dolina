use super::*;
use std::{
    ffi::{CStr, CString, c_char},
    sync::OnceLock,
};

unsafe extern "C" {
    fn pg_notifications_prepare();
    fn pg_notifications_badge(count: usize);
    fn pg_notifications_check(request: bool);
    fn pg_notifications_show(tag: *const c_char, body: *const c_char, sound: bool);
    fn pg_notifications_remove(tag: *const c_char);
}

// Install the delegate before AppKit finishes launching. Buffer cold-start
// responses until the window has restored the workspace.
fn channel() -> &'static (Sender<Event>, async_channel::Receiver<Event>) {
    static CHANNEL: OnceLock<(Sender<Event>, async_channel::Receiver<Event>)> = OnceLock::new();
    CHANNEL.get_or_init(async_channel::unbounded)
}
pub(crate) fn prepare() {
    unsafe { pg_notifications_prepare() }
}
#[unsafe(no_mangle)]
extern "C" fn pg_notification_callback(code: i32, tag: *const c_char) {
    let event = if !tag.is_null() {
        // The delegate keeps NSString alive through this synchronous copy.
        Event::Open(
            unsafe { CStr::from_ptr(tag) }
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        Event::Access(match code {
            0 => Access::Ready,
            1 => Access::Blocked,
            2 => Access::Request,
            _ => Access::Unavailable,
        })
    };
    let _ = channel().0.try_send(event);
}

pub(super) fn start(rx: async_channel::Receiver<Command>, events: Sender<Event>) {
    smol::spawn(async move {
        while let Ok(event) = channel().1.recv().await {
            if events.send(event).await.is_err() {
                break;
            }
        }
    })
    .detach();
    std::thread::spawn(move || {
        while let Ok(cmd) = rx.recv_blocking() {
            // Native functions synchronously copy UTF-8 into owned strings.
            unsafe {
                match cmd {
                    Command::Check { request } => pg_notifications_check(request),
                    Command::Show { tag, body, sound } => {
                        if let (Ok(tag), Ok(body)) = (CString::new(tag), CString::new(body)) {
                            pg_notifications_show(tag.as_ptr(), body.as_ptr(), sound)
                        }
                    }
                    Command::Badge(count) => {
                        pg_notifications_badge(count);
                        if count > 0 { pg_notifications_check(false); }
                    }
                    Command::Remove(tag) => {
                        if let Ok(tag) = CString::new(tag) {
                            pg_notifications_remove(tag.as_ptr())
                        }
                    }
                }
            }
        }
    });
}
