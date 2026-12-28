# Known issues

- No real provider has been called, so request or stream details may be wrong.
- Security limits are listed in [SECURITY](../architecture/SECURITY.md).
- A process that detaches from its group (Unix), or outlives its parent
  (Windows), can survive after a command ends.
- The destructive-command check does not know PowerShell commands.
- Token counts are estimated from bytes, so compaction can trigger early or late.
- Replies are shown as plain text, without markdown rendering.
- Mouse capture stops the terminal's own text selection; most terminals allow it
  with Shift held.
- The database has no schema version.
- An activity card from a reopened session has no duration.
