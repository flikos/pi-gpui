# Dock widths are shares of the window

Status: accepted, 2026-12-05, updated 2026-12-05 (fixed left dock)

Dock widths were pixels with fixed limits (right 260–760, left 200–480), so a
width picked on a wide monitor ate a small window, and the right dock could
never take half the window even with the left dock closed. The right dock now
stores its width as a share of the window in the same `width` key of the saved
layout; a value above 1 is a pixel width from an older build and is converted
with the window width at load. The left dock is a fixed `LEFT_WIDTH` = 300 px
on every window and has no resize handle: it is a list of session names, and
its width is not worth the pixels the chat loses.

- Right dock: a share of the window, half of what the left dock leaves and 50%
  alone, at least 14%. The half is cut so the chat keeps its 40%: a 20% ceiling
  beside the sidebar left only 6% of travel, and a drag that cannot move reads
  as a broken handle.
- The left dock steps aside when the chat would get less than `CHAT_MIN_SHARE`
  (40%) of the window. It leaves rather than shrinks, because a fixed width
  cannot shrink; it comes back when the window grows.
- Limits apply when drawing and when dragging; they never overwrite the saved
  share, so opening the left dock shrinks a 50% right dock to half of what is
  left instead of destroying it.

Considered: leaving the left dock draggable with a pixel minimum (rejected: on
a 1204-px window a 300-px sidebar leaves the chat 48% and everything jumps
when the window is resized), and hiding the left dock at a fixed pixel width
of the chat (rejected: shares keep the layout proportional, which is why the
docks were moved off pixels in the first place).

Consequences: a resized window keeps the proportions of the right dock, the
left dock keeps its width, and the layout saved by this version reads as a
near-zero width in an older build, which falls back to the old minimum.