//! Platform pieces gpui 0.2.2 does not provide: AppKit calls on macOS, the
//! freedesktop equivalents on Linux.

// `objc` 0.2 macros probe a `cargo-clippy` feature that modern rustc flags.
#![allow(unexpected_cfgs)]

// UserNotifications: system notifications without AppleScript.
#[cfg(target_os = "macos")]
#[link(name = "UserNotifications", kind = "framework")]
unsafe extern "C" {}

use gpui::Window;

/// Starts dragging the window from our custom title bar.
///
/// Call it on the first mouse move after a mouse down in the title bar, like
/// Zed does. Newer gpui implements this in `Window::start_window_move` with
/// `-[NSWindow performWindowDragWithEvent:]`; in 0.2.2 that method is a no-op
/// on macOS, so we send the same message ourselves.
#[cfg(target_os = "macos")]
pub fn start_window_drag(window: &Window) {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // `Window` also has an inherent `window_handle()`; ask the raw-window-handle trait.
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let view = appkit.ns_view.as_ptr() as *mut Object;

    // SAFETY: `view` is gpui's live NSView for this window (we are inside one of
    // its event handlers, on the main thread). All messages are standard AppKit
    // API, and null results are checked before use.
    unsafe {
        let ns_window: *mut Object = msg_send![view, window];
        if ns_window.is_null() {
            return;
        }
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let event: *mut Object = msg_send![app, currentEvent];
        if event.is_null() {
            return;
        }
        let _: () = msg_send![ns_window, performWindowDragWithEvent: event];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn start_window_drag(window: &Window) {
    window.start_window_move();
}

/// Tells macOS whether the app looks dark or light, so system-drawn parts
/// (traffic lights, menus, scroll bars, permission sheets) and other apps
/// asking for our appearance match the theme instead of the system setting.
#[cfg(target_os = "macos")]
pub fn set_app_appearance(dark: bool) {
    use std::ffi::CString;

    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    let name = if dark {
        "NSAppearanceNameDarkAqua"
    } else {
        "NSAppearanceNameAqua"
    };
    let Ok(name) = CString::new(name) else {
        return;
    };
    // SAFETY: called on the main thread after AppKit finished launching; all
    // messages are standard AppKit API and null results are checked.
    unsafe {
        let name: *mut Object = msg_send![class!(NSString), stringWithUTF8String: name.as_ptr()];
        let appearance: *mut Object = msg_send![class!(NSAppearance), appearanceNamed: name];
        if appearance.is_null() {
            return;
        }
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, setAppearance: appearance];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn set_app_appearance(_dark: bool) {}

/// Moves a file to the Trash, so a deleted session can still be restored.
#[cfg(target_os = "macos")]
pub fn move_to_trash(path: &std::path::Path) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt as _;

    use objc::runtime::{NO, Object};
    use objc::{class, msg_send, sel, sel_impl};

    let path_c = CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
    // SAFETY: standard Foundation calls on the main thread; the out-pointers
    // are valid for the duration of the call and results are checked.
    unsafe {
        let string: *mut Object =
            msg_send![class!(NSString), stringWithUTF8String: path_c.as_ptr()];
        let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: string];
        let manager: *mut Object = msg_send![class!(NSFileManager), defaultManager];
        let mut error: *mut Object = std::ptr::null_mut();
        let ok: objc::runtime::BOOL = msg_send![
            manager,
            trashItemAtURL: url
            resultingItemURL: std::ptr::null_mut::<*mut Object>()
            error: &mut error
        ];
        if ok != NO {
            return Ok(());
        }
        if error.is_null() {
            return Err("the file could not be moved to the Trash".to_string());
        }
        let description: *mut Object = msg_send![error, localizedDescription];
        let utf8: *const std::os::raw::c_char = msg_send![description, UTF8String];
        Err(std::ffi::CStr::from_ptr(utf8)
            .to_string_lossy()
            .into_owned())
    }
}

/// `gio trash` (GLib, on GNOME and most other desktops), then `kioclient`
/// (KDE), then `trash-put` (trash-cli). Never deletes for good: without any of
/// them the file stays where it is.
#[cfg(not(target_os = "macos"))]
pub fn move_to_trash(path: &std::path::Path) -> Result<(), String> {
    use std::process::Command;

    let attempts: [(&str, &[&str]); 3] = [
        ("gio", &["trash", "--"]),
        ("kioclient", &["move"]),
        ("trash-put", &["--"]),
    ];
    for (program, args) in attempts {
        let mut command = Command::new(program);
        command.args(args).arg(path);
        if program == "kioclient" {
            command.arg("trash:/");
        }
        match command.output() {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(if message.is_empty() {
                    "the file could not be moved to the Trash".to_string()
                } else {
                    message
                });
            }
            Err(_) => continue,
        }
    }
    Err("no trash tool found (install gio, kioclient or trash-cli)".to_string())
}

