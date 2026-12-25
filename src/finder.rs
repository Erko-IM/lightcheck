//! Files the operating system asks lightcheck to open.
//!
//! macOS never passes files as arguments. Double-click, Open With and
//! dropping onto the Dock icon all send an Apple Event instead, at launch
//! and while running, and winit has no hook for it, so this installs the
//! handler itself. Windows and Linux start the app with the files as
//! arguments, which `main` reads.

use std::path::PathBuf;

/// Has Command and Q close the window as its button does, which asks first while
/// pictures are being converted. By itself macOS ends the app at once.
#[cfg(target_os = "macos")]
pub fn quit_closes(window: &winit::window::Window) {
    use objc2::{MainThreadMarker, sel};
    use objc2_app_kit::NSApplication;
    let menu =
        MainThreadMarker::new().and_then(|main| NSApplication::sharedApplication(main).mainMenu());
    let menu = menu.and_then(|menu| menu.itemAtIndex(0)?.submenu());
    let (Some(menu), Some(window)) = (menu, crate::display::mac_window(window)) else {
        return;
    };
    for item in menu.itemArray() {
        if item.action() == Some(sel!(terminate:)) {
            // SAFETY: a window takes `performClose:`, and lives as long as the app.
            unsafe {
                item.setTarget(Some(&window));
                item.setAction(Some(sel!(performClose:)));
            }
        }
    }
}

/// Calls `then` each time a window is out of full screen. Until then macOS moves
/// it, and gives it the size it wants itself.
#[cfg(target_os = "macos")]
pub fn out_of_full_screen(window: &winit::window::Window, then: impl Fn() + 'static) {
    use objc2_app_kit::NSWindowDidExitFullScreenNotification;
    use objc2_foundation::NSNotificationCenter;
    let window = crate::display::mac_window(window);
    let block = block2::RcBlock::new(move |_| then());
    // SAFETY: the name is AppKit's own, and a window's are sent on the main
    // thread, where this is called too. It listens for as long as the app runs.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSWindowDidExitFullScreenNotification),
            window.as_ref().map(|window| window.as_ref()),
            None,
            &block,
        );
    }
}

/// Keeps listening while it lives. Must be made before the event loop
/// starts, or the event that launched the app arrives before anything
/// listens for it.
pub struct Listener {
    #[cfg(target_os = "macos")]
    _handler: mac::Listener,
}

impl Listener {
    pub fn new(open: impl Fn(Vec<PathBuf>) + 'static) -> Listener {
        #[cfg(not(target_os = "macos"))]
        drop(open);
        Listener {
            #[cfg(target_os = "macos")]
            _handler: mac::Listener::install(Box::new(open)),
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
    use objc2_app_kit::NSApplicationWillFinishLaunchingNotification;
    use objc2_core_services::{kAEOpenDocuments, kCoreEventClass, keyDirectObject, typeAEList};
    use objc2_foundation::{
        NSAppleEventDescriptor, NSAppleEventManager, NSNotification, NSNotificationCenter, NSObject,
    };
    use std::path::PathBuf;

    type Open = Box<dyn Fn(Vec<PathBuf>)>;

    define_class!(
        // SAFETY: NSObject has no subclassing requirements, and `Handler`
        // does not implement `Drop`.
        #[unsafe(super(NSObject))]
        #[name = "LightcheckOpenDocuments"]
        #[ivars = Open]
        pub struct Handler;

        impl Handler {
            // SAFETY: notification observers receive the notification.
            #[unsafe(method(willFinishLaunching:))]
            fn will_finish_launching(&self, _notification: &NSNotification) {
                // AppKit installs its own handler as it launches, just before
                // this notification, and delivers the event that launched the
                // app just after it: earlier would be overwritten, later
                // would miss that event.
                let this: &AnyObject = self.as_ref();
                // SAFETY: the selector names the method below, whose signature
                // is the one Apple Event handlers are called with.
                unsafe {
                    NSAppleEventManager::sharedAppleEventManager()
                        .setEventHandler_andSelector_forEventClass_andEventID(
                            this,
                            sel!(openDocuments:withReply:),
                            kCoreEventClass,
                            kAEOpenDocuments,
                        );
                }
            }

            // SAFETY: Apple Event handlers receive the event and its reply.
            #[unsafe(method(openDocuments:withReply:))]
            fn open_documents(&self, event: &NSAppleEventDescriptor, _reply: &NSAppleEventDescriptor) {
                let files = files(event);
                if !files.is_empty() {
                    (self.ivars())(files);
                }
            }
        }
    );

    /// The files an "open documents" event names.
    pub fn files(event: &NSAppleEventDescriptor) -> Vec<PathBuf> {
        let Some(direct) = event.paramDescriptorForKeyword(keyDirectObject) else {
            return Vec::new();
        };
        let items = if direct.descriptorType() == typeAEList {
            (1..=direct.numberOfItems())
                .filter_map(|i| direct.descriptorAtIndex(i))
                .collect()
        } else {
            vec![direct]
        };
        items
            .iter()
            .filter_map(|item| item.fileURLValue()?.to_file_path())
            .collect()
    }

    /// AppKit holds on to the handler only weakly, so dropping this also
    /// takes it out.
    pub struct Listener(Retained<Handler>);

    impl Listener {
        pub fn install(open: Open) -> Listener {
            let handler = Handler::alloc().set_ivars(open);
            // SAFETY: NSObject's `init` takes no arguments.
            let handler: Retained<Handler> = unsafe { msg_send![super(handler), init] };
            let this: &AnyObject = handler.as_ref();
            // SAFETY: the selector names the observer method above, and the
            // name is AppKit's own constant.
            unsafe {
                NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                    this,
                    sel!(willFinishLaunching:),
                    Some(NSApplicationWillFinishLaunchingNotification),
                    None,
                );
            }
            Listener(handler)
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            NSAppleEventManager::sharedAppleEventManager()
                .removeEventHandlerForEventClass_andEventID(kCoreEventClass, kAEOpenDocuments);
            let this: &AnyObject = self.0.as_ref();
            // SAFETY: `this` is the observer registered in `install`.
            unsafe { NSNotificationCenter::defaultCenter().removeObserver(this) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use objc2_core_services::{kAnyTransactionID, kAutoGenerateReturnID};
        use objc2_foundation::NSURL;

        fn event(direct: &NSAppleEventDescriptor) -> Retained<NSAppleEventDescriptor> {
            let event = NSAppleEventDescriptor::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
                kCoreEventClass,
                kAEOpenDocuments,
                None,
                kAutoGenerateReturnID as _,
                kAnyTransactionID as _,
            );
            event.setParamDescriptor_forKeyword(direct, keyDirectObject);
            event
        }

        fn file(path: &str) -> Retained<NSAppleEventDescriptor> {
            NSAppleEventDescriptor::descriptorWithFileURL(&NSURL::from_file_path(path).unwrap())
        }

        #[test]
        fn a_finder_selection_arrives_as_its_files() {
            let list = NSAppleEventDescriptor::listDescriptor();
            list.insertDescriptor_atIndex(&file("/Volumes/X8/Dawn 1.tif"), 0);
            list.insertDescriptor_atIndex(&file("/Volumes/X8/Heron.heic"), 0);
            let want = ["/Volumes/X8/Dawn 1.tif", "/Volumes/X8/Heron.heic"].map(PathBuf::from);
            assert_eq!(files(&event(&list)), want);
            assert_eq!(
                files(&event(&file("/tmp/one.jpg"))),
                [PathBuf::from("/tmp/one.jpg")]
            );
        }
    }
}
