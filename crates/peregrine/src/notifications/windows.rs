//! WinRT toast notifications for the unpackaged desktop executable.
use super::*;
use std::collections::HashMap;
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{
        NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier,
    },
    core::{IInspectable, Result, h},
};

fn notifier() -> Result<ToastNotifier> {
    let key = windows_registry::CURRENT_USER
        .create(r"Software\Classes\AppUserModelId\com.peregrine.desktop")?;
    key.set_string("DisplayName", "Peregrine")?;
    ToastNotificationManager::CreateToastNotifierWithId(h!("com.peregrine.desktop"))
}
fn show(
    notifier: &ToastNotifier,
    tag: String,
    body: &str,
    sound: bool,
    events: Sender<Event>,
) -> Result<ToastNotification> {
    let doc = XmlDocument::new()?;
    let audio = if sound {
        ""
    } else {
        r#"<audio silent="true"/>"#
    };
    doc.LoadXml(&format!(r#"<toast><visual><binding template="ToastGeneric"><text>Peregrine</text><text/></binding></visual>{audio}</toast>"#).into())?;
    doc.GetElementsByTagName(h!("text"))?
        .Item(1)?
        .SetInnerText(&body.into())?;
    let toast = ToastNotification::CreateToastNotification(&doc)?;
    toast.SetTag(&tag.as_str().into())?;
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
        move |_, _| {
            let _ = events.try_send(Event::Open(tag.clone()));
            Ok(())
        },
    ))?;
    notifier.Show(&toast)?;
    Ok(toast)
}
pub(super) fn start(rx: async_channel::Receiver<Command>, events: Sender<Event>) {
    std::thread::spawn(move || {
        use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
        if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
            let _ = events.try_send(Event::Access(Access::Unavailable));
            return;
        }
        let mut active = HashMap::<String, ToastNotification>::new();
        let mut service = None;
        while let Ok(command) = rx.recv_blocking() {
            if unsafe { windows::Win32::UI::Shell::IsUserAnAdmin() }.as_bool() {
                let _ = events.try_send(Event::Access(Access::Elevated));
                continue;
            }
            let result = (|| -> Result<()> {
                if service.is_none() {
                    service = Some(notifier()?);
                }
                let service = service.as_ref().unwrap();
                if let Command::Remove(tag) = command {
                    if let Some(toast) = active.remove(&tag) {
                        let _ = service.Hide(&toast);
                    }
                    return Ok(());
                }
                if service.Setting()? != NotificationSetting::Enabled {
                    let _ = events.try_send(Event::Access(Access::Blocked));
                    return Ok(());
                }
                if let Command::Show { tag, body, sound } = command {
                    let toast = show(service, tag.clone(), &body, sound, events.clone())?;
                    active.insert(tag, toast);
                }
                let _ = events.try_send(Event::Access(Access::Ready));
                Ok(())
            })();
            if let Err(e) = result {
                service = None;
                log::warn!("Windows notification: {e}");
                let _ = events.try_send(Event::Access(Access::Unavailable));
            }
        }
        drop(active);
        drop(service);
        unsafe { RoUninitialize() };
    });
}
