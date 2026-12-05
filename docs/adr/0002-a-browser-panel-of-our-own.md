# A browser panel of our own

Status: accepted, 2026-12-05

The app needs to show pages it cannot draw itself: HTML the agent generated,
and px0's interface, which is a page a local server serves. gpui has no HTML
renderer, so the page goes into a `WKWebView` added as a subview of the
window's own view, inside a Browser panel of the right dock.

- macOS only. The web view comes from WebKit, loaded at runtime so nothing has
  to be linked at build time; on Linux the panel has no web view.
- The page arrives three ways: a string (generated HTML, through
  `loadHTMLString:`), a `file:` URL, or an `http:` URL of a local server. WebKit
  refuses top-level `data:` URLs, which is why the string path exists.
- A native subview draws above everything gpui draws, so the panel hides it
  while a menu, the palette or the shortcuts sheet is open: the hub reports
  that state every frame.
- px0 rides the same panel: the app starts `px0 -no-open -port 0 <project>`,
  reads the address from the `url` line it prints, and opens that address here,
  with the file asked for as the `?path=` parameter. The panel is switched to
  before px0 starts, since px0 is killed whenever its page is not on screen,
  and px0's output is drained after that line: a pipe nobody reads fills up and
  stops the server.

Considered: a separate panel per page kind (rejected: one web view, one panel),
and reaching px0 only through its own panel (rejected: the same mechanism
already shows generated HTML, and px0 is one URL among others).

Consequences: the page has its own scrolling and its own keyboard handling, so
shortcuts like ⌘K reach it while it has focus; the File panel keeps its native
editor instead. Every new overlay in the app must also hide the web view.