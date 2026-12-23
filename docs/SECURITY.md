# Security Notes

- No telemetry, hosted compiler, model, or remote source upload.
- MCP is read-only by default. `--allow-new-output` explicitly permits only supported
  DTO and module conversions (TypeScript, Python, JSDoc-typed JavaScript and Go sources
  to Python, Rust or Go module targets, plus TypeScript DTOs) into new directories
  beneath the canonical startup root; no shell, replacement, install, or project-script
  execution is available. A workspace authorization file can narrow this further.
- MCP conversion jobs are capped at two concurrent jobs and 64 retained entries. Cancellation is
  accepted only before atomic publish, with staged output removed at safe cancellation boundaries.
- MCP task, progress, and elicitation support follows protocol negotiation; legacy
  `initialize` sessions negotiate at most `2025-11-25` and receive an explicit error for
  MRTR elicitation instead of a silent approximation.
- MCP roots requests at its startup directory and checks canonical paths.
- Project scanning does not follow symlinks and prunes common dependency/build directories.
- New output defaults to a new directory; generation stages before publishing. Destructive
  replacement and restore require explicit CLI switches plus exact typed confirmations;
  interrupted operations are journaled and recoverable.
- Dynamic plugins run as isolated subprocesses with bounded messages, timeouts, a cleared
  environment, and validated manifests; installation is explicit and MCP cannot install or
  remove them. This is process isolation, not an OS sandbox: native plugins run with the
  invoking user's permissions and are trusted/unsandboxed by decision.
- Target project dependencies and scripts are never installed or run automatically. Optional
  compile checks use fixed commands only after `--allow-execution` and a typed confirmation.

The threat model and review record is [`THREAT-MODEL.md`](THREAT-MODEL.md). This is an early
implementation and has not had a dedicated independent security review; native plugin
sandboxing, plugin signing, dependency installation and an approved installer remain future
work. Remote CI has never started, so supply-chain checks are local-only.
