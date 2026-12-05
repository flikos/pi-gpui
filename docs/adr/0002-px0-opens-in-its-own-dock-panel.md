# px0 opens in its own dock panel

Status: accepted, 2026-12-05

px0 is a local HTTP server that serves its UI as a web page, so showing it
inside the app means embedding a browser. The `Edit` button of the File panel
always opened Zed and ignored the `open_in` setting.

Decision: a fifth dock panel, `px0`, in the right dock, holding a `WKWebView`
on px0's page. The `Edit` button of the File panel opens px0 there and does not
read `open_in`; where px0 is not installed, the button keeps today's behaviour
(Zed, else the system editor).

- One px0 process at a time, for the workspace of the active chat: started with
  `-no-open -port 0`, its port read from the `url` line it prints, killed when
  the panel is hidden or the workspace changes.
- The panel shows the last file opened with `Edit`, as the `?path=` query
  parameter. It keeps no tabs of its own: the way back to another file is the
  file tree, as px0 has its own navigation inside the page.
- The panel header has one button: open the same file in the browser.
- A native webview always draws above everything gpui draws, so it is hidden
  while a menu, the palette or a dialog is open.
- macOS only. Linux has no webview: px0 stays an external program there, and
  the panel does not appear.

Considered: a native panel that drives px0 through its HTTP API without
embedding — rejected, it does not show px0's interface, which is what was
asked for.

Consequences: every new overlay in the app must also hide the webview, and
keyboard shortcuts reach the page while the panel has focus.