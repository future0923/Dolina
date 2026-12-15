//! One session-bus connection and one signal stream for the whole window.
use super::*;
use smol::stream::StreamExt;
use std::collections::HashMap;
use zbus::{Proxy, zvariant::Value};

const SERVICE: &str = "org.freedesktop.Notifications";
pub(super) fn start(rx: async_channel::Receiver<Command>, events: Sender<Event>) {
    smol::spawn(async move {
        while let Ok(first) = rx.recv().await {
            if let Err(error) = serve(first, &rx, &events).await {
                log::warn!("desktop notification service: {error}");
                let _ = events.try_send(Event::Access(Access::Missing));
            }
        }
    })
    .detach();
}

async fn serve(
    first: Command,
    rx: &async_channel::Receiver<Command>,
    events: &Sender<Event>,
) -> zbus::Result<()> {
    let connection = zbus::Connection::session().await?;
    let proxy = Proxy::new(
        &connection,
        SERVICE,
        "/org/freedesktop/Notifications",
        SERVICE,
    )
    .await?;
    let mut signals = proxy.receive_all_signals().await?;
    let mut active = HashMap::<u32, String>::new();
    let mut first = Some(first);
    loop {
        let cmd = if let Some(first) = first.take() {
            first
        } else {
            let next = smol::future::or(async { Ok(rx.recv().await) }, async {
                Err(signals.next().await)
            })
            .await;
            match next {
                Ok(Ok(cmd)) => cmd,
                Ok(Err(_)) => return Ok(()),
                Err(None) => return Err(zbus::Error::Failure("notification bus closed".into())),
                Err(Some(msg)) => {
                    match msg.header().member().map(|name| name.as_str()) {
                        Some("ActionInvoked") => {
                            if let Ok((id, action)) = msg.body().deserialize::<(u32, String)>()
                                && action == "default"
                                && let Some(tag) = active.remove(&id)
                            {
                                let _ = events.try_send(Event::Open(tag));
                            }
                        }
                        Some("NotificationClosed") => {
                            if let Ok((id, _)) = msg.body().deserialize::<(u32, u32)>()
                                && let Some(tag) = active.remove(&id)
                            {
                                let _ = events.try_send(Event::Closed(tag));
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
            }
        };
        if let Command::Remove(tag) = cmd {
            if let Some(id) = active
                .iter()
                .find_map(|(id, key)| (*key == tag).then_some(*id))
            {
                active.remove(&id);
                let _: zbus::Result<()> = proxy.call("CloseNotification", &(id,)).await;
            }
            continue;
        }
        let caps: Vec<String> = proxy.call("GetCapabilities", &()).await?;
        let has = |cap: &str| caps.iter().any(|v| v == cap);
        let actions = has("actions");
        let _ = events.try_send(Event::Access(if actions {
            Access::Ready
        } else {
            Access::Limited
        }));
        if let Command::Show { tag, body, sound } = cmd {
            let mut hints = HashMap::<&str, Value>::new();
            if !sound {
                hints.insert("suppress-sound", Value::from(true));
            } else if has("sound") {
                hints.insert("sound-name", Value::from("message-new-instant"));
            }
            let buttons = if actions {
                vec!["default", "打开"]
            } else {
                vec![]
            };
            let escaped = if has("body-markup") {
                body.replace('&', "&amp;")
                    .replace('<', "&lt;")
                    .replace('>', "&gt;")
            } else {
                body.clone()
            };
            let (title, detail) = if has("body") {
                ("Peregrine", escaped.as_str())
            } else {
                (body.as_str(), "")
            };
            let id: u32 = proxy
                .call(
                    "Notify",
                    &("Peregrine", 0u32, "", title, detail, buttons, hints, -1i32),
                )
                .await?;
            active.insert(id, tag);
        }
    }
}