/// Shows the file in Finder, or in the file manager on Linux.
pub fn reveal_in_file_manager(path: &std::path::Path) {
    use std::process::Command;

    let result = if cfg!(target_os = "macos") {
        Command::new("open").arg("-R").arg(path).spawn().map(drop)
    } else {
        // The freedesktop FileManager1 interface selects the file (Nautilus,
        // Dolphin, Nemo, Thunar…); otherwise just open its folder.
        let uri = file_uri(path);
        let selected = Command::new("gdbus")
            .args([
                "call",
                "--session",
                "--dest",
                "org.freedesktop.FileManager1",
                "--object-path",
                "/org/freedesktop/FileManager1",
                "--method",
                "org.freedesktop.FileManager1.ShowItems",
            ])
            .arg(format!("['{}']", uri.replace('\'', "%27")))
            .arg("")
            .output()
            .is_ok_and(|output| output.status.success());
        if selected {
            Ok(())
        } else {
            let folder = path.parent().unwrap_or(path);
            Command::new("xdg-open").arg(folder).spawn().map(drop)
        }
    };
    if let Err(error) = result {
        eprintln!("pi-gpui: could not reveal {}: {error}", path.display());
    }
}

/// Opens a file in Zed when it is installed, otherwise in the default editor.
pub fn open_in_editor(path: &std::path::Path) {
    use std::process::Command;

    let result = if cfg!(target_os = "macos") {
        let zed = std::path::Path::new("/Applications/Zed.app");
        let mut command = Command::new("open");
        if zed.exists() {
            command.arg("-a").arg(zed);
        } else {
            command.arg("-t");
        }
        command.arg(path).spawn().map(drop)
    } else {
        // Zed's CLI is `zed`, or `zeditor` in some distributions' packages.
        match ["zed", "zeditor"]
            .into_iter()
            .find(|program| on_path(program))
        {
            Some(zed) => Command::new(zed).arg(path).spawn().map(drop),
            None => Command::new("xdg-open").arg(path).spawn().map(drop),
        }
    };
    if let Err(error) = result {
        eprintln!("pi-gpui: could not open {}: {error}", path.display());
    }
}

/// The px0 binary, when it is installed: a code navigator the app shows in its
/// Browser panel. It has no bundle, so it lives on PATH alone.
pub fn px0_program() -> Option<std::path::PathBuf> {
    program_path(&crate::pi::standard_path(), "px0")
}

/// Whether `program` is on PATH. Uses the augmented PATH, not the app's own:
/// an app opened from Finder has launchd's bare one, without ~/.local/bin.
fn on_path(program: &str) -> bool {
    on_path_in(&crate::pi::standard_path(), program)
}

fn on_path_in(path: &std::ffi::OsStr, program: &str) -> bool {
    program_path(path, program).is_some()
}

/// The absolute path of `program`, so a tool found on the augmented PATH can
/// be started even though the app's own PATH does not hold it.
fn program_path(path: &std::ffi::OsStr, program: &str) -> Option<std::path::PathBuf> {
    std::env::split_paths(path)
        .map(|directory| directory.join(program))
        .find(|candidate| candidate.is_file())
}

/// The entries without a macOS bundle, found in `path`, in `EDITORS` order.
#[cfg(target_os = "macos")]
fn editors_on_path(path: &std::ffi::OsStr) -> Vec<(&'static str, &'static str)> {
    EDITORS
        .iter()
        .filter(|editor| editor.2.is_empty() && on_path_in(path, editor.3))
        .map(|editor| (editor.0, editor.1))
        .collect()
}

/// Editors "Open in" offers: (the `open_in` setting id, the name shown, the
/// macOS app bundle, the program on PATH). Xcode is left out: it opens single
/// files, not project folders.
const EDITORS: &[(&str, &str, &str, &str)] = &[
    ("cursor", "Cursor", "Cursor.app", "cursor"),
    ("vscode", "VS Code", "Visual Studio Code.app", "code"),
    ("zed", "Zed", "Zed.app", "zed"),
    ("sublime", "Sublime Text", "Sublime Text.app", "subl"),
    ("nova", "Nova", "Nova.app", "nova"),
    // Not an editor: a code viewer and review workbench that serves a browser
    // UI. It takes a folder or a file, so it rides the same menu.
    ("px0", "px0", "", "px0"),
];

