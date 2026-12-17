# Third-Party Notices

Direct Rust dependencies are recorded in [`licenses/third-party.json`](licenses/third-party.json).
That register is incomplete and does not replace a transitive dependency license audit.

The official `rmcp` SDK (3.15.0) backs the MCP stdio service and transport. Exact workspace pins
for `unicode-ident` 1.0.0 and `unicode-normalization` 0.1.24 keep the resolved dependency graph
within the approved license allowlist; newer compatible releases currently declare
Unicode-3.0 terms, which are not allowed by `deny.toml`. These direct dependencies are policy
pins, not SDK features. All integrated dependencies remain subject to the allowlist in
`deny.toml` and CI license checks.
