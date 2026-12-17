# Security Notes

- No telemetry, hosted compiler, model, or remote source upload.
- MCP is read-only by default. `--allow-new-output` explicitly permits only supported DTO
  conversions into new directories beneath the canonical startup root; no shell, replacement,
  restore, install, or project-script execution is available.
- MCP conversion jobs are capped at two concurrent jobs and 64 retained entries. Cancellation is
  accepted only before atomic publish, with staged output removed at safe cancellation boundaries.
- MCP roots requests at its startup directory and checks canonical paths.
- Project scanning does not follow symlinks and prunes common dependency/build directories.
- Scaffold output defaults to a new directory; generation stages before publishing.
- Destructive replacement and restore require explicit CLI switches plus exact typed confirmations.
- Target project dependencies and scripts are never installed or run automatically.

This is an early implementation and has not had a dedicated security review. The complete threat
model, transaction/recovery design, dependency audit, and process runner described by the plan
remain future work.
