//! Keeps still what only decorates while the desktop asks for less motion.

use gpui::App;
use smol::stream::StreamExt;
use zbus::{Connection, Proxy, zvariant::OwnedValue};

pub(crate) fn follow(cx: &App) {
    cx.spawn(async |cx| {
        let _: zbus::Result<()> = async {
            let connection = Connection::session().await?;
            let settings = Proxy::new(
                &connection,
                "org.freedesktop.portal.Desktop",
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.Settings",
            ).await?;
            let mut changes = settings.receive_signal("SettingChanged").await?;
            loop {
                let still = still(&settings).await;
                cx.update(|cx| cx.set_reduce_motion(still));
                if changes.next().await.is_none() {
                    return Ok(());
                }
            }
        }.await;
    }).detach();
}

async fn still(settings: &Proxy<'_>) -> bool {
    let read = async |space: &str, key: &str| settings.call::<_, _, OwnedValue>("ReadOne", &(space, key)).await.ok();
    match read("org.freedesktop.appearance", "reduced-motion").await.and_then(|value| u32::try_from(value).ok()) {
        Some(asked) => asked == 1,
        None => read("org.gnome.desktop.interface", "enable-animations").await.and_then(|value| bool::try_from(value).ok()) == Some(false),
    }
}
