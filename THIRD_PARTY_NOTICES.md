# Third-Party Notices

Direct Rust dependencies are recorded in [`licenses/third-party.json`](licenses/third-party.json).
That register is incomplete and does not replace a transitive dependency license audit; the
locked graph in `Cargo.lock` plus `deny.toml` is the authoritative policy surface.

The Tree-sitter C runtime (`tree-sitter`, MIT) and the TypeScript/TSX, Python and Go grammars
(`tree-sitter-typescript`, `tree-sitter-python`, `tree-sitter-go`, all MIT) contain native C
code compiled at build time by the `cc` crate. They are third-party dependencies, not
first-party code. `cargo deny` and `cargo audit` cover the resolved graph.

The official `rmcp` SDK (3.15.0) backs the MCP stdio service and transport. Exact workspace pins
for `unicode-ident` 1.0.0 and `unicode-normalization` 0.1.24 keep the resolved dependency graph
within the approved license allowlist; newer compatible releases currently declare
Unicode-3.0 terms, which are not allowed by `deny.toml`. These direct dependencies are policy
pins, not SDK features. All integrated dependencies remain subject to the allowlist in
`deny.toml` and CI license checks (CI is configured but has not yet started a job).
