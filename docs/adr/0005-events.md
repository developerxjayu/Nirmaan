# 5. The engine reports events; frontends only render

Status: accepted.

Decision: the engine emits `Event`s and asks questions through `Interactor`.

Consequences: the TUI, headless output and session replay share one source of
truth, and the engine is tested without a terminal.
