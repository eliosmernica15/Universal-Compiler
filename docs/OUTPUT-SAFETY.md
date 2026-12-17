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

`backups [directory]` lists sibling `.universal-backup-*` directories. `restore` requires
`--allow-destructive` plus `UNIVERSAL-RESTORE-CONFIRMED` and replaces the destination with the
selected backup. MCP exposes no replacement or restore tool.

The TypeScript DTO converter also writes only to a new destination and stages its generated
directory before publishing. It does not modify the source project.
