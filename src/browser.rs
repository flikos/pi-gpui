//! The Browser panel: a page inside the app — generated HTML, or a page a
//! local server such as px0 serves.
//!
//! macOS only, where a `WKWebView` is added as a subview of the window's own
//! view. It draws above everything gpui draws, so the panel hides it while a
//! menu, the palette or a dialog is open (see [`BrowserView::set_covered`]).

#[cfg(target_os = "macos")]
use gpui::{Bounds, Pixels, canvas};
use gpui::{Context, Render, SharedString, Window, px};

use crate::ui::prelude::*;

pub struct BrowserView {
    /// The URL shown, for the empty state and for tests.
    page: Option<SharedString>,
    #[cfg(target_os = "macos")]
    web: Option<std::rc::Rc<webkit::WebView>>,
    /// A menu, the palette or a dialog is open over the panel.
    covered: bool,
}

impl BrowserView {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            page: None,
            #[cfg(target_os = "macos")]
            web: None,
            covered: false,
        }
    }

    /// Shows `html`, a page built by the app or by the agent. WebKit refuses
    /// top-level `data:` URLs, so the page goes in as a string.
    #[cfg(target_os = "macos")]
    pub fn show_html(&mut self, html: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Some("about:blank".into());
        #[cfg(target_os = "macos")]
        if let Some(web) = self.web(window) {
            web.load_html(html);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (html, window);
        cx.notify();
    }

    /// Loads a local page. WebKit wants the folder it may read along with the
    /// file, or a `file:` request shows nothing.
    pub fn open_file(
        &mut self,
        path: &std::path::Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.page = Some(path.display().to_string().into());
        #[cfg(target_os = "macos")]
        if let Some(web) = self.web(window) {
            web.load_file(path);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (path, window);
        cx.notify();
    }

    /// Loads `url`: `file:`, `http:` or `data:`.
    pub fn open(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Some(url.to_string().into());
        #[cfg(target_os = "macos")]
        if let Some(web) = self.web(window) {
            web.load(url);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = window;
        cx.notify();
    }

    /// The address of the page shown, for the "open in the browser" button.
    pub fn page(&self) -> Option<&str> {
        self.page.as_deref()
    }

    /// The hub reports every frame whether something is open over the panel.
    pub fn set_covered(&mut self, covered: bool) {
        if self.covered == covered {
            return;
        }
        self.covered = covered;
        #[cfg(target_os = "macos")]
        if let Some(web) = &self.web {
            web.set_hidden(covered);
        }
    }

    #[cfg(target_os = "macos")]
    fn web(&mut self, window: &mut Window) -> Option<std::rc::Rc<webkit::WebView>> {
        if self.web.is_none() {
            self.web = webkit::WebView::attach(window).map(std::rc::Rc::new);
            if let (Some(web), Some(page)) = (&self.web, &self.page) {
                web.load(page);
            }
        }
        self.web.clone()
    }
}

/// Files the browser panel shows instead of the code view.
pub fn is_page(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

/// Shown before anything is opened, so the panel is never a blank rectangle.
#[cfg(target_os = "macos")]
const WELCOME: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><style>
  body { margin: 0; padding: 18px; font: 13px/1.5 -apple-system, sans-serif;
         color: #3c4149; background: #f4f5f7; }
  h1 { font-size: 14px; margin: 0 0 8px; }
  p { margin: 0 0 8px; color: #6b7280; }
  code { background: #e7e9ee; padding: 1px 4px; border-radius: 4px; }
</style></head><body>
  <h1>Browser</h1>
  <p>This panel shows a page inside the app: generated HTML, or a page a
     local server such as <code>px0</code> serves.</p>
  <p>Nothing is open yet.</p>
</body></html>"#;

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        #[cfg(target_os = "macos")]
        if self.page.is_none() {
            self.show_html(WELCOME, window, cx);
        }
        #[cfg(target_os = "macos")]
        if let Some(web) = self.web(window) {
            let hidden = self.covered;
            // A canvas has no content of its own: it is the slot the native
            // view is laid over.
            return canvas(
                move |bounds: Bounds<Pixels>, _window, _cx| {
                    web.place(bounds);
                    web.set_hidden(hidden);
                },
                |_, _, _, _| {},
            )
            .size_full()
            .into_any_element();
        }

        #[cfg(not(target_os = "macos"))]
        let _ = window;
        let message = match &self.page {
            Some(_) => "This page cannot be shown here.",
            None => "Nothing to show yet.",
        };
        let _ = cx;
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px(px(24.))
            .child(
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Placeholder),
            )
            .into_any_element()
    }
}

#[cfg(target_os = "macos")]
mod webkit {
    use std::ffi::CString;
    use std::sync::Once;

    use gpui::{Bounds, Pixels, Window};
    use objc::runtime::{NO, Object, YES};
    use objc::{class, msg_send, sel, sel_impl};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    /// `NSRect`, which is a `CGRect` on 64-bit macOS.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    /// One `WKWebView` over the window's view, kept for the panel's lifetime.
    pub struct WebView {
        /// The window's own view: the web view is its subview.
        parent: *mut Object,
        web: *mut Object,
    }

    impl WebView {
        /// Adds a web view over the window. `None` when the window is not an
        /// AppKit one or WebKit could not be loaded.
        pub fn attach(window: &Window) -> Option<Self> {
            load_webkit();
            let parent = parent_view(window)?;
            // SAFETY: standard AppKit and WebKit calls on the main thread with
            // a live view from `window`; every result is checked for null.
            unsafe {
                let configuration: *mut Object = msg_send![class!(WKWebViewConfiguration), new];
                let web: *mut Object = msg_send![class!(WKWebView), alloc];
                let frame = Rect {
                    x: 0.,
                    y: 0.,
                    width: 0.,
                    height: 0.,
                };
                let web: *mut Object =
                    msg_send![web, initWithFrame: frame configuration: configuration];
                if web.is_null() {
                    return None;
                }
                let _: () = msg_send![parent, addSubview: web];
                let _: () = msg_send![web, setAutoresizingMask: 0u64];
                Some(Self { parent, web })
            }
        }

        /// Lays the web view over `bounds`, given in the window's coordinates
        /// from its top left corner.
        pub fn place(&self, bounds: Bounds<Pixels>) {
            // SAFETY: as in `attach`; the view is alive as long as the app is.
            unsafe {
                let size: Rect = msg_send![self.parent, bounds];
                let height = f32::from(bounds.size.height) as f64;
                let top = f32::from(bounds.origin.y) as f64;
                // The parent view is not flipped: its origin is bottom left.
                let frame = Rect {
                    x: f32::from(bounds.origin.x) as f64,
                    y: size.height - top - height,
                    width: f32::from(bounds.size.width) as f64,
                    height,
                };
                let _: () = msg_send![self.web, setFrame: frame];
            }
        }

        pub fn load(&self, url: &str) {
            let Ok(url) = CString::new(url) else {
                return;
            };
            // SAFETY: as in `attach`.
            unsafe {
                let text: *mut Object = msg_send![class!(NSString), alloc];
                let text: *mut Object = msg_send![text, initWithBytes: url.as_ptr() length: url.as_bytes().len() encoding: 4u64];
                if text.is_null() {
                    return;
                }
                let address: *mut Object = msg_send![class!(NSURL), URLWithString: text];
                let _: () = msg_send![text, release];
                if address.is_null() {
                    return;
                }
                let request: *mut Object = msg_send![class!(NSURLRequest), requestWithURL: address];
                let _: () = msg_send![self.web, loadRequest: request];
            }
        }

        /// A local file, with its folder as the read root, so the page can pull
        /// in the styles and images that sit next to it.
        pub fn load_file(&self, path: &std::path::Path) {
            let Some(folder) = path.parent() else {
                return;
            };
            let Ok(file) = CString::new(path.to_string_lossy().as_bytes()) else {
                return;
            };
            let Ok(root) = CString::new(folder.to_string_lossy().as_bytes()) else {
                return;
            };
            // SAFETY: as in `attach`.
            unsafe {
                let file_url = Self::file_url(&file);
                let root_url = Self::file_url(&root);
                if file_url.is_null() || root_url.is_null() {
                    return;
                }
                // The URLs are autoreleased: releasing them here frees them
                // twice and takes the app down.
                let _: () =
                    msg_send![self.web, loadFileURL: file_url allowingReadAccessToURL: root_url];
            }
        }

        /// An autoreleased `NSURL` for a filesystem path.
        unsafe fn file_url(path: &CString) -> *mut Object {
            let text: *mut Object = msg_send![class!(NSString), alloc];
            let text: *mut Object = msg_send![text, initWithBytes: path.as_ptr()
                length: path.as_bytes().len() encoding: 4u64];
            if text.is_null() {
                return std::ptr::null_mut();
            }
            let url: *mut Object = msg_send![class!(NSURL), fileURLWithPath: text];
            let _: () = msg_send![text, release];
            url
        }

        /// Loads `html` as the page: `baseURL:` is empty, so the page has no
        /// folder of its own to resolve links against yet.
        pub fn load_html(&self, html: &str) {
            let Ok(html) = CString::new(html) else {
                return;
            };
            // SAFETY: as in `attach`.
            unsafe {
                let text: *mut Object = msg_send![class!(NSString), alloc];
                let text: *mut Object = msg_send![text, initWithBytes: html.as_ptr()
                    length: html.as_bytes().len() encoding: 4u64];
                if text.is_null() {
                    return;
                }
                let _: () = msg_send![self.web, loadHTMLString: text baseURL: std::ptr::null_mut::<Object>()];
                let _: () = msg_send![text, release];
            }
        }

        pub fn set_hidden(&self, hidden: bool) {
            // SAFETY: as in `attach`.
            unsafe {
                let value = if hidden { YES } else { NO };
                let _: () = msg_send![self.web, setHidden: value];
            }
        }
    }

    impl Drop for WebView {
        fn drop(&mut self) {
            // SAFETY: the view is ours and the window outlives the panel.
            unsafe {
                let _: () = msg_send![self.web, removeFromSuperview];
                let _: () = msg_send![self.web, release];
            }
        }
    }

    /// gpui's own `NSView` of the window, the one the web view is added to.
    fn parent_view(window: &Window) -> Option<*mut Object> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        Some(appkit.ns_view.as_ptr() as *mut Object)
    }

    /// WebKit is not linked: loading it at runtime registers its classes, so
    /// `class!(WKWebView)` finds them.
    fn load_webkit() {
        static ONCE: Once = Once::new();
        ONCE.call_once(|| {
            let path = CString::new("/System/Library/Frameworks/WebKit.framework/WebKit")
                .expect("path has no NUL");
            // SAFETY: a library path that exists on every macOS.
            unsafe {
                libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::is_page;
    use std::path::Path;

    #[test]
    fn pages_go_to_the_browser_and_other_files_do_not() {
        assert!(is_page(Path::new("/repo/index.html")));
        assert!(is_page(Path::new("/repo/ARCHITECTURE.HTM")));
        assert!(!is_page(Path::new("/repo/src/main.rs")));
        assert!(!is_page(Path::new("/repo/html")));
    }
}
