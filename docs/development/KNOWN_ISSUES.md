# Known issues

- No real model or search API has been called, so request or stream details may
  be wrong. The search request shapes follow each service's documentation.
- Security limits are listed in [SECURITY](../architecture/SECURITY.md).
- No release has been published, so installing builds from source.
- Release downloads are checked by SHA-256 but not signed.
- A process that detaches from its group (Unix), or outlives its parent
  (Windows), can survive after a command or background process ends.
- Background processes do not get a terminal, so programs that require one fail.
- The destructive-command check does not know PowerShell commands.
- Token counts are estimated from bytes between replies, so compaction can
  trigger early or late.
- Pages that build their content with JavaScript read as nearly empty without a
  Firecrawl key. PDFs and other binary files are not converted.
- A parallel `worker` cannot run: workers take turns, as they share the files.
- Replies are shown as plain text, without markdown rendering.
- Mouse capture stops the terminal's own text selection; most terminals allow it
  with Shift held.
- The database has no schema version.
- An activity card from a reopened session has no duration.
