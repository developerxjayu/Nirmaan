# Context management

The model sees a limited window. The store keeps everything; only what is *sent*
gets smaller.

## Measuring

- The estimate is bytes ÷ 4 over the system prompt, tool schemas and messages.
- After each reply the provider's reported input tokens correct the estimate, so
  it adapts to the model, the language and the content.

## Budget

- **Window**: the model's `context_window` if configured (or reported by the
  provider when the model is added), capped by `limits.context_tokens`.
- **Reserve** for the reply: the larger of 15% and 16,000 tokens, but never more
  than a quarter of the window.
- Compaction starts when the estimate passes *window − reserve*.

## Layers, cheapest first

1. **At the source.** A tool result over 30,000 characters keeps its start and
   end; the full text is saved to a private file the agent can read or search.
   `read_file` returns large files a page at a time.
2. **Pruning.** Older tool results and large written-file arguments become
   one-line stubs that say what ran and how it ended. A recent tail, sized in
   tokens, stays untouched.
3. **Summary.** If that is not enough, older turns are replaced by a digest:
   - your messages, verbatim, newest first within a budget;
   - a structured summary (objective, constraints, decisions, progress, next
     steps, relevant files, critical details) which the next compaction
     *updates* instead of summarising a summary;
   - the files read and changed, the current plan, and the commits, pushes and
     GitHub posts already made, taken from tool records rather than from the
     model's memory of them.
4. **Emergency.** If the provider still says the request is too long, compaction
   repeats with smaller targets. If summarising itself fails, a digest is built
   from the records alone.

## Instruction files

Part of the system prompt, so compaction never drops them
(`crates/nirmaan-agent/src/instructions.rs`).

- Order, general to specific: your own, the project from its repository top down
  to the workspace, then folders below the workspace.
- A folder's file loads when a file tool first works in that folder. The system
  prompt is rebuilt for the next request, and the model is told.
- A change in a folder whose file the model has not seen is not made: the file
  loads and the model makes the change again.
- A resumed session, and a subagent, start with the folders already worked in.
  They are worked out from the conversation and the summary's file lists.
- Budget: 32 characters per 100 tokens of window (about 8%), between 3,000 and
  32,000. Short files stay whole; long ones share the rest and keep their start
  and end. Past eight folders, the least recently used are only named.

## Task guidance

`/init`, `/review` and `/plan` add their instructions to the system prompt for
that one task. They survive compaction and are not carried into the next task or
the transcript.

## Guarantees

- A tool call is never separated from its result.
- The digest and kept messages are saved, so the next task in a session starts
  from them without summarising again.
- After two compactions in a row that cannot get under budget, automatic
  compaction stops and says so, instead of looping.
- After compaction the agent must re-read a file before replacing it whole.

## Controls

- `/context` shows where the tokens go.
- `/compact [focus]` compacts now, optionally saying what to keep.
- The status line shows how full the window is.
- `/agent-config` sets the budget.

## Limits

- Token counts are estimates between replies.
- Nirmaan cannot detect a server that silently truncates long prompts (some local
  servers do). Set the model's window correctly.
