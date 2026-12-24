use super::{Command, Delivery};
use block2::{DynBlock, RcBlock};
use objc2::{AnyThread, DefinedClass, define_class, msg_send,
    rc::{Retained, autoreleasepool}, runtime::{Bool, ProtocolObject}};
use objc2_foundation::{NSArray, NSBundle, NSError, NSObject, NSObjectProtocol, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationDefaultActionIdentifier,
    UNNotificationRequest, UNNotificationResponse, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};
use smol::channel::{Receiver, Sender};
use std::collections::{HashMap, HashSet};

pub(super) fn bundled() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

pub(super) async fn run(commands: Receiver<Command>, responses: Sender<u64>) {
    // Keep the retained center and delegate on one worker, never across a GPUI thread hop.
    smol::unblock(move || smol::block_on(run_local(commands, responses))).await;
}

async fn run_local(commands: Receiver<Command>, responses: Sender<u64>) {
    let mut first = loop {
        match commands.recv().await {
            Ok(Command::Show(delivery)) if delivery.can_post() => break Some(Command::Show(delivery)),
            Ok(_) => {}
            Err(_) => return,
        }
    };
    let (center, _delegate) = autoreleasepool(|_| {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let delegate: Retained<Delegate> = unsafe { msg_send![super(Delegate::alloc().set_ivars(responses)), init] };
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        (center, delegate)
    });
    let (authorized, approval) = smol::channel::bounded(1);
    let mut authorize = Some(authorized);
    let mut granted = None;
    let mut waiting = HashMap::new();
    let mut posted = HashSet::new();
    enum Next {
        Command(Option<Command>),
        Authorization(bool),
    }
    loop {
        let command = async {
            Next::Command(match first.take() {
                Some(first) => Some(first),
                None => commands.recv().await.ok(),
            })
        };
        let next = if granted.is_none() && authorize.is_none() {
            smol::future::or(command, async { Next::Authorization(approval.recv().await.unwrap_or(false)) }).await
        } else {
            command.await
        };
        match next {
            Next::Command(Some(Command::Show(delivery))) if delivery.can_post() => {
                match granted {
                    Some(true) => {
                        if show(&center, &delivery).await {
                            posted.insert(delivery.slot);
                        } else if posted.remove(&delivery.slot) {
                            close(&center, [delivery.slot]);
                        }
                    }
                    Some(false) => {}
                    None => {
                        waiting.insert(delivery.slot, delivery);
                        if let Some(authorized) = authorize.take() {
                            let completion = RcBlock::new(move |allowed: Bool, _: *mut NSError| {
                                let _ = authorized.try_send(allowed.as_bool());
                            });
                            autoreleasepool(|_| center.requestAuthorizationWithOptions_completionHandler(
                                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound, &completion,
                            ));
                        }
                    }
                }
            }
            Next::Command(Some(Command::Show(delivery))) => {
                waiting.remove(&delivery.slot);
                if posted.remove(&delivery.slot) {
                    close(&center, [delivery.slot]);
                }
            }
            Next::Command(Some(Command::Close(slot))) => {
                waiting.remove(&slot);
                if posted.remove(&slot) {
                    close(&center, [slot]);
                }
            }
            Next::Authorization(allowed) => {
                granted = Some(allowed);
                for delivery in waiting.drain().map(|(_, delivery)| delivery) {
                    if allowed && show(&center, &delivery).await {
                        posted.insert(delivery.slot);
                    }
                }
            }
            Next::Command(None) => break,
        }
    }
    if !posted.is_empty() {
        close(&center, posted);
    }
}

async fn show(center: &UNUserNotificationCenter, delivery: &Delivery) -> bool {
    let added = autoreleasepool(|_| {
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&delivery.title));
        content.setSubtitle(&NSString::from_str(&delivery.folder));
        content.setBody(&NSString::from_str(&delivery.body));
        let id = NSString::from_str(&delivery.slot.to_string());
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(&id, &content, None);
        let (completed, added) = smol::channel::bounded(1);
        let completion = RcBlock::new(move |error: *mut NSError| {
            let _ = completed.try_send(error.is_null());
        });
        if !delivery.can_post() {
            return None;
        }
        center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
        Some(added)
    });
    let Some(added) = added else { return false };
    let posted = smol::future::race(
        async { added.recv().await.unwrap_or(false) },
        async { smol::Timer::after(std::time::Duration::from_secs(2)).await; true },
    ).await;
    if posted && !delivery.current.load(std::sync::atomic::Ordering::Relaxed) {
        close(center, [delivery.slot]);
        return false;
    }
    posted
}

fn close(center: &UNUserNotificationCenter, slots: impl IntoIterator<Item = u64>) {
    autoreleasepool(|_| {
        let slots: Vec<_> = slots.into_iter().map(|slot| NSString::from_str(&slot.to_string())).collect();
        let ids = NSArray::from_retained_slice(&slots);
        center.removePendingNotificationRequestsWithIdentifiers(&ids);
        center.removeDeliveredNotificationsWithIdentifiers(&ids);
    });
}

define_class!(
    // SAFETY: NSObject allows subclassing, and the only ivar is a thread-safe sender.
    #[unsafe(super(NSObject))]
    #[ivars = Sender<u64>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl UNUserNotificationCenterDelegate for Delegate {
        #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
        fn received(&self, _: &UNUserNotificationCenter, response: &UNNotificationResponse, completion: &DynBlock<dyn Fn()>) {
            if &*response.actionIdentifier() == unsafe { UNNotificationDefaultActionIdentifier }
                && let Ok(slot) = response.notification().request().identifier().to_string().parse()
            {
                let _ = self.ivars().try_send(slot);
            }
            completion.call(());
        }
    }
);
