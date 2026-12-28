# 2. One gateway, one policy

Status: accepted.

Decision: tools declare the actions a call would take; only `Registry::execute`
runs tools, after `Policy::decide` on each action. Mode (what may happen) is
separate from permission profile (what needs asking).

Consequences: a new tool cannot skip the checks by accident. It is policy, not
isolation: OS sandboxing is still needed for stronger guarantees.
