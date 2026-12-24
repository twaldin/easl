use super::{Command, Delivery};
use smol::channel::{Receiver, Sender};
use std::collections::HashMap;
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier},
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    core::{HSTRING, IInspectable, h},
};

const APP_ID: &str = "sh.easl.desktop";

pub(super) async fn run(commands: Receiver<Command>, responses: Sender<u64>) {
    smol::unblock(move || {
        while let Ok(command) = commands.recv_blocking() {
            if let Command::Show(first) = command && first.can_post() {
                // SAFETY: This worker owns its WinRT apartment; each successful init is balanced.
                if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok() {
                    session(first, commands, responses);
                    unsafe { RoUninitialize() };
                }
                break;
            }
        }
    }).await;
}

fn session(first: std::sync::Arc<Delivery>, commands: Receiver<Command>, responses: Sender<u64>) {
    let registered = windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))
        .and_then(|key| key.set_string("DisplayName", "easl"));
    if registered.is_err() {
        return;
    }
    let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID)) else {
        return;
    };
    let mut toasts = HashMap::new();
    let mut command = Command::Show(first);
    loop {
        match command {
            Command::Close(slot) => {
                if let Some(toast) = toasts.remove(&slot) {
                    let _ = notifier.Hide(&toast);
                }
            }
            Command::Show(delivery) => {
                if let Some(toast) = toasts.remove(&delivery.slot) {
                    let _ = notifier.Hide(&toast);
                }
                if delivery.can_post() && let Ok(Some(toast)) = show(&notifier, &delivery, responses.clone()) {
                    toasts.insert(delivery.slot, toast);
                }
            }
        }
        match commands.recv_blocking() {
            Ok(next) => command = next,
            Err(_) => break,
        }
    }
    for toast in toasts.into_values() {
        let _ = notifier.Hide(&toast);
    }
}

fn show(notifier: &ToastNotifier, delivery: &Delivery, responses: Sender<u64>) -> windows::core::Result<Option<ToastNotification>> {
    let document = XmlDocument::new()?;
    document.LoadXml(h!("<toast><visual><binding template='ToastGeneric'/></visual></toast>"))?;
    let binding = document.SelectSingleNode(h!("//binding"))?;
    for line in [delivery.title.as_str(), &delivery.folder, delivery.body.as_ref()] {
        let element = document.CreateElement(h!("text"))?;
        element.SetInnerText(&HSTRING::from(line))?;
        binding.AppendChild(&element)?;
    }
    let toast = ToastNotification::CreateToastNotification(&document)?;
    let slot = delivery.slot;
    toast.SetTag(&HSTRING::from(slot.to_string()))?;
    toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
        let _ = responses.try_send(slot);
        Ok(())
    }))?;
    if !delivery.can_post() {
        return Ok(None);
    }
    notifier.Show(&toast)?;
    Ok(Some(toast))
}
