# CodeGuard Workflow (Auto-Enforced)

1. Bundle 2+ read/explore queries (`outline`, `read_symbol`, `references`, `reuse`, `context`) into ONE `codeguard_batch` call (or pipe JSONL into `codeguard batch --stdin` when filtering large results via script) instead of sequential turns.
2. On large files (>250 lines), use `codeguard_outline` then `codeguard_read_symbol` (read small files <150 lines directly).
3. Before refactoring or renaming any symbol, call `codeguard_references` with `include_enclosing_symbol: true` to get AST-verified callers & containing functions in one call.
4. Before creating new components, helpers, composables, services, enums, or constants, call `codeguard_context` (use `sections` for targeted slices; static sections auto-deduplicate per session) and `codeguard_find_reuse`.
5. Never hardcode routes, permission codes, inline user-facing strings, or insert inline lint/type suppression directives — `PreToolUse` / `PostToolUse` (`edit_file|write_file` + `run_command`) hooks catch them automatically, so skip manual `codeguard_check_file` after small edits.
6. Before finishing any code change, run `codeguard_final_verify` (`scope: 'changed'`, `deep: true` for final build/typecheck). Do not call `codeguard_audit_debt` just to verify your own diff (for repo debt inspection, `codeguard_audit_debt` defaults to compact `format: 'json'` returning summary counts + NEW issues only; pass `include_baseline: true` or `format: 'md'` only when inspecting legacy `[BASELINE]` items).
