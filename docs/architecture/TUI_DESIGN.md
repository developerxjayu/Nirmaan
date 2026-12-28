# Terminal interface

`apps/nirmaan-tui`, built on ratatui. It draws state and sends input; all work
happens in the engine.

- **Welcome:** banner (spaced text on narrow screens) and two aligned columns of commands.
- **Bottom:** slash popup, queued messages, input, status line (mode, permissions,
  model, thinking level, directory, state). Fields wrap on narrow screens.
- **Menus and dialogs:** numbered two-column list with `›` marker; type to filter.
- **Activity card:** one per task. Collapsed, the header shimmers. Expanded, the
  running event shimmers instead. Events open to show input, output and diffs.
- **Sidebar:** `←` on an empty input, or Ctrl+B.

Rules:

- Model and tool text is stripped of control and bidirectional characters.
- A new approval or question dialog ignores typing until the keyboard has been
  quiet for 0.6 s, so keys already in flight cannot approve a command.
- Delete, clear and `unrestricted` confirmations default to Cancel.
- Reduced motion turns off the shimmer.

Not built: themes, markdown rendering, media attachment.