/// The editors installed in `apps`, in the order of `EDITORS`.
#[cfg(target_os = "macos")]
pub fn editors_in(apps: &std::path::Path) -> Vec<(&'static str, &'static str)> {
    EDITORS
        .iter()
        // An empty bundle means "only on PATH": `apps.join("")` is the folder
        // itself, which always exists.
        .filter(|editor| !editor.2.is_empty() && apps.join(editor.2).exists())
        .map(|editor| (editor.0, editor.1))
        .collect()
}

/// The editors installed on this machine, in the order of `EDITORS`.
#[cfg(target_os = "macos")]
pub fn installed_editors() -> Vec<(&'static str, &'static str)> {
    // Casks and apps dragged into place both land here.
    let mut found = editors_in(std::path::Path::new("/Applications"));
    // Tools without a bundle (px0) are found on PATH; they are last in EDITORS.
    found.extend(editors_on_path(&crate::pi::standard_path()));
    found
}

/// The editors installed on this machine, in the order of `EDITORS`.
#[cfg(not(target_os = "macos"))]
pub fn installed_editors() -> Vec<(&'static str, &'static str)> {
    EDITORS
        .iter()
        .filter(|editor| on_path(editor.3))
        .map(|editor| (editor.0, editor.1))
        .collect()
}

/// Opens `folder` in the editor `id` of `installed_editors`.
pub fn open_folder_in_editor(id: &str, folder: &std::path::Path) -> Result<(), String> {
    use std::process::Command;

    let Some((_, name, bundle, program)) = EDITORS.iter().find(|editor| editor.0 == id) else {
        return Err(format!("\"{id}\" is not an editor this app knows"));
    };
    let app = std::path::Path::new("/Applications").join(bundle);
    let result = if cfg!(target_os = "macos") && app.exists() {
        Command::new("open").arg("-a").arg(app).arg(folder).spawn()
    } else {
        // An editor only on PATH (px0, macOS CLIs, Linux packages): its own
        // name would search the app's bare PATH, so use the resolved file.
        let executable = program_path(&crate::pi::standard_path(), program)
            .unwrap_or_else(|| std::path::PathBuf::from(program));
        Command::new(executable).arg(folder).spawn()
    };
    result
        .map(drop)
        .map_err(|error| format!("Could not open {name}: {error}"))
}

