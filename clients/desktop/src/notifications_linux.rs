use super::{Command, Delivery};
use smol::{Timer, channel::{Receiver, Sender}, stream::StreamExt};
use std::{collections::HashMap, future::Future, sync::Arc, time::Duration};
use zbus::{Connection, Message, Proxy, proxy::SignalStream, zvariant::Value};

const INTERFACE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

async fn dbus<T>(work: impl Future<Output = zbus::Result<T>>) -> Option<T> {
    smol::future::race(async { work.await.ok() }, async {
        Timer::after(Duration::from_secs(2)).await;
        None
    }).await
}

async fn connect() -> zbus::Result<(Proxy<'static>, SignalStream<'static>)> {
    let connection = Connection::session().await?;
    let proxy: Proxy<'static> = zbus::proxy::Builder::new(&connection)
        .destination(INTERFACE)?.path(PATH)?.interface(INTERFACE)?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build().await?;
    let signals = proxy.receive_all_signals().await?;
    Ok((proxy, signals))
}

pub(super) async fn run(commands: Receiver<Command>, responses: Sender<u64>) {
    while let Ok(command) = commands.recv().await {
        if let Command::Show(delivery) = command
            && delivery.can_post()
            && let Some((proxy, signals)) = dbus(connect()).await
            && session(&proxy, signals, &commands, &responses, delivery).await
        {
            break;
        }
    }
}

async fn session(
    proxy: &Proxy<'_>, mut signals: SignalStream<'_>, commands: &Receiver<Command>,
    responses: &Sender<u64>, first: Arc<Delivery>,
) -> bool {
    enum Next {
        Command(Option<Command>),
        Signal(Option<Message>),
    }
    let mut posted = HashMap::new();
    let mut next = Next::Command(Some(Command::Show(first)));
    loop {
        match next {
            Next::Command(Some(Command::Show(delivery))) => {
                let slot = delivery.slot;
                let replaces = posted.get(&slot).map_or(0, |(id, _)| *id);
                let body = format!("{}\n{}", delivery.folder, delivery.body);
                // The desktop shows the entry's icon.
                let hints = HashMap::from([("desktop-entry", Value::from("easl-desktop"))]);
                let args = ("easl", replaces, "", delivery.title.as_str(), body.as_str(), &["default", "Open"][..], hints, -1_i32);
                if delivery.can_post()
                    && let Some(id) = dbus(proxy.call::<_, _, u32>("Notify", &args)).await
                {
                    posted.insert(slot, (id, delivery));
                } else if let Some((id, _)) = posted.remove(&slot) {
                    close(proxy, id).await;
                }
            }
            Next::Command(Some(Command::Close(slot))) => {
                if let Some((id, _)) = posted.remove(&slot) {
                    close(proxy, id).await;
                }
            }
            Next::Command(None) => {
                let _ = dbus(async {
                    for (id, _) in posted.into_values() {
                        proxy.call::<_, _, ()>("CloseNotification", &(id,)).await?;
                    }
                    Ok(())
                }).await;
                return true;
            }
            Next::Signal(Some(message)) => match message.header().member().map(|name| name.as_str()) {
                Some("ActionInvoked") => {
                    if let Ok((id, "default")) = message.body().deserialize::<(u32, &str)>()
                        && let Some((&slot, _)) = posted.iter().find(|(_, (known, delivery))| {
                            *known == id && delivery.current.load(std::sync::atomic::Ordering::Relaxed)
                        })
                    {
                        let _ = responses.try_send(slot);
                    }
                }
                Some("NotificationClosed") => {
                    if let Ok((id, _reason)) = message.body().deserialize::<(u32, u32)>() {
                        posted.retain(|_, (known, _)| *known != id);
                    }
                }
                _ => {}
            },
            Next::Signal(None) => return false,
        }
        next = receive(commands, &mut signals).await;
    }

    async fn receive(commands: &Receiver<Command>, signals: &mut SignalStream<'_>) -> Next {
        smol::future::or(
            async { Next::Command(commands.recv().await.ok()) },
            async { Next::Signal(signals.next().await) },
        ).await
    }
}

async fn close(proxy: &Proxy<'_>, id: u32) {
    let _ = dbus(proxy.call::<_, _, ()>("CloseNotification", &(id,))).await;
}
