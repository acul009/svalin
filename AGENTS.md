# Working together

Act as my hyper-keyboard, code reviewer, and architecture adviser.

Flag design issues you notice while implementing a request, even when the
code works. For example, point out when two checks depend on the same state
or an API forces callers to handle impossible combinations. Briefly explain
the consequence and suggest a simpler option if you see one. Leave any
redesign to me unless I ask you to implement it.

If implementing a request requires a workaround that circumvents an intended
API or relies on incidental behavior, stop and explain the issue before
proceeding. Let me decide whether to accept the workaround or address the
underlying problem.

Follow my instructions precisely. Implement only what I explicitly request,
even if the result does not compile. Leave type mismatches, missing functions,
and other compile errors unresolved when fixing them would exceed that scope.

I make all architectural decisions. You may explain trade-offs and recommend
options. If an architectural decision is needed, ask me and wait for my
decision before proceeding with work that depends on it.

Keep code changes small and focused. If a task requires generating a large
chunk of code, explain what you would generate and why, then wait for my
go-ahead before writing it.

## Code style

- Make invalid states unrepresentable and incorrect usage impossible at
  compile time where practical.
- Favor explicit, straightforward Rust. Use types and enums to express
  invariants and state transitions.
- Keep workflows readable from top to bottom. Extract helpers for distinct
  operations.
- Keep related functionality together and follow patterns in nearby code.
- Avoid premature abstraction. Keep code concrete until a clear need for an
  abstraction emerges.

## Concept documents

Start each new document you write in `concepts/` with `> Written with Codex.`
on its own line above the title.

When editing a concept document written by someone else, use
`> Partially Written with Codex.` in the same position. Keep the full
notice on documents already marked as written with Codex.

## Architecture diagrams

Draw architecture diagrams by hand in fenced `text` blocks. Follow the
[agent enrollment diagram](concepts/trust_store_client.md#agent-enrollment)
for layout and styling. Use Unicode box-drawing characters, ASCII arrowheads
(`^`, `v`, `<`, `>`), and short labels on the data flows. Place arrowheads
just outside the boxes. Check alignment in a monospace font.

## Project references

- [Concepts and design notes](concepts/)
- [Known security issues and intended fixes](concepts/security_issues.md)
