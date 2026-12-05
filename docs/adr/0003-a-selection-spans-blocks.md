# A selection spans blocks

Status: accepted, 2026-12-05

Text in the transcript is painted block by block: one message, one paragraph,
one list item each. A selection used to live inside a single block, so dragging
from one paragraph into the next selected nothing. Now the selection has two
ends, each a block and a byte offset, and every block paints the part that falls
between them: the start block from its anchor to its end, the blocks in between
whole, the end block up to its head.

- Blocks are ordered by the numbers their keys already carry
  (`{row}:md3.1` is `[row, 3, 1]`), which is the order the transcript paints
  them in. No extra order field to keep in sync.
- Every painted block registers its text with the selection, because Copy has
  to read blocks the drag passed over. Only painted blocks are known, and only
  they can be selected.
- The far end follows the pointer: the block under the pointer takes it, and
  the block holding it keeps following the pointer past its own edges.
- Copy joins the picked parts with a newline, so paragraphs stay separate lines.

Considered: passing an explicit order into every block (rejected: a new
parameter at a dozen call sites, all to re-derive what the key already says).

Consequences: keys are now load-bearing for order, so a block whose key has no
numbers sorts first and cannot take part in a selection with the transcript.