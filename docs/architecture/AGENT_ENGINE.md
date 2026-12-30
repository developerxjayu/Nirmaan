# Agent engine

`crates/nirmaan-agent`. One loop: call the model, run its tool calls through the
gateway, give back the results, repeat.

## One step

1. Stop if interrupted, or at the step or runtime limit.
2. Compact the context if it is over budget ([how](CONTEXT_MANAGEMENT.md)).
3. Call the model, retrying failures that can heal.
4. Run the tool calls. Reads that cannot change anything run together; everything
   else runs alone, in order.
5. Append results, news from background processes, and messages you typed
   meanwhile.

## Stopping

| Outcome | When |
|---|---|
| Completed | The model replies without tool calls, after the checks below |
| Cancelled | You interrupt; the running command is killed |
| Stalled | The same call gives the same result 5 times, or 8 tool errors in a row |
| LimitReached | Step or runtime limit, or the reply hit the output limit |
| Failed | A provider error that retrying cannot fix, a refusal, or two empty replies |

After 3 identical call-and-result pairs, a note in the result tells the model to
change approach. A real file change resets the count. At a step or runtime limit
the model is asked once, without tools, to report where it got to.

## Checks before "done"

Each is asked at most once or twice, so they cannot loop:

- **Open plan steps:** finish them, or say why not.
- **Unchecked code** (build mode): code changed in a project with a build file and
  no command was run: run the build or tests, or say why not. Commands that only
  look (`ls`, `cat`, `git status`, …) do not count. Turn off with
  `verify_changes`.
- **Goal mode:** check each success criterion against tool results, and again if
  changes are still unverified.
- **Output limit:** continue from where the reply stopped, up to twice.

These are prompts to verify, not proof of correctness. The final summary lists
changed files and the commands run since the last change from tool records.

## Retries

Rate limits, server errors and network failures retry with exponential backoff
(1 s doubling to 60 s, or the server's `Retry-After`), up to `max_retries`.
Authentication and invalid requests do not retry.

## Follow-ups

Messages typed while working join the task after the current step. After an
interrupted or failed run, unsent ones return to the input box.

## Delegation

The `delegate` tool runs the same loop one level down:
[subagents](SUBAGENT_SYSTEM.md).
