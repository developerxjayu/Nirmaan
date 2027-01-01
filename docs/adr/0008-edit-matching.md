# ADR 0008: Edits match strictly in steps, never by similarity

Status: accepted (0.3.0)

## Context

Models often send text with different indentation, trailing spaces or quote
characters than the file has. Refusing every such edit wastes turns. Some
agents fall back to similarity scores, which can replace the wrong block.

## Decision

A fixed ladder (exact, plain characters, trailing space, indentation) in which
every line must agree and a loose match must be unique. Indentation is carried
over only when the matched lines determine it. The same code serves
`edit_file` and `apply_patch`.

## Consequences

- A misremembered word is an error with the closest text shown, not a guess.
- Some edits another agent would have forced through need a second turn.