/// `file://` URI with the bytes that need it percent-encoded.
fn file_uri(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;

    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

/// Files copied in Finder (file URLs on the general pasteboard).
#[cfg(target_os = "macos")]
pub fn clipboard_file_paths() -> Vec<std::path::PathBuf> {
    use std::ffi::{CStr, CString};

    use objc::runtime::{Class, Object, YES};
    use objc::{class, msg_send, sel, sel_impl};

    let Ok(key) = CString::new("NSPasteboardURLReadingFileURLsOnlyKey") else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    // SAFETY: standard AppKit/Foundation calls on the main thread; every
    // returned object is checked for null before use.
    unsafe {
        let pasteboard: *mut Object = msg_send![class!(NSPasteboard), generalPasteboard];
        if pasteboard.is_null() {
            return paths;
        }
        let url_class: *const Class = class!(NSURL);
        let classes: *mut Object = msg_send![class!(NSArray), arrayWithObject: url_class];
        let key: *mut Object = msg_send![class!(NSString), stringWithUTF8String: key.as_ptr()];
        let yes: *mut Object = msg_send![class!(NSNumber), numberWithBool: YES];
        let options: *mut Object =
            msg_send![class!(NSDictionary), dictionaryWithObject: yes forKey: key];
        let urls: *mut Object =
            msg_send![pasteboard, readObjectsForClasses: classes options: options];
        if urls.is_null() {
            return paths;
        }
        let count: usize = msg_send![urls, count];
        for index in 0..count {
            let url: *mut Object = msg_send![urls, objectAtIndex: index];
            let path: *mut Object = msg_send![url, path];
            if path.is_null() {
                continue;
            }
            let utf8: *const std::os::raw::c_char = msg_send![path, UTF8String];
            if !utf8.is_null() {
                paths.push(std::path::PathBuf::from(
                    CStr::from_ptr(utf8).to_string_lossy().into_owned(),
                ));
            }
        }
    }
    paths
}

#[cfg(not(target_os = "macos"))]
pub fn clipboard_file_paths() -> Vec<std::path::PathBuf> {
    Vec::new()
}

/// Asks for one or more folders with the system open panel.
///
/// gpui builds a new `NSOpenPanel` for every prompt, and building one blocks
/// the main thread while AppKit connects to its out-of-process panel service
/// (about half a second the first time, 150 ms after that). We build the panel
/// once and reuse it, so only the first prompt pays that cost.
///
/// Must not be polled while gpui is mid-update: call it from a spawned task.
#[cfg(target_os = "macos")]
pub async fn pick_folders(prompt: &str) -> Result<Option<Vec<std::path::PathBuf>>, String> {
    use std::cell::{Cell, RefCell};
    use std::ffi::{CStr, CString};

    use block::ConcreteBlock;
    use futures::channel::oneshot;
    use objc::runtime::{NO, Object, YES};
    use objc::{class, msg_send, sel, sel_impl};

    thread_local! {
        static PANEL: Cell<*mut Object> = const { Cell::new(std::ptr::null_mut()) };
    }
    const MODAL_RESPONSE_OK: isize = 1;

    let prompt = CString::new(prompt).map_err(|error| error.to_string())?;
    let (done_tx, done_rx) = oneshot::channel::<Option<Vec<std::path::PathBuf>>>();
    // SAFETY: runs on the main thread (gpui's foreground executor). The panel
    // is retained for the life of the app, so the pointer the completion block
    // captures stays valid; all other messages are standard AppKit API.
    unsafe {
        let mut panel = PANEL.with(Cell::get);
        if panel.is_null() {
            panel = msg_send![class!(NSOpenPanel), openPanel];
            if panel.is_null() {
                return Err("NSOpenPanel is unavailable".to_string());
            }
            let _: *mut Object = msg_send![panel, retain];
            PANEL.with(|cell| cell.set(panel));
        }
        let visible: objc::runtime::BOOL = msg_send![panel, isVisible];
        if visible != NO {
            // Already asking; bring it forward instead of starting a second prompt.
            let _: () = msg_send![panel, makeKeyAndOrderFront: std::ptr::null_mut::<Object>()];
            return Ok(None);
        }
        let _: () = msg_send![panel, setCanChooseDirectories: YES];
        let _: () = msg_send![panel, setCanChooseFiles: NO];
        let _: () = msg_send![panel, setAllowsMultipleSelection: YES];
        let _: () = msg_send![panel, setCanCreateDirectories: YES];
        let _: () = msg_send![panel, setResolvesAliases: NO];
        let prompt: *mut Object =
            msg_send![class!(NSString), stringWithUTF8String: prompt.as_ptr()];
        let _: () = msg_send![panel, setPrompt: prompt];

        let done_tx = RefCell::new(Some(done_tx));
        let block = ConcreteBlock::new(move |response: isize| {
            let mut paths = Vec::new();
            if response == MODAL_RESPONSE_OK {
                let urls: *mut Object = msg_send![panel, URLs];
                let count: usize = if urls.is_null() {
                    0
                } else {
                    msg_send![urls, count]
                };
                for index in 0..count {
                    let url: *mut Object = msg_send![urls, objectAtIndex: index];
                    let path: *mut Object = msg_send![url, path];
                    if path.is_null() {
                        continue;
                    }
                    let utf8: *const std::os::raw::c_char = msg_send![path, UTF8String];
                    if !utf8.is_null() {
                        paths.push(std::path::PathBuf::from(
                            CStr::from_ptr(utf8).to_string_lossy().into_owned(),
                        ));
                    }
                }
            }
            if let Some(done_tx) = done_tx.borrow_mut().take() {
                let _ = done_tx.send((response == MODAL_RESPONSE_OK).then_some(paths));
            }
        });
        let block = block.copy();
        let _: () = msg_send![panel, beginWithCompletionHandler: &*block];
    }
    Ok(done_rx.await.unwrap_or(None))
}

/// A desktop notification, for a finished run or a question from pi.
///
/// macOS posts it through UserNotifications (`request_notification_permission`
/// asks for the grant first); Linux through the notification daemon.
#[cfg(target_os = "macos")]
pub fn notify(title: &str, body: &str) {
    use std::ffi::CString;
    use std::sync::atomic::{AtomicU64, Ordering};

    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    static COUNT: AtomicU64 = AtomicU64::new(0);

    // Unbundled (a bare binary from `cargo run`) there is no bundle for the
    // notification centre to attribute the banner to; messaging it throws.
    if !in_app_bundle() {
        return;
    }
    let (Ok(title), Ok(body), Ok(identifier)) = (
        CString::new(title),
        CString::new(body),
        CString::new(format!("pi-gpui-{}", COUNT.fetch_add(1, Ordering::Relaxed))),
    ) else {
        return;
    };
    // SAFETY: called on the main thread, inside AppKit's run loop. All messages
    // are standard UserNotifications API; the objects a message returns
    // autoreleased are never released by us, and `content` is ours to release.
    unsafe {
        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        let string = |text: *const std::os::raw::c_char| -> *mut Object {
            msg_send![class!(NSString), stringWithUTF8String: text]
        };
        let content: *mut Object = msg_send![class!(UNMutableNotificationContent), new];
        if center.is_null() || content.is_null() {
            return;
        }
        let _: () = msg_send![content, setTitle: string(title.as_ptr())];
        let _: () = msg_send![content, setBody: string(body.as_ptr())];
        let sound: *mut Object = msg_send![class!(UNNotificationSound), defaultSound];
        let _: () = msg_send![content, setSound: sound];
        let request: *mut Object = msg_send![class!(UNNotificationRequest),
            requestWithIdentifier: string(identifier.as_ptr())
            content: content
            trigger: std::ptr::null_mut::<Object>()];
        let _: () = msg_send![center,
            addNotificationRequest: request
            withCompletionHandler: std::ptr::null_mut::<Object>()];
        let _: () = msg_send![content, release];
    }
}

/// Asks for permission to post notifications. Call it once at startup, on the
/// main thread: until macOS has the answer, notifications are dropped.
#[cfg(target_os = "macos")]
pub fn request_notification_permission() {
    use block::ConcreteBlock;

    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    /// Alert, sound and badge.
    const OPTIONS: usize = 7;

    if !in_app_bundle() {
        return;
    }
    // SAFETY: standard UserNotifications call from the main thread; the block
    // is copied to the heap and owned by the call.
    unsafe {
        let center: *mut Object =
            msg_send![class!(UNUserNotificationCenter), currentNotificationCenter];
        if center.is_null() {
            return;
        }
        let handler = ConcreteBlock::new(|_granted: objc::runtime::BOOL, _error: *mut Object| {});
        let handler = handler.copy();
        let _: () = msg_send![center,
            requestAuthorizationWithOptions: OPTIONS
            completionHandler: &*handler];
    }
}

/// Whether macOS has a bundle to name in a notification. A bare binary has
/// none, and the notification centre refuses to work without one.
#[cfg(target_os = "macos")]
fn in_app_bundle() -> bool {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    // SAFETY: standard Foundation call; the results are checked.
    unsafe {
        let bundle: *mut Object = msg_send![class!(NSBundle), mainBundle];
        if bundle.is_null() {
            return false;
        }
        let identifier: *mut Object = msg_send![bundle, bundleIdentifier];
        !identifier.is_null()
    }
}

#[cfg(not(target_os = "macos"))]
pub fn notify(title: &str, body: &str) {
    let result = std::process::Command::new("notify-send")
        .args(["--app-name=pi-gpui", title, body])
        .spawn()
        .map(drop);
    if let Err(error) = result {
        eprintln!("pi-gpui: could not show a notification: {error}");
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::editors_in;

    #[test]
    fn finds_the_editors_installed_in_the_apps_folder() {
        let apps = std::env::temp_dir().join(format!("pi-gpui-apps-{}", std::process::id()));
        std::fs::create_dir_all(apps.join("Zed.app")).unwrap();
        std::fs::create_dir_all(apps.join("Nova.app")).unwrap();
        std::fs::create_dir_all(apps.join("Xcode.app")).unwrap();

        let found = editors_in(&apps);
        std::fs::remove_dir_all(&apps).ok();

        assert_eq!(found, [("zed", "Zed"), ("nova", "Nova")]);
    }

    #[test]
    fn finds_tools_without_a_bundle_on_path() {
        let bin = std::env::temp_dir().join(format!("pi-gpui-bin-{}", std::process::id()));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("px0"), "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([&bin]).unwrap();

        let found = super::editors_on_path(&path);
        std::fs::remove_dir_all(&bin).ok();

        // px0 is the only editor offered without an .app bundle.
        assert_eq!(found, [("px0", "px0")]);
    }
}
