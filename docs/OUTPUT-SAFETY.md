# Output Safety

Current scaffold generation defaults to a new sibling directory and accepts only a destination directory that does not exist and whose
parent already exists. The parent is canonicalized, content is generated into a unique sibling
staging directory, and the staging directory is renamed to the destination after generation.
Existing output is never overwritten; a failed generation removes its staging directory.

The source directory is not modified. No package installation, build, test, or project-defined
script is run.

Explicit scaffold replacement is available through `replace`. It requires
`--allow-destructive` plus the exact typed confirmation `UNIVERSAL-REPLACE-CONFIRMED`. Generation
uses a sibling staging directory, the existing destination is renamed to a sibling backup, and
the staged replacement is renamed into place. A failed swap restores the backup. Git worktree
transactions remain unimplemented.

Replacement, restore, and other destructive publishes are journaled. A private
`.universal-transaction-<id>.json` file beside the output records the operation, destination,
staging and backup paths, and the phase (`staged`, `destination-moved`, `published`) before each
filesystem step. `universal recover [directory]` reports interrupted transactions without
changing anything; `universal recover <dir> --run --confirm UNIVERSAL-RECOVER-CONFIRMED` rolls
them back or completes them. Journals whose paths are not siblings of the journal, or whose
state is inconsistent, are reported for manual review and left untouched. The MCP server can
inspect transactions read-only; it has no recovery write tool.

`backups [directory]` lists sibling `.universal-backup-*` directories. `restore` requires
`--allow-destructive` plus `UNIVERSAL-RESTORE-CONFIRMED` and replaces the destination with the
selected backup.

The TypeScript DTO and module converters also write only to a new destination and stage
their generated directory before publishing. They do not modify the source project.

Module conversion can run a process-isolated validator over read-only staged file contents
before the staging directory is renamed. The host owns the publication decision (failed status,
error severity or an explicit blocking flag stops publication), so a blocked conversion leaves
no destination and its staging directory is removed. Validators receive no writable output
path. This is a protocol restriction, not an OS sandbox: an installed plugin executable still
runs with the invoking user's permissions, which is why installation is explicit.
