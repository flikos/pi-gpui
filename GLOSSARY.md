# Glossary

**Dock** — one of the two side columns of the window, left and right. A dock
holds panels and shows one of them at a time. It can be hidden, and it can hold
no panels at all.

**Panel** — one view inside a dock: Projects, Files, File, Changes, Overview or
px0. Panels move between docks, and the layout is saved between runs.

**Dock share** — the width of the right dock as a fraction of the window width,
so it keeps its proportion when the window is resized. A share is stored as the
user's preference: limits apply when the dock is drawn and dragged, and never
overwrite the preference. The left dock has no share: its width is fixed.

**Main area** — the middle of the window: the tab bar and the chat. With both
docks open it keeps 60% of the window; with one dock open, that dock and the
main area take half the window each.

**Dock minimum** — the narrowest a dock may get: 14% of the window for the
right one. The left dock is a fixed 300 px instead, and steps aside when the
main area would drop below 40% of the window.

**File panel** — the built-in read-only viewer with folder tabs, opened from the
file tree.

**Browser panel** — a web view in the right dock, showing a page gpui cannot
draw: generated HTML, or px0.

**px0** — a code navigator installed separately, serving its interface as a web
page. The app starts it for the open project and shows it in the Browser panel;
the `Edit` button of the File panel opens the file there.

**Block** — one piece of selectable text: a message, a paragraph, a list item.
Its key carries its place in the transcript (`12:md3.1`), which is how a
selection knows what lies between its ends.

**Selection** — the text picked with the mouse, from the block where the drag
started to the block under the pointer. Copy joins its parts with a newline.