# Agent engine

`crates/nirmaan-agent`.

## Stopping

| Outcome | When |
|---|---|
| Completed | The model replies without tool calls |
| Cancelled | You interrupt; the running command is killed |
| Stalled | The same call gives the same result 5 times, or 8 tool errors in a row |
| LimitReached | Step or runtime limit, or the reply hit the output limit |
| Failed | A provider error that retrying cannot fix, or a refusal |

After 3 identical call-and-result pairs, a note in the result tells the model to
change approach. A real file change resets the count.

## Retries

Rate limits, server errors and network failures retry with exponential backoff
(1 s doubling to 60 s, or the server's `Retry-After`), up to `max_retries`.
Authentication and invalid requests do not retry.

## Goal mode

No step limit by default. When the model says it is done, the engine asks it once
to check each success criterion against tool results, and once more if files
changed and no command has succeeded since. This is a prompt to verify, not a
proof of correctness.

## Context

When the estimate (4 bytes per token) passes 80% of `context_tokens`, or the
provider says the prompt is too long:

1. Old tool output is shortened and old provider reasoning dropped.
2. If still too big, older turns are replaced by a model-written summary. Your
   own messages from that part are copied into it (each up to 2,000 characters).

The database keeps the full history. Cuts never separate a tool call from its
result, and a history broken by a crash is repaired on load.

## Follow-ups

Messages typed while working join the task after the current step. After an
interrupted or failed run, unsent ones return to the input box.
