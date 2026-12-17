# Third-Party Notices

Direct Rust dependencies are recorded in [`licenses/third-party.json`](licenses/third-party.json).
That register is incomplete and does not replace a transitive dependency license audit.

The official `rmcp` SDK was evaluated at version 3.15.0 but not integrated: its dependency graph
includes Unicode-3.0 terms that are not in the approved allowlist. The first-party MCP adapter
implements a deliberately limited subset. All integrated dependencies remain subject to the
allowlist in `deny.toml` and CI license checks.
